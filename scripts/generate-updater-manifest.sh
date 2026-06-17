#!/usr/bin/env bash
# Generate (or merge into) the Tauri updater manifest (latest.json).
#
# Usage:
#   ./generate-updater-manifest.sh \
#     --version 0.4.0 \
#     --artifact-url "https://github.com/.../VoiceMind.app.tar.gz" \
#     --signature-path ./VoiceMind.app.tar.gz.sig \
#     [--platform darwin-aarch64] \
#     [--notes-path RELEASE_NOTES.md] \
#     [--output-path latest.json] \
#     [--repo qingzhi0508/VoiceMind] \
#     [--tag v0.4.0]

set -euo pipefail

# Defaults
PLATFORM=""
NOTES_PATH=""
OUTPUT_PATH="latest.json"
REPO=""
TAG=""

# Parse args
while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)        VERSION="$2"; shift 2 ;;
    --artifact-url)   ARTIFACT_URL="$2"; shift 2 ;;
    --signature-path) SIGNATURE_PATH="$2"; shift 2 ;;
    --platform)       PLATFORM="$2"; shift 2 ;;
    --notes-path)     NOTES_PATH="$2"; shift 2 ;;
    --output-path)    OUTPUT_PATH="$2"; shift 2 ;;
    --repo)           REPO="$2"; shift 2 ;;
    --tag)            TAG="$2"; shift 2 ;;
    *) echo "Unknown option: $1"; exit 1 ;;
  esac
done

# Validate required args
: "${VERSION:?--version is required}"
: "${ARTIFACT_URL:?--artifact-url is required}"
: "${SIGNATURE_PATH:?--signature-path is required}"

# Auto-detect platform
if [[ -z "$PLATFORM" ]]; then
  OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
  ARCH="$(uname -m)"
  case "$ARCH" in
    x86_64|amd64) ARCH="x86_64" ;;
    arm64|aarch64) ARCH="aarch64" ;;
  esac
  PLATFORM="${OS}-${ARCH}"
fi

if [[ ! -f "$SIGNATURE_PATH" ]]; then
  echo "Error: Signature file not found: $SIGNATURE_PATH" >&2
  exit 1
fi

SIGNATURE="$(cat "$SIGNATURE_PATH" | tr -d '[:space:]')"

NOTES=""
if [[ -n "$NOTES_PATH" ]]; then
  if [[ ! -f "$NOTES_PATH" ]]; then
    echo "Error: Notes file not found: $NOTES_PATH" >&2
    exit 1
  fi
  NOTES="$(cat "$NOTES_PATH")"
fi

PUB_DATE="$(date -u +"%Y-%m-%dT%H:%M:%SZ")"

# ============================================================
# Merge logic: preserve other platforms' entries
# ============================================================

PLATFORMS_JSON="{}"

if [[ -n "$REPO" && -n "$TAG" ]]; then
  echo "Attempting to download existing latest.json from $REPO release $TAG ..."

  TEMP_MANIFEST="$(mktemp)"
  if gh release download "$TAG" --repo "$REPO" --pattern "latest.json" --dir "$(dirname "$TEMP_MANIFEST")" --clobber 2>/dev/null; then
    # gh downloads with original filename, find it
    DOWNLOADED="$(find "$(dirname "$TEMP_MANIFEST")" -name "latest.json" -newer "$TEMP_MANIFEST" 2>/dev/null | head -1 || true)"
    if [[ -z "$DOWNLOADED" ]]; then
      # Fallback: try direct path
      DOWNLOADED="$(dirname "$TEMP_MANIFEST")/latest.json"
    fi

    if [[ -f "$DOWNLOADED" ]]; then
      EXISTING_VERSION="$(jq -r '.version // empty' "$DOWNLOADED")"

      # Version check: abort if existing is newer
      if [[ -n "$EXISTING_VERSION" && "$EXISTING_VERSION" != "$VERSION" ]]; then
        # Simple semver comparison
        HIGHER="$(printf '%s\n%s' "$EXISTING_VERSION" "$VERSION" | sort -V | tail -1)"
        if [[ "$HIGHER" == "$EXISTING_VERSION" && "$EXISTING_VERSION" != "$VERSION" ]]; then
          echo "Error: Existing manifest version ($EXISTING_VERSION) is newer than ($VERSION). Cannot downgrade." >&2
          rm -f "$TEMP_MANIFEST" "$DOWNLOADED"
          exit 1
        fi
        echo "Warning: Existing version '$EXISTING_VERSION' differs from '$VERSION'. Proceeding with merge."
      fi

      # Merge existing platform entries (validate each)
      PLATFORMS_JSON="$(jq --arg plat "$PLATFORM" '
        .platforms // {} |
        to_entries |
        map(select(
          .value.signature and (.value.signature | length > 0) and
          .value.url and (.value.url | length > 0)
        )) |
        from_entries
      ' "$DOWNLOADED")"

      ENTRY_COUNT="$(echo "$PLATFORMS_JSON" | jq 'length')"
      echo "Merged $ENTRY_COUNT existing platform entry/entries."

      # Use existing notes if no new notes provided
      if [[ -z "$NOTES" ]]; then
        NOTES="$(jq -r '.notes // empty' "$DOWNLOADED")"
      fi

      rm -f "$TEMP_MANIFEST" "$DOWNLOADED"
    else
      echo "No existing manifest found (first platform publish)."
      rm -f "$TEMP_MANIFEST"
    fi
  else
    echo "No existing manifest found (first platform publish)."
    rm -f "$TEMP_MANIFEST"
  fi
fi

# ============================================================
# Build manifest
# ============================================================

# Add current platform entry to the merged platforms
FINAL_JSON="$(echo "$PLATFORMS_JSON" | jq \
  --arg sig "$SIGNATURE" \
  --arg url "$ARTIFACT_URL" \
  --arg plat "$PLATFORM" \
  '. + { ($plat): { signature: $sig, url: $url } }')"

# Wrap in full manifest
MANIFEST="$(jq -n \
  --arg version "$VERSION" \
  --arg notes "$NOTES" \
  --arg pub_date "$PUB_DATE" \
  --argjson platforms "$FINAL_JSON" \
  '{
    version: $version,
    notes: $notes,
    pub_date: $pub_date,
    platforms: $platforms
  }')"

OUTPUT_DIR="$(dirname "$OUTPUT_PATH")"
if [[ -n "$OUTPUT_DIR" && "$OUTPUT_DIR" != "." ]]; then
  mkdir -p "$OUTPUT_DIR"
fi

echo "$MANIFEST" > "$OUTPUT_PATH"

PLAT_LIST="$(echo "$FINAL_JSON" | jq -r 'keys | join(", ")')"
PLAT_COUNT="$(echo "$FINAL_JSON" | jq 'length')"
echo "Updater manifest written to $OUTPUT_PATH ($PLAT_COUNT platform(s): $PLAT_LIST)"
