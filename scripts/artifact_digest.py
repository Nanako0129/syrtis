#!/usr/bin/env python3
"""One SHA-256 for a directory tree, to hand an artifact from job to job.

Any job of a run can replace another job's artifact by uploading the same name.
A job output cannot be replaced that way. So the job that makes an artifact
publishes this digest as a job output, and the job that uses the artifact
checks what it downloaded against it before reading anything else:

    artifact_digest.py compute <dir>                 prints the digest
    artifact_digest.py verify <dir> <sha256>         exits 1 on any difference

The digest covers every file's relative path and content. File modes and empty
directories are not covered: upload-artifact does not keep them. The same tree
gives the same digest on Linux, macOS and Windows.
"""
import hashlib
import os
import re
import sys


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.digest()


def tree_digest(root):
    if os.path.islink(root) or not os.path.isdir(root):
        raise SystemExit(f"error: artifact_digest: not a directory: {root}")
    entries = []

    def fail(error):
        raise error

    for folder, dirs, files in os.walk(root, onerror=fail):
        for name in dirs + files:
            path = os.path.join(folder, name)
            if os.path.islink(path) or not (os.path.isdir(path) or os.path.isfile(path)):
                raise SystemExit(f"error: artifact_digest: not a regular file or directory: {path}")
        for name in files:
            path = os.path.join(folder, name)
            relative = os.path.relpath(path, root).replace(os.sep, "/")
            entries.append((relative.encode("utf-8"), file_sha256(path)))
    if not entries:
        raise SystemExit(f"error: artifact_digest: no files under {root}")
    total = hashlib.sha256()
    for relative, digest in sorted(entries):
        # Fixed-width fields first, so no two trees share one encoding.
        total.update(len(relative).to_bytes(8, "big") + digest + relative)
    return total.hexdigest()


def main(argv):
    if len(argv) == 3 and argv[1] == "compute":
        print(tree_digest(argv[2]))
        return 0
    if len(argv) == 4 and argv[1] == "verify":
        expected = argv[3]
        if not re.fullmatch(r"[0-9a-f]{64}", expected):
            print(f"error: artifact_digest: the producing job gave no usable digest ('{expected}')", file=sys.stderr)
            return 1
        actual = tree_digest(argv[2])
        if actual != expected:
            print(f"error: artifact_digest: {argv[2]} is not what the producing job uploaded: "
                  f"expected {expected}, got {actual}", file=sys.stderr)
            return 1
        print(f"artifact digest verified: {actual}")
        return 0
    print("usage: artifact_digest.py compute <dir> | verify <dir> <sha256>", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
