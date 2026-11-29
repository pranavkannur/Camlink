# CamLink Architecture & Developer Guide

This document covers the internal design, wire protocol, decode/encode pipelines, and building from source for both desktop and Android.

---

## System Overview

```text
+-----------------------------------+           TCP :7878 (Control)           +-------------------------------------+
| Android App (Kotlin + UniFFI)     | <=====================================> | camlink-desktop (Rust + GPUI)       |
|                                   |           TCP :7879 (VideoH264)         |                                     |
| Camera2 (TEMPLATE_RECORD)         | ======================================> | network::run_video_server           |
|   -> MediaCodec AVC Surface       |           UDP :7880 (Discovery)         |   -> decoder (NAL IDR/SPS/PPS guard)|
|   -> CamLinkClient (Tokio mpsc16) | < - - - - - - - - - - - - - - - - - - - |   -> ffmpeg (-hwaccel auto -> YUYV) |
|                                   |                                         |   -> V4l2Sink (/dev/video10)        |
+-----------------------------------+                                         |   -> preview::yuyv_to_bgra (GPUI)   |
                                                                              +-------------------------------------+
```

---

## 1. Shared Protocol (`crates/camlink-protocol`)

Source: [crates/camlink-protocol/src/lib.rs](../crates/camlink-protocol/src/lib.rs)

### Network Ports

| Constant | Port | Transport | Purpose |
| :--- | :--- | :--- | :--- |
| `CONTROL_PORT` | `7878` | TCP | Bidirectional JSON control messages |
| `VIDEO_PORT` | `7879` | TCP | Unidirectional Annex-B H.264 video stream |
| `DISCOVERY_PORT` | `7880` | UDP | Broadcast `DiscoveryBeacon` LAN discovery |

### TCP Packet Framing

Every TCP message uses a 5-byte big-endian header (`MAX_PACKET_SIZE = 16 MiB`):

```text
+-------------------+-----------------------------------+-------------------------+
| kind: u8 (1 byte) | payload_len: u32 BE (4 bytes)     | payload ([u8; len])     |
+-------------------+-----------------------------------+-------------------------+
```

- `PacketType::Control = 1`: UTF-8 JSON-serialized `ControlMessage`
- `PacketType::VideoH264 = 2`: Raw Annex-B H.264 NAL byte stream

### Control Messages (`ControlMessage`)

Tagged JSON (`#[serde(tag = "type", rename_all = "snake_case")]`):
- `hello { device_name, supported_profiles }` — sent by phone right after TCP handshake
- `set_config` (`VideoProfile`: `width`, `height`, `fps`, `bitrate_kbps`) — sent by desktop on connect and preset switch
- `set_bitrate { bitrate_kbps }` — live bitrate update (`MediaCodec.PARAMETER_KEY_VIDEO_BITRATE`) without restarting the camera session
- `request_keyframe` — requests immediate IDR frame (`PARAMETER_KEY_REQUEST_SYNC_FRAME`)
- `switch_camera` — toggles rear/front Camera2 sensor
- `ping { timestamp_ms }` / `pong { timestamp_ms }`

### Discovery Beacon (`DiscoveryBeacon`)

Broadcast every `1500ms` by desktop (`network::run_discovery_beacon`) to `255.255.255.255:7880` and the `/24` directed broadcast of `detect_lan_ip()`:

```json
{
  "service": "camlink",
  "host_name": "arch",
  "control_port": 7878,
  "video_port": 7879
}
```

---

## 2. Desktop Receiver (`crates/camlink-desktop`)

### Key Modules

- [main.rs](../crates/camlink-desktop/src/main.rs): Coordinates `run_control_server`, `run_video_server`, `run_discovery_beacon`, `run_decoder_pipeline`, `setup_adb_reverse`, `check_wifi_firewall`, and `V4l2Sink` (with `NullSink` fallback).
- [decoder.rs](../crates/camlink-desktop/src/decoder.rs):
  - Spawns `ffmpeg -loglevel error -probesize 524288 -analyzeduration 500000 -flags low_delay -hwaccel auto -f h264 -i pipe:0` outputting `yuyv422` (`rawvideo`).
  - Applies `-vf` rotation/mirror filters (`transpose=1`, `hflip,vflip`, `transpose=2`, `hflip`) built by `build_video_filter`.
  - Scans Annex-B NAL units (`find_nal_units`, `extract_sps_pps`, `contains_idr`) to cache `SPS`/`PPS` across `ffmpeg` restarts. When rotation or resolution changes, non-IDR frames are dropped until an IDR arrives, prepending cached `SPS`/`PPS` if missing.
  - Uses `tokio::select!` on both `reader_task` completion and `wait_for_reconfigure` so unexpected `ffmpeg` exits recover automatically.
