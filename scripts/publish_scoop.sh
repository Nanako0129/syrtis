#!/usr/bin/env bash
# Point bucket/syrtis.json on main at the release that has just been published.
#
#   scripts/publish_scoop.sh <SHA256SUMS.txt of this release>
#
# The new manifest is the tagged commit's one with this release's version, URLs
# and hashes (windows/scripts/update-scoop-manifest.sh). Main's copy must
# therefore be either the tagged one (publish it) or already the new one (an
# earlier attempt got this far: nothing to do). Anything else was changed by
# hand or by another release since the tag: stop, and update it by hand.
#
# Env: GITHUB_SHA (tagged commit), GITHUB_REF_NAME (tag). Needs a checkout that
# can push to main. It runs after the release is public and takes nothing back.
set -euo pipefail

SUMS="${1:?path of the published SHA256SUMS.txt}"
: "${GITHUB_SHA:?}" "${GITHUB_REF_NAME:?}"
FILE=bucket/syrtis.json
fail() { echo "::error::Scoop manifest not updated for $GITHUB_REF_NAME: $1" >&2; exit 1; }
[[ -s "$SUMS" ]] || fail "no checksums at $SUMS"

NEW="$(mktemp)"
trap 'rm -f "$NEW"' EXIT
git show "$GITHUB_SHA:$FILE" > "$NEW"
SCOOP_MANIFEST="$NEW" SCOOP_SUMS="$SUMS" bash windows/scripts/update-scoop-manifest.sh "$GITHUB_REF_NAME" \
  || fail "could not generate it"

git fetch origin +refs/heads/main:refs/remotes/origin/main
main_blob="$(git rev-parse --verify "refs/remotes/origin/main:$FILE")"
if [[ "$main_blob" == "$(git hash-object --no-filters "$NEW")" ]]; then
  echo "scoop: main already has the manifest for $GITHUB_REF_NAME"
  exit 0
fi
[[ "$main_blob" == "$(git rev-parse --verify "$GITHUB_SHA:$FILE")" ]] \
  || fail "main's $FILE changed after the tag; run windows/scripts/update-scoop-manifest.sh $GITHUB_REF_NAME on main and commit it"

git config user.name "github-actions[bot]"
git config user.email "github-actions[bot]@users.noreply.github.com"
git checkout -B main refs/remotes/origin/main
cp "$NEW" "$FILE"
git add "$FILE"
git commit -m "chore(release): Scoop manifest for $GITHUB_REF_NAME"
git push origin main || fail "the push to main was refused; re-run this job"
