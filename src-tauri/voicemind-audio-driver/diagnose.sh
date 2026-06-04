#!/bin/bash
# Print local diagnostics for the VoiceMind macOS virtual microphone driver.
set -euo pipefail

INSTALLED="/Library/Audio/Plug-Ins/HAL/VoiceMindMic.driver"
LOCAL="$(cd "$(dirname "$0")" && pwd)/src/VoiceMindMic.driver"

print_bundle() {
  local label="$1"
  local bundle="$2"

  echo "== $label =="
  if [[ ! -d "$bundle" ]]; then
    echo "Missing: $bundle"
    echo
    return
  fi

  echo "Path: $bundle"
  /usr/bin/file "$bundle/Contents/MacOS/VoiceMindMic" || true
  /usr/bin/codesign --verify --deep --strict --verbose=2 "$bundle" || true
  /usr/bin/codesign -dv "$bundle" 2>&1 || true
  /usr/bin/plutil -lint "$bundle/Contents/Info.plist" || true
  echo
}

print_bundle "Local Bundle" "$LOCAL"
print_bundle "Installed Bundle" "$INSTALLED"

echo "== Audio Device Listing =="
/usr/sbin/system_profiler SPAudioDataType 2>/dev/null | /usr/bin/grep -A 8 -B 2 "VoiceMind" || echo "VoiceMind device not found by system_profiler"
echo

echo "== Recent CoreAudio Logs =="
/usr/bin/log show --last 5m --style compact --predicate 'process == "coreaudiod" || subsystem == "com.voicemind.driver.VoiceMindMic"' 2>/dev/null | /usr/bin/tail -n 80 || true
