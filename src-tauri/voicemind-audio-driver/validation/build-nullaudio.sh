#!/bin/bash
set -e
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR/NullAudio"

echo "Compiling NullAudio..."
cc -shared -o NullAudio \
    -framework CoreAudio -framework CoreFoundation \
    -arch arm64 \
    -mmacosx-version-min=14.0 \
    NullAudio.c

mkdir -p "NullAudioTest.driver/Contents/MacOS"
cp NullAudio "NullAudioTest.driver/Contents/MacOS/"
cp Info.plist "NullAudioTest.driver/Contents/"

# Fix install_name
install_name_tool -id "@executable_path/../MacOS/NullAudio" "NullAudioTest.driver/Contents/MacOS/NullAudio"

plutil -lint "NullAudioTest.driver/Contents/Info.plist"

# Sign with Developer ID
SIGN_ID="${1:-Developer ID Application: QINGZHI XIE (7C7627YUTV)}"
echo "Signing with: $SIGN_ID"
codesign --force --deep --timestamp=none --sign "$SIGN_ID" "NullAudioTest.driver"

echo ""
echo "Build complete: NullAudioTest.driver"
echo "Install: sudo cp -R NullAudioTest.driver /Library/Audio/Plug-Ins/HAL/ && sudo chown -R root:wheel /Library/Audio/Plug-Ins/HAL/NullAudioTest.driver && sudo killall coreaudiod"
