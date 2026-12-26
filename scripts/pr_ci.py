import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

RELEASE_METADATA = ("release/changelog.json", "extensions/index.json", "runtime/release.lock.json")


def needs_native(paths):
    return any(
        path.startswith(("runtime/omd/", "runtime/native/"))
        or not (path.endswith(".md") or path in RELEASE_METADATA
                or path.startswith(("docs/", "mods/first-party/", "mods/examples/", "plugins/", "tests/")))
        for path in paths
    )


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


def process_sandbox():
    """The name of this Windows build, and whether it has the process sandbox API that `mxc-sdk` needs."""
    import ctypes
    import winreg

    implemented = ctypes.WinDLL("api-ms-win-core-apiquery-l2-1-0.dll").IsApiSetImplemented
    implemented.argtypes = [ctypes.c_char_p]
    present = bool(implemented(b"api-win-appmodel-processmodel~securityenvironment"))
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") as key:
        build, update = (winreg.QueryValueEx(key, name)[0] for name in ("CurrentBuild", "UBR"))
    return f"{build}.{update}", present


def gate(needs):
    selection = needs["changes"]
    selected = selection.get("outputs", {}).get("native")
    return (
        selection["result"] == "success"
        and selected in ("true", "false")
        and needs["portable"]["result"] == "success"
        and needs["native"]["result"] == ("success" if selected == "true" else "skipped")
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=("select", "gate", "fingerprint", "mxc"))
    args = parser.parse_args()
    if args.command == "mxc":
        build, present = process_sandbox()
        print(f"MXC process sandbox: {'available' if present else 'missing'} on Windows build {build}")
        if not present:
            print("::warning::This runner has no process sandbox, so the windows_sandbox tests don't run here")
        with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
            output.write(f"present={str(present).lower()}\n")
        return
    if args.command == "fingerprint":
        fingerprint = native_fingerprint()
        with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
            output.write(f"key=native-success-v1-macos-15-{fingerprint}\n")
            output.write(f"windows-key=windows-success-v1-windows-2025-{fingerprint}\n")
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
    selected = str(needs_native(path for path in paths if path)).lower()
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
        output.write(f"native={selected}\n")
    print(f"Native validation: {selected}")


if __name__ == "__main__":
    main()
