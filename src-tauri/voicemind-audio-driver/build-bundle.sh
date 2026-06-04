#!/bin/bash
# Build VoiceMindMic AudioServerPlugin driver bundle.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR"

SOURCE="src/VoiceMindMic.c"
BINARY="src/VoiceMindMic"
BUNDLE_DIR="src/VoiceMindMic.driver"
CONTENTS_DIR="$BUNDLE_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
PLIST_SOURCE="src/VoiceMindMic.plist"

SIGN_ID="-"
ARCH_MODE="arm64"

usage() {
  cat <<'USAGE'
Usage: build-bundle.sh [--sign SIGN_ID] [--arch arm64|x86_64|universal]

Examples:
  ./build-bundle.sh
  ./build-bundle.sh --sign -
  ./build-bundle.sh --sign "Developer ID Application: Example (TEAMID)" --arch universal
USAGE
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --sign)
      SIGN_ID="${2:-}"
      shift 2
      ;;
    --arch)
      ARCH_MODE="${2:-}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      if [[ "$1" == "arm64" || "$1" == "x86_64" || "$1" == "universal" ]]; then
        ARCH_MODE="$1"
        shift
      elif [[ -z "$SIGN_ID" || "$SIGN_ID" == "-" ]]; then
        SIGN_ID="$1"
        shift
      else
        echo "Unknown argument: $1" >&2
        usage >&2
        exit 2
      fi
      ;;
  esac
done

case "$ARCH_MODE" in
  arm64|x86_64|universal) ;;
  *)
    echo "Unsupported architecture mode: $ARCH_MODE" >&2
    usage >&2
    exit 2
    ;;
esac

compile_arch() {
  local arch="$1"
  local output="$2"

  cc -arch "$arch" \
    -shared \
    -fvisibility=hidden \
    -Os \
    -Wall \
    -Wextra \
    -mmacosx-version-min=12.0 \
    -framework CoreAudio \
    -framework CoreFoundation \
    -framework CoreServices \
    -o "$output" \
    "$SOURCE"
}

echo "=== Building VoiceMindMic AudioServerPlugin ==="
echo "Architecture: $ARCH_MODE"
echo "Signing identity: $SIGN_ID"

rm -rf "$BUNDLE_DIR" "$BINARY" src/VoiceMindMic.arm64 src/VoiceMindMic.x86_64

if [[ "$ARCH_MODE" == "universal" ]]; then
  compile_arch arm64 src/VoiceMindMic.arm64
  compile_arch x86_64 src/VoiceMindMic.x86_64
  lipo -create src/VoiceMindMic.arm64 src/VoiceMindMic.x86_64 -output "$BINARY"
else
  compile_arch "$ARCH_MODE" "$BINARY"
fi

echo "Binary: $BINARY ($(file "$BINARY" | cut -d: -f2 | xargs))"

mkdir -p "$MACOS_DIR"
cp "$BINARY" "$MACOS_DIR/VoiceMindMic"
install_name_tool -id "@executable_path/../MacOS/VoiceMindMic" "$MACOS_DIR/VoiceMindMic"
cp "$PLIST_SOURCE" "$CONTENTS_DIR/Info.plist"
plutil -lint "$CONTENTS_DIR/Info.plist"

codesign --force --deep --timestamp=none --sign "$SIGN_ID" "$BUNDLE_DIR"

echo ""
echo "=== Build complete: $BUNDLE_DIR ==="
echo ""
echo "Install:"
echo "  sudo cp -R $BUNDLE_DIR /Library/Audio/Plug-Ins/HAL/"
echo "  sudo chown -R root:wheel /Library/Audio/Plug-Ins/HAL/VoiceMindMic.driver"
echo "  sudo killall coreaudiod"
