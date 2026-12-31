#!/usr/bin/env python3
"""Tests for the scripts that release.yml and windows-release.yml run.

    python3 scripts/release_scripts_test.py

No network and no keys: gh is a fake that keeps its releases in a JSON file,
and git works on repositories made in a temporary folder.
"""
import datetime
import hashlib
import json
import os
import plistlib
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
sys.dont_write_bytecode = True
import check_sync_helper  # noqa: E402
from publish_release import CHANNELS, expected_names  # noqa: E402

SHA = "0123456789abcdef0123456789abcdef01234567"
OTHER_SHA = "f" * 40

# The fake accepts exactly the calls publish_release.py needs; any other call
# exits 9. $FAKE_GH/state.json: tag_type, tag_sha, releases, calls.
FAKE_GH = r'''#!/usr/bin/env python3
import hashlib, json, os, re, sys
folder = os.environ["FAKE_GH"]
state_path = os.path.join(folder, "state.json")
state = json.load(open(state_path))
args = sys.argv[1:]
state["calls"].append(args)
def save(): json.dump(state, open(state_path, "w"))
def out(value): save(); print(json.dumps(value)); sys.exit(0)
def public(r): return {k: v for k, v in r.items() if k != "assets"}
if args[:2] == ["release", "create"]:
    files = [a for a in args[3:] if os.path.isabs(a) and a != args[args.index("--notes-file") + 1]]
    assert "--draft" in args and "--verify-tag" in args
    assets = []
    for f in files:
        data = open(f, "rb").read()
        if os.path.basename(f) == state.get("corrupt_upload"): data += b"x"
        assets.append({"name": os.path.basename(f), "state": "uploaded",
                       "digest": "sha256:" + hashlib.sha256(data).hexdigest()})
    if state.get("drop_upload"):
        assets = [a for a in assets if a["name"] != state["drop_upload"]]
    state["releases"].append({"id": 77, "tag_name": args[2], "draft": True,
                              "prerelease": "--prerelease" in args, "html_url": "https://example.invalid/r",
                              "assets": assets})
    if state.get("move_tag_on_create"): state["tag_sha"] = state["move_tag_on_create"]
    save(); sys.exit(state.get("create_exit", 0))
assert args[0] == "api", args
path = args[1]
if re.fullmatch(r"repos/o/r/git/ref/tags/v[^/]+", path):
    out({"ref": "refs/tags/" + path.rsplit("/", 1)[1],
         "object": {"type": state["tag_type"], "sha": "a" * 40 if state["tag_type"] == "tag" else state["tag_sha"]}})
if path == "repos/o/r/git/tags/" + "a" * 40:
    out({"object": {"type": "commit", "sha": state["tag_sha"]}})
if path == "repos/o/r/releases?per_page=100":
    out([[], [public(r) for r in state["releases"]]])
m = re.fullmatch(r"repos/o/r/releases/(\d+)(/assets\?per_page=100)?", path)
if m:
    release = next(r for r in state["releases"] if r["id"] == int(m[1]))
    if m[2]:
        assets = [dict(a) for a in release["assets"]]
        if state.get("digest_after", 0) > 0:
            state["digest_after"] -= 1
            assets[0]["digest"] = None
        out([assets])
    if args[2:] == ["--method", "PATCH", "--input", "-"]:
        release.update(json.load(sys.stdin))
        out(public(release))
sys.exit(9)
'''


def run(command, extra=None, cwd=None):
    return subprocess.run([str(c) for c in command], text=True, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, timeout=60, cwd=cwd,
                          env=dict(os.environ, LC_ALL="C", **(extra or {})))


class Case(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def check(self, done, code, text):
        self.assertEqual(done.returncode, code, done.stdout)
        self.assertIn(text, done.stdout)


class ArtifactDigest(Case):
    def digest(self, *args):
        return run([sys.executable, "-I", SCRIPTS / "artifact_digest.py", *args])

    def tree(self, name, files):
        for path, text in files.items():
            target = self.tmp / name / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text)
        return self.tmp / name

    def test_same_tree_same_digest(self):
        files = {"unsigned.tar": "app", "sub/b": "2"}
        made = self.digest("compute", self.tree("made", files)).stdout.strip()
        got = self.tree("got", dict(reversed(files.items())))
        self.check(self.digest("verify", got, made), 0, "artifact digest verified")

    # Design, negative test 1: another job uploads its own `unsigned`.
    def test_swapped_unsigned_is_refused(self):
        made = self.digest("compute", self.tree("made", {"unsigned.tar": "app", "release-notes.txt": "n"})).stdout.strip()
        swaps = {"content": {"unsigned.tar": "evil", "release-notes.txt": "n"},
                 "added": {"unsigned.tar": "app", "release-notes.txt": "n", "x": ""},
                 "removed": {"unsigned.tar": "app"},
                 "renamed": {"unsigned.tar": "app", "release-notes.md": "n"}}
        for name, files in swaps.items():
            with self.subTest(name):
                self.check(self.digest("verify", self.tree(name, files), made), 1,
                           "is not what the producing job uploaded")

    def test_missing_output_or_artifact_is_refused(self):
        tree = self.tree("made", {"unsigned.tar": "app"})
        self.check(self.digest("verify", tree, ""), 1, "gave no usable digest")
        self.check(self.digest("verify", self.tmp / "absent", "0" * 64), 1, "not a directory")
        (self.tmp / "empty").mkdir()
        self.check(self.digest("compute", self.tmp / "empty"), 1, "no files under")

    def test_symlink_is_refused(self):
        tree = self.tree("made", {"unsigned.tar": "app"})
        (tree / "link").symlink_to("unsigned.tar")
        self.check(self.digest("compute", tree), 1, "not a regular file")


