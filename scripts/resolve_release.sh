#!/usr/bin/env bash
# Decide what a Release run is, and pin the one commit all its jobs use.
#
# The mode comes from the event and the ref only; there is no input for it:
#
#   push of refs/tags/v*              -> mode=release
#   workflow_dispatch on main         -> mode=rehearsal
#   anything else                     -> refused
#
# release.yml and windows-release.yml both run this, so neither trusts a value
# handed over by the other. The commit must be on origin/main, and
# windows/Directory.Build.props at that commit names the version: a tag has to
# equal it, a rehearsal is named after it.
#
# Env: GITHUB_EVENT_NAME, GITHUB_REF, GITHUB_SHA, GITHUB_OUTPUT.
# Needs full history (a checkout with fetch-depth: 0).
# Outputs: mode, tag, sha.
set -euo pipefail

TAG_PATTERN='^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'
die() { echo "error: resolve_release: $*" >&2; exit 1; }

case "${GITHUB_EVENT_NAME:?}:${GITHUB_REF:?}" in
  push:refs/tags/v*) MODE=release ;;
  workflow_dispatch:refs/heads/main) MODE=rehearsal ;;
  *) die "a release runs from a v* tag, a rehearsal from main; refused $GITHUB_EVENT_NAME on $GITHUB_REF" ;;
esac

[[ "${GITHUB_SHA:?}" =~ ^[0-9a-f]{40}$ ]] || die "GITHUB_SHA is not a commit SHA: '$GITHUB_SHA'"
SHA="$GITHUB_SHA"

git rev-parse --verify --quiet "refs/remotes/origin/main^{commit}" >/dev/null \
  || die "refs/remotes/origin/main is missing from the checkout"
git merge-base --is-ancestor "$SHA" refs/remotes/origin/main \
  || die "$SHA is not on origin/main; refusing to sign it"

CONTRACT="v$(git show "$SHA:windows/Directory.Build.props" \
  | sed -n 's:.*<TbSemanticVersion>\(.*\)</TbSemanticVersion>.*:\1:p')"
[[ "$CONTRACT" =~ $TAG_PATTERN ]] || die "windows/Directory.Build.props has no usable TbSemanticVersion ('$CONTRACT')"

if [[ "$MODE" == release ]]; then
  TAG="${GITHUB_REF#refs/tags/}"
  [[ "$TAG" =~ $TAG_PATTERN ]] || die "invalid release tag '$TAG'"
  PINNED="$(git rev-parse --verify --quiet "refs/tags/$TAG^{commit}")" || die "tag $TAG is missing from the checkout"
  [[ "$PINNED" == "$SHA" ]] || die "tag $TAG is at $PINNED, but this run was started for $SHA"
  [[ "$TAG" == "$CONTRACT" ]] || die "tag $TAG does not match TbSemanticVersion ${CONTRACT#v} in windows/Directory.Build.props"
else
  TAG="$CONTRACT"
fi

{ echo "mode=$MODE"; echo "tag=$TAG"; echo "sha=$SHA"; } >> "${GITHUB_OUTPUT:?}"
echo "pinned $MODE $TAG -> $SHA"
if [[ "$MODE" == rehearsal ]]; then echo "::notice::Rehearsal: this run signs main and publishes nothing."; fi
