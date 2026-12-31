#!/bin/bash
# Append the download table, GitHub's contributor credit and the changelog tail
# to a release body:
#
#   ## Which file to download     one row per installer; 20 files are attached
#
#   Contributors: @a, @b          plain mentions, which is what fills the
#                                 Contributors avatars on the release page
#                                 (the hand-written `[@a](url)` links do not)
#   ## New Contributors …         GitHub's own tail, verbatim, ending with
#   **Full Changelog**: …/compare/<prev>...<tag>
#
# Runs in `publish`, the only job with `contents: write`, which
# `releases/generate-notes` requires. Every failure is fatal and stops the
# release before it is created: v2.2.0 through v2.10.0 ran this call under a
# read-only token with its errors discarded, and eleven releases shipped with
# no range and no credit.
#
# Usage: release_credit.sh <release-notes.md>
# Env: GITHUB_REF_NAME (tag), GITHUB_REPOSITORY (owner/repo), GH_TOKEN.
# Needs the tag history (a checkout with fetch-depth: 0).
set -euo pipefail

MD="${1:?release-notes.md path required}"
TAG="${GITHUB_REF_NAME:?GITHUB_REF_NAME (tag) required}"
REPO="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY (owner/repo) required}"
: "${GH_TOKEN:?GH_TOKEN required}"
[[ -s "$MD" ]] || { echo "error: $MD is missing or empty" >&2; exit 1; }
OWNER="${REPO%%/*}"

# Named explicitly: left out, GitHub picks the previous release itself. A tag
# that was never published is passed over (v3.2.1 was stopped before its files
# went public): the range would start there and leave its changes out.
RELEASED="$(gh api --paginate "repos/${REPO}/releases?per_page=100" --jq '.[] | select(.draft | not) | .tag_name')"
PREV="$TAG"
while :; do
  PREV="$(git describe --tags --abbrev=0 "${PREV}^")"
  if grep -qxF -- "$PREV" <<< "$RELEASED"; then break; fi
  echo "passed over $PREV: it has no release"
done
AUTO="$(gh api "repos/${REPO}/releases/generate-notes" \
  -f tag_name="$TAG" -f previous_tag_name="$PREV" --jq .body)"

TAIL="$(printf '%s\n' "$AUTO" | awk '/^## New Contributors/{f=1} f')"
[[ -n "$TAIL" ]] || TAIL="$(printf '%s\n' "$AUTO" | grep '^\*\*Full Changelog' || true)"
grep -q '^\*\*Full Changelog' <<< "$TAIL" || {
  echo "error: generate-notes returned no Full Changelog line for $PREV...$TAG" >&2
  exit 1
}

# PR authors ("by @login" in GitHub's notes) plus everyone the hand-written
# body thanks as `[@login](url)`, e.g. the reporter of a fixed issue; the
# owner and bots (GitHub writes them as `@name[bot]`) excluded.
CONTRIB="$( { printf '%s\n' "$AUTO" | grep -oE 'by @[A-Za-z0-9_-]+(\[bot\])?' \
    | grep -v '\[bot\]$' | sed 's/^by //'
  grep -oE '\[@[A-Za-z0-9_-]+\]' "$MD" | tr -d '[]'; } \
  | sort -fu | grep -vix "@${OWNER}" || true)"

BASE="https://github.com/${REPO}/releases/download/${TAG}"
{
  printf '\n## Which file to download\n\n| Computer | File |\n|---|---|\n'
  printf '| %s | [%s](%s) |\n' \
    "Mac" "Syrtis-${TAG#v}.dmg" "$BASE/Syrtis-${TAG#v}.dmg" \
    "Windows" "Nyanako.Syrtis-win-x64-Setup.exe" "$BASE/Nyanako.Syrtis-win-x64-Setup.exe" \
    "Windows on ARM" "Nyanako.Syrtis-win-arm64-Setup.exe" "$BASE/Nyanako.Syrtis-win-arm64-Setup.exe" \
    "Windows, smaller, installs .NET 10 if it is missing" "Nyanako.Syrtis-win-x64-lite-Setup.exe" "$BASE/Nyanako.Syrtis-win-x64-lite-Setup.exe" \
    "Windows on ARM, smaller, installs .NET 10 if it is missing" "Nyanako.Syrtis-win-arm64-lite-Setup.exe" "$BASE/Nyanako.Syrtis-win-arm64-lite-Setup.exe"
  printf '\nThe other files are for the built-in updates. An installed app updates itself.\n'
  if [[ -n "$CONTRIB" ]]; then
    printf '\nContributors: %s\n' "$(printf '%s\n' "$CONTRIB" | paste -sd, - | sed 's/,/, /g')"
  fi
  printf '\n%s\n' "$TAIL"
} >> "$MD"

echo "previous tag: $PREV"
cat "$MD"
