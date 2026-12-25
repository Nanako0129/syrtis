#!/usr/bin/env python3
"""What SyrtisSync.app may do, and whether a signed one may do exactly that.

  check_sync_helper.py entitlements PROFILE             the entitlements to sign with
  check_sync_helper.py verify PROFILE TEAM CERT < ENT   exit 1 unless all are right

CERT is the certificate the helper was signed with (DER). macOS accepts only
those the profile lists, so a renewed one needs a new profile.

The profile is the Developer ID one that goes into the helper. macOS refuses to
start the helper once it has expired, in versions long since installed too.
"""
import datetime
import plistlib
import subprocess
import sys

BUNDLE = "com.nyanako.tokenbar.sync"
CONTAINER = "iCloud.com.nyanako.syrtis"
ENVIRONMENT = "com.apple.developer.icloud-container-environment"
YEAR = datetime.timedelta(days=365)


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


def main(arguments):
    now = datetime.datetime.now(datetime.timezone.utc).replace(tzinfo=None)
    if len(arguments) == 2 and arguments[0] == "entitlements":
        profile = read_profile(arguments[1])
        team = (profile.get("TeamIdentifier") or [""])[0]
        found = profile_problems(profile, team, now)
        if not found:
            sys.stdout.buffer.write(plistlib.dumps(expected(team)))
    elif len(arguments) == 4 and arguments[0] == "verify":
        raw = sys.stdin.buffer.read()
        with open(arguments[3], "rb") as file:
            certificate = file.read()
        entitlements = plistlib.loads(raw) if raw.strip() else {}
        found = problems(entitlements, read_profile(arguments[1]), arguments[2], certificate, now)
    else:
        print(__doc__, file=sys.stderr)
        return 2
    for line in found:
        print(f"error: {line}", file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