class PublishRelease(Case):
    def setUp(self):
        super().setUp()
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        (bin_dir / "gh").write_text(FAKE_GH)
        (bin_dir / "gh").chmod(0o755)
        self.extra = {"PATH": f"{bin_dir}{os.pathsep}{os.defpath}{os.pathsep}{Path(sys.executable).parent}",
                      "FAKE_GH": str(self.tmp), "PUBLISH_RETRY_DELAY": "0"}
        self.assets = self.tmp / "assets"
        self.use_version("3.0.0")
        self.notes = self.tmp / "notes.md"
        self.notes.write_text("the notes\n")
        self.set_state()

    def use_version(self, version):
        shutil.rmtree(self.assets, ignore_errors=True)
        self.assets.mkdir()
        self.tag = f"v{version}"
        for name in expected_names(version):
            (self.assets / name).write_text(f"content of {name}")

    def set_state(self, **values):
        state = {"tag_type": "tag", "tag_sha": SHA, "releases": [], "calls": [], **values}
        (self.tmp / "state.json").write_text(json.dumps(state))

    def state(self):
        return json.loads((self.tmp / "state.json").read_text())

    def release(self, draft, **values):
        assets = [{"name": p.name, "state": "uploaded",
                   "digest": "sha256:" + hashlib.sha256(p.read_bytes()).hexdigest()}
                  for p in sorted(self.assets.iterdir())]
        return {"id": 5, "tag_name": self.tag, "draft": draft, "prerelease": False,
                "html_url": "https://example.invalid/r", "assets": assets, **values}

    def publish(self):
        return run([sys.executable, SCRIPTS / "publish_release.py", "--repo", "o/r", "--tag", self.tag,
                    "--sha", SHA, "--assets", self.assets, "--notes", self.notes], self.extra)

    def writes(self):
        return [c for c in self.state()["calls"] if c[0] == "release" or "PATCH" in c]

    def refused(self, text, writes=0):
        self.check(self.publish(), 1, text)
        self.assertEqual(len(self.writes()), writes, self.writes())
        self.assertFalse([r for r in self.state()["releases"] if not r["draft"]], "something became public")

    def test_twenty_files(self):
        self.assertEqual(len(expected_names("3.0.0")), 20)
        self.assertNotIn("latest.json", expected_names("3.1.0-beta.1"))

    def test_first_run(self):
        self.check(self.publish(), 0, "published v3.0.0")
        release, = self.state()["releases"]
        self.assertEqual((release["id"], release["draft"], release["prerelease"], release["make_latest"],
                          release["name"], release["body"]),
                         (77, False, False, "true", "Syrtis 3.0.0", "the notes\n"))
        self.assertEqual(len(release["assets"]), 20)

    def test_prerelease_is_not_latest(self):
        self.use_version("3.1.0-beta.1")
        self.check(self.publish(), 0, "published")
        release, = self.state()["releases"]
        self.assertEqual((release["prerelease"], release["make_latest"]), (True, "false"))

    def test_waits_for_a_late_digest(self):
        self.set_state(digest_after=2)
        self.check(self.publish(), 0, "published")

    def test_digest_that_never_comes_stops(self):
        self.set_state(digest_after=1000)
        self.refused("GitHub None", writes=1)

    def test_rerun_with_equal_draft_reuses_it(self):
        self.set_state(releases=[self.release(True)])
        self.check(self.publish(), 0, "published v3.0.0")
        release, = self.state()["releases"]
        self.assertEqual((release["id"], release["draft"]), (5, False))
        self.assertEqual(len(self.writes()), 1)

    def test_rerun_after_publication_changes_nothing(self):
        self.set_state(releases=[self.release(False)])
        self.check(self.publish(), 0, "already public")
        self.assertEqual(self.writes(), [])

    # Design, negative test 2: a draft file is missing or altered.
    def test_changed_draft_stops(self):
        good = self.release(True)["assets"]
        cases = {"missing: ": good[1:],
                 "different: ": [{**good[0], "digest": "sha256:" + "0" * 64}] + good[1:],
                 "unexpected: ": good + [{**good[0], "name": "extra.exe"}],
                 "not fully uploaded: ": [{**good[0], "state": "starter"}] + good[1:]}
        for text, assets in cases.items():
            with self.subTest(text):
                self.set_state(releases=[self.release(True, assets=assets)])
                self.refused(text)

    def test_upload_that_loses_or_changes_a_file_stops(self):
        for key, text in (("drop_upload", "missing: SHA256SUMS.txt"),
                          ("corrupt_upload", "different: SHA256SUMS.txt")):
            with self.subTest(key):
                self.set_state(**{key: "SHA256SUMS.txt"})
                self.refused(text, writes=1)

    def test_failed_create_stops(self):
        self.set_state(create_exit=1)
        self.refused("gh release create v3.0.0 failed", writes=1)

    def test_public_release_with_other_files_stops(self):
        release = self.release(False)
        release["assets"][3]["digest"] = "sha256:" + "0" * 64
        self.set_state(releases=[release])
        self.check(self.publish(), 1, "different: ")
        self.assertEqual(self.writes(), [])

    def test_two_releases_for_the_tag_stop(self):
        self.set_state(releases=[self.release(True), self.release(True, id=6)])
        self.refused("2 releases exist")

    def test_moved_tag_stops(self):
        for tag_type in ("tag", "commit"):
            with self.subTest(tag_type):
                self.set_state(tag_type=tag_type, tag_sha=OTHER_SHA)
                self.refused("is now at commit")

    def test_tag_moved_while_uploading_stops(self):
        self.set_state(move_tag_on_create=OTHER_SHA)
        self.refused("is now at commit", writes=1)

    def test_incomplete_local_files_stop(self):
        (self.assets / "Syrtis.app.tar.gz").unlink()
        self.refused("missing ['Syrtis.app.tar.gz']")
        self.use_version("3.0.0")
        (self.assets / "Portable.zip").write_text("")
        self.refused("unexpected ['Portable.zip']")

    def test_empty_notes_stop(self):
        self.notes.write_text("\n")
        self.refused("is empty")


