use anyhow::Result;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{info, warn};

use crate::preview::{PreviewFrame, yuyv_to_downscaled_bgra};
use crate::sink::{PixelFormat, VideoFrame, VirtualCameraSink};
use crate::state::DecoderConfig;

fn build_video_filter(width: u32, height: u32, rotation_deg: u16, mirror: bool) -> String {
    let mut parts = Vec::new();
    match rotation_deg {
        90 => parts.push(format!(
            "transpose=1,scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
        )),
        180 => parts.push(format!("hflip,vflip,scale={width}:{height}")),
        270 => parts.push(format!(
            "transpose=2,scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2"
        )),
        _ => parts.push(format!("scale={width}:{height}")),
    }
    if mirror {
        parts.push("hflip".to_string());
    }
    parts.join(",")
}

/// Scans an Annex-B byte slice for `(nal_start_index, nal_type)` pairs.
fn find_nal_units(data: &[u8]) -> Vec<(usize, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if i + 4 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                out.push((i, data[i + 4] & 0x1F));
                i += 5;
                continue;
            } else if data[i + 2] == 1 {
                out.push((i, data[i + 3] & 0x1F));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn contains_idr(data: &[u8]) -> bool {
    find_nal_units(data).iter().any(|&(_, t)| t == 5)
}

fn extract_sps_pps(data: &[u8]) -> Option<Vec<u8>> {
    let nals = find_nal_units(data);
    let first_sps = nals.iter().find(|&&(_, t)| t == 7)?.0;
    let after_pps = nals
        .iter()
        .find(|&&(pos, t)| pos > first_sps && t != 7 && t != 8)
        .map(|&(pos, _)| pos)
        .unwrap_or(data.len());
    Some(data[first_sps..after_pps].to_vec())
}

async fn wait_for_reconfigure(
    cfg_rx: &mut watch::Receiver<DecoderConfig>,
    current: DecoderConfig,
) -> bool {
    loop {
        if cfg_rx.changed().await.is_err() {
            return false;
        }
        let next = *cfg_rx.borrow_and_update();
        if next.profile.width != current.profile.width
            || next.profile.height != current.profile.height
            || next.rotation_deg != current.rotation_deg
            || next.mirror != current.mirror
        {
            return true;
        }
    }
}

pub async fn run_decoder_pipeline<S: VirtualCameraSink + 'static>(
    mut cfg_rx: watch::Receiver<DecoderConfig>,
    mut video_rx: mpsc::Receiver<Vec<u8>>,
    mut sink: S,
    preview_tx: watch::Sender<Option<Arc<PreviewFrame>>>,
    preview_enabled: Arc<AtomicBool>,
    fps_tx: watch::Sender<u32>,
) -> Result<()> {
    let mut cached_sps_pps: Option<Vec<u8>> = None;
    let mut is_restart = false;

    loop {
        let cfg = *cfg_rx.borrow_and_update();
        let profile = cfg.profile;
        let (width, height) = match sink.configure(profile.width, profile.height, PixelFormat::Yuyv)
        {
            Ok(()) => (profile.width, profile.height),
            Err(e) => {
                let (cur_w, cur_h) = sink.current_size();
                if cur_w > 0 && cur_h > 0 {
                    warn!("Virtual cam busy ({e}); scaling output to {cur_w}x{cur_h}");
                    (cur_w, cur_h)
                } else {
                    return Err(e);
                }
            }
        };
        let frame_len = PixelFormat::Yuyv.frame_byte_len(width, height);
        let vf = build_video_filter(width, height, cfg.rotation_deg, cfg.mirror);

        let mut child = Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-probesize",
                "524288",
                "-analyzeduration",
                "500000",
                "-flags",
                "low_delay",
                "-hwaccel",
                "auto",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-vf",
                &vf,
                "-pix_fmt",
                "yuyv422",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()?;

        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");

        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let mut sps_pps_state = cached_sps_pps.clone();
        let mut waiting_for_idr = is_restart;

        let writer_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stop_rx => return (Some(video_rx), sps_pps_state),
                    maybe_chunk = video_rx.recv() => {
                        let Some(chunk) = maybe_chunk else { return (None, sps_pps_state); };

                        if let Some(hdr) = extract_sps_pps(&chunk) {
                            sps_pps_state = Some(hdr);
                        }

                        if waiting_for_idr {
                            if !contains_idr(&chunk) {
                                continue;
                            }
                            waiting_for_idr = false;
                            // Ensure ffmpeg always sees SPS/PPS right before the first IDR
                            if extract_sps_pps(&chunk).is_none()
                                && let Some(ref hdr) = sps_pps_state
                                && stdin.write_all(hdr).await.is_err()
                            {
                                return (Some(video_rx), sps_pps_state);
                            }
                        }

                        if stdin.write_all(&chunk).await.is_err() {
                            return (Some(video_rx), sps_pps_state);
                        }
                    }
                }
            }
        });

        let (frame_tx, mut frame_rx) = mpsc::channel::<Vec<u8>>(2);
        let preview_tx_clone = preview_tx.clone();
        let preview_enabled_clone = preview_enabled.clone();
        let fps_tx_clone = fps_tx.clone();

        let mut reader_task = tokio::spawn(async move {
            let mut frame_buf = vec![0u8; frame_len];
            let mut frame_count: u32 = 0;
            let mut last_log = tokio::time::Instant::now();
            let mut last_preview = tokio::time::Instant::now();

            loop {
                match stdout.read_exact(&mut frame_buf).await {
                    Ok(_) => {
                        frame_count += 1;
                        if last_log.elapsed().as_secs() >= 1 {
                            info!("Decoded & pushing {frame_count} fps ({width}x{height} YUYV)");
                            let _ = fps_tx_clone.send(frame_count);
                            frame_count = 0;
                            last_log = tokio::time::Instant::now();
                        }

                        let _ = frame_tx.try_send(frame_buf.clone());

                        if preview_enabled_clone.load(Ordering::Relaxed)
                            && last_preview.elapsed().as_millis() >= 15
                        {
                            last_preview = tokio::time::Instant::now();
                            let preview =
                                yuyv_to_downscaled_bgra(&frame_buf, width, height, 960, 540);
                            let _ = preview_tx_clone.send(Some(Arc::new(preview)));
                        }
                    }
                    Err(e) => {
                        warn!("Decoder stdout ended: {e}");
                        let _ = fps_tx_clone.send(0);
                        break;
                    }
                }
            }
        });

        let sink_task = tokio::task::spawn_blocking(move || {
            while let Some(data) = frame_rx.blocking_recv() {
                if let Err(e) = sink.write_frame(&VideoFrame {
                    width,
                    height,
                    format: PixelFormat::Yuyv,
                    data: &data,
                }) {
                    warn!("Virtual cam write error: {e}");
                    break;
                }
            }
            sink
        });

        let mut channel_open = true;
        let mut reader_finished = false;

        tokio::select! {
            _ = &mut reader_task => {
                reader_finished = true;
                warn!("Decoder exited unexpectedly; respawning on next IDR...");
            }
            open = wait_for_reconfigure(&mut cfg_rx, cfg) => {
                channel_open = open;
            }
        }

        let _ = stop_tx.send(());
        let _ = child.kill().await;

        let (returned_rx, updated_sps_pps) = writer_task
            .await
            .unwrap_or((None, None));
        cached_sps_pps = updated_sps_pps;

        if !reader_finished {
            let _ = reader_task.await;
        }
        sink = sink_task.await?;

        if !channel_open {
            break;
        }

        is_restart = true;
        match returned_rx {
            Some(rx) => video_rx = rx,
            None => break,
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_sps_pps_and_detects_idr() {
        let mut pkt = vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2A]; // SPS
        pkt.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]); // PPS
        pkt.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]); // IDR

        let hdr = extract_sps_pps(&pkt).expect("should extract SPS/PPS");
        assert_eq!(
            hdr,
            vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2A, 0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]
        );
        assert!(contains_idr(&pkt));
        assert!(!contains_idr(&[0, 0, 0, 1, 0x41, 0x9A])); // P-frame
    }
}
