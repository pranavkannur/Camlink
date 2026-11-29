#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd -- "$SCRIPT_DIR/.." && pwd)"
ARCH_PKG_DIR="$ROOT_DIR/packaging/arch"

INSTALL_DEPS=1
SETUP_V4L2=1
SETUP_FIREWALL=1

usage() {
    cat <<'EOF'
Usage: scripts/setup-arch.sh [OPTIONS]

Installs Arch Linux runtime dependencies, configures persistent v4l2loopback
(/dev/video10), and opens CamLink Wi-Fi ports (7878/tcp, 7879/tcp, 7880/udp).

Options:
  --no-deps         Skip pacman dependency installation
  --v4l2-only       Only configure persistent v4l2loopback & /dev/video10
  --firewall-only   Only configure firewall rules
  -h, --help        Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --no-deps) INSTALL_DEPS=0 ;;
        --v4l2-only)
            INSTALL_DEPS=0
            SETUP_FIREWALL=0
            ;;
        --firewall-only)
            INSTALL_DEPS=0
            SETUP_V4L2=0
            ;;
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

detect_kernel_headers_pkg() {
    local kver kernel_pkg
    kver="$(uname -r)"
    if [[ -f "/usr/lib/modules/${kver}/pkgbase" ]]; then
        kernel_pkg="$(cat "/usr/lib/modules/${kver}/pkgbase")"
        if pacman -Si "${kernel_pkg}-headers" >/dev/null 2>&1; then
            echo "${kernel_pkg}-headers"
            return 0
        fi
    fi

    case "$kver" in
        *-lts*) echo "linux-lts-headers" ;;
        *-zen*) echo "linux-zen-headers" ;;
        *-hardened*) echo "linux-hardened-headers" ;;
        *) echo "linux-headers" ;;
    esac
}

install_dependencies() {
    if ! command -v pacman >/dev/null 2>&1; then
        echo "Error: pacman not found. This script targets Arch Linux." >&2
        exit 1
    fi

    local headers_pkg
    headers_pkg="$(detect_kernel_headers_pkg)"
    local pkgs=(
        ffmpeg
        v4l2loopback-dkms
        "$headers_pkg"
        android-tools
        fontconfig
        libxcb
        libxkbcommon
        libxkbcommon-x11
        freetype2
        vulkan-icd-loader
    )

    echo "==> Installing Arch dependencies: ${pkgs[*]}"
    run_root pacman -S --needed "${pkgs[@]}"
}

configure_v4l2loopback() {
    echo "==> Configuring persistent v4l2loopback (/dev/video10)..."
    run_root install -Dm644 "$ARCH_PKG_DIR/camlink-modules-load.conf" \
        /etc/modules-load.d/camlink.conf
    run_root install -Dm644 "$ARCH_PKG_DIR/camlink-modprobe.conf" \
        /etc/modprobe.d/camlink.conf

    if lsmod | grep -q '^v4l2loopback\b'; then
        if [[ ! -e /dev/video10 ]]; then
            echo "==> Reloading v4l2loopback so /dev/video10 is active..."
            run_root modprobe -r v4l2loopback 2>/dev/null || true
            run_root modprobe v4l2loopback video_nr=10 card_label="CamLink Virtual Cam" exclusive_caps=1
        fi
    else
        run_root modprobe v4l2loopback video_nr=10 card_label="CamLink Virtual Cam" exclusive_caps=1
    fi

    if [[ -e /dev/video10 ]]; then
        echo "    OK: /dev/video10 is ready"
    else
        echo "    WARN: /dev/video10 did not appear; check dkms status or reboot into updated kernel headers" >&2
    fi
}

configure_firewall() {
    echo "==> Checking firewall configuration..."
    if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet firewalld; then
        echo "    Detected active firewalld — installing camlink service (7878/tcp, 7879/tcp, 7880/udp)..."
        run_root install -Dm644 "$ARCH_PKG_DIR/camlink-firewalld.xml" \
            /etc/firewalld/services/camlink.xml
        run_root firewall-cmd --reload
        run_root firewall-cmd --add-service=camlink --permanent
        run_root firewall-cmd --reload
        echo "    OK: firewalld service 'camlink' enabled"
    elif command -v ufw >/dev/null 2>&1 && run_root ufw status | grep -q "Status: active"; then
        echo "    Detected active ufw — allowing 7878/tcp, 7879/tcp, 7880/udp..."
        run_root ufw allow 7878/tcp comment 'CamLink control'
        run_root ufw allow 7879/tcp comment 'CamLink H.264 stream'
        run_root ufw allow 7880/udp comment 'CamLink LAN discovery'
        echo "    OK: ufw rules added"
    elif command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet nftables; then
        echo "    WARN: nftables is active. Ensure inet filter input allows tcp dport { 7878, 7879 } and udp dport 7880."
    else
        echo "    No active firewalld/ufw detected — skipping firewall rules."
    fi
}

if [[ $INSTALL_DEPS -eq 1 ]]; then
    install_dependencies
fi
if [[ $SETUP_V4L2 -eq 1 ]]; then
    configure_v4l2loopback
fi
if [[ $SETUP_FIREWALL -eq 1 ]]; then
    configure_firewall
fi

echo "==> Arch setup complete."
