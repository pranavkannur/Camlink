mod network;
mod sink;
mod v4l2;
mod decoder;
mod gui;
mod preview;
mod theme;
mod state;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;
use camlink_protocol::{
    CONTROL_PORT, ControlMessage, PacketType, VIDEO_PORT, VideoProfile,
    read_packet, write_control, write_packet,
};
use decoder::run_decoder_pipeline;
use network::{ControlEvent, run_control_server, run_discovery_beacon, run_video_server};
use preview::PreviewFrame;
use sink::{NullSink, PixelFormat, VideoFrame, VirtualCameraSink};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::process::Command;
use tracing::{info, warn};
use v4l2::V4l2Sink;
use tokio::sync::{broadcast, mpsc, watch};
use state::{AppStatus, DecoderConfig, UiCommand};

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    if std::env::args().any(|a| a == "--test-cam") {
        return run_test_cam();
    }

    let rt = tokio::runtime::Runtime::new()?;

    if std::env::args().any(|a| a == "--mock-phone") {
        return rt.block_on(run_mock_phone());
    }

    let (preview_tx, preview_rx) = watch::channel::<Option<Arc<PreviewFrame>>>(None);
    let preview_enabled = Arc::new(AtomicBool::new(true));
    let (status_tx, status_rx) = watch::channel(AppStatus::default());
    let (ui_tx, ui_rx) = mpsc::unbounded_channel::<UiCommand>();

    if std::env::args().any(|a| a == "--headless") {
        preview_enabled.store(false, Ordering::Relaxed);
        return rt.block_on(run_backend(preview_tx, preview_enabled, status_tx, ui_rx));
    }

    let backend_preview_enabled = preview_enabled.clone();
    std::thread::spawn(move || {
        if let Err(e) =
            rt.block_on(run_backend(preview_tx, backend_preview_enabled, status_tx, ui_rx))
        {
            eprintln!("Backend error: {e}");
        }
    });

    gui::run_gui(preview_rx, preview_enabled, status_rx, ui_tx);
    Ok(())
}

