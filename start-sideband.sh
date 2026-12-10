#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_BUNDLE="$DIR/src-tauri/target/release/bundle/macos/Sideband.app"

if [ -d "$APP_BUNDLE" ]; then
  echo "[sideband] Opening standalone macOS app (auto-manages the local daemon)..."
  open "$APP_BUNDLE"
else
  cd "$DIR"
  echo "[sideband] Starting local web companion on http://127.0.0.1:47821..."
  pnpm start
fi
