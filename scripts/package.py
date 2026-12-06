#!/usr/bin/env python3
import argparse
import json
import lzma
import os
from pathlib import Path
import shutil
import sys
import tarfile
import tempfile

from scripts import release_lock as release
from scripts import install_support as support
from scripts import build_provenance, release_artifacts


ROOT = Path(__file__).resolve().parents[1]
MAX_UNPACKED_BYTES = 1_200_000_000
MAX_MEMBER_BYTES = 1_000_000_000
XZ_FILTERS = [{"id": lzma.FILTER_LZMA2, "preset": 9 | lzma.PRESET_EXTREME, "dict_size": 256 << 20}]


def copy_sources(destination):
    plugin = support.plugin_sources()
    listed = set(release.SOURCES)
    listed.update(("runtime/release.lock.json", plugin["guide"]["path"],
                   json.loads((ROOT / "runtime/patches/manifest.json").read_text())["patch"]["path"]))
    listed.update(f"{plugin['source']}/{name}" for name in plugin["files"])
    for name in sorted(listed):
        source = ROOT / name
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)


def archive_payload(artifact_dir, destination, target=release_artifacts.DARWIN):
    frozen = json.loads(release.OUTPUT.read_text())
    record = release.build(artifact_dir, version=frozen["version"], target=target)
    if record != frozen:
        raise ValueError("release lock differs from exact artifacts and sources")
    expected = json.dumps(record, indent=2, sort_keys=True) + "\n"
    destination = destination.resolve()
    if destination.exists():
        raise ValueError("package archive already exists")
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".omd-package-", dir=destination.parent) as publication, \
            tempfile.TemporaryDirectory(prefix="omd-package-stage-", dir=support.scratch_root()) as temporary:
        payload = Path(temporary) / "payload"
        payload.mkdir()
        copy_sources(payload)
        binaries = payload / "artifacts"
        binaries.mkdir()
        for name in release_artifacts.binaries(target) + (release.AUTHOR_ARCHIVE, build_provenance.RECORD):
            shutil.copy2(artifact_dir / name, binaries / name)
        files = {path.relative_to(payload).as_posix():
                 {"sha256": support.digest(path), "bytes": path.stat().st_size}
                 for path in payload.rglob("*") if path.is_file()}
        support.atomic_text(payload / "package-manifest.json",
                            json.dumps({"schema": 1, "files": files}, indent=2, sort_keys=True) + "\n")
        staged = Path(publication) / destination.name
        with lzma.open(staged, "wb", filters=XZ_FILTERS) as packed, tarfile.open(fileobj=packed, mode="w") as archive:
            for path in sorted(path for path in payload.rglob("*") if path.is_file()):
                info = archive.gettarinfo(str(path), f"payload/{path.relative_to(payload).as_posix()}")
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                info.mtime = 0
                with path.open("rb") as source:
                    archive.addfile(info, source)
        packed = {"archive": str(destination), "sha256": support.digest(staged),
                  "bytes": staged.stat().st_size, "files": len(files)}
        os.link(staged, destination)
    manifest = destination.with_name(release_artifacts.manifest_name(target))
    support.atomic_text(manifest, json.dumps(
        {"schema": 1, "version": record["version"], "target": record["target"], "upstream_tag": record["upstream_tag"],
         "mod_api": record["mod_api"], "node": record["node"], "archive": destination.name,
         "sha256": packed["sha256"], "bytes": packed["bytes"],
         "artifacts": {name: details["sha256"] for name, details in record["artifacts"].items()}}, indent=2, sort_keys=True) + "\n")
    return {**packed, "manifest": str(manifest)}


def checked_extract(archive_path, expected, destination):
    if support.digest(archive_path) != expected:
        raise ValueError("prebuilt package SHA-256 mismatch")
    count = total = 0
    with tarfile.open(archive_path, "r:xz") as archive:
        for item in archive:
            count += 1
            total += item.size
            if count > 1000:
                raise ValueError("unrecognized package file count")
            if total > MAX_UNPACKED_BYTES:
                raise ValueError("prebuilt package exceeds unpacked byte limit")
            if (not item.isfile() or not item.name.startswith("payload/")
                    or any(part in ("", ".", "..") for part in item.name.split("/"))):
                raise ValueError("unsafe package member")
            if item.size > MAX_MEMBER_BYTES:
                raise ValueError("prebuilt package member exceeds byte limit")
            archive.extract(item, destination, filter="data")
    if not count:
        raise ValueError("unrecognized package file count")
    return verified_payload(destination / "payload")


