#!/usr/bin/env python3
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]


def git_blob_digests(checkout, revision, names):
    queries = [(name, os.fsencode(f"{revision}:{name}")) for name in names]
    if not queries:
        return {}
    output = subprocess.run(["git", "cat-file", "--batch", "-z"], cwd=checkout,
                            input=b"".join(query + b"\0" for _, query in queries),
                            capture_output=True, check=True).stdout
    contents = memoryview(output)
    digests = {}
    cursor = 0
    for name, query in queries:
        missing = query + b" missing\n"
        if output.startswith(missing, cursor):
            digests[name] = None
            cursor += len(missing)
            continue
        header_end = output.index(b"\n", cursor)
        fields = output[cursor:header_end].split()
        if len(fields) != 3 or fields[1] != b"blob":
            raise ValueError(f"expected Git blob for {revision}:{name}")
        start = header_end + 1
        end = start + int(fields[2])
        if output[end:end + 1] != b"\n":
            raise ValueError(f"incomplete Git blob for {revision}:{name}")
        digests[name] = hashlib.sha256(contents[start:end]).hexdigest()
        cursor = end + 1
    if cursor != len(output):
        raise ValueError("unexpected extra Git blobs")
    return digests


def destination_digest(checkout, name):
    path = checkout / name
    if path.is_symlink() or any(parent.is_symlink() for parent in path.parents if parent != checkout):
        raise ValueError("symlink in patch destination")
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def apply(checkout):
    pin = json.loads((ROOT / "upstream.lock.json").read_text())
    manifest = json.loads((ROOT / "runtime/patches/manifest.json").read_text())
    run = lambda *args: subprocess.run(["git", *args], cwd=checkout, check=True, capture_output=True)
    if run("rev-parse", "HEAD").stdout.decode().strip() != pin["commit"]:
        raise ValueError("runtime patch requires the exact pinned upstream commit")
    patch = ROOT / manifest["patch"]["path"]
    if hashlib.sha256(patch.read_bytes()).hexdigest() != manifest["patch"]["sha256"]:
        raise ValueError("runtime patch hash mismatch")
    states = {}
    for name, hashes in manifest["files"].items():
        current = destination_digest(checkout, name)
        states[name] = current
        if current not in (hashes["before"], hashes["after"]):
            raise ValueError("refusing to overwrite modified patch destination: " + name)
    if all(states[name] == hashes["after"] for name, hashes in manifest["files"].items()):
        return "Pinned runtime patch already applied"
    if not all(states[name] == hashes["before"] for name, hashes in manifest["files"].items()):
        raise ValueError("partially applied patch; restore a clean pinned checkout")
    run("apply", "--check", str(patch))
    run("apply", str(patch))
    for name, hashes in manifest["files"].items():
        if destination_digest(checkout, name) != hashes["after"]:
            raise ValueError("post-apply hash mismatch: " + name)
    return "Applied and verified the pinned runtime patch"


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: python3 scripts/apply_runtime_patch.py PINNED_UPSTREAM_CHECKOUT")
    print(apply(Path(sys.argv[1]).resolve()))


if __name__ == "__main__":
    main()
