import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

RELEASE_METADATA = ("release/changelog.json", "extensions/index.json", "runtime/release.lock.json")


def needs_native(paths):
    return any(
        path.startswith(("runtime/omd/", "runtime/native/")) or path == "tests/test_linux_sandbox.py"
        or not (path.endswith(".md") or path in RELEASE_METADATA
                or path.startswith(("docs/", "mods/first-party/", "mods/examples/", "plugins/", "tests/")))
        for path in paths
    )


def needs_mods(paths):
    paths = list(paths)
    return needs_native(paths) or any(path.startswith(("mods/", "plugins/", "tests/")) for path in paths)


def native_fingerprint():
    records = subprocess.check_output(["git", "ls-tree", "-r", "-z", "HEAD"]).split(b"\0")
    digest = hashlib.sha256()
    for record in records:
        if not record:
            continue
        path = record.split(b"\t", 1)[1].decode()
        if needs_native([path]) and path not in ("runtime/mods.lock.json", "runtime/plugins.lock.json"):
            digest.update(record + b"\0")
    return digest.hexdigest()


def gate(needs):
    selection = needs["changes"]
    native, mods, release = (selection.get("outputs", {}).get(name) for name in ("native", "mods", "release"))
    selected = {"portable": "true", "native": native, "clippy": native, "linux": native, "mods": mods, "validate": release}
    return selection["result"] == "success" and all(
        needs[job]["result"] == {"true": "success", "false": "skipped"}.get(wanted) for job, wanted in selected.items())


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=("select", "gate", "fingerprint"))
    args = parser.parse_args()
    if args.command == "fingerprint":
        fingerprint = native_fingerprint()
        with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
            output.write(f"key=native-success-v1-macos-15-{fingerprint}\n")
            output.write(f"host-key=mod-host-v1-ubuntu-24.04-{fingerprint}\n")
        return
    if args.command == "gate":
        results = json.loads(os.environ["PR_NEEDS"])
        print(json.dumps(results, indent=2))
        raise SystemExit(0 if gate(results) else 1)
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    if os.environ["GITHUB_EVENT_NAME"] == "push":
        base = event["before"]
    elif os.environ["GITHUB_EVENT_NAME"] == "merge_group":
        base = event["merge_group"]["base_sha"]
    else:
        base = "HEAD^1"
    paths = subprocess.check_output([
        "git", "diff", "--name-only", "--no-renames", "-z", base, "HEAD", "--",
    ]).decode().split("\0")
    paths = [path for path in paths if path]
    branch = os.environ.get("GITHUB_HEAD_REF", "")
    head = (event.get("pull_request") or {}).get("head", {}).get("repo") or {}
    release = branch.startswith("release/v") and head.get("full_name") == os.environ["GITHUB_REPOSITORY"]
    # On a release branch validate.yml covers the native jobs.
    selected = {"native": needs_native(paths) and not release, "mods": needs_mods(paths), "release": release}
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
        output.writelines(f"{name}={str(value).lower()}\n" for name, value in selected.items())
        output.write(f"version={branch.removeprefix('release/v') if release else ''}\n")
    print(f"Selected: {', '.join(name for name, value in selected.items() if value) or 'portable checks only'}")


if __name__ == "__main__":
    main()