def verified_payload(payload):
    manifest = json.loads((payload / "package-manifest.json").read_text())
    actual = {path.relative_to(payload).as_posix() for path in payload.rglob("*") if path.is_file()}
    expected_files = manifest["files"]
    if manifest.get("schema") != 1 or actual != set(expected_files) | {"package-manifest.json"}:
        raise ValueError("prebuilt package inventory mismatch")
    for name, details in expected_files.items():
        path = payload / name
        if path.stat().st_size != details["bytes"] or support.digest(path) != details["sha256"]:
            raise ValueError(f"prebuilt package file changed: {name}")
    return payload


def install_archive(args):
    if getattr(args, "payload", None):
        return install_payload(verified_payload(Path(args.payload).resolve()), args)
    with tempfile.TemporaryDirectory(prefix="omd-package-install-", dir=support.scratch_root()) as temporary:
        install_payload(checked_extract(Path(args.archive).resolve(), args.sha256, Path(temporary)), args)


def install_payload(payload, args):
    upstream = support.binary_identity(args.upstream)
    expected_version = json.loads((ROOT / "upstream.lock.json").read_text())["tag"].removeprefix("rust-v")
    if not support.compatible_upstream(upstream["version"], expected_version):
        raise ValueError("upstream fallback does not match the package's Codex minor version")
    support.run([sys.executable, "-m", "scripts.release_lock", "--artifact-dir", payload / "artifacts",
                 "--package-mode", "--version", json.loads((payload / "runtime/release.lock.json").read_text())["version"]],
                cwd=payload, capture=False)
    command = [sys.executable, "-m", "scripts.profiles", "--prefix", args.prefix,
               "--bin-dir", args.bin_dir, "install", "--profile", args.profile,
               "--binary", payload / "artifacts/codex", "--manager", payload / "artifacts/omd-mod", "--omd", payload / "artifacts/omd", "--omd-contract", payload / "artifacts/omd-contract",
               "--author-archive", payload / "artifacts/mod-api.tgz", "--store", args.store]
    if args.node:
        command += ["--node", args.node]
    if args.attach_store:
        command.append("--attach-store")
    if getattr(args, "previous", None):
        command += ["--previous", args.previous]
    if getattr(args, "defer_store", False):
        command.append("--defer-store")
    environment = os.environ.copy()
    environment["PATH"] = str(Path(upstream["path"]).parent) + os.pathsep + environment.get("PATH", "")
    support.run(command, cwd=payload, env=environment, capture=False)


def main():
    parser = argparse.ArgumentParser(description="Package and install OMD Core and OMD+")
    commands = parser.add_subparsers(dest="command", required=True)
    pack = commands.add_parser("pack")
    pack.add_argument("--artifact-dir", type=Path, required=True)
    pack.add_argument("--output", type=Path, required=True)
    pack.add_argument("--target", choices=release_artifacts.TARGETS, default=release_artifacts.DARWIN)
    install = commands.add_parser("install")
    source_group = install.add_mutually_exclusive_group(required=True)
    source_group.add_argument("--archive", type=Path)
    source_group.add_argument("--payload", type=Path, help=argparse.SUPPRESS)
    install.add_argument("--sha256")
    install.add_argument("--previous", type=Path, help="prefix of the installation this one replaces")
    install.add_argument("--upstream", type=Path, required=True)
    install.add_argument("--profile", choices=("platform", "full"), required=True, help="platform: OMD Core; full: OMD+")
    install.add_argument("--prefix", type=Path, required=True)
    install.add_argument("--bin-dir", type=Path, required=True)
    install.add_argument("--store", type=Path, required=True)
    install.add_argument("--node", type=Path, help="Node.js for omd-mod-author and route setup (default: node on PATH)")
    install.add_argument("--attach-store", action="store_true")
    install.add_argument("--defer-store", action="store_true", help="leave the attached mod store unchanged until store-sync")
    args = parser.parse_args()
    if args.command == "install" and args.archive and not args.sha256:
        parser.error("--archive needs --sha256")
    if args.command == "pack":
        print(json.dumps(archive_payload(args.artifact_dir.resolve(), args.output, args.target), indent=2))
    else:
        install_archive(args)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, tarfile.TarError) as error:
        raise SystemExit(str(error)) from error
