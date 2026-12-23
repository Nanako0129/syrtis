#!/usr/bin/env bash
# Put this release's appcast.xml on main, once.
#
#   scripts/publish_appcast.sh check <new-appcast>   before the release exists
#   scripts/publish_appcast.sh push  <new-appcast>   after it is public
#
# The new feed was generated from the tagged commit's appcast.xml. Main's copy
# must therefore be either that one (publish it) or already the new one (an
# earlier attempt of this run got this far: nothing to do). Anything else means
# another release landed in between, and pushing would drop its item: stop.
#
# Env: GITHUB_SHA (tagged commit), GITHUB_REF_NAME (tag). `push` needs a
# checkout that can push to main.
set -euo pipefail

MODE="${1:?check or push}"
NEW="${2:?path of the new appcast.xml}"
: "${GITHUB_SHA:?}" "${GITHUB_REF_NAME:?}"
[[ "$MODE" == check || "$MODE" == push ]] || { echo "error: unknown mode '$MODE'" >&2; exit 2; }
[[ -s "$NEW" ]] || { echo "error: no new appcast at $NEW" >&2; exit 1; }
grep -qF "/releases/download/$GITHUB_REF_NAME/" "$NEW" \
  || { echo "error: $NEW has no item for $GITHUB_REF_NAME" >&2; exit 1; }

git fetch origin +refs/heads/main:refs/remotes/origin/main
main_blob="$(git rev-parse --verify refs/remotes/origin/main:appcast.xml)"
if [[ "$main_blob" == "$(git hash-object --no-filters "$NEW")" ]]; then
  echo "appcast: main already has the feed for $GITHUB_REF_NAME"
  exit 0
fi
if [[ "$main_blob" != "$(git rev-parse --verify "$GITHUB_SHA:appcast.xml")" ]]; then
  echo "error: main's appcast.xml changed after $GITHUB_REF_NAME was tagged; regenerate the feed on top of it" >&2
  exit 1
fi
if [[ "$MODE" == check ]]; then
  echo "appcast: main still matches the tagged commit"
  exit 0
fi

git config user.name "github-actions[bot]"
git config user.email "github-actions[bot]@users.noreply.github.com"
git checkout -B main refs/remotes/origin/main
cp "$NEW" appcast.xml
git add appcast.xml
git commit -m "chore(release): appcast for $GITHUB_REF_NAME"
git push origin main