class WindowsBundle(Case):
    def setUp(self):
        super().setUp()
        self.upload = self.tmp / "upload"
        self.upload.mkdir()
        self.names = sorted(n for c in CHANNELS for n in (
            f"Nyanako.Syrtis-3.0.0-{c}-full.nupkg", f"Nyanako.Syrtis-{c}-Setup.exe",
            f"releases.{c}.json", f"RELEASES-{c}"))
        for name in self.names:
            (self.upload / name).write_text(name)
        lines = ["# Syrtis v3.0.0", f"# built from {SHA} by Release run 1", ""]
        lines += [f"{hashlib.sha256(n.encode()).hexdigest()}  {n}" for n in self.names]
        self.sums = self.tmp / "SHA256SUMS.txt"
        self.sums.write_text("\n".join(lines) + "\n")
        self.expected = hashlib.sha256(self.sums.read_bytes()).hexdigest()

    def verify(self, **changes):
        return run(["bash", SCRIPTS / "verify_windows_bundle.sh", self.tmp],
                   {"TAG": "v3.0.0", "SHA": SHA, "EXPECTED_SUMS_SHA256": self.expected, **changes})

    def test_good_bundle(self):
        self.check(self.verify(), 0, "all 16 signed release assets")

    def test_bad_bundles(self):
        self.check(self.verify(TAG="v3.0.1"), 1, "header line 1")
        self.check(self.verify(SHA=OTHER_SHA), 1, "header line 2")
        self.check(self.verify(EXPECTED_SUMS_SHA256="0" * 64), 1, "digest mismatch")
        done = self.verify(EXPECTED_SUMS_SHA256="")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("gave no sums_sha256", done.stdout)
        (self.upload / self.names[0]).write_text("evil")
        done = self.verify()
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("FAILED", done.stdout)
        (self.upload / self.names[0]).unlink()
        self.check(self.verify(), 1, "file set does not match")


class GitCase(Case):
    """A clone of a bare origin whose main has one tagged commit."""

    def setUp(self):
        super().setUp()
        self.extra = {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}
        for who in ("AUTHOR", "COMMITTER"):
            self.extra[f"GIT_{who}_NAME"] = "t"
            self.extra[f"GIT_{who}_EMAIL"] = "t@example.invalid"
        self.repo = self.tmp / "repo"
        self.git("init", "-q", "--bare", "-b", "main", "origin.git", cwd=self.tmp)
        self.git("clone", "-q", "origin.git", "repo", cwd=self.tmp)
        self.git("checkout", "-q", "-B", "main")
        self.commit("windows/Directory.Build.props",
                    "<P>\n  <TbSemanticVersion>3.0.0</TbSemanticVersion>\n</P>\n")
        self.sha = self.commit("appcast.xml", "old feed\n")
        self.git("tag", "-a", "v3.0.0", "-m", "Syrtis 3.0.0")
        self.git("push", "-q", "origin", "main", "v3.0.0")

    def git(self, *args, cwd=None):
        done = run(["git", *args], self.extra, cwd or self.repo)
        self.assertEqual(done.returncode, 0, done.stdout)
        return done.stdout.strip()

    def commit(self, name, text):
        path = self.repo / name
        path.parent.mkdir(exist_ok=True)
        path.write_text(text)
        self.git("add", name)
        self.git("commit", "-q", "-m", name)
        return self.git("rev-parse", "HEAD")


