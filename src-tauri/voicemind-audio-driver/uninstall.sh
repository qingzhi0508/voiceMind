#!/bin/bash
# Remove VoiceMindMic.driver from the system CoreAudio HAL plug-in directory.
set -euo pipefail

TARGET="/Library/Audio/Plug-Ins/HAL/VoiceMindMic.driver"

if [[ ! -e "$TARGET" ]]; then
  echo "VoiceMindMic.driver is not installed at $TARGET"
  exit 0
fi

echo "Removing $TARGET"
sudo rm -rf "$TARGET"

echo "Restarting CoreAudio..."
sudo killall coreaudiod

echo "Uninstalled VoiceMindMic.driver."
