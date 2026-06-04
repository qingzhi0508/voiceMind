#!/bin/bash
# Compatibility wrapper. The canonical builder lives one directory up.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
exec "$SCRIPT_DIR/../build-bundle.sh" "$@"
