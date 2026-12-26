#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
ICON_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"

mkdir -p "$APP_DIR" "$ICON_DIR"
cp "$ROOT/assets/video-studio.svg" "$ICON_DIR/video-studio.svg"

cat > "$APP_DIR/video-studio.desktop" <<EOF
[Desktop Entry]
Name=Video Studio
Comment=Pure Rust Agentic FFmpeg Video Studio
Exec=$ROOT/scripts/launch_app.sh
Icon=video-studio
Terminal=false
Type=Application
Categories=AudioVideo;Video;AudioVideoEditing;
EOF

echo "Installed desktop entry: $APP_DIR/video-studio.desktop"