class ResolveRelease(GitCase):
    def resolve(self, event, ref, sha=None):
        output = self.tmp / "output"
        output.write_text("")
        done = run(["bash", SCRIPTS / "resolve_release.sh"],
                   {**self.extra, "GITHUB_EVENT_NAME": event, "GITHUB_REF": ref,
                    "GITHUB_SHA": sha or self.sha, "GITHUB_OUTPUT": str(output)}, self.repo)
        self.output = output.read_text()
        return done

    def test_modes(self):
        self.check(self.resolve("push", "refs/tags/v3.0.0"), 0, "pinned release v3.0.0")
        self.assertEqual(self.output, f"mode=release\ntag=v3.0.0\nsha={self.sha}\n")
        self.check(self.resolve("workflow_dispatch", "refs/heads/main"), 0, "pinned rehearsal v3.0.0")
        self.assertIn("mode=rehearsal\n", self.output)

    def test_refused(self):
        for event, ref in (("workflow_dispatch", "refs/tags/v3.0.0"), ("workflow_dispatch", "refs/heads/x"),
                           ("push", "refs/heads/main"), ("pull_request", "refs/pull/1/merge")):
            with self.subTest(event=event, ref=ref):
                self.check(self.resolve(event, ref), 1, "refused")
                self.assertEqual(self.output, "")

    def test_commit_must_be_on_main(self):
        self.git("checkout", "-q", "-b", "side")
        side = self.commit("x", "x")
        self.check(self.resolve("workflow_dispatch", "refs/heads/main", side), 1, "is not on origin/main")

    def test_tag_must_match_version_and_commit(self):
        self.git("tag", "v3.0.1")
        self.check(self.resolve("push", "refs/tags/v3.0.1"), 1, "does not match TbSemanticVersion 3.0.0")
        self.git("tag", "-f", "v3.0.0", "HEAD~1")
        self.check(self.resolve("push", "refs/tags/v3.0.0"), 1, "but this run was started for")


class ReleaseCredit(GitCase):
    """The compare range starts at the newest earlier tag that was published."""

    def setUp(self):
        super().setUp()
        for version in ("3.0.1", "3.0.2"):
            self.commit("x", version)
            self.git("tag", "-a", f"v{version}", "-m", f"Syrtis {version}")
        self.notes = self.tmp / "notes.md"
        self.notes.write_text("## Fixes\n\n- One. Thanks [@reporter](https://github.com/reporter)\n")
        self.released = self.tmp / "released"
        gh = self.tmp / "bin" / "gh"
        gh.parent.mkdir()
        gh.write_text('''#!/bin/bash
case "$*" in
  "api --paginate repos/o/r/releases?per_page=100 --jq "*) cat "$RELEASED_FILE" ;;
  "api repos/o/r/releases/generate-notes -f tag_name=v3.0.2 -f previous_tag_name="*)
    prev=${6#previous_tag_name=}; echo "**Full Changelog**: https://example.invalid/compare/$prev...v3.0.2" ;;
  *) echo "unexpected: $*" >&2; exit 9 ;;
esac
''')
        gh.chmod(0o755)

    def credit(self):
        return run(["bash", SCRIPTS / "release_credit.sh", self.notes],
                   {**self.extra, "GITHUB_REF_NAME": "v3.0.2", "GITHUB_REPOSITORY": "o/r", "GH_TOKEN": "t",
                    "RELEASED_FILE": str(self.released),
                    "PATH": f"{self.tmp / 'bin'}:{os.environ['PATH']}"}, self.repo)

    def test_previous_release(self):
        self.released.write_text("v3.0.1\nv3.0.0\n")
        self.check(self.credit(), 0, "previous tag: v3.0.1\n")
        body = self.notes.read_text()
        self.assertIn("compare/v3.0.1...v3.0.2", body)
        self.assertIn("Contributors: @reporter\n", body)

    def test_a_tag_without_a_release_is_passed_over(self):
        self.released.write_text("v3.0.0\n")
        done = self.credit()
        self.check(done, 0, "passed over v3.0.1: it has no release")
        self.assertIn("compare/v3.0.0...v3.0.2", self.notes.read_text())

    def test_no_earlier_release_or_no_list_stops(self):
        before = self.notes.read_text()
        for listed in ("v2.0.0\n", None):
            with self.subTest(listed=listed):
                self.released.write_text(listed) if listed else self.released.unlink()
                self.assertNotEqual(self.credit().returncode, 0)
                self.assertEqual(self.notes.read_text(), before)


