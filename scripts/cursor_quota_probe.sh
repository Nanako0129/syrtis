#!/usr/bin/env bash
# Probe Cursor plan / quota dashboard APIs using the same local login path as Syrtis.
# May prompt for Keychain access to "Cursor Safe Storage". Never prints tokens.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
exec cargo run -p tb_core_ffi --features cursor-quota-probe --bin cursor_quota_probe -- "$@"