async fn run_backend(
    preview_tx: watch::Sender<Option<Arc<PreviewFrame>>>,
    preview_enabled: Arc<AtomicBool>,
    status_tx: watch::Sender<AppStatus>,
    mut ui_rx: mpsc::UnboundedReceiver<UiCommand>,
) -> Result<()> {
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<ControlEvent>(32);
    let (video_tx, video_rx) = mpsc::channel::<Vec<u8>>(32);
    let (outbound_tx, _) = broadcast::channel::<ControlMessage>(16);
    let (profile_tx, profile_rx) = watch::channel(VideoProfile::P1080_30);
    let (dec_cfg_tx, dec_cfg_rx) = watch::channel(DecoderConfig::default());
    let (mbps_tx, mut mbps_rx) = watch::channel(0.0f32);
    let (fps_tx, mut fps_rx) = watch::channel(0u32);

    let outbound_for_ctrl = outbound_tx.clone();
    let profile_for_ctrl = profile_rx.clone();
    tokio::spawn(async move {
        if let Err(e) =
            run_control_server(CONTROL_PORT, ctrl_tx, outbound_for_ctrl, profile_for_ctrl).await
        {
            eprintln!("Control server error: {e}");
        }
    });

    tokio::spawn(async move {
        if let Err(e) = run_video_server(VIDEO_PORT, video_tx, mbps_tx).await {
            eprintln!("Video server error: {e}");
        }
    });

    let (sink, v4l2_ready): (Box<dyn VirtualCameraSink>, bool) = match V4l2Sink::open("/dev/video10")
    {
        Ok(s) => (Box::new(s), true),
        Err(e) => {
            warn!("{e} — running in preview-only mode (run `sudo modprobe v4l2loopback video_nr=10 card_label=\"CamLink Virtual Cam\" exclusive_caps=1` for virtual webcam)");
            (Box::new(NullSink::new()), false)
        }
    };
    tokio::spawn(async move {
        if let Err(e) = run_decoder_pipeline(
            dec_cfg_rx,
            video_rx,
            sink,
            preview_tx,
            preview_enabled,
            fps_tx,
        )
        .await
        {
            eprintln!("Decoder error: {e}");
        }
    });

    let host_name = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "CamLink-PC".to_string());
    tokio::spawn(run_discovery_beacon(host_name));

    let (adb_tx, mut adb_rx) = mpsc::channel::<String>(4);
    tokio::spawn(async move {
        let note = setup_adb_reverse().await;
        let _ = adb_tx.send(note).await;
    });

    let (fw_tx, mut fw_rx) = mpsc::channel::<Option<String>>(2);
    tokio::spawn(async move {
        let warning = check_wifi_firewall().await;
        let _ = fw_tx.send(warning).await;
    });

    let mut dec_cfg = DecoderConfig::default();
    let mut status = AppStatus {
        v4l2_ready,
        ..AppStatus::default()
    };
    let _ = status_tx.send(status.clone());

    loop {
        tokio::select! {
            Some(note) = adb_rx.recv() => {
                status.usb_note = Some(note);
                let _ = status_tx.send(status.clone());
            }
            Some(warning) = fw_rx.recv() => {
                if let Some(ref w) = warning {
                    warn!("{w}");
                }
                status.wifi_warning = warning;
                let _ = status_tx.send(status.clone());
            }
            Some(event) = ctrl_rx.recv() => {
                match event {
                    ControlEvent::Connected(addr) => info!("Phone control connected: {addr}"),
                    ControlEvent::Message(msg) => match msg {
                        ControlMessage::Hello { device_name, supported_profiles } => {
                            info!("Phone ready: {device_name} ({} profiles)", supported_profiles.len());
                            status.connected_device = Some(device_name);
                            status.supported_profiles = supported_profiles;
                            let _ = status_tx.send(status.clone());
                        }
                        other => info!("Control message: {other:?}"),
                    },
                    ControlEvent::Disconnected => {
                        info!("Phone control disconnected");
                        status.connected_device = None;
                        status.supported_profiles.clear();
                        let _ = status_tx.send(status.clone());
                    }
                }
            }
            Some(cmd) = ui_rx.recv() => {
                match cmd {
                    UiCommand::SetProfile(profile) => {
                        status.active_profile = profile;
                        status.bitrate_kbps = profile.bitrate_kbps;
                        dec_cfg.profile = profile;
                        let _ = profile_tx.send(profile);
                        let _ = dec_cfg_tx.send(dec_cfg);
                        let _ = outbound_tx.send(ControlMessage::SetConfig(profile));
                        let _ = status_tx.send(status.clone());
                    }
                    UiCommand::CycleBitrate => {
                        let next_kbps = match status.bitrate_kbps {
                            ..=10_000 => 20_000,
                            10_001..=20_000 => 30_000,
                            _ => 10_000,
                        };
                        status.bitrate_kbps = next_kbps;
                        let mut updated = status.active_profile;
                        updated.bitrate_kbps = next_kbps;
                        status.active_profile = updated;
                        let _ = profile_tx.send(updated);
                        let _ = outbound_tx.send(ControlMessage::SetBitrate {
                            bitrate_kbps: next_kbps,
                        });
                        let _ = status_tx.send(status.clone());
                    }
                    UiCommand::SwitchCamera => {
                        let _ = outbound_tx.send(ControlMessage::SwitchCamera);
                    }
                    UiCommand::CycleRotation => {
                        dec_cfg.rotation_deg = (dec_cfg.rotation_deg + 90) % 360;
                        status.rotation_deg = dec_cfg.rotation_deg;
                        let _ = dec_cfg_tx.send(dec_cfg);
                        let _ = outbound_tx.send(ControlMessage::RequestKeyframe);
                        let _ = status_tx.send(status.clone());
                    }
                    UiCommand::ToggleMirror => {
                        dec_cfg.mirror = !dec_cfg.mirror;
                        status.mirror = dec_cfg.mirror;
                        let _ = dec_cfg_tx.send(dec_cfg);
                        let _ = outbound_tx.send(ControlMessage::RequestKeyframe);
                        let _ = status_tx.send(status.clone());
                    }
                    UiCommand::SetupUsb => {
                        status.usb_note = Some(setup_adb_reverse().await);
                        let _ = status_tx.send(status.clone());
                    }
                }
            }
            Ok(()) = fps_rx.changed() => {
                status.fps = *fps_rx.borrow_and_update();
                let _ = status_tx.send(status.clone());
            }
            Ok(()) = mbps_rx.changed() => {
                status.mbps = *mbps_rx.borrow_and_update();
                let _ = status_tx.send(status.clone());
            }
        }
    }
}
/// Clears stale ADB reverse bindings and sets up TCP port forwarding for USB streaming.
async fn setup_adb_reverse() -> String {
    let _ = Command::new("adb")
        .args(["reverse", "--remove-all"])
        .status()
        .await;

    let ok1 = Command::new("adb")
        .args([
            "reverse",
            &format!("tcp:{CONTROL_PORT}"),
            &format!("tcp:{CONTROL_PORT}"),
        ])
        .status()
        .await
        .is_ok_and(|s| s.success());
    let ok2 = Command::new("adb")
        .args([
            "reverse",
            &format!("tcp:{VIDEO_PORT}"),
            &format!("tcp:{VIDEO_PORT}"),
        ])
        .status()
        .await
        .is_ok_and(|s| s.success());

    if ok1 && ok2 {
        info!("ADB reverse active on tcp:{CONTROL_PORT} and tcp:{VIDEO_PORT}");
        "USB bridge active (adb reverse ready)".into()
    } else {
        "ADB failed — check USB debugging on phone".into()
    }
}