class PublishAppcast(GitCase):
    def setUp(self):
        super().setUp()
        self.new = self.tmp / "new.xml"
        self.new.write_text("old feed\nhttps://example.invalid/releases/download/v3.0.0/a\n")

    def appcast(self, mode):
        return run(["bash", SCRIPTS / "publish_appcast.sh", mode, self.new],
                   {**self.extra, "GITHUB_SHA": self.sha, "GITHUB_REF_NAME": "v3.0.0"}, self.repo)

    def main_feed(self):
        self.git("fetch", "-q", "origin")
        return self.git("show", "origin/main:appcast.xml")

    def test_publishes_once(self):
        self.commit("other", "main moved on\n")
        self.git("push", "-q", "origin", "main")
        self.git("checkout", "-q", self.sha)
        self.check(self.appcast("check"), 0, "still matches")
        self.assertEqual(self.main_feed(), "old feed")
        done = self.appcast("push")
        self.assertEqual(done.returncode, 0, done.stdout)
        self.assertEqual(self.main_feed(), self.new.read_text().strip())
        head = self.git("rev-parse", "origin/main")
        for mode in ("check", "push"):
            self.check(self.appcast(mode), 0, "already has the feed")
        self.assertEqual(self.git("rev-parse", "origin/main"), head)

    def test_another_release_in_between_stops(self):
        self.commit("appcast.xml", "another feed\n")
        self.git("push", "-q", "origin", "main")
        for mode in ("check", "push"):
            self.check(self.appcast(mode), 1, "changed after v3.0.0 was tagged")
        self.assertEqual(self.main_feed(), "another feed")

    def test_wrong_feed_stops(self):
        self.new.write_text("old feed\n")
        self.check(self.appcast("push"), 1, "has no item for v3.0.0")


class PublishScoop(GitCase):
    def setUp(self):
        super().setUp()
        script = "windows/scripts/update-scoop-manifest.sh"
        source = (SCRIPTS.parent / script).read_text()
        self.commit(script, source)
        arch = {"url": "old", "hash": "old"}
        self.old = json.dumps({"version": "1.0.0", "architecture": {"64bit": arch, "arm64": arch}}, indent=4) + "\n"
        self.sha = self.commit("bucket/syrtis.json", self.old)
        self.git("push", "-q", "origin", "main")
        self.sums = self.tmp / "SHA256SUMS.txt"
        self.sums.write_text("# Syrtis v3.0.0\n\n" + "".join(
            f"{digit * 64}  Nyanako.Syrtis-3.0.0-win-{arch}-full.nupkg\n"
            for digit, arch in (("a", "x64"), ("b", "arm64"))))

    def scoop(self):
        self.git("checkout", "-q", self.sha)
        return run(["bash", SCRIPTS / "publish_scoop.sh", self.sums],
                   {**self.extra, "GITHUB_SHA": self.sha, "GITHUB_REF_NAME": "v3.0.0"}, self.repo)

    def main_manifest(self):
        self.git("fetch", "-q", "origin")
        return self.git("show", "origin/main:bucket/syrtis.json")

    def test_publishes_once(self):
        self.git("checkout", "-q", "main")
        self.commit("other", "main moved on\n")
        self.git("push", "-q", "origin", "main")
        done = self.scoop()
        self.assertEqual(done.returncode, 0, done.stdout)
        manifest = json.loads(self.main_manifest())
        self.assertEqual(manifest["version"], "3.0.0")
        for key, digit, arch in (("64bit", "a", "x64"), ("arm64", "b", "arm64")):
            self.assertEqual(manifest["architecture"][key], {
                "url": "https://github.com/Nanako0129/syrtis/releases/download/v3.0.0/"
                       f"Nyanako.Syrtis-3.0.0-win-{arch}-full.nupkg#/syrtis.zip",
                "hash": digit * 64})
        self.assertEqual(self.git("show", "origin/main:other"), "main moved on")
        head = self.git("rev-parse", "origin/main")
        self.check(self.scoop(), 0, "already has the manifest")
        self.assertEqual(self.git("rev-parse", "origin/main"), head)

    def test_manifest_changed_after_the_tag_stops(self):
        self.git("checkout", "-q", "main")
        self.commit("bucket/syrtis.json", self.old.replace("1.0.0", "1.0.1"))
        self.git("push", "-q", "origin", "main")
        head = self.git("rev-parse", "origin/main")
        self.check(self.scoop(), 1, "changed after the tag")
        self.assertEqual(self.git("rev-parse", "origin/main"), head)

    def test_missing_checksum_stops(self):
        self.sums.write_text("")
        self.check(self.scoop(), 1, "no checksums")
        self.sums.write_text("# Syrtis v3.0.0\n")
        self.check(self.scoop(), 1, "no checksum for")
        self.assertEqual(self.main_manifest(), self.old.strip())


class OneRustVersion(unittest.TestCase):
    def test_every_pin_is_the_same(self):
        root = SCRIPTS.parent
        files = ("rust-toolchain.toml", "windows/rust-toolchain.toml",
                 "vendor/tokscale-core/rust-toolchain.toml")
        # CI checks out the engine for the build jobs only.
        pins = {name: re.search(r'^channel = "([^"]+)"', (root / name).read_text(), re.M)[1]
                for name in files if (root / name).exists()}
        script = (root / "windows/scripts/build-app-artifact.ps1").read_text()
        pins["build-app-artifact.ps1"] = re.search(r'^\$ExpectedRustVersion = "([^"]+)"', script, re.M)[1]
        self.assertEqual(len(set(pins.values())), 1, pins)


