#!/bin/bash
# Build VoiceMindMic AudioServerPlugin driver bundle
# Pure C implementation — no tympan-aspl dependency
# Compatible with macOS 26 (Tahoe)
set -e

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

SOURCE="src/VoiceMindMic.c"
BUNDLE_DIR="src/VoiceMindMic.driver"
CONTENTS_DIR="$BUNDLE_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"

echo "=== Building VoiceMindMic pure C AudioServerPlugin ==="

# Compile
echo "Compiling $SOURCE ..."
cc -arch arm64 \
   -shared \
   -fvisibility=hidden \
   -Os \
   -Wall \
   -Wextra \
   -framework CoreAudio \
   -framework CoreFoundation \
   -framework CoreServices \
   -o src/VoiceMindMic \
   "$SOURCE"

echo "Binary: src/VoiceMindMic ($(file src/VoiceMindMic | cut -d: -f2 | xargs))"

# Build .driver bundle structure
echo "Assembling bundle..."
mkdir -p "$MACOS_DIR"

# Copy binary
cp src/VoiceMindMic "$MACOS_DIR/VoiceMindMic"

# Fix install_name — must be done BEFORE signing
install_name_tool -id "@executable_path/../MacOS/VoiceMindMic" "$MACOS_DIR/VoiceMindMic"

# Create Info.plist with macOS 26 compatible UUIDs
cat > "$CONTENTS_DIR/Info.plist" << 'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>VoiceMindMic</string>
    <key>CFBundleIdentifier</key>
    <string>com.voicemind.driver.VoiceMindMic</string>
    <key>CFBundleName</key>
    <string>VoiceMind Mic</string>
    <key>CFBundlePackageType</key>
    <string>BNDL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>CFPlugInFactories</key>
    <dict>
        <key>6972C0E0-8292-44AB-AEBD-428BBFAD4D90</key>
        <string>VoiceMindMicFactory</string>
    </dict>
    <key>CFPlugInTypes</key>
    <dict>
        <key>443ABAB8-E7B3-491A-B985-BEB9187030DB</key>
        <array>
            <string>6972C0E0-8292-44AB-AEBD-428BBFAD4D90</string>
        </array>
    </dict>
    <key>AudioServerPlugIn_LoadingConditions</key>
    <dict>
        <key>IOService Matching</key>
        <array>
            <dict>
                <key>IOProviderClass</key>
                <string>IOPlatformExpertDevice</string>
            </dict>
        </array>
    </dict>
</dict>
</plist>
PLIST

# Verify plist
plutil -lint "$CONTENTS_DIR/Info.plist"

# Sign with Developer ID (required on macOS 15+ / Tahoe 26)
# Ad-hoc signatures are rejected by AMFI
SIGN_ID="${1:-Developer ID Application: QINGZHI XIE (7C7627YUTV)}"
echo "Signing with: $SIGN_ID"
codesign --force --deep --timestamp=none --sign "$SIGN_ID" "$BUNDLE_DIR"

echo ""
echo "=== Build complete: $BUNDLE_DIR ==="
echo ""
echo "Install command:"
echo "  sudo cp -R $BUNDLE_DIR /Library/Audio/Plug-Ins/HAL/"
echo "  sudo chown -R root:wheel /Library/Audio/Plug-Ins/HAL/VoiceMindMic.driver"
echo "  sudo killall coreaudiod"
echo ""
echo "Uninstall (if crash):"
echo "  sudo rm -rf /Library/Audio/Plug-Ins/HAL/VoiceMindMic.driver && sudo killall coreaudiod"
echo ""
echo "Check logs:"
echo "  log show --predicate 'subsystem == \"com.voicemind.driver.VoiceMindMic\"' --last 1m"
echo "  cat /tmp/voicemind-driver-debug.log"
