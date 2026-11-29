use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use camlink_protocol::{
    CONTROL_PORT, ControlMessage, PacketType, VIDEO_PORT, VideoProfile,
    read_packet, write_control, write_packet,
};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, watch};

uniffi::setup_scaffolding!();

#[derive(Debug, Clone, Copy, uniffi::Record)]
pub struct MobileVideoProfile {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

impl From<VideoProfile> for MobileVideoProfile {
    fn from(p: VideoProfile) -> Self {
        Self {
            width: p.width,
            height: p.height,
            fps: p.fps,
            bitrate_kbps: p.bitrate_kbps,
        }
    }
}

impl From<MobileVideoProfile> for VideoProfile {
    fn from(p: MobileVideoProfile) -> Self {
        Self {
            width: p.width,
            height: p.height,
            fps: p.fps,
            bitrate_kbps: p.bitrate_kbps,
        }
    }
}

#[uniffi::export(with_foreign)]
pub trait CamLinkCallbacks: Send + Sync {
    fn on_connected(&self, transport: String);
    fn on_disconnected(&self, reason: String);
    fn on_set_config(&self, profile: MobileVideoProfile);
    fn on_set_bitrate(&self, bitrate_kbps: u32);
    fn on_switch_camera(&self);
    fn on_request_keyframe(&self);
}

#[derive(uniffi::Object)]
pub struct CamLinkClient {
    rt: Runtime,
    callbacks: Arc<dyn CamLinkCallbacks>,
    video_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    stop_tx: Mutex<Option<watch::Sender<bool>>>,
    conn_gen: AtomicU64,
    last_keyframe_req_ms: AtomicU64,
}

#[uniffi::export]
impl CamLinkClient {
    #[uniffi::constructor]
    pub fn new(callbacks: Arc<dyn CamLinkCallbacks>) -> Arc<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to build Tokio runtime");

        Arc::new(Self {
            rt,
            callbacks,
            video_tx: Mutex::new(None),
            stop_tx: Mutex::new(None),
            conn_gen: AtomicU64::new(0),
            last_keyframe_req_ms: AtomicU64::new(0),
        })
    }

    pub fn connect(
        self: &Arc<Self>,
        lan_host: String,
        try_usb_first: bool,
        device_name: String,
        profiles: Vec<MobileVideoProfile>,
    ) {
        self.disconnect();
        let my_gen = self.conn_gen.fetch_add(1, Ordering::SeqCst) + 1;

        let (video_tx, mut video_rx) = mpsc::channel::<Vec<u8>>(16);
        let (stop_tx, mut stop_rx) = watch::channel(false);

        *self.video_tx.lock().unwrap() = Some(video_tx);
        *self.stop_tx.lock().unwrap() = Some(stop_tx);

        let client = Arc::clone(self);
        let cb = Arc::clone(&self.callbacks);
        let proto_profiles: Vec<VideoProfile> = profiles.into_iter().map(Into::into).collect();

        let notify_disconnect = move |client: &CamLinkClient, cb: &Arc<dyn CamLinkCallbacks>, reason: String| {
            if client.conn_gen.load(Ordering::SeqCst) == my_gen {
                *client.video_tx.lock().unwrap() = None;
                cb.on_disconnected(reason);
            }
        };

        self.rt.spawn(async move {
            let mut connected_ctrl: Option<(&str, String, TcpStream)> = None;

            if try_usb_first {
                let usb_addr = format!("127.0.0.1:{CONTROL_PORT}");
                if let Ok(Ok(stream)) = tokio::time::timeout(
                    Duration::from_millis(400),
                    TcpStream::connect(&usb_addr),
                )
                .await
                {
                    connected_ctrl = Some(("USB", "127.0.0.1".to_string(), stream));
                }
            }

            if client.conn_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }

            let (mode, host, mut ctrl_stream) = match connected_ctrl {
                Some(ok) => ok,
                None => {
                    let trimmed = lan_host.trim().to_string();
                    if trimmed.is_empty() {
                        notify_disconnect(&client, &cb, "No USB bridge or Wi-Fi host provided".into());
                        return;
                    }
                    let ctrl_addr = format!("{trimmed}:{CONTROL_PORT}");
                    match tokio::time::timeout(
                        Duration::from_secs(3),
                        TcpStream::connect(&ctrl_addr),
                    )
                    .await
                    {
                        Ok(Ok(s)) => ("Wi-Fi", trimmed, s),
                        Ok(Err(e)) => {
                            notify_disconnect(&client, &cb, format!("Control connect failed ({ctrl_addr}): {e}"));
                            return;
                        }
                        Err(_) => {
                            notify_disconnect(&client, &cb, format!("Timed out connecting to {ctrl_addr}"));
                            return;
                        }
                    }
                }
            };

            let _ = ctrl_stream.set_nodelay(true);
            let video_addr = format!("{host}:{VIDEO_PORT}");

            let mut video_stream = match tokio::time::timeout(
                Duration::from_secs(3),
                TcpStream::connect(&video_addr),
            )
            .await
            {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    notify_disconnect(&client, &cb, format!("Video connect failed ({video_addr}): {e}"));
                    return;
                }
                Err(_) => {
                    notify_disconnect(&client, &cb, format!("Timed out connecting to {video_addr}"));
                    return;
                }
            };
            let _ = video_stream.set_nodelay(true);

            if client.conn_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }

