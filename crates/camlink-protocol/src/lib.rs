use std::io;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const CONTROL_PORT: u16 = 7878;
pub const VIDEO_PORT: u16 = 7879;
pub const DISCOVERY_PORT: u16 = 7880;
pub const MAX_PACKET_SIZE: usize = 16 * 1024 * 1024; // 16 MiB safety cap

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoProfile {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

impl VideoProfile {
    pub const P1080_60: Self = Self { width: 1920, height: 1080, fps: 60, bitrate_kbps: 15_000 };
    pub const P1080_30: Self = Self { width: 1920, height: 1080, fps: 30, bitrate_kbps: 10_000 };
    pub const P720_60: Self  = Self { width: 1280, height: 720,  fps: 60, bitrate_kbps: 9_000 };
    pub const P720_30: Self  = Self { width: 1280, height: 720,  fps: 30, bitrate_kbps: 5_000 };
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveryBeacon {
    pub service: String,
    pub host_name: String,
    pub control_port: u16,
    pub video_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketType {
    Control = 1,
    VideoH264 = 2,
}

impl TryFrom<u8> for PacketType {
    type Error = io::Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Control),
            2 => Ok(Self::VideoH264),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown packet type: {other}"),
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    Hello {
        device_name: String,
        supported_profiles: Vec<VideoProfile>,
    },
    SetConfig(VideoProfile),
    SetBitrate { bitrate_kbps: u32 },
    RequestKeyframe,
    SwitchCamera,
    Ping { timestamp_ms: u64 },
    Pong { timestamp_ms: u64 },
}

pub async fn write_packet<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    kind: PacketType,
    payload: &[u8],
) -> io::Result<()> {
    let len: u32 = payload.len().try_into().map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "packet exceeds u32 length")
    })?;

    let mut header = [0u8; 5];
    header[0] = kind as u8;
    header[1..5].copy_from_slice(&len.to_be_bytes());

    writer.write_all(&header).await?;
    writer.write_all(payload).await?;
    Ok(())
}

pub async fn write_control<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    msg: &ControlMessage,
) -> io::Result<()> {
    let json = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_packet(writer, PacketType::Control, &json).await
}

pub async fn read_packet<R: AsyncReadExt + Unpin>(
    reader: &mut R,
) -> io::Result<(PacketType, Vec<u8>)> {
    let mut header = [0u8; 5];
    reader.read_exact(&mut header).await?;

    let kind = PacketType::try_from(header[0])?;
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;

    if len > MAX_PACKET_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("packet too large: {len} bytes"),
        ));
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok((kind, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn control_packet_round_trip() {
        let mut buf = Vec::new();
        let msg = ControlMessage::Hello {
            device_name: "TestPhone".into(),
            supported_profiles: vec![VideoProfile::P1080_60, VideoProfile::P1080_30],
        };
        write_control(&mut buf, &msg).await.unwrap();

        let mut cursor = Cursor::new(buf);
        let (kind, payload) = read_packet(&mut cursor).await.unwrap();
        assert_eq!(kind, PacketType::Control);

        let decoded: ControlMessage = serde_json::from_slice(&payload).unwrap();
        match decoded {
            ControlMessage::Hello { device_name, supported_profiles } => {
                assert_eq!(device_name, "TestPhone");
                assert_eq!(supported_profiles.len(), 2);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_oversized_packet() {
        let mut header = [0u8; 5];
        header[0] = PacketType::VideoH264 as u8;
        header[1..5].copy_from_slice(&((MAX_PACKET_SIZE as u32) + 1).to_be_bytes());

        let mut cursor = Cursor::new(header);
        let err = read_packet(&mut cursor).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn discovery_beacon_round_trip() {
        let beacon = DiscoveryBeacon {
            service: "camlink".into(),
            host_name: "arch-laptop".into(),
            control_port: CONTROL_PORT,
            video_port: VIDEO_PORT,
        };
        let json = serde_json::to_vec(&beacon).unwrap();
        let decoded: DiscoveryBeacon = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded, beacon);
    }
}