#!/usr/bin/env bash
# Build and publish a VoiceMind release to GitHub Releases.
#
# This is the macOS equivalent of publish-github-release.ps1.
#
# Usage:
#   npm run release:github:mac
#   npm run release:github:mac -- --skip-build
#   npm run release:github:mac -- --version 0.4.0 --tag v0.4.0

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Defaults
VERSION=""
TAG=""
REPO="qingzhi0508/VoiceMind"
RELEASE_TITLE=""
RELEASE_NOTES_PATH=""
TARGET="all"
SKIP_BUILD=false
DRAFT=false
PRERELEASE=false
DRY_RUN=false
GENERATE_NOTES=false
UPDATER_ARTIFACT_PATH=""
UPDATER_SIGNATURE_PATH=""
INSTALLER_ASSET_PATHS=()

# Parse args
while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)         VERSION="$2"; shift 2 ;;
    --tag)             TAG="$2"; shift 2 ;;
    --repo)            REPO="$2"; shift 2 ;;
    --title)           RELEASE_TITLE="$2"; shift 2 ;;
    --notes-path)      RELEASE_NOTES_PATH="$2"; shift 2 ;;
    --target)          TARGET="$2"; shift 2 ;;
    --skip-build)      SKIP_BUILD=true; shift ;;
    --draft)           DRAFT=true; shift ;;
    --prerelease)      PRERELEASE=true; shift ;;
    --dry-run)         DRY_RUN=true; shift ;;
    --generate-notes)  GENERATE_NOTES=true; shift ;;
    --updater-artifact) UPDATER_ARTIFACT_PATH="$2"; shift 2 ;;
    --updater-signature) UPDATER_SIGNATURE_PATH="$2"; shift 2 ;;
    --installer)       INSTALLER_ASSET_PATHS+=("$2"); shift 2 ;;
    *) echo "Unknown option: $1"; exit 1 ;;
  esac
done

# Resolve version from tauri.conf.json if not provided
if [[ -z "$VERSION" ]]; then
  VERSION="$(jq -r '.version' "$REPO_ROOT/src-tauri/tauri.conf.json")"
fi

if [[ -z "$VERSION" ]]; then
  echo "Error: Could not determine version from tauri.conf.json" >&2
  exit 1
fi

RELEASE_TAG="${TAG:-v$VERSION}"
RELEASE_TITLE="${RELEASE_TITLE:-VoiceMind macOS $RELEASE_TAG}"
BUNDLE_ROOT="$REPO_ROOT/src-tauri/target/release/bundle"
MANIFEST_OUTPUT="$BUNDLE_ROOT/latest.json"
MANIFEST_SCRIPT="$SCRIPT_DIR/generate-updater-manifest.sh"

echo "==> Configuration"
echo "    Version:  $VERSION"
echo "    Tag:      $RELEASE_TAG"
echo "    Repo:     $REPO"
echo "    Bundle:   $BUNDLE_ROOT"

# Auto-load Mac signing key from the repo if not already in the environment.
# Lets `npm run release:github:mac` work without manually exporting the key.
# See keys/README.md.
if [[ -z "${TAURI_SIGNING_PRIVATE_KEY:-}" && -z "${TAURI_SIGNING_PRIVATE_KEY_PATH:-}" && -f "$REPO_ROOT/keys/macos/voicemind-updater.key" ]]; then
  export TAURI_SIGNING_PRIVATE_KEY="$(cat "$REPO_ROOT/keys/macos/voicemind-updater.key")"
  export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
  echo "    Loaded signing key from keys/macos/voicemind-updater.key"
fi

# ============================================================
# Build
# ============================================================

if [[ "$SKIP_BUILD" == "false" ]]; then
  if [[ -z "${TAURI_SIGNING_PRIVATE_KEY_PATH:-}" && -z "${TAURI_SIGNING_PRIVATE_KEY:-}" ]]; then
    echo "Error: TAURI_SIGNING_PRIVATE_KEY_PATH or TAURI_SIGNING_PRIVATE_KEY must be set." >&2
    exit 1
  fi

  echo "==> Building macOS release bundles ..."
  cd "$REPO_ROOT"
  npm run build
  if [[ -n "$TARGET" && "$TARGET" != "all" ]]; then
    npx tauri build --target "$TARGET"
  else
    npx tauri build
  fi
fi

# ============================================================
# Discover artifacts
# ============================================================

echo "==> Discovering release artifacts ..."

# Find installer (.dmg)
INSTALLERS=()
if [[ ${#INSTALLER_ASSET_PATHS[@]} -gt 0 ]]; then
  for p in "${INSTALLER_ASSET_PATHS[@]}"; do
    if [[ ! -f "$p" ]]; then
      echo "Error: Installer asset not found: $p" >&2
      exit 1
    fi
    INSTALLERS+=("$p")
  done
else
  while IFS= read -r -d '' f; do
    INSTALLERS+=("$f")
  done < <(find "$BUNDLE_ROOT" -name "*.dmg" -print0 2>/dev/null)
  if [[ ${#INSTALLERS[@]} -eq 0 ]]; then
    echo "Warning: No .dmg installer found."
  fi
fi

# Find updater artifact pairs (.tar.gz + .sig)
if [[ -n "$UPDATER_ARTIFACT_PATH" && -n "$UPDATER_SIGNATURE_PATH" ]]; then
  UPDATER_ARTIFACT="$UPDATER_ARTIFACT_PATH"
  UPDATER_SIG="$UPDATER_SIGNATURE_PATH"
  if [[ ! -f "$UPDATER_ARTIFACT" ]]; then
    echo "Error: Updater artifact not found: $UPDATER_ARTIFACT" >&2
    exit 1
  fi
  if [[ ! -f "$UPDATER_SIG" ]]; then
    echo "Error: Updater signature not found: $UPDATER_SIG" >&2
    exit 1
  fi
else
  # Find .tar.gz with matching .sig
  UPDATER_ARTIFACT=""
  UPDATER_SIG=""
  while IFS= read -r -d '' sig_file; do
    artifact="${sig_file%.sig}"
    if [[ -f "$artifact" ]]; then
      UPDATER_ARTIFACT="$artifact"
      UPDATER_SIG="$sig_file"
      break
    fi
  done < <(find "$BUNDLE_ROOT" -name "*.tar.gz.sig" -print0 2>/dev/null)

  if [[ -z "$UPDATER_ARTIFACT" ]]; then
    echo "Error: No updater artifact with matching .sig file found." >&2
    exit 1
  fi
fi

ARTIFACT_NAME="$(basename "$UPDATER_ARTIFACT")"
ARTIFACT_URL="https://github.com/$REPO/releases/download/$RELEASE_TAG/$ARTIFACT_NAME"

echo "    Updater artifact: $UPDATER_ARTIFACT"
echo "    Updater signature: $UPDATER_SIG"
echo "    Artifact URL: $ARTIFACT_URL"

# ============================================================
# Generate manifest (with merge support)
# ============================================================

echo "==> Generating latest.json updater manifest ..."
chmod +x "$MANIFEST_SCRIPT"
bash "$MANIFEST_SCRIPT" \
  --version "$VERSION" \
  --artifact-url "$ARTIFACT_URL" \
  --signature-path "$UPDATER_SIG" \
  --notes-path "${RELEASE_NOTES_PATH:-}" \
  --output-path "$MANIFEST_OUTPUT" \
  --repo "$REPO" \
  --tag "$RELEASE_TAG"

# ============================================================
# Dry run check
# ============================================================

if [[ "$DRY_RUN" == "true" ]]; then
  echo "Dry run enabled. Skipping GitHub release creation and upload." >&2
  echo "Manifest contents:"
  cat "$MANIFEST_OUTPUT"
  exit 0
fi

# Check gh CLI
if ! command -v gh &>/dev/null; then
  echo "Error: GitHub CLI 'gh' is required. Install from https://cli.github.com/" >&2
  exit 1
fi

# ============================================================
# Create or update GitHub Release
# ============================================================

RELEASE_EXISTS=false
if gh release view "$RELEASE_TAG" --repo "$REPO" &>/dev/null; then
  RELEASE_EXISTS=true
  echo "GitHub release $RELEASE_TAG already exists. Assets will be updated with --clobber."
fi

if [[ "$RELEASE_EXISTS" == "false" ]]; then
  echo "==> Creating GitHub release $RELEASE_TAG ..."
  CREATE_ARGS=("release" "create" "$RELEASE_TAG" "--repo" "$REPO" "--title" "$RELEASE_TITLE")

  if [[ "$DRAFT" == "true" ]]; then CREATE_ARGS+=("--draft"); fi
  if [[ "$PRERELEASE" == "true" ]]; then CREATE_ARGS+=("--prerelease"); fi

  if [[ "$GENERATE_NOTES" == "true" ]]; then
    CREATE_ARGS+=("--generate-notes")
  elif [[ -n "$RELEASE_NOTES_PATH" ]]; then
    CREATE_ARGS+=("--notes-file" "$RELEASE_NOTES_PATH")
  else
    CREATE_ARGS+=("--notes" "macOS release $RELEASE_TAG")
  fi

  gh "${CREATE_ARGS[@]}"
fi

# ============================================================
# Upload assets
# ============================================================

echo "==> Uploading assets to GitHub release $RELEASE_TAG ..."
UPLOAD_ARGS=("release" "upload" "$RELEASE_TAG" "--repo" "$REPO" "--clobber")

for inst in "${INSTALLERS[@]}"; do
  UPLOAD_ARGS+=("$inst")
done
UPLOAD_ARGS+=("$UPDATER_ARTIFACT")
UPLOAD_ARGS+=("$UPDATER_SIG")
UPLOAD_ARGS+=("$MANIFEST_OUTPUT")

gh "${UPLOAD_ARGS[@]}"

echo "==> GitHub release publish complete for $RELEASE_TAG"
