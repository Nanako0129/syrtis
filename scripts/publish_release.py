#!/usr/bin/env python3
"""Publish one GitHub Release that holds the Mac and the Windows files, or stop.

    publish_release.py --repo O/R --tag vX.Y.Z --sha <commit> \\
        --assets <dir> --notes <file.md>

The release is built as a draft, every asset on it is compared with the local
file through the SHA-256 that GitHub reports, and only then is that same
release (by id, not by tag) made public. What happens depends on what exists:

    no release for the tag           create the draft, compare, publish
    a draft with the same assets     compare, publish it
    a public release, same assets    nothing to publish; succeed, so that the
                                     steps after this one can finish
    anything else                    stop and change nothing

"Same" means the same file names, no more and no fewer, with equal digests. A
draft left incomplete by a failed upload is "anything else": look at it, delete
it, and re-run the job.

The tag is checked against the pinned commit before anything is created and
again just before publication. Needs gh and GH_TOKEN with contents: write.
Tested against a fake gh in release_scripts_test.py.
"""
import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time

CHANNELS = ("win-x64", "win-x64-lite", "win-arm64", "win-arm64-lite")
MAX_TAG_DEPTH = 5
# GitHub may take a moment to list a new draft or to fill in an asset digest.
ATTEMPTS = 6
DELAY = float(os.environ.get("PUBLISH_RETRY_DELAY", "5"))


class Stop(Exception):
    """The release is not in a state this script may continue from."""


def expected_names(version):
    names = {"Syrtis.app.tar.gz", f"Syrtis-{version}.dmg", "SHA256SUMS.txt"}
    if "-" not in version:
        names.add("latest.json")  # frozen legacy Tauri manifest, stable only
    for channel in CHANNELS:
        names |= {f"Nyanako.Syrtis-{version}-{channel}-full.nupkg",
                  f"Nyanako.Syrtis-{channel}-Setup.exe",
                  f"releases.{channel}.json",
                  f"RELEASES-{channel}"}
    return names


def gh(*args, stdin=None):
    done = subprocess.run(["gh", *args], input=stdin, text=True, stdout=subprocess.PIPE)
    if done.returncode != 0:
        raise Stop(f"gh {' '.join(args[:3])} failed (exit code {done.returncode})")
    return done.stdout


def api(path, *args, stdin=None):
    try:
        return json.loads(gh("api", path, *args, stdin=stdin))
    except ValueError:
        raise Stop(f"gh api {path} did not return JSON") from None


def api_list(path):
    return [item for page in api(path, "--paginate", "--slurp") for item in page]


def local_assets(folder, version):
    found = {}
    for name in os.listdir(folder):
        path = os.path.join(folder, name)
        if os.path.islink(path) or not os.path.isfile(path):
            raise Stop(f"{name} is not a regular file")
        digest = hashlib.sha256()
        with open(path, "rb") as f:
            for block in iter(lambda: f.read(1 << 20), b""):
                digest.update(block)
        found[name] = f"sha256:{digest.hexdigest()}"
    expected = expected_names(version)
    if set(found) != expected:
        raise Stop("the files to publish are not the expected set: "
                   f"missing {sorted(expected - set(found))}, unexpected {sorted(set(found) - expected)}")
    return found


def require_tag_at(repo, tag, sha):
    ref = api(f"repos/{repo}/git/ref/tags/{tag}")
    if not isinstance(ref, dict) or ref.get("ref") != f"refs/tags/{tag}":
        raise Stop(f"could not read tag {tag}")
    target = ref["object"]
    for _ in range(MAX_TAG_DEPTH):
        if target["type"] != "tag":
            break
        target = api(f"repos/{repo}/git/tags/{target['sha']}")["object"]
    if target["type"] != "commit" or target["sha"] != sha:
        raise Stop(f"tag {tag} is now at {target['type']} {target['sha']}, expected commit {sha}")


def find_release(repo, tag):
    """The one release for the tag, drafts included, or None."""
    matches = [r for r in api_list(f"repos/{repo}/releases?per_page=100") if r["tag_name"] == tag]
    if len(matches) > 1:
        raise Stop(f"{len(matches)} releases exist for {tag}: ids {[r['id'] for r in matches]}")
    return matches[0] if matches else None


