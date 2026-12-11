#!/bin/sh
# Builds the app for testing on this Mac, signed with your Apple Development
# certificate. A signed build keeps the same identity from one build to the
# next, so macOS doesn't ask again for the Keychain password or the Spotify
# permission after every rebuild (an ad-hoc signed build is a new app each time).
# Release builds are signed with Developer ID in CI; see docs/RELEASING.md.
set -eu

identity=$(security find-identity -v -p codesigning |
  sed -n 's/.*"\(Apple Development: [^"]*\)".*/\1/p' | head -n 1)

if [ -z "$identity" ]; then
  echo "No Apple Development certificate in your keychain." >&2
  echo "Create one in Xcode: Settings → Accounts → Manage Certificates → + → Apple Development." >&2
  exit 1
fi

APPLE_SIGNING_IDENTITY="$identity" exec pnpm tauri build "$@"
