# Contributing to CamLink

Thanks for contributing!

## Development Setup

See [README.md](README.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for architecture details and build instructions.

### Before Submitting a Pull Request

1. Run workspace unit tests:
   ```bash
   cargo test --workspace
   ```
2. Verify the desktop release binary compiles cleanly:
   ```bash
   cargo build --release -p camlink-desktop
   ```
3. If you modified `scripts/`, `install.sh`, or `packaging/arch/`, validate syntax:
   ```bash
   bash -n install.sh scripts/setup-arch.sh packaging/arch/PKGBUILD packaging/arch/camlink.install
   ```
4. If you modified `crates/camlink-mobile-core`, rebuild the Android native library with `cargo ndk` (and regenerate UniFFI Kotlin bindings if exported signatures changed) and test `./gradlew assembleDebug` inside `android/`.
