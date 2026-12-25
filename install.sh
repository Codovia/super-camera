#!/bin/sh
# Builds Super Camera and adds it to your app menu. No administrator rights needed.
set -e
cd "$(dirname "$0")"
id=io.github.supercamera.SuperCamera
bin="$HOME/.local/bin"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
cargo build --release
install -Dm755 target/release/super-camera "$bin/super-camera"
install -Dm644 "data/$id.svg" "$share/icons/hicolor/scalable/apps/$id.svg"
mkdir -p "$share/applications"
sed "s|@BIN@|$bin|" "data/$id.desktop" > "$share/applications/$id.desktop"
echo "Installed. Look for Super Camera in your app menu."