def require_same_assets(repo, release_id, local):
    for attempt in range(ATTEMPTS):
        assets = api_list(f"repos/{repo}/releases/{release_id}/assets?per_page=100")
        remote = {a["name"]: a.get("digest") for a in assets}
        # Only a digest GitHub has not computed yet is worth waiting for.
        if all(remote.values()) or attempt == ATTEMPTS - 1:
            break
        time.sleep(DELAY)
    problems = [f"missing: {n}" for n in sorted(set(local) - set(remote))]
    problems += [f"unexpected: {n}" for n in sorted(set(remote) - set(local))]
    problems += [f"different: {n} (GitHub {remote[n]}, local {local[n]})"
                 for n in sorted(set(local) & set(remote)) if remote[n] != local[n]]
    problems += [f"not fully uploaded: {a['name']} ({a.get('state')})"
                 for a in assets if a.get("state") != "uploaded"]
    if problems:
        raise Stop(f"release {release_id} does not hold exactly the verified files:\n  " + "\n  ".join(problems))
    print(f"release {release_id}: all {len(local)} assets match their SHA-256")


def publish(args):
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?", args.tag):
        raise Stop(f"invalid release tag '{args.tag}'")
    if not re.fullmatch(r"[0-9a-f]{40}", args.sha):
        raise Stop(f"invalid commit SHA '{args.sha}'")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", args.repo):
        raise Stop(f"invalid repository '{args.repo}'")
    version = args.tag[1:]
    prerelease = "-" in version
    title = f"Syrtis {version}"
    with open(args.notes, encoding="utf-8") as f:
        notes = f.read()
    if not notes.strip():
        raise Stop(f"{args.notes} is empty")

    local = local_assets(args.assets, version)
    require_tag_at(args.repo, args.tag, args.sha)

    release = find_release(args.repo, args.tag)
    if release is None:
        print(f"creating draft {args.tag} with {len(local)} files")
        gh("release", "create", args.tag, "--repo", args.repo, "--draft", "--verify-tag",
           "--title", title, "--notes-file", args.notes,
           *(["--prerelease"] if prerelease else []),
           *(os.path.join(args.assets, name) for name in sorted(local)))
        for _ in range(ATTEMPTS):
            release = find_release(args.repo, args.tag)
            if release is not None:
                break
            time.sleep(DELAY)
        else:
            raise Stop(f"the draft for {args.tag} was created but GitHub does not list it")
    elif not release["draft"]:
        require_same_assets(args.repo, release["id"], local)
        if release["prerelease"] != prerelease:
            raise Stop(f"release {release['id']} is public with prerelease={release['prerelease']}")
        print(f"{args.tag} is already public with these files: {release['html_url']}")
        return
    else:
        print(f"a draft for {args.tag} exists: {release['id']}")

    release_id = release["id"]
    require_same_assets(args.repo, release_id, local)
    require_tag_at(args.repo, args.tag, args.sha)
    # Title and notes are sent again so that a reused draft ends up with the
    # committed ones.
    public = api(f"repos/{args.repo}/releases/{release_id}", "--method", "PATCH", "--input", "-",
                 stdin=json.dumps({"tag_name": args.tag, "name": title, "body": notes, "draft": False,
                                   "prerelease": prerelease,
                                   "make_latest": "false" if prerelease else "true"}))
    if public["id"] != release_id or public["draft"] or public["tag_name"] != args.tag:
        raise Stop(f"release {release_id} did not become public as {args.tag}")
    require_same_assets(args.repo, release_id, local)
    print(f"published {args.tag}: {public['html_url']}")


def main():
    parser = argparse.ArgumentParser()
    for name in ("repo", "tag", "sha", "assets", "notes"):
        parser.add_argument(f"--{name}", required=True)
    try:
        publish(parser.parse_args())
    except Stop as stop:
        sys.stdout.flush()
        print(f"error: publish_release: {stop}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