            if let Err(e) = write_control(
                &mut ctrl_stream,
                &ControlMessage::Hello {
                    device_name,
                    supported_profiles: proto_profiles,
                },
            )
            .await
            {
                notify_disconnect(&client, &cb, format!("Handshake failed: {e}"));
                return;
            }

            if client.conn_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }
            cb.on_connected(format!("{mode} ({host})"));

            let mut ctrl_stop = stop_rx.clone();
            let cb_ctrl = Arc::clone(&cb);
            let ctrl_task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = ctrl_stop.changed() => break "Disconnected by user".to_string(),
                        res = read_packet(&mut ctrl_stream) => {
                            match res {
                                Ok((PacketType::Control, bytes)) => {
                                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(&bytes) {
                                        match msg {
                                            ControlMessage::SetConfig(p) => cb_ctrl.on_set_config(p.into()),
                                            ControlMessage::SetBitrate { bitrate_kbps } => cb_ctrl.on_set_bitrate(bitrate_kbps),
                                            ControlMessage::SwitchCamera => cb_ctrl.on_switch_camera(),
                                            ControlMessage::RequestKeyframe => cb_ctrl.on_request_keyframe(),
                                            _ => {}
                                        }
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => break format!("Control closed: {e}"),
                            }
                        }
                    }
                }
            });

            let video_task = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        maybe_bytes = video_rx.recv() => {
                            let Some(bytes) = maybe_bytes else { break; };
                            if write_packet(&mut video_stream, PacketType::VideoH264, &bytes).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });

            let reason = ctrl_task.await.unwrap_or_else(|_| "Connection ended".into());
            video_task.abort();
            notify_disconnect(&client, &cb, reason);
        });
    }

    pub fn send_h264(&self, data: Vec<u8>) -> bool {
        let guard = self.video_tx.lock().unwrap();
        match guard.as_ref() {
            Some(tx) => match tx.try_send(data) {
                Ok(()) => true,
                Err(_) => {
                    let now_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let prev = self.last_keyframe_req_ms.load(Ordering::Relaxed);
                    if now_ms.saturating_sub(prev) >= 1000
                        && self
                            .last_keyframe_req_ms
                            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                            .is_ok()
                    {
                        self.callbacks.on_request_keyframe();
                    }
                    false
                }
            },
            None => false,
        }
    }

    pub fn disconnect(&self) {
        self.conn_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(true);
        }
        *self.video_tx.lock().unwrap() = None;
    }
}