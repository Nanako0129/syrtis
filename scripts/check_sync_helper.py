#!/usr/bin/env python3
"""What SyrtisSync.app may do, and whether a signed app gives that to it alone.

  check_sync_helper.py entitlements PROFILE   the entitlements to sign with
  check_sync_helper.py verify APP TEAM        exit 1 unless all are right

The profile is the Developer ID one that goes into the helper. macOS refuses to
start the helper once it has expired, in versions long since installed too, and
when the certificate that signed it is not one the profile lists: a renewed
certificate needs a new profile.

`verify` reads every architecture of every program by itself, cut out of the
file, because each is signed on its own and codesign shows only one. Whatever
cannot be read stops the release: it must never pass for "has no rights".
"""
import datetime
import os
import plistlib
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

BUNDLE = "com.nyanako.tokenbar.sync"
CONTAINER = "iCloud.com.nyanako.syrtis"
ENVIRONMENT = "com.apple.developer.icloud-container-environment"
YEAR = datetime.timedelta(days=365)
HELPER = "Contents/Helpers/SyrtisSync.app/Contents/"


def expected(team):
    return {
        "com.apple.application-identifier": f"{team}.{BUNDLE}",
        "com.apple.developer.team-identifier": team,
        "com.apple.developer.icloud-container-identifiers": [CONTAINER],
        "com.apple.developer.icloud-services": ["CloudKit"],
        # Without it a Developer ID build would not say which data it means.
        ENVIRONMENT: "Production",
    }


def listed(value):
    return value if isinstance(value, list) else [] if value is None else [value]


def profile_problems(profile, team, now):
    allowed = profile.get("Entitlements", {})
    problems = []
    if team not in profile.get("TeamIdentifier", []):
        problems.append("the profile belongs to another team")
    if not profile.get("ProvisionsAllDevices"):
        problems.append("the profile is for registered computers only, not Developer ID")
    if allowed.get("com.apple.application-identifier") != f"{team}.{BUNDLE}":
        problems.append(f"the profile is not for {BUNDLE}")
    if CONTAINER not in listed(allowed.get("com.apple.developer.icloud-container-identifiers")):
        problems.append(f"the profile does not allow {CONTAINER}")
    if not {"CloudKit", "*"} & set(listed(allowed.get("com.apple.developer.icloud-services"))):
        problems.append("the profile does not allow CloudKit")
    if "Production" not in listed(allowed.get(ENVIRONMENT)):
        problems.append("the profile does not allow the production environment")
    expires = profile.get("ExpirationDate")
    if expires is None or expires < now + YEAR:
        problems.append(f"the profile expires within a year: {expires}")
    return problems


def problems(entitlements, profile, team, certificate, now):
    found = profile_problems(profile, team, now)
    if certificate not in profile.get("DeveloperCertificates", []):
        found.append("the profile does not list the certificate the helper was signed with")
    wanted = expected(team)
    for key in sorted(set(wanted) | set(entitlements)):
        if entitlements.get(key) != wanted.get(key):
            found.append(f"{key} is {entitlements.get(key)!r}, not {wanted.get(key)!r}")
    return found


def read_profile(path):
    decoded = subprocess.run(["/usr/bin/security", "cms", "-D", "-i", path], check=True, capture_output=True)
    return plistlib.loads(decoded.stdout)


def slices(path):
    """The programs in a file, one per architecture; none if it is not one."""
    data = path.read_bytes()
    magic = data[:4]
    if magic in (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe", b"\xfe\xed\xfa\xcf", b"\xfe\xed\xfa\xce"):
        return [data]
    # A universal one, with offsets of 32 or 64 bits.
    entry = {b"\xca\xfe\xba\xbe": ">8xII4x", b"\xca\xfe\xba\xbf": ">8xQQ8x"}.get(magic)
    if entry is None:
        return []
    count = struct.unpack_from(">I", data, 4)[0]
    found = [struct.unpack_from(entry, data, 8 + i * struct.calcsize(entry)) for i in range(count)]
    if not found or any(offset + size > len(data) or not size for offset, size in found):
        raise ValueError(f"{path} is no universal program that can be read")
    return [data[offset:offset + size] for offset, size in found]


def codesign(*arguments):
    # An unsigned program fails here too, and may not ship either.
    return subprocess.run(["codesign", *arguments], check=True, capture_output=True)


def app_problems(app, team, now):
    def unreadable(error):
        raise error

    found, profiles, helpers = [], [], 0
    with tempfile.TemporaryDirectory() as folder:
        for parent, _, names in os.walk(app, onerror=unreadable):
            for path in (Path(parent, name) for name in names):
                name = path.relative_to(app).as_posix()
                if name.lower().endswith(".provisionprofile"):
                    profiles.append(name)
                if path.is_symlink():
                    continue
                for number, data in enumerate(slices(path), 1):
                    one = Path(folder, "one")
                    one.write_bytes(data)
                    raw = codesign("-d", "--entitlements", "-", "--xml", one).stdout
                    entitlements = plistlib.loads(raw) if raw.strip() else {}
                    if name != HELPER + "MacOS/SyrtisSync":
                        if entitlements:
                            found.append(f"{name} ({number}) carries entitlements; adding any needs the maintainer's sign-off")
                        continue
                    helpers += 1
                    info = codesign("-dv", "--verbose=2", one).stderr.decode().splitlines()
                    if f"Identifier={BUNDLE}" not in info:
                        found.append("the sync helper has another identifier")
                    if f"TeamIdentifier={team}" not in info:
                        found.append(f"the sync helper's team identifier is not {team}")
                    if not any(re.search(r"flags=.*\(.*runtime.*\)", line) for line in info):
                        found.append("the sync helper has no hardened runtime")
                    codesign("-d", f"--extract-certificates={folder}/c", one)
                    leaf = Path(folder, "c0")
                    certificate = leaf.read_bytes()
                    leaf.unlink()
                    inside = Path(app, HELPER, "embedded.provisionprofile")
                    profile = read_profile(inside) if inside.is_file() else {}
                    found += problems(entitlements, profile, team, certificate, now)
    if not helpers:
        found.append("there is no sync helper")
    if profiles != [HELPER + "embedded.provisionprofile"]:
        found.append(f"expected one provisioning profile, in the sync helper; found: {profiles or 'none'}")
    return found


def main(arguments):
    now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    if len(arguments) == 2 and arguments[0] == "entitlements":
        profile = read_profile(arguments[1])
        team = (profile.get("TeamIdentifier") or [""])[0]
        found = profile_problems(profile, team, now)
        if not found:
            sys.stdout.buffer.write(plistlib.dumps(expected(team)))
    elif len(arguments) == 3 and arguments[0] == "verify":
        found = app_problems(Path(arguments[1]), arguments[2], now)
    else:
        print(__doc__, file=sys.stderr)
        return 2
    for line in found:
        print(f"error: {line}", file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