/// Checks if firewalld is active and blocking CamLink Wi-Fi ports.
async fn check_wifi_firewall() -> Option<String> {
    let active = Command::new("systemctl")
        .args(["is-active", "--quiet", "firewalld"])
        .status()
        .await
        .is_ok_and(|s| s.success());
    if !active {
        return None;
    }

    if let Ok(svc_out) = Command::new("firewall-cmd")
        .args(["--list-services"])
        .output()
        .await
        && svc_out.status.success()
    {
        let services = String::from_utf8_lossy(&svc_out.stdout);
        if services.split_whitespace().any(|s| s == "camlink") {
            return None;
        }
    }

    let out = Command::new("firewall-cmd")
        .args(["--list-ports"])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let ports = String::from_utf8_lossy(&out.stdout);
    let ctrl_ok = ports.contains(&format!("{CONTROL_PORT}/tcp"));
    let vid_ok = ports.contains(&format!("{VIDEO_PORT}/tcp"));
    if ctrl_ok && vid_ok {
        None
    } else {
        Some(format!(
            "firewalld blocks Wi-Fi ({CONTROL_PORT}/tcp, {VIDEO_PORT}/tcp closed)"
        ))
    }
}

async fn run_mock_phone() -> Result<()> {
    let mut ctrl_stream = TcpStream::connect(("127.0.0.1", CONTROL_PORT)).await?;
    let mut video_stream = TcpStream::connect(("127.0.0.1", VIDEO_PORT)).await?;
    write_control(
        &mut ctrl_stream,
        &ControlMessage::Hello {
            device_name: "Mock-FFmpeg-1080p60".into(),
            supported_profiles: vec![
                VideoProfile::P1080_60,
                VideoProfile::P1080_30,
                VideoProfile::P720_60,
                VideoProfile::P720_30,
            ],
        },
    )
    .await?;
    tokio::spawn(async move {
        while let Ok((PacketType::Control, bytes)) = read_packet(&mut ctrl_stream).await {
            if let Ok(msg) = serde_json::from_slice::<ControlMessage>(&bytes) {
                info!("Mock phone received control: {msg:?}");
            }
        }
    });
    let mut child = Command::new("ffmpeg")
        .args([
            "-loglevel", "error",
            "-re",
            "-f", "lavfi",
            "-i", "testsrc=size=1920x1080:rate=60",
            "-c:v", "libx264",
            "-tune", "zerolatency",
            "-profile:v", "high",
            "-pix_fmt", "yuv420p",
            "-b:v", "8M",
            "-g", "60",
            "-f", "h264",
            "pipe:1",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = stdout.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        write_packet(&mut video_stream, PacketType::VideoH264, &buf[..n]).await?;
    }
    Ok(())
}

fn run_test_cam() -> Result<()> {
    let width = 1280;
    let height = 720;
    let mut sink = V4l2Sink::open("/dev/video10")?;
    sink.configure(width, height, PixelFormat::Yuyv)?;
    info!("Streaming animated YUYV pattern to /dev/video10 (Ctrl+C to stop)...");
    let mut buf = vec![0u8; PixelFormat::Yuyv.frame_byte_len(width, height)];
    let mut offset: u8 = 0;
    loop {
        for (i, chunk) in buf.chunks_exact_mut(4).enumerate() {
            let y = ((i as u8).wrapping_add(offset)) & 0xFF;
            chunk[0] = y;
            chunk[1] = 128;
            chunk[2] = y;
            chunk[3] = 180;
        }
        sink.write_frame(&VideoFrame {
            width,
            height,
            format: PixelFormat::Yuyv,
            data: &buf,
        })?;
        offset = offset.wrapping_add(4);
        std::thread::sleep(std::time::Duration::from_millis(33));
    }
}