# CamLink

Low-latency Android-to-PC virtual webcam receiver written in Rust (desktop receiver + mobile networking core) and Kotlin (Android Camera2 / MediaCodec H.264 encoder).

- **Virtual Webcam Output**: Zero-RGB hot path writing `YUYV` frames directly into `/dev/video10` (`v4l2loopback`) for Discord, OBS, Zoom, and browsers.
- **Transports**:
  - **USB** via `adb reverse` (`127.0.0.1:7878` & `:7879`)
  - **Wi-Fi** via LAN UDP auto-discovery (`7880/udp`), QR code pairing, or manual PC IP
- **Desktop Controls (GPUI)**: Live quality presets (`1080p60`, `1080p30`, `720p60`, `720p30`), bitrate cycling (`10M` / `20M` / `30M`), camera flip (`Flip`), rotation (`0°`/`90°`/`180°`/`270°`), mirror (`Mirror`), `USB`, `QR`, and preview pause (`Pause` / `Preview`).

---

## Repository Layout

| Path | Description |
| :--- | :--- |
| [crates/camlink-protocol](crates/camlink-protocol) | Shared 5-byte TCP packet framing, `ControlMessage`, `VideoProfile`, and `DiscoveryBeacon` |
| [crates/camlink-desktop](crates/camlink-desktop) | Arch Linux desktop receiver, `ffmpeg` H.264 decoder, `/dev/video10` V4L2 sink, and GPUI interface |
| [crates/camlink-mobile-core](crates/camlink-mobile-core) | Rust networking core compiled via `cargo-ndk` and exposed to Kotlin through UniFFI |
| [android](android) | Native Android app (`minSdk = 26`, Camera2 hardware surface -> `MediaCodec` AVC -> `CamLinkClient`) |
| [packaging/arch](packaging/arch) | Arch Linux `PKGBUILD`, `camlink.install`, `.desktop`, `v4l2loopback`, and `firewalld` configs |
| [scripts/setup-arch.sh](scripts/setup-arch.sh) | Installs Arch runtime deps, configures persistent `/dev/video10`, and opens firewall ports |
| [install.sh](install.sh) | One-command installer for package/local desktop install and optional Android APK install |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Wire protocol, decoder pipeline, Android encoder internals, and build-from-source guide |

---

## Arch Linux Quick Start

### Prebuilt GitHub Releases

