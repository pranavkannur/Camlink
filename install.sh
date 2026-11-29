#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
ARCH_DIR="$ROOT_DIR/packaging/arch"

MODE="pkg"
INSTALL_ANDROID=0
SKIP_DEPS=0

usage() {
    cat <<'EOF'
Usage: ./install.sh [OPTIONS]

Builds and installs CamLink Desktop on Arch Linux, sets up runtime
dependencies, loads /dev/video10 permanently, and configures firewalld/ufw.

Options:
  --pkg          Build & install via Arch PKGBUILD (makepkg -si) [default]
  --local        Build release binary and install to ~/.local/bin + desktop entry
  --deps-only    Only install dependencies, v4l2loopback config, and firewall rules
  --skip-deps    Skip running scripts/setup-arch.sh
  --android      Also install the Android APK via ADB (if device is connected)
  --uninstall    Remove installed CamLink files and firewall/v4l2 config
  -h, --help     Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --pkg) MODE="pkg" ;;
        --local) MODE="local" ;;
        --deps-only) MODE="deps-only" ;;
        --uninstall) MODE="uninstall" ;;
        --skip-deps) SKIP_DEPS=1 ;;
        --android) INSTALL_ANDROID=1 ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
    shift
done

run_root() {
    if [[ $EUID -eq 0 ]]; then
        "$@"
    else
        sudo "$@"
    fi
}

do_uninstall() {
    echo "==> Uninstalling CamLink..."
    if command -v pacman >/dev/null 2>&1 && pacman -Qi camlink >/dev/null 2>&1; then
        run_root pacman -Rns camlink || true
    fi
    rm -f "$HOME/.local/bin/camlink-desktop" "$HOME/.local/share/applications/camlink.desktop"

    if [[ -f /etc/modules-load.d/camlink.conf || -f /etc/modprobe.d/camlink.conf ]]; then
        run_root rm -f /etc/modules-load.d/camlink.conf /etc/modprobe.d/camlink.conf
    fi
    if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet firewalld; then
        run_root firewall-cmd --remove-service=camlink --permanent >/dev/null 2>&1 || true
        run_root rm -f /etc/firewalld/services/camlink.xml
        run_root firewall-cmd --reload >/dev/null 2>&1 || true
    fi
    echo "==> Uninstall finished."
}

install_android_apk() {
    if ! command -v adb >/dev/null 2>&1; then
        echo "Error: adb not found (install android-tools)." >&2
        exit 1
    fi
    if ! adb get-state >/dev/null 2>&1; then
        echo "==> No Android device connected over ADB; skipping APK install."
        return 0
    fi

    local apk_path="$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk"
    local jni_lib="$ROOT_DIR/android/app/src/main/jniLibs/arm64-v8a/libcamlink_mobile_core.so"
    if [[ ! -f "$jni_lib" ]]; then
        if ! command -v cargo-ndk >/dev/null 2>&1; then
            echo "Error: cargo-ndk not found (cargo install cargo-ndk) and $jni_lib is missing." >&2
            exit 1
        fi
        echo "==> Building Android native Rust library (arm64-v8a)..."
        (cd "$ROOT_DIR" && cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build -p camlink-mobile-core --release)
    fi
    if [[ ! -f "$apk_path" ]]; then
        echo "==> Building Android APK first..."
        local jhome="${JAVA_HOME:-}"
        if [[ -z "$jhome" && -d /opt/android-studio/jbr ]]; then
            jhome="/opt/android-studio/jbr"
        fi
        (
            cd "$ROOT_DIR/android"
            if [[ -n "$jhome" ]]; then
                JAVA_HOME="$jhome" ./gradlew assembleDebug
            else
                ./gradlew assembleDebug
            fi
        )
    fi

    echo "==> Installing APK to connected Android device..."
    adb install -r "$apk_path"
}

if [[ "$MODE" == "uninstall" ]]; then
    do_uninstall
    exit 0
fi

if [[ $SKIP_DEPS -eq 0 ]]; then
    "$ROOT_DIR/scripts/setup-arch.sh"
fi

case "$MODE" in
    deps-only)
        ;;
    pkg)
        if ! command -v makepkg >/dev/null 2>&1; then
            echo "Error: makepkg not found. Use --local instead." >&2
            exit 1
        fi
        echo "==> Building and installing Arch package from $ARCH_DIR..."
        if pacman -Qi cargo >/dev/null 2>&1 || pacman -Qi rustup >/dev/null 2>&1 || pacman -Qi rust >/dev/null 2>&1; then
            (cd "$ARCH_DIR" && makepkg -fsi)
        else
            # Rustup installed outside pacman doesn't satisfy pacman makedepends check.
            echo "    (Rust/Cargo found outside pacman DB; passing -d to makepkg)"
            (cd "$ARCH_DIR" && makepkg -fsid)
        fi
        ;;
    local)
        echo "==> Building release binary..."
        (cd "$ROOT_DIR" && cargo build --release --frozen -p camlink-desktop)
        install -Dm755 "$ROOT_DIR/target/release/camlink-desktop" "$HOME/.local/bin/camlink-desktop"
        mkdir -p "$HOME/.local/share/applications"
        sed "s|Exec=/usr/bin/camlink-desktop|Exec=$HOME/.local/bin/camlink-desktop|" \
            "$ARCH_DIR/camlink.desktop" > "$HOME/.local/share/applications/camlink.desktop"
        chmod 644 "$HOME/.local/share/applications/camlink.desktop"
        echo "    Installed: $HOME/.local/bin/camlink-desktop"
        echo "    Launcher:  $HOME/.local/share/applications/camlink.desktop"
        ;;
esac

if [[ $INSTALL_ANDROID -eq 1 ]]; then
    install_android_apk
fi

echo "==> Done! Launch 'camlink-desktop' (or find 'CamLink' in your app launcher)."