class OneWindowsVersion(unittest.TestCase):
    """windows/Directory.Build.props states the version; the copies follow it."""

    def test_copies_match_directory_build_props(self):
        windows = SCRIPTS.parent / "windows"
        props = (windows / "Directory.Build.props").read_text()
        semantic = re.search(r"<TbSemanticVersion>([^<]+)<", props)[1]
        assembly = re.search(r"<TbAssemblyVersion>([^<]+)<", props)[1]
        self.assertEqual(assembly, semantic.split("-")[0] + ".0")
        manifest = (windows / "src/TokenBar.App/app.manifest").read_text()
        self.assertIn(f'<assemblyIdentity version="{assembly}"', manifest)
        script = (windows / "scripts/build-app-artifact.ps1").read_text()
        for name, value in (("Semantic", semantic), ("Assembly", assembly)):
            self.assertIn(f'\n$Expected{name}Version = "{value}"\n', script.replace("\r\n", "\n"))


class SyncHelper(unittest.TestCase):
    """Only SyrtisSync.app may reach iCloud, and only one container in it."""

    TEAM = "ABCDE12345"
    NOW = datetime.datetime(2026, 12, 25)
    CERTIFICATE = b"the one that signs"

    def profile(self, **changes):
        # As Apple issues them: a Developer ID profile names what may be claimed.
        return {
            "TeamIdentifier": [self.TEAM],
            "ProvisionsAllDevices": True,
            "DeveloperCertificates": [b"an older one", self.CERTIFICATE],
            "ExpirationDate": datetime.datetime(2044, 1, 1),
            "Entitlements": {
                "com.apple.application-identifier": f"{self.TEAM}.com.nyanako.tokenbar.sync",
                "com.apple.developer.team-identifier": self.TEAM,
                "com.apple.developer.icloud-container-identifiers": ["iCloud.com.nyanako.syrtis"],
                "com.apple.developer.icloud-services": "*",
                "com.apple.developer.icloud-container-environment": "Production",
            },
        } | changes

    def problems(self, changed=None, **profile):
        entitlements = check_sync_helper.expected(self.TEAM) | (changed or {})
        entitlements = {k: v for k, v in entitlements.items() if v is not None}
        return check_sync_helper.problems(
            entitlements, self.profile(**profile), self.TEAM, self.CERTIFICATE, self.NOW)

    def test_exactly_these_entitlements(self):
        self.assertEqual(self.problems(), [])
        # Written out: compared with itself a wrong key would pass.
        self.assertEqual(check_sync_helper.expected("T"), {
            "com.apple.application-identifier": "T.com.nyanako.tokenbar.sync",
            "com.apple.developer.team-identifier": "T",
            "com.apple.developer.icloud-container-identifiers": ["iCloud.com.nyanako.syrtis"],
            "com.apple.developer.icloud-services": ["CloudKit"],
            "com.apple.developer.icloud-container-environment": "Production",
        })
        environment = "com.apple.developer.icloud-container-environment"
        for changed in (
            {"com.apple.security.get-task-allow": True},
            {"com.apple.security.cs.disable-library-validation": True},
            {environment: "Development"},
            {environment: None},
            {"com.apple.developer.icloud-container-identifiers": ["iCloud.com.nyanako.syrtis", "iCloud.other"]},
            {"com.apple.application-identifier": f"{self.TEAM}.com.nyanako.tokenbar"},
        ):
            with self.subTest(changed):
                self.assertEqual(len(self.problems(changed)), 1)
        self.assertTrue(check_sync_helper.problems({}, self.profile(), self.TEAM, self.CERTIFICATE, self.NOW))

    def test_the_profile_is_a_lasting_developer_id_one(self):
        rights = self.profile()["Entitlements"]
        for changed in (
            {"TeamIdentifier": ["OTHER12345"]},
            {"ProvisionsAllDevices": False},
            {"DeveloperCertificates": [b"an older one"]},
            {"Entitlements": {k: v for k, v in rights.items() if not k.endswith("icloud-services")}},
            {"ExpirationDate": datetime.datetime(2027, 12, 1)},
            {"Entitlements": rights | {"com.apple.developer.icloud-container-identifiers": []}},
            {"Entitlements": rights | {"com.apple.developer.icloud-container-environment": "Development"}},
            {"Entitlements": rights | {"com.apple.application-identifier": f"{self.TEAM}.other"}},
        ):
            with self.subTest(changed):
                self.assertEqual(len(self.problems(**changed)), 1)

    @unittest.skipUnless(sys.platform == "darwin", "signs with codesign")
    def test_signing_leaves_one_profile_and_one_program_with_rights(self):
        folder = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, folder)
        app = folder / "Syrtis.app"
        helper = app / "Contents/Helpers/SyrtisSync.app"
        sparkle = app / "Contents/Frameworks/Sparkle.framework"
        for bundle, name in ((app, "Syrtis"), (helper, "SyrtisSync"), (sparkle / "Versions/B/Updater.app", "Updater")):
            (bundle / "Contents/MacOS").mkdir(parents=True)
            shutil.copy("/usr/bin/true", bundle / "Contents/MacOS" / name)
            (bundle / "Contents/Info.plist").write_bytes(plistlib.dumps(
                {"CFBundleExecutable": name, "CFBundlePackageType": "APPL",
                 "CFBundleIdentifier": "com.nyanako.tokenbar.sync" if name == "SyrtisSync" else f"test.{name}"}))
        version = sparkle / "Versions/B"
        shutil.copy("/usr/bin/true", version / "Autoupdate")
        shutil.copy("/usr/bin/true", version / "Sparkle")
        (version / "Resources").mkdir()
        (version / "Resources/Info.plist").write_bytes(plistlib.dumps(
            {"CFBundleExecutable": "Sparkle", "CFBundleIdentifier": "test.Sparkle", "CFBundlePackageType": "FMWK"}))
        (sparkle / "Versions/Current").symlink_to("B")
        for name in ("Sparkle", "Resources"):
            (sparkle / name).symlink_to(f"Versions/Current/{name}")
        # One from the build job, which must not survive.
        (app / "Contents/embedded.provisionprofile").write_text("planted")
        (helper / "Contents/embedded.provisionprofile").write_text("planted")
        (version / "Updater.app/Contents/embedded.provisionprofile").write_text("planted")

        def rights(path):
            done = subprocess.run(["codesign", "-d", "--entitlements", "-", "--xml", path], capture_output=True)
            return plistlib.loads(done.stdout) if done.stdout else {}

        # Stand-ins where Apple is needed. codesign signs ad hoc and answers "who
        # signed this" as for a Developer ID; everything else is the real one.
        fake = folder / "bin"
        fake.mkdir()
        (folder / "certificate").write_bytes(self.CERTIFICATE)
        for name, script in {
            "codesign": f'''
                args=(); for a in "$@"; do case "$a" in --timestamp) ;; TEST) args+=(-) ;; *) args+=("$a") ;; esac; done
                case "$*" in
                *--extract-certificates=*) for a in "$@"; do case "$a" in --extract*) cp {folder}/certificate "${{a#*=}}0" ;; esac; done ;;
                "-dv --verbose=2 "*) set -o pipefail
                  /usr/bin/codesign "$@" 2>&1 | grep -v TeamIdentifier | sed 's/adhoc,//' >&2 || exit 1
                  team={self.TEAM}; case "$*" in *Syrtis.app) f=app ;; *) f=slice ;; esac
                  [ ! -e {folder}/team-$f ] || team=OTHER12345
                  printf 'Authority=Developer ID Application: Test\nTeamIdentifier=%s\n' $team >&2 ;;
                "-d --entitlements"*) out=$(/usr/bin/codesign "$@") || exit 1
                  case "$out" in *get-task-allow*) [ ! -e {folder}/broken ] || exit 1 ;; esac; printf %s "$out" ;;
                *) exec /usr/bin/codesign "${{args[@]}}" ;; esac''',
            "xcrun": "true",
            "spctl": "echo source=Notarized Developer ID",
        }.items():
            (fake / name).write_text(f"#!/bin/bash\n{script}\n")
            (fake / name).chmod(0o755)
        plain = folder / "profile.plist"
        plain.write_bytes(plistlib.dumps(self.profile()))
        signed = folder / "sync.provisionprofile"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=test", "-days", "2",
                        "-keyout", folder / "key.pem", "-out", folder / "cert.pem"], check=True, capture_output=True)
        subprocess.run(["openssl", "smime", "-sign", "-nodetach", "-binary", "-outform", "DER", "-in", plain,
                        "-signer", folder / "cert.pem", "-inkey", folder / "key.pem", "-out", signed],
                       check=True, capture_output=True)

        def sign(**extra):
            env = os.environ | {"PATH": f"{fake}:{os.environ['PATH']}"} | extra
            done = subprocess.run(["bash", SCRIPTS / "codesign_app.sh", app, "TEST"], capture_output=True, text=True, env=env)
            self.assertEqual(done.returncode, 0, done.stderr)
            return [str(p.relative_to(app)) for p in app.rglob("embedded.provisionprofile")]

        self.assertEqual(sign(), [])
        self.assertEqual((rights(helper), rights(app)), ({}, {}))
        self.assertEqual(sign(SYNC_PROFILE=str(signed)), ["Contents/Helpers/SyrtisSync.app/Contents/embedded.provisionprofile"])
        self.assertEqual(rights(helper), check_sync_helper.expected(self.TEAM))
        for path in (app, sparkle, version / "Autoupdate", version / "Updater.app"):
            self.assertEqual(rights(path), {}, path)

        def verify():
            env = os.environ | {"PATH": f"{fake}:{os.environ['PATH']}"}
            return subprocess.run(["bash", SCRIPTS / "verify_signed_app.sh", app, self.TEAM],
                                  capture_output=True, text=True, env=env)

        def refused(why):
            done = verify()
            self.assertEqual(done.returncode, 1, done.stderr)
            self.assertIn(why, done.stderr)

        self.assertEqual(verify().returncode, 0, verify().stderr)
        (folder / "certificate").write_bytes(b"a renewed one")
        refused("does not list the certificate")
        (folder / "certificate").write_bytes(self.CERTIFICATE)
        self.assertEqual(verify().returncode, 0)

        for who, why in (("app", "error: team identifier is not"), ("slice", "the sync helper's team identifier is not")):
            (folder / f"team-{who}").touch()
            refused(why)
            (folder / f"team-{who}").unlink()
        def seal():
            subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", "--options", "runtime", app], check=True, capture_output=True)

        def cut(source, arch, name):
            subprocess.run(["lipo", source, "-thin", arch, "-output", folder / name], check=True)
            return folder / name

        # The helper itself: wrong in one architecture, right in the other.
        program = helper / "Contents/MacOS/SyrtisSync"
        right = program.read_bytes()
        wanted = folder / "wanted.plist"
        wanted.write_bytes(plistlib.dumps(check_sync_helper.expected(self.TEAM)))
        named, hard, able = ("--identifier", "com.nyanako.tokenbar.sync"), ("--options", "runtime"), ("--entitlements", wanted)
        for options, why in (
            ((*named, *hard), "is None, not"),
            ((*named, *able), "no hardened runtime"),
            (("--identifier", "another", *hard, *able), "another identifier"),
        ):
            for last in ("x86_64", "arm64e"):
                with self.subTest(why, last=last):
                    other = "arm64e" if last == "x86_64" else "x86_64"
                    halves = [cut(program, other, "good")]
                    subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", *options, helper], check=True, capture_output=True)
                    halves.append(cut(program, last, "bad"))
                    subprocess.run(["lipo", "-create", *halves, "-output", folder / "both"], check=True)
                    program.write_bytes((folder / "both").read_bytes())
                    seal()
                    refused(why)
                    program.write_bytes(right)
        seal()
        self.assertEqual(verify().returncode, 0, verify().stderr)

        # Rights in the half of a universal program that this Mac does not run.
        ent = folder / "ent.plist"
        ent.write_bytes(plistlib.dumps({"com.apple.security.get-task-allow": True}))
        for arch in ("x86_64", "arm64e"):
            subprocess.run(["lipo", "/usr/bin/true", "-thin", arch, "-output", folder / arch], check=True)
            for extra in (["--entitlements", ent],) if arch == "x86_64" else ([],):
                subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", *extra, folder / arch], check=True, capture_output=True)
        (app / "Contents/Resources").mkdir()
        fat = app / "Contents/Resources/one more"
        subprocess.run(["lipo", "-create", folder / "x86_64", folder / "arm64e", "-output", fat], check=True)
        sign(SYNC_PROFILE=str(signed))
        refused("carries entitlements")
        # What cannot be read is not the same as having no rights.
        (folder / "broken").touch()
        refused("CalledProcessError")
        (folder / "broken").unlink()
        # The same with the other half in front, with 64-bit offsets, and as a
        # processor type that codesign does not know by its name.
        for options in (["-fat64"], []):
            subprocess.run(["lipo", "-create", folder / "arm64e", folder / "x86_64", *options, "-output", fat], check=True)
            data = bytearray(fat.read_bytes())
            size = 32 if options else 20
            entries = [bytes(data[8 + i * size:8 + (i + 1) * size]) for i in (1, 0)]
            for order in (entries, entries[::-1]):
                data[8:8 + 2 * size] = b"".join(order)
                fat.write_bytes(data)
                seal()
                refused("carries entitlements")
        odd = bytearray(cut("/usr/bin/true", "arm64e", "odd").read_bytes())
        odd[8:12] = (1).to_bytes(4, "little")
        (folder / "odd").write_bytes(odd)
        subprocess.run(["/usr/bin/codesign", "--force", "--sign", "-", "--entitlements", ent, folder / "odd"], check=True, capture_output=True)
        fat.write_bytes((folder / "odd").read_bytes())
        seal()
        refused("carries entitlements")
        fat.unlink()
        shutil.copy(signed, app / "Contents/Resources/embedded.provisionprofile")
        seal()
        refused("expected one provisioning profile")
        # One that find cannot delete must stop the signing.
        (app / "Contents/Resources/embedded.provisionprofile").unlink()
        (app / "Contents/Resources/Embedded.ProvisionProfile/x").mkdir(parents=True)
        env = os.environ | {"PATH": f"{fake}:{os.environ['PATH']}"}
        done = subprocess.run(["bash", SCRIPTS / "codesign_app.sh", app, "TEST"], capture_output=True, text=True, env=env)
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn("cannot remove", done.stderr)


if __name__ == "__main__":
    unittest.main()
