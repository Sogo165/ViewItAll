#!/usr/bin/env bash
# Builds the .deb package (Ubuntu, Debian, Linux Mint and derivatives).
#
# Build requirements: Rust, pkg-config, libssl-dev.
# libmpv isn't bundled: it comes from the distro as a dependency.
set -euo pipefail
cd "$(dirname "$0")/../.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(dpkg --print-architecture)
ROOT=dist/deb-root

cargo build --release

rm -rf "$ROOT"
install -Dm755 target/release/viewitall "$ROOT/usr/bin/viewitall"
install -Dm644 packaging/linux/viewitall.desktop "$ROOT/usr/share/applications/viewitall.desktop"
install -Dm644 assets/viewitall.png "$ROOT/usr/share/icons/hicolor/256x256/apps/viewitall.png"
install -Dm644 LICENSE "$ROOT/usr/share/doc/viewitall/copyright"

mkdir -p "$ROOT/DEBIAN"
cat > "$ROOT/DEBIAN/control" <<CONTROL
Package: viewitall
Version: $VERSION
Architecture: $ARCH
Maintainer: Sogo165
Homepage: https://github.com/Sogo165/ViewItAll
Section: video
Priority: optional
Depends: libc6, libssl3 | libssl1.1, libmpv2 | libmpv1, libgl1, libegl1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-egl1, libx11-6, libxcursor1, libxi6, libxrandr2
Recommends: ffmpeg, xdg-desktop-portal
Description: Lightweight video player and image viewer
 Plays video and audio through libmpv, views and edits images
 (crop, rotate, flip), and trims video losslessly with FFmpeg.
CONTROL

DEB="dist/viewitall_${VERSION}_${ARCH}.deb"
dpkg-deb --build --root-owner-group "$ROOT" "$DEB"
echo "Done: $DEB"
