#!/usr/bin/env python3
"""Look up every Rust library both apps ship in the OSV database.

Dependabot alerts come from GitHub's own database, which can lack an advisory
that exists only in RustSec: serde_json's stack overflow (RUSTSEC-2026-0650)
had no GitHub entry when it was found here, 18 days after it was published.

Fails when a library has an advisory that ACCEPTED does not name, and when
ACCEPTED names one that no longer applies, so that the list cannot go stale.
A notice that a library is unmaintained is printed and does not fail.
`--self-test` runs the rules on made-up answers and needs no network.
"""
import json
import pathlib
import sys
import tomllib
import urllib.request

API = "https://api.osv.dev/v1"
LOCKS = ("Cargo.lock", "windows/Cargo.lock")

# Advisory id -> why it does not affect the apps, or what the fix waits for.
ACCEPTED = {
    "RUSTSEC-2026-0626": "snow: only a handshake retried after an error; the agent drops the connection on the first error",
    "RUSTSEC-2026-0620": "curve25519-dalek: only its AVX-512 code, which needs a nightly compiler",
    "RUSTSEC-2026-0459": "bundled SQLite: needs a crafted database beside a crafted log; the fix needs a newer Rust than the agent supports",
}


def fetch(path, body=None):
    request = urllib.request.Request(f"{API}/{path}", data=None if body is None else json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(request, timeout=60) as answer:
        return json.load(answer)


def libraries(lock):
    return {(p["name"], p["version"]) for p in tomllib.loads(lock)["package"]
            if p.get("source", "").startswith("registry+")}


def check(locks, accepted, ask):
    """The report lines and whether the check passed."""
    names = sorted(set().union(*(libraries(lock) for lock in locks)))
    results = []
    for i in range(0, len(names), 500):
        queries = [{"package": {"ecosystem": "crates.io", "name": n}, "version": v} for n, v in names[i:i + 500]]
        results += ask("querybatch", {"queries": queries})["results"]
    if len(results) != len(names) or any("next_page_token" in r for r in results):
        raise SystemExit("OSV gave an incomplete answer")
    lines, used, ok = [f"{len(names)} libraries looked up"], set(), True
    for (name, version), result in zip(names, results):
        seen = set()
        for found in result.get("vulns", []):
            entry = ask(f"vulns/{found['id']}")
            ids = {entry["id"], *entry.get("aliases", [])}
            if ids & seen:      # the same advisory from a second database
                continue
            seen |= ids
            kinds = {a.get("database_specific", {}).get("informational") for a in entry.get("affected", [])}
            text = f"{name} {version}: {entry['id']} {entry.get('summary', '').strip()}"
            if ids & accepted.keys():
                used |= ids & accepted.keys()
                lines.append(f"accepted    {text}")
            elif kinds == {"unmaintained"}:
                lines.append(f"notice      {text}")
            else:
                ok = False
                lines.append(f"NOT HANDLED {text}")
    for stale in sorted(accepted.keys() - used):
        ok = False
        lines.append(f"STALE       {stale} is in ACCEPTED and applies to no library any more")
    return lines, ok


def self_test():
    def lock(*packages):
        return "".join(f'[[package]]\nname = "{n}"\nversion = "1.0.0"\n'
                       + (f'source = "{s}"\n' if s else "") for n, s in packages)

    registry = "registry+https://github.com/rust-lang/crates.io-index"
    entries = {
        "RUSTSEC-1": {"id": "RUSTSEC-1", "aliases": ["GHSA-1"], "affected": [{}]},
        "GHSA-1": {"id": "GHSA-1", "aliases": ["RUSTSEC-1"], "affected": [{}]},
        "RUSTSEC-2": {"id": "RUSTSEC-2", "affected": [{"database_specific": {"informational": "unmaintained"}}]},
        "RUSTSEC-3": {"id": "RUSTSEC-3", "affected": [{"database_specific": {"informational": "unsound"}}]},
    }

    def answers(by_name, **extra):
        def ask(path, body=None):
            if path != "querybatch":
                return entries[path.removeprefix("vulns/")]
            return {"results": [{"vulns": [{"id": i} for i in by_name.get(q["package"]["name"], [])], **extra}
                                for q in body["queries"]]}
        return ask

    two = [lock(("a", registry), ("ours", "")), lock(("a", registry), ("b", registry))]
    lines, ok = check(two, {}, answers({"a": ["RUSTSEC-1", "GHSA-1"], "ours": ["RUSTSEC-1"]}))
    assert not ok and lines[0] == "2 libraries looked up" and len(lines) == 2, lines
    assert check(two, {}, answers({}))[1]
    assert check(two, {}, answers({"b": ["RUSTSEC-2"]}))[1], "unmaintained is a notice"
    assert not check(two, {}, answers({"b": ["RUSTSEC-3"]}))[1], "unsound is not"
    assert check(two, {"RUSTSEC-1": "why"}, answers({"a": ["GHSA-1"]}))[1], "accepted under its other id"
    assert not check(two, {"RUSTSEC-1": "why"}, answers({}))[1], "a stale entry"
    try:
        check(two, {}, answers({}, next_page_token="x"))
    except SystemExit:
        pass
    else:
        raise AssertionError("a cut answer passed")
    print("self-test passed")


def main():
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        return 0
    root = pathlib.Path(__file__).resolve().parent.parent
    lines, ok = check([(root / lock).read_text(encoding="utf-8") for lock in LOCKS], ACCEPTED, fetch)
    print("\n".join(lines))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
