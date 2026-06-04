#!/bin/bash
# Build VoiceMindMic AudioServerPlugin driver bundle
set -e

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

echo "Compiling VoiceMindMic..."
cc -shared -o VoiceMindMic \
    -std=c11 \
    -framework CoreAudio -framework CoreFoundation \
    -arch arm64 \
    -mmacosx-version-min=14.0 \
    -Wall -Wextra \
    VoiceMindMic.c

BUNDLE_DIR="VoiceMindMic.driver"
CONTENTS_DIR="$BUNDLE_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"

mkdir -p "$MACOS_DIR"

# Copy binary
cp VoiceMindMic "$MACOS_DIR/"

# Copy plist
cp VoiceMindMic.plist "$CONTENTS_DIR/Info.plist"

# Fix install_name — must be done BEFORE signing
install_name_tool -id "@executable_path/../MacOS/VoiceMindMic" "$MACOS_DIR/VoiceMindMic"

# Verify plist
plutil -lint "$CONTENTS_DIR/Info.plist"

# Sign with Developer ID (required on macOS 15+ / Tahoe 26)
SIGN_ID="${1:-Developer ID Application: QINGZHI XIE (7C7627YUTV)}"
echo "Signing with: $SIGN_ID"
codesign --force --deep --timestamp=none --sign "$SIGN_ID" "$BUNDLE_DIR"

echo ""
echo "Build complete: $BUNDLE_DIR"
echo "Install: sudo cp -R $BUNDLE_DIR /Library/Audio/Plug-Ins/HAL/ && sudo chown -R root:wheel /Library/Audio/Plug-Ins/HAL/$BUNDLE_DIR && sudo killall coreaudiod"
