#!/usr/bin/env bash
# Verify the signed Windows bundle before anything is published: SHA256SUMS.txt
# must have the digest that sign-and-package gave as a job output, name exactly
# the 16 expected files for this tag and commit, and match every one of them.
#
#   TAG=v3.0.0 SHA=<commit> EXPECTED_SUMS_SHA256=<hex> \
#     scripts/verify_windows_bundle.sh <bundle-dir>
#
# <bundle-dir> holds SHA256SUMS.txt and upload/ (the signed-release-bundle
# artifact of windows-release.yml).
set -euo pipefail
cd "${1:?bundle directory required}"
: "${TAG:?}" "${SHA:?}" "${EXPECTED_SUMS_SHA256:?the Windows signing job gave no sums_sha256}"

if [[ ! "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "Invalid release tag: '$TAG'" >&2
  exit 1
fi
if [[ ! "$SHA" =~ ^[0-9a-f]{40}$ ]]; then
  echo "Invalid commit SHA: '$SHA'" >&2
  exit 1
fi
if [[ ! "$EXPECTED_SUMS_SHA256" =~ ^[0-9a-f]{64}$ ]]; then
  echo "Invalid expected sums_sha256: '$EXPECTED_SUMS_SHA256'" >&2
  exit 1
fi

SUMS="SHA256SUMS.txt"
UPLOAD_DIR="upload"
if [ ! -f "$SUMS" ] || [ -L "$SUMS" ]; then
  echo "Missing or non-regular SHA256SUMS.txt: $SUMS" >&2
  exit 1
fi
if [ ! -d "$UPLOAD_DIR" ] || [ -L "$UPLOAD_DIR" ]; then
  echo "Missing or non-directory upload folder: $UPLOAD_DIR" >&2
  exit 1
fi

ACTUAL_SUMS_SHA256="$(sha256sum "$SUMS" | awk '{print $1}')"
if [ "$ACTUAL_SUMS_SHA256" != "$EXPECTED_SUMS_SHA256" ]; then
  echo "SHA256SUMS.txt digest mismatch: expected $EXPECTED_SUMS_SHA256, got $ACTUAL_SUMS_SHA256" >&2
  exit 1
fi

FIRST_3_HEX="$(head -c 3 "$SUMS" | od -An -tx1 | tr -d ' \n')"
if [ "$FIRST_3_HEX" = "efbbbf" ]; then
  echo "SHA256SUMS.txt must not contain a UTF-8 BOM" >&2
  exit 1
fi
if LC_ALL=C grep -q $'\r' "$SUMS"; then
  echo "SHA256SUMS.txt must use LF line endings (CR detected)" >&2
  exit 1
fi
LAST_BYTE_HEX="$(tail -c 1 "$SUMS" | od -An -tx1 | tr -d ' \n')"
if [ "$LAST_BYTE_HEX" != "0a" ]; then
  echo "SHA256SUMS.txt must end with LF" >&2
  exit 1
fi

TOTAL_LINES="$(wc -l < "$SUMS" | tr -d ' ')"
if [ "$TOTAL_LINES" -ne 19 ]; then
  echo "Expected 19 lines in SHA256SUMS.txt (3 header + 16 entries), got $TOTAL_LINES" >&2
  exit 1
fi

LINE1="$(sed -n '1p' "$SUMS")"
LINE2="$(sed -n '2p' "$SUMS")"
LINE3="$(sed -n '3p' "$SUMS")"
if [ "$LINE1" != "# Syrtis ${TAG}" ]; then
  echo "Unexpected SHA256SUMS.txt header line 1: '$LINE1'" >&2
  exit 1
fi
if [[ ! "$LINE2" =~ ^#\ built\ from\ ([0-9a-f]{40})\ by\ .+\ run\ [0-9]+$ ]] || [ "${BASH_REMATCH[1]}" != "$SHA" ]; then
  echo "Unexpected SHA256SUMS.txt header line 2: '$LINE2'" >&2
  exit 1
fi
if [ -n "$LINE3" ]; then
  echo "SHA256SUMS.txt header line 3 must be empty" >&2
  exit 1
fi

VERSION="${TAG#v}"
EXPECTED_LIST="$(
  for ch in win-x64 win-x64-lite win-arm64 win-arm64-lite; do
    printf '%s\n' \
      "Nyanako.Syrtis-${VERSION}-${ch}-full.nupkg" \
      "Nyanako.Syrtis-${ch}-Setup.exe" \
      "releases.${ch}.json" \
      "RELEASES-${ch}"
  done | LC_ALL=C sort
)"

ENTRIES="$(tail -n +4 "$SUMS")"
ENTRY_COUNT=0
ACTUAL_NAMES_RAW=""
while IFS= read -r line; do
  if [[ ! "$line" =~ ^[0-9a-f]{64}\ \ [A-Za-z0-9._-]+$ ]]; then
    echo "Malformed SHA256SUMS.txt entry: '$line'" >&2
    exit 1
  fi
  fname="${line#*  }"
  ACTUAL_NAMES_RAW+="${fname}"$'\n'
  ENTRY_COUNT=$((ENTRY_COUNT + 1))
done <<< "$ENTRIES"

if [ "$ENTRY_COUNT" -ne 16 ]; then
  echo "Expected 16 checksum entries, got $ENTRY_COUNT" >&2
  exit 1
fi

ACTUAL_NAMES_SORTED="$(printf '%s' "$ACTUAL_NAMES_RAW" | LC_ALL=C sort)"
if [ "$ACTUAL_NAMES_SORTED" != "$EXPECTED_LIST" ]; then
  echo "SHA256SUMS.txt filenames do not match the exact 16 expected release assets." >&2
  diff -u <(printf '%s\n' "$EXPECTED_LIST") <(printf '%s\n' "$ACTUAL_NAMES_SORTED") >&2 || true
  exit 1
fi

NON_REGULAR="$(find "$UPLOAD_DIR" -mindepth 1 ! -type f)"
if [ -n "$NON_REGULAR" ]; then
  echo "upload contains non-regular entries:" >&2
  echo "$NON_REGULAR" >&2
  exit 1
fi

UPLOAD_NAMES_SORTED="$(find "$UPLOAD_DIR" -mindepth 1 -maxdepth 1 -type f -exec basename {} \; | LC_ALL=C sort)"
if [ "$UPLOAD_NAMES_SORTED" != "$EXPECTED_LIST" ]; then
  echo "upload file set does not match the exact 16 expected release assets." >&2
  diff -u <(printf '%s\n' "$EXPECTED_LIST") <(printf '%s\n' "$UPLOAD_NAMES_SORTED") >&2 || true
  exit 1
fi

(cd "$UPLOAD_DIR" && tail -n +4 ../SHA256SUMS.txt | sha256sum -c --strict -)
echo "Verified SHA256SUMS.txt ($ACTUAL_SUMS_SHA256) and all 16 signed release assets."
