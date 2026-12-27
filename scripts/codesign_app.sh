#!/bin/bash
# Sign an assembled Syrtis.app with a Developer ID, inside-out, in Sparkle's
# documented order, with the hardened runtime and a secure timestamp (both
# required for notarization).
#
#   scripts/codesign_app.sh <Syrtis.app> <identity> [keychain]
#
# The app gets no entitlements: it needs none (Keychain reads go through a
# child /usr/bin/security process, the Rust core is statically linked, nothing
# is loaded at runtime). Adding one is a maintainer decision, and
# verify_signed_app.sh fails a release whose main executable carries any.
#
# Only SyrtisSync.app, which writes to the user's iCloud, has some, and only
# with SYNC_PROFILE=<file.provisionprofile>. macOS kills a helper that claims
# iCloud without a matching profile, so without one it is signed bare and the
# app leaves it alone.
set -euo pipefail

APP="$1"
IDENTITY="$2"
KEYCHAIN="${3:-}"

SIGN=(codesign --force --options runtime --timestamp --sign "$IDENTITY")
[ -n "$KEYCHAIN" ] && SIGN+=(--keychain "$KEYCHAIN")

SPARKLE="$APP/Contents/Frameworks/Sparkle.framework"
# bundle.sh removes Sparkle's XPC services (only sandboxed apps use them). A
# bundle that still has them would carry unsigned nested code and fail
# notarization later with a less obvious message, so stop here instead.
if [ -e "$SPARKLE/Versions/B/XPCServices" ]; then
  echo "error: $SPARKLE still has XPCServices; bundle.sh should have removed them" >&2
  exit 1
fi

# The app was put together by a job that is not trusted with signing. A profile
# it brought along is not the one meant to ship.
find "$APP" -iname '*.provisionprofile' -delete
# find reports success when it could not delete one.
LEFT=$(find "$APP" -iname '*.provisionprofile')
[ -z "$LEFT" ] || { echo "error: cannot remove $LEFT" >&2; exit 1; }

"${SIGN[@]}" "$SPARKLE/Versions/B/Autoupdate"
"${SIGN[@]}" "$SPARKLE/Versions/B/Updater.app"
"${SIGN[@]}" "$SPARKLE"

HELPER="$APP/Contents/Helpers/SyrtisSync.app"
if [ -n "${SYNC_PROFILE:-}" ]; then
  ENTITLEMENTS="$(mktemp)"
  trap 'rm -f "$ENTITLEMENTS"' EXIT
  "$(dirname "$0")/check_sync_helper.py" entitlements "$SYNC_PROFILE" > "$ENTITLEMENTS"
  cp "$SYNC_PROFILE" "$HELPER/Contents/embedded.provisionprofile"
  "${SIGN[@]}" --entitlements "$ENTITLEMENTS" "$HELPER"
else
  "${SIGN[@]}" "$HELPER"
fi

"${SIGN[@]}" "$APP"
codesign --verify --deep --strict "$APP"