- [v4l2.rs](../crates/camlink-desktop/src/v4l2.rs) & [sink.rs](../crates/camlink-desktop/src/sink.rs): Opens `/dev/video10`, configures `V4L2_PIX_FMT_YUYV` via `VIDIOC_S_FMT`, and writes `YUYV` frames directly (`VirtualCameraSink`).
- [preview.rs](../crates/camlink-desktop/src/preview.rs): Downscales every `YUYV` frame into `BGRA` for GPUI `RenderImage` preview.
- [gui.rs](../crates/camlink-desktop/src/gui.rs): Dark GPUI window polling `preview_rx`/`status_rx` at ~60 Hz (`16ms`) and releasing old textures with `cx.drop_image`.

---

## 3. Android App & Mobile Core

### Rust Mobile Core (`crates/camlink-mobile-core`)

Source: [crates/camlink-mobile-core/src/lib.rs](../crates/camlink-mobile-core/src/lib.rs)

- Exports `CamLinkClient` and foreign callback trait `CamLinkCallbacks` via UniFFI (`0.32`).
- `connect(lan_host, try_usb_first, device_name, profiles)`:
  - Increments `conn_gen: AtomicU64` so cancelled or stale tasks never emit late `on_disconnected` callbacks.
  - When `try_usb_first` is `true`, attempts `127.0.0.1:7878` with a `400ms` timeout before falling back to `lan_host:7878` (`3s` timeout).
  - Streams encoded H.264 frames over a bounded `mpsc::channel(16)` with `TCP_NODELAY`. When congested/dropped, triggers a 1s-debounced `on_request_keyframe` callback.

### Kotlin Layer (`android/app/src/main/java/com/camlink/app`)

- [CameraEncoder.kt](../android/app/src/main/java/com/camlink/app/CameraEncoder.kt): Serializes all `Camera2` and `MediaCodec` operations onto a single `HandlerThread("CamLinkEncoder")`. Precomputes supported camera profiles off the UI thread, configures `MediaFormat.MIMETYPE_VIDEO_AVC` (`BITRATE_MODE_VBR`, `KEY_I_FRAME_INTERVAL = 2`, `KEY_MAX_B_FRAMES = 0`, `KEY_LATENCY = 1`), and supports both standard Camera2 FPS ranges and MediaTek `com.mediatek.streamingfeature.hfpsMode` `1080p60`.
- [StreamService.kt](../android/app/src/main/java/com/camlink/app/StreamService.kt): Foreground camera service holding a `PARTIAL_WAKE_LOCK`, coordinating `CameraEncoder` and `CamLinkClient`. Keeps local preview running across failed connects/disconnects while `hasPreviewSurface` is active.
- [MainActivity.kt](../android/app/src/main/java/com/camlink/app/MainActivity.kt): Dark `TextureView` viewfinder, `SharedPreferences` `last_host` persistence, QR scanner (`camlink://<ip>:<port>`), and UDP `7880` auto-discovery listener (`MulticastLock` + `DatagramSocket(7880)`).

---

## 4. Building from Source

### Prerequisites (Build-Time Only)

- **Desktop**: Rust toolchain (`cargo`), standard X11/Wayland/font dev headers (`fontconfig`, `libxcb`, `libxkbcommon`).
- **Android**:
  - Rust targets: `rustup target add aarch64-linux-android`
  - `cargo-ndk` (`cargo install cargo-ndk`)
  - Android SDK + NDK (`ANDROID_HOME`)
  - JDK 11–21 for Android Gradle (e.g. Android Studio's bundled JBR `/opt/android-studio/jbr`)

### Desktop Build & Unit Tests

```bash
cargo test --workspace
cargo build --release -p camlink-desktop
```

### Android Native Core + APK Build

```bash
# 1. Build Rust shared library for arm64-v8a
cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build -p camlink-mobile-core --release

# 2. (Only if UniFFI signatures changed) Regenerate Kotlin bindings
cargo build -p camlink-mobile-core --release
cargo run -p camlink-mobile-core --features cli --bin uniffi-bindgen -- \
  generate --library target/release/libcamlink_mobile_core.so \
  --language kotlin --out-dir android/app/src/main/java

# 3. Build / install Android APK
cd android
JAVA_HOME=/opt/android-studio/jbr ANDROID_HOME="$HOME/Android/Sdk" ./gradlew assembleDebug
```
