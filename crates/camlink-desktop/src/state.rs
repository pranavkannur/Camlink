use camlink_protocol::VideoProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderConfig {
    pub profile: VideoProfile,
    pub rotation_deg: u16,
    pub mirror: bool,
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            profile: VideoProfile::P1080_30,
            rotation_deg: 0,
            mirror: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppStatus {
    pub connected_device: Option<String>,
    pub supported_profiles: Vec<VideoProfile>,
    pub active_profile: VideoProfile,
    pub bitrate_kbps: u32,
    pub rotation_deg: u16,
    pub mirror: bool,
    pub fps: u32,
    pub mbps: f32,
    pub usb_note: Option<String>,
    pub wifi_warning: Option<String>,
    pub v4l2_ready: bool,
}

impl Default for AppStatus {
    fn default() -> Self {
        Self {
            connected_device: None,
            supported_profiles: Vec::new(),
            active_profile: VideoProfile::P1080_30,
            bitrate_kbps: VideoProfile::P1080_30.bitrate_kbps,
            rotation_deg: 0,
            mirror: false,
            fps: 0,
            mbps: 0.0,
            usb_note: None,
            wifi_warning: None,
            v4l2_ready: true,
        }
    }
}

#[derive(Debug, Clone)]
pub enum UiCommand {
    SetProfile(VideoProfile),
    CycleBitrate,
    SwitchCamera,
    CycleRotation,
    ToggleMirror,
    SetupUsb,
}