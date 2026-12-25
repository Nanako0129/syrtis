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

# One program may reach iCloud, and nothing else in here has any rights.
"$(dirname "$0")/check_sync_helper.py" verify "$APP" "$TEAM" || fail "the entitlements in this app may not ship"

xcrun stapler validate "$APP" >/dev/null || fail "no stapled notarization ticket"
# Captured first: `spctl | grep -q` under pipefail can fail a passing check
# when grep exits early and spctl dies of SIGPIPE.
GATEKEEPER=$(spctl -a -vv -t exec "$APP" 2>&1 || true)
grep -qx 'source=Notarized Developer ID' <<<"$GATEKEEPER" || fail "Gatekeeper does not report Notarized Developer ID: $GATEKEEPER"
echo "verified: $APP"
