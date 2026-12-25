#!/bin/bash
# Assert that a Syrtis.app is what a release must ship: Developer ID signed by
# the expected team, hardened runtime, no entitlements but the sync helper's own,
# notarized with the ticket stapled, and accepted by Gatekeeper. Run it on the app as extracted
# from the final archive, not on the folder that was signed.
#
#   scripts/verify_signed_app.sh <Syrtis.app> <team-id>
set -euo pipefail

APP="$1"
TEAM="$2"
fail() { echo "error: $*" >&2; exit 1; }

[ -n "$TEAM" ] || fail "no team id given"
codesign --verify --deep --strict "$APP" || fail "codesign --verify --deep --strict failed"

INFO=$(codesign -dv --verbose=2 "$APP" 2>&1)
grep -q '^Authority=Developer ID Application: ' <<<"$INFO" || fail "not signed with a Developer ID Application certificate"
grep -qx "TeamIdentifier=$TEAM" <<<"$INFO" || fail "team identifier is not $TEAM"
grep -q 'flags=.*(runtime)' <<<"$INFO" || fail "hardened runtime flag missing"

SPARKLE="$APP/Contents/Frameworks/Sparkle.framework"
for code in "$APP" "$SPARKLE" "$SPARKLE/Versions/B/Autoupdate" "$SPARKLE/Versions/B/Updater.app"; do
  # A path that is gone would read as "no entitlements"; a changed Sparkle
  # layout has to fail here, not be skipped.
  [ -e "$code" ] || fail "$code is missing; update this list to Sparkle's current layout"
  ENT=$(codesign -d --entitlements - --xml "$code" 2>/dev/null || true)
  [ -z "$ENT" ] || fail "$code carries entitlements; adding any needs the maintainer's sign-off"
done

# Whatever else is in there: one executable may reach iCloud and no other.
HELPER="$APP/Contents/Helpers/SyrtisSync.app"
while IFS= read -r -d '' file; do
  case "$(file -b "$file")" in Mach-O*) ;; *) continue ;; esac
  [ "$file" != "$HELPER/Contents/MacOS/SyrtisSync" ] || continue
  # Each architecture is signed on its own, and codesign shows one of them.
  ARCHS=$(lipo -archs "$file") || fail "cannot read the architectures of $file"
  read -ra ARCH_LIST <<<"$ARCHS"
  for arch in "${ARCH_LIST[@]}"; do
    ENT=$(codesign -d -a "$arch" --entitlements - --xml "$file" 2>/dev/null || true)
    [ -z "$ENT" ] || fail "$file ($arch) carries entitlements; adding any needs the maintainer's sign-off"
  done
done < <(find "$APP" -type f -print0)
PROFILES=$(find "$APP" -name embedded.provisionprofile)
[ "$PROFILES" = "$HELPER/Contents/embedded.provisionprofile" ] || fail "expected one provisioning profile, in the sync helper; found: ${PROFILES:-none}"
HELPER_INFO=$(codesign -dv --verbose=2 "$HELPER" 2>&1)
grep -qx 'Identifier=com.nyanako.tokenbar.sync' <<<"$HELPER_INFO" || fail "the sync helper has another identifier"
grep -qx "TeamIdentifier=$TEAM" <<<"$HELPER_INFO" || fail "the sync helper's team identifier is not $TEAM"
grep -q 'flags=.*(runtime)' <<<"$HELPER_INFO" || fail "the sync helper has no hardened runtime"
CERTIFICATES=$(mktemp -d)
trap 'rm -rf "$CERTIFICATES"' EXIT
codesign -d --extract-certificates="$CERTIFICATES/c" "$HELPER" 2>/dev/null || fail "cannot read who signed the sync helper"
codesign -d --entitlements - --xml "$HELPER" 2>/dev/null \
  | "$(dirname "$0")/check_sync_helper.py" verify "$HELPER/Contents/embedded.provisionprofile" "$TEAM" "$CERTIFICATES/c0" \
  || fail "the sync helper may not ship like this"

xcrun stapler validate "$APP" >/dev/null || fail "no stapled notarization ticket"
# Captured first: `spctl | grep -q` under pipefail can fail a passing check
# when grep exits early and spctl dies of SIGPIPE.
GATEKEEPER=$(spctl -a -vv -t exec "$APP" 2>&1 || true)
grep -qx 'source=Notarized Developer ID' <<<"$GATEKEEPER" || fail "Gatekeeper does not report Notarized Developer ID: $GATEKEEPER"
echo "verified: $APP"
