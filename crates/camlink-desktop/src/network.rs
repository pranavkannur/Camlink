use std::net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::time::Duration;
use anyhow::Result;
use camlink_protocol::{
    CONTROL_PORT, ControlMessage, DISCOVERY_PORT, DiscoveryBeacon, PacketType, VIDEO_PORT,
    VideoProfile, read_packet, write_control,
};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{info, warn};

#[derive(Debug)]
pub enum ControlEvent {
    Connected(SocketAddr),
    Message(ControlMessage),
    Disconnected,
}

pub async fn run_control_server(
    port: u16,
    ctrl_tx: mpsc::Sender<ControlEvent>,
    outbound_tx: broadcast::Sender<ControlMessage>,
    profile_rx: watch::Receiver<VideoProfile>,
) -> Result<()> {
    let addr = format!("0.0.0.0:{port}");
    let listener = TcpListener::bind(&addr).await?;
    info!("Control server listening on {addr}");

    loop {
        let (stream, peer_addr) = listener.accept().await?;
        let _ = stream.set_nodelay(true);
        info!("Control peer connected: {peer_addr}");
        let _ = ctrl_tx.send(ControlEvent::Connected(peer_addr)).await;

        let outbound_rx = outbound_tx.subscribe();
        let initial_profile = *profile_rx.borrow();
        handle_control(stream, &ctrl_tx, outbound_rx, initial_profile).await;
        let _ = ctrl_tx.send(ControlEvent::Disconnected).await;
    }
}

async fn handle_control(
    stream: TcpStream,
    ctrl_tx: &mpsc::Sender<ControlEvent>,
    mut outbound_rx: broadcast::Receiver<ControlMessage>,
    initial_profile: VideoProfile,
) {
    let (mut reader, mut writer) = stream.into_split();

    if let Err(e) = write_control(&mut writer, &ControlMessage::SetConfig(initial_profile)).await {
        warn!("Failed to send initial config: {e}");
        return;
    }

    loop {
        tokio::select! {
            res = read_packet(&mut reader) => {
                match res {
                    Ok((PacketType::Control, bytes)) => {
                        match serde_json::from_slice::<ControlMessage>(&bytes) {
                            Ok(msg) => {
                                if ctrl_tx.send(ControlEvent::Message(msg)).await.is_err() {
                                    break;
                                }
                            }
                            Err(e) => warn!("Invalid control JSON: {e}"),
                        }
                    }
                    Ok((PacketType::VideoH264, _)) => {
                        warn!("Ignored video packet received on control port");
                    }
                    Err(e) => {
                        warn!("Control connection closed: {e}");
                        break;
                    }
                }
            }
            res = outbound_rx.recv() => {
                match res {
                    Ok(cmd) => {
                        if let Err(e) = write_control(&mut writer, &cmd).await {
                            warn!("Failed to send control command: {e}");
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!("Control outbound lagged by {n} messages");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

pub async fn run_video_server(
    port: u16,
    video_tx: mpsc::Sender<Vec<u8>>,
    mbps_tx: watch::Sender<f32>,
) -> Result<()> {
    let addr = format!("0.0.0.0:{port}");
    let listener = TcpListener::bind(&addr).await?;
    info!("Video server listening on {addr}");

    loop {
        let (stream, peer_addr) = listener.accept().await?;
        let _ = stream.set_nodelay(true);
        info!("Video stream connected: {peer_addr}");
        handle_video(stream, &video_tx, &mbps_tx).await;
        let _ = mbps_tx.send(0.0);
        info!("Video stream disconnected: {peer_addr}");
    }
}

async fn handle_video(
    mut stream: TcpStream,
    video_tx: &mpsc::Sender<Vec<u8>>,
    mbps_tx: &watch::Sender<f32>,
) {
    let mut bytes_this_sec: usize = 0;
    let mut last_tick = tokio::time::Instant::now();

    loop {
        match read_packet(&mut stream).await {
            Ok((PacketType::VideoH264, bytes)) => {
                bytes_this_sec += bytes.len();
                if last_tick.elapsed().as_secs_f32() >= 1.0 {
                    let mbps = (bytes_this_sec as f32 * 8.0) / 1_000_000.0;
                    let _ = mbps_tx.send(mbps);
                    bytes_this_sec = 0;
                    last_tick = tokio::time::Instant::now();
                }

                if video_tx.send(bytes).await.is_err() {
                    break;
                }
            }
            Ok((PacketType::Control, _)) => {
                warn!("Ignored control packet received on video port");
            }
            Err(e) => {
                warn!("Video socket closed: {e}");
                break;
            }
        }
    }
}

/// Detects the primary outbound LAN IPv4 address for Wi-Fi pairing.
pub fn detect_lan_ip() -> String {
    StdUdpSocket::bind("0.0.0.0:0")
        .and_then(|sock| {
            sock.connect("8.8.8.8:80")?;
            sock.local_addr()
        })
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

/// Periodically broadcasts a LAN UDP discovery beacon so phones can find this PC without typing an IP.
pub async fn run_discovery_beacon(host_name: String) {
    let sock = match UdpSocket::bind(("0.0.0.0", 0)).await {
        Ok(s) => s,
        Err(e) => {
            warn!("Failed to bind discovery socket: {e}");
            return;
        }
    };
    if let Err(e) = sock.set_broadcast(true) {
        warn!("Failed to enable UDP broadcast: {e}");
    }

    let payload = match serde_json::to_vec(&DiscoveryBeacon {
        service: "camlink".into(),
        host_name,
        control_port: CONTROL_PORT,
        video_port: VIDEO_PORT,
    }) {
        Ok(p) => p,
        Err(_) => return,
    };

    let mut tick = tokio::time::interval(Duration::from_millis(1500));
    loop {
        tick.tick().await;
        let _ = sock.send_to(&payload, ("255.255.255.255", DISCOVERY_PORT)).await;

        if let Ok(ip) = detect_lan_ip().parse::<Ipv4Addr>()
            && !ip.is_loopback()
        {
            let octets = ip.octets();
            let directed = Ipv4Addr::new(octets[0], octets[1], octets[2], 255);
            let _ = sock.send_to(&payload, (directed, DISCOVERY_PORT)).await;
        }
    }
}