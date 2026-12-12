#!/bin/sh
# Builds the app for testing on this Mac. A signed build keeps the same
# identity from one build to the next, so macOS doesn't ask again for the
# Keychain password or the Spotify permission after every rebuild (an ad-hoc
# signed build is a new app each time).
#
# Signs with your Developer ID certificate if you have one: that is what the
# released app is signed with, so macOS treats this build and an installed
# release as the same app and they share Keychain access without asking.
# Otherwise falls back to Apple Development. Release builds are signed and
# notarized in CI; see docs/RELEASING.md.
set -eu

identities=$(security find-identity -v -p codesigning)
pick() {
  printf '%s\n' "$identities" | sed -n "s/.*\"\($1: [^\"]*\)\".*/\1/p" | head -n 1
}

identity=$(pick "Developer ID Application")
[ -n "$identity" ] || identity=$(pick "Apple Development")

if [ -z "$identity" ]; then
  echo "No Developer ID or Apple Development certificate in your keychain." >&2
  echo "Create one in Xcode: Settings → Accounts → Manage Certificates → + → Apple Development." >&2
  exit 1
fi

echo "Signing with: $identity"
APPLE_SIGNING_IDENTITY="$identity" exec pnpm tauri build "$@"
