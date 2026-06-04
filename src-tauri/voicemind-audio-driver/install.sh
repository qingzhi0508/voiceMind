#!/bin/bash
# Install VoiceMindMic.driver into the system CoreAudio HAL plug-in directory.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
BUNDLE="$SCRIPT_DIR/src/VoiceMindMic.driver"
TARGET_DIR="/Library/Audio/Plug-Ins/HAL"
TARGET="$TARGET_DIR/VoiceMindMic.driver"

if [[ ! -d "$BUNDLE" ]]; then
  echo "Driver bundle not found: $BUNDLE" >&2
  echo "Run: $SCRIPT_DIR/build-bundle.sh --sign - --arch arm64" >&2
  exit 1
fi

echo "Installing $BUNDLE to $TARGET"
sudo mkdir -p "$TARGET_DIR"
sudo rm -rf "$TARGET"
sudo cp -R "$BUNDLE" "$TARGET_DIR/"
sudo chown -R root:wheel "$TARGET"
sudo chmod -R go-w "$TARGET"

echo "Restarting CoreAudio..."
sudo killall coreaudiod

echo "Installed VoiceMindMic.driver."