Direct downloads from [GitHub Releases](https://github.com/pranavkannur/Camlink/releases/latest):

- **Android APK (`arm64-v8a`)**: [Download `camlink-android-arm64.apk`](https://github.com/pranavkannur/Camlink/releases/latest/download/camlink-android-arm64.apk) — download and install directly on your phone (no build tools required).
- **Arch Linux package**: download `camlink-*.pkg.tar.zst` and run `sudo pacman -U camlink-*.pkg.tar.zst`
- **Standalone Linux x86_64 tarball**: [Download `camlink-linux-x86_64.tar.gz`](https://github.com/pranavkannur/Camlink/releases/latest/download/camlink-linux-x86_64.tar.gz)

Prebuilt artifacts are published automatically via [.github/workflows/release.yml](.github/workflows/release.yml) whenever a `v*` tag is pushed (or via manual workflow dispatch):

To cut a new release tag:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

### Build & Install From Source (Arch Linux)

### 1. Install Desktop App, Dependencies, Virtual Cam & Firewall Rules

From the repository root:

```bash
./install.sh
```

What this runs:
1. **`scripts/setup-arch.sh`**:
   - Installs `ffmpeg`, `v4l2loopback-dkms`, matching kernel headers, `android-tools`, and GUI runtime libraries (`fontconfig`, `libxcb`, `libxkbcommon`, `libxkbcommon-x11`, `freetype2`, `vulkan-icd-loader`).
   - Persists `v4l2loopback` across reboots via `/etc/modules-load.d/camlink.conf` and `/etc/modprobe.d/camlink.conf` (`video_nr=10 card_label="CamLink Virtual Cam" exclusive_caps=1`) and loads `/dev/video10` immediately.
   - Configures `firewalld` (installs and enables the `camlink` service for `7878/tcp`, `7879/tcp`, `7880/udp`) or `ufw` if active.
2. **`makepkg`**: Builds `camlink` from [packaging/arch/PKGBUILD](packaging/arch/PKGBUILD) and installs `/usr/bin/camlink-desktop` plus the desktop menu entry.

#### Installer Options

| Command | Behavior |
| :--- | :--- |
| `./install.sh` | Install dependencies, setup `/dev/video10` & firewall, build and install Arch package (`--pkg`) |
| `./install.sh --local` | Run Arch setup and install release binary to `~/.local/bin/camlink-desktop` + `~/.local/share/applications/camlink.desktop` |
| `./install.sh --deps-only` | Only install dependencies, `v4l2loopback` module config, and firewall rules |
| `./install.sh --skip-deps` | Build/install CamLink without re-running `scripts/setup-arch.sh` |
| `./install.sh --android` | Also build (if needed) and install `app-debug.apk` to a connected Android phone via `adb install -r` |
| `./install.sh --uninstall` | Remove installed CamLink package/files, `/etc/{modules-load,modprobe}.d/camlink.conf`, and `firewalld` rules |

You can also run setup steps selectively with [scripts/setup-arch.sh](scripts/setup-arch.sh):

```bash
./scripts/setup-arch.sh --v4l2-only
./scripts/setup-arch.sh --firewall-only
./scripts/setup-arch.sh --no-deps
```

---

## Using CamLink

### 1. Start the Desktop Receiver

Launch **CamLink** from your application menu or run:

```bash
camlink-desktop
```

When running without `/dev/video10`, CamLink automatically starts in preview-only mode (`NullSink`) and warns that `v4l2loopback` is unavailable.

#### Desktop CLI Flags

| Flag | Purpose |
| :--- | :--- |
| `--headless` | Run control/video/V4L2 backend without opening the GPUI preview window |
| `--mock-phone` | Stream an `ffmpeg` synthetic `1920x1080` test pattern into localhost `:7878` / `:7879` |
| `--test-cam` | Write synthetic `YUYV` color bars directly to `/dev/video10` to verify V4L2 output |

### 2. Connect Your Android Phone

Install the APK ([android/app/build/outputs/apk/debug/app-debug.apk](android/app/build/outputs/apk/debug/app-debug.apk) after building, or via `./install.sh --android`), grant Camera and Notification permissions, then connect via **USB** or **Wi-Fi**:

#### Option A: USB (`adb reverse`)
1. Enable **USB Debugging** on Android and plug in the USB cable.
2. `camlink-desktop` automatically runs `adb reverse --remove-all` and forwards `tcp:7878` & `tcp:7879` on startup (you can also click **USB** in the desktop toolbar anytime to refresh the bridge).
3. Tap **Connect (USB / Wi-Fi)** on the phone.

#### Option B: Wi-Fi (Auto-Discovery or QR)
1. Ensure your phone and PC are on the same LAN and ports `7878/tcp`, `7879/tcp` (plus `7880/udp` for discovery) are open.
2. Open **CamLink** on the phone:
   - **Auto-discovery**: The PC broadcasts UDP beacons on port `7880`. When detected, a cyan **`Found on Wi-Fi: <host> (<ip>) — Tap to use`** banner appears; tap it to connect immediately.
   - **QR pairing**: Click **QR** on desktop and tap **Scan QR** on Android.
   - **Saved IP**: The last Wi-Fi host IP is saved in `SharedPreferences` (`camlink_prefs`) for one-tap reconnection.

### 3. Desktop Toolbar Controls

- **Presets (`1080p60`, `1080p30`, `720p60`, `720p30`)**: Switch resolution and frame rate (presets unsupported by the connected camera are dimmed).
- **`10M` / `20M` / `30M`**: Cycle target H.264 encoder bitrate (`10_000` -> `20_000` -> `30_000` kbps).
- **`Flip`**: Toggle between back and front cameras.
- **`0°` / `90°` / `180°` / `270°`**: Rotate video output cleanly (`ffmpeg` restarts with cached `SPS`/`PPS` + keyframe resync).
- **`Mirror`**: Horizontally flip output (`hflip`).
- **`USB`**: Reset stale ADB reverse entries and re-forward `tcp:7878` & `tcp:7879`.
- **`QR` / `Video`**: Toggle LAN pairing QR code view (refreshes local LAN IP on open).
- **`Pause` / `Preview`**: Pause local GPUI preview rendering to save GPU/CPU while keeping `/dev/video10` virtual webcam active.

---

## Troubleshooting

### `/dev/video10` missing after reboot or kernel update
Check whether kernel headers for your active kernel (`uname -r`) and `v4l2loopback-dkms` are installed, then reload:

```bash
./scripts/setup-arch.sh --v4l2-only
ls -l /dev/video10
```

### USB stays stuck on `No USB bridge or Wi-Fi host provided`
Host `adb reverse --list` can occasionally retain stale entries after USB disconnects while the device returns `Connection refused`. Click **USB** in `camlink-desktop` or run:

```bash
adb reverse --remove-all && adb reverse tcp:7878 tcp:7878 && adb reverse tcp:7879 tcp:7879
```

### Wi-Fi times out or refuses connection
On Arch Linux with `firewalld` active, `camlink-desktop` checks `firewall-cmd --list-services` / `--list-ports` at startup and displays an amber warning if ports are closed. Run:

```bash
./scripts/setup-arch.sh --firewall-only
```

Or manually open the ports:

```bash
sudo firewall-cmd --add-port=7878/tcp --add-port=7879/tcp --permanent && sudo firewall-cmd --reload
```
