#!/usr/bin/env python3
import argparse
import contextlib
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from datetime import datetime, timezone

from scripts import install_support as support
from scripts import mods_lock


ROOT = Path(__file__).resolve().parents[1]
PRODUCT = "oh-my-diff-install-v1"
SCHEMA = 1
PROFILE_LABELS = {"platform": "OMD Core", "full": "OMD+"}
DEFAULT_ACTIVE = ("omd_logo", "omd_mods", "omd_statusline", "omd_tool_lines", "omd_update")
PACKAGES = tuple(sorted(support.mods_lock()["packages"]))
PLATFORM_PACKAGES = ("omd_logo", "omd_mods", "omd_update")
HOST_TOOLS = ("omd", "omd-contract")
LAUNCHERS = ("codex", "omd-mod-author", "omd-package", *HOST_TOOLS, "omd-mod")
UNINSTALL_JOURNAL = ".uninstall.json"
CURSOR_DATA = support.scratch_root() / f"omd-cursor-{os.getuid()}"
MODS_MARKER = ".mods-applying.json"
STORE_SYNC_PENDING = "This release's first-party mod changes apply the next time codex starts with no other OMD session open."
DAMAGED_EXIT = 3
ROUTES = {"profiles": "omd_profiles"}
APPARMOR_PROFILE = Path("/etc/apparmor.d/oh-my-diff-sandbox")
SYSTEM_HELPER = Path("/usr/local/libexec/oh-my-diff/omd-sandbox")
APPARMOR_RESTRICT = Path("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
APPARMOR_LOADED = Path("/sys/kernel/security/apparmor/profiles")
APPARMOR_PATH = "/usr/sbin:/sbin:/usr/bin:/bin"
ENABLE_NAMESPACES = "omd-package sandbox enable-namespaces"
INSTALL_COMMAND = ("curl --proto '=https' --tlsv1.2 -fsSL "
                   "https://github.com/dzkchen/oh-my-diff/releases/latest/download/install.sh | sh -s -- --profile")
CODEX_VALUE_OPTIONS = {"-c", "--config", "--enable", "--disable", "-m", "--model", "--local-provider", "-p", "--profile",
                       "-s", "--sandbox", "-a", "--ask-for-approval", "-C", "--cd", "--add-dir", "--remote",
                       "--remote-auth-token-env", "--listen", "--ws-auth", "--ws-token-file", "--ws-token-sha256",
                       "--ws-shared-secret-file", "--ws-issuer", "--ws-audience", "--ws-max-clock-skew-seconds",
                       "--ws-allowed-origin"}
UNATTENDED_COMMANDS = ("exec", "e", "review", "login", "logout", "mcp", "plugin", "app-server", "remote-control", "app", "completion", "update", "doctor",
                       "sandbox", "debug", "apply", "a", "queue", "archive", "delete", "migrate-rollouts", "migrate-nfs-db", "unarchive", "exec-server",
                       "features", "help", "stdio-to-uds", "responses-api-proxy")
CODEX_FLAGS = {"--oss", "--approve-for-me", "--not-so-yolo", "--dangerously-bypass-approvals-and-sandbox", "--yolo",
               "--dangerously-bypass-hook-trust", "--search", "--no-daemon", "--strict-config"}
MANAGEMENT_FILES = ("scripts/profiles.py", "scripts/install_support.py",
                    "scripts/mods_lock.py", "runtime/mods.lock.json", "extensions/index.json",
                    "upstream.lock.json", "docs/install.md", "install.sh")


def invoke(*arguments):
    return json.loads(support.output(arguments))


def profile_packages(profile):
    if profile == "full":
        experimental = {entry["id"] for entry in json.loads((ROOT / "extensions/index.json").read_text())["packages"]
                        if entry["support_status"] == "experimental"}
        return tuple(identifier for identifier in PACKAGES if identifier not in experimental)
    return PLATFORM_PACKAGES


def link(source, target):
    try:
        os.link(source, target)
    except OSError as error:
        if error.errno == errno.EEXIST:
            raise
        shutil.copy2(source, target)


def relink(source, target, objects):
    temporary = objects / f".{target.name}.{os.urandom(4).hex()}"
    try:
        os.link(source, temporary)
        os.replace(temporary, target)
    finally:
        temporary.unlink(missing_ok=True)


def share(objects, path):
    try:
        name = support.digest(path)
        stored = objects / name
        objects.mkdir(exist_ok=True)
        try:
            os.link(path, stored)
        except FileExistsError:
            if not os.path.samestat(path.stat(), stored.stat()) and path.stat().st_mode == stored.stat().st_mode:
                if support.digest(stored) == name:
                    relink(stored, path, objects)
                else:
                    relink(path, stored, objects)
        return name
    except OSError:
        return None


def place(source, target, objects):
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, target)
    return objects and share(objects, target) or support.digest(target)


def deduplicate(root):
    objects = root / "objects"
    for directory in (root / "catalog", *root.glob("releases/*/prefix/sources")):
        for path in directory.rglob("*"):
            try:
                single = path.is_file() and not path.is_symlink() and path.stat().st_nlink == 1
            except OSError:
                continue
            if single:
                share(objects, path)


def replace_tree(source, target):
    staged, retired = target.with_name(f".{target.name}.new"), target.with_name(f".{target.name}.old")
    for leftover in (staged, retired):
        shutil.rmtree(leftover, ignore_errors=True)
    shutil.copytree(source, staged)
    if target.is_dir():
        target.rename(retired)
    staged.rename(target)
    shutil.rmtree(retired, ignore_errors=True)


def sync_sources(manager, store, origin, packages):
    selections = {item.get("path"): item for item in invoke(manager, "selection-status", store)["selections"]}
    changed = []
    for identifier, package in packages.items():
        target = store / "sources" / identifier
        pending = target.with_name(f".{identifier}.pending.json")
        selection = selections.get(str(target), {})
        files = {path.relative_to(target).as_posix() for path in target.rglob("*") if path.is_file()}
        current = files == set(package["files"]) and all(support.digest(target / name) == digest
                                                         for name, digest in package["files"].items())
        if current and not pending.exists() and selection.get("sha256", package["sha256"]) == package["sha256"]:
            continue
        if not pending.exists():
            support.atomic_text(pending, json.dumps({"selected": bool(selection.get("selected"))}))
        if not current:
            replace_tree(origin / identifier, target)
        invoke(manager, "trust-all", store, json.dumps([{"path": str(target), "sha256": package["sha256"],
                                                         "capabilities": package["capabilities"]}]))
        if json.loads(pending.read_text())["selected"]:
            invoke(manager, "enable", store, target)
        pending.unlink()
        changed.append(identifier)
    if changed:
        invoke(manager, "reload", store)
    return changed


def kept_copies(store, packages, installed):
    return {identifier: {"sha256": package["package_sha256"], "files": package["files"], "capabilities": package["capabilities"]}
            for identifier, package in packages.items() if identifier not in installed and (store / "sources" / identifier).is_dir()}


def refresh_kept_copies(manager, store, origin, packages, installed):
    return sync_sources(manager, store, origin, kept_copies(store, packages, installed))


def catalog_installed(manager, store):
    try:
        return {identifier for identifier, entry in invoke(manager, "package-lock", store)["packages"].items()
                if entry["source"].get("kind") == "package"}
    except (RuntimeError, KeyError, TypeError, AttributeError):
        return set()


def directory_entries(index):
    return {identifier: entries for identifier, entries in index["packages"].items() if entries[0]["source"]["kind"] != "local"}


def prune_shelves(root):
    wanted = set()
    for lock in (*root.glob("releases/*/prefix/management/runtime/mods.lock.json"), *root.glob("releases/*/prefix/mods-previous/mods.lock.json")):
        with contextlib.suppress(OSError, ValueError, KeyError, TypeError):
            wanted |= {(identifier, package["package_sha256"]) for identifier, package in json.loads(lock.read_text())["packages"].items()}
    for index in root.glob("stores/*/package-index.json"):
        with contextlib.suppress(OSError, ValueError, KeyError, TypeError):
            wanted |= {(Path(path).parent.name, Path(path).name) for entries in json.loads(index.read_text())["packages"].values()
                       for entry in entries if entry["source"]["kind"] == "local" and (path := entry["source"]["path"])}
    for shelf in root.glob("catalog/*/*"):
        if shelf.is_dir() and (shelf.parent.name, shelf.name) not in wanted:
            shutil.rmtree(shelf, ignore_errors=True)


def update_catalog_copies(manager, store, packages):
    index = store / "package-index.json"
    odd = (RuntimeError, KeyError, TypeError, AttributeError)
    updated, review = [], []
    try:
        locked = invoke(manager, "package-lock", store)["packages"]
    except odd:
        return {"catalog_updated": updated, "needs_review": review}
    for identifier, package in sorted(packages.items()):
        try:
            entry = locked.get(identifier)
            if (not entry or entry["source"] != {"kind": "package", "index": str(index), "id": identifier, "version": entry["version"]}
                    or entry["integrity"] == package["package_sha256"]):
                continue
            request = json.dumps({"action": "update", "scope": entry["scope"], "offline": True,
                                  "source": {"kind": "package", "index": str(index), "id": identifier, "version": package["version"]},
                                  "trust": {"packages": {name: item["trust"] for name, item in locked.items()}}})
            preview = invoke(manager, "package-plan", store, request)
            if (any(item["id"] in locked and locked[item["id"]]["scope"] != item["scope"] for item in preview["packages"])
                    or any(change.get("renewed_approval") or change["state_version"]["migration_required"]
                           for change in preview["changes"]["packages"])):
                review.append(identifier)
                continue
            invoke(manager, "package-apply", store, request, preview["confirmation"])
            updated.append(identifier)
            locked = invoke(manager, "package-lock", store)["packages"]
        except odd:
            if identifier not in updated:
                review.append(identifier)
    if updated:
        with contextlib.suppress(RuntimeError):
            invoke(manager, "reload", store)
    return {"catalog_updated": updated, "needs_review": review}


def point_index(prefix, store, packages, described=None):
    path = store / "package-index.json"
    index = json.loads(path.read_text())
    managed = prefix.name == "prefix" and prefix.parent.parent.name == "releases"
    for identifier, package in packages.items():
        details = (described or {}).get(identifier, {})
        entry = (index["packages"].get(identifier) or [details and {"source": {"kind": "local"}}])[0]
        if entry and entry["source"]["kind"] == "local":
            shelf = (shelve(prefix / "sources" / identifier, prefix.parents[2] / "catalog" / identifier / package["package_sha256"])
                     if managed else prefix / "sources" / identifier)
            index["packages"][identifier] = [entry | details | {"version": package["version"], "integrity": package["package_sha256"],
                                                                "source": {"kind": "local", "path": str(shelf)}}]
    support.atomic_text(path, json.dumps(index, indent=2) + "\n")


def align_catalog(prefix, manager, store):
    lock = prefix / "management/runtime/mods.lock.json"
    if not lock.is_file() or not (store / "package-index.json").is_file():
        return {"catalog_updated": [], "needs_review": []}
    packages = json.loads(lock.read_text())["packages"]
    point_index(prefix, store, packages)
    return update_catalog_copies(manager, store, packages)


def keep_bundled_copies(manager, store):
    selected = [item for item in invoke(manager, "selection-status", store)["selections"] if item["selected"]]
    for item in selected:
        if item["packaged"] and any(other["path"] == str(store / "sources" / item["id"]) and other["scope"] == item["scope"]
                                    for other in selected):
            invoke(manager, "package-disable", store, item["id"])


def retired_packages(profile, previous):
    if previous and profile != "full":
        return set(previous.get("retired", ()))
    return set(PACKAGES) - set(profile_packages("full")) - set(ROUTES.values())


def retire_packages(manager, store, profile, previous):
    retired = retired_packages(profile, previous)
    newly = retired - set(previous.get("retired", ())) if previous and profile == "full" else set()
    if newly:
        for item in invoke(manager, "selection-status", store)["selections"]:
            if item["selected"] and item["id"] in newly and item["path"] == str(store / "sources" / item["id"]):
                invoke(manager, "disable", store, item["path"])
    return retired


def restore_selection(manager, store, record):
    sources = store / "sources"
    listed = {item.get("path") for item in invoke(manager, "selection-status", store)["selections"]}
    missing = [identifier for identifier in record["packages"] if str(sources / identifier) not in listed]
    aside = store / "mods.json.corrupt"
    if not missing:
        if aside.exists():
            aside.replace(store / "mods.json.restored")
        return {}
    try:
        entries = json.loads(aside.read_text())["mods"]
        saved = {Path(entry["path"]).name: entry for entry in entries if Path(entry["path"]).parent == sources}
        others = sorted(str(entry["path"]) for entry in entries if Path(entry["path"]).parent != sources)
    except (OSError, ValueError, KeyError, TypeError):
        saved, others = None, []
    invoke(manager, "trust-all", store, json.dumps([{"path": str(sources / identifier), "sha256": record["packages"][identifier]["sha256"],
                                                     "capabilities": record["packages"][identifier]["capabilities"]}
                                                    for identifier in missing]))
    defaults = set(record["default_active"]) | set(PLATFORM_PACKAGES)
    enabled = []
    for identifier in missing:
        entry = (saved or {}).get(identifier)
        if entry and isinstance(entry.get("settings"), dict) and entry["settings"]:
            invoke(manager, "settings", store, sources / identifier, json.dumps(entry["settings"]))
        if entry.get("enabled") is True if entry else identifier in defaults:
            invoke(manager, "enable", store, sources / identifier)
            enabled.append(identifier)
        if identifier in PLATFORM_PACKAGES:
            invoke(manager, "require", store, sources / identifier)
    if aside.exists():
        aside.replace(store / "mods.json.restored")
    invoke(manager, "reload", store)
    return {"selections_from": "mods.json.corrupt" if saved is not None else "profile defaults",
            "turned_on": enabled, "not_restored": others}


def reconcile(prefix, bin_dir):
    store_sync(prefix, bin_dir)
    record = load(prefix)
    _, manager = check(record, bin_dir)
    store = Path(record["store"])
    restored = restore_selection(manager, store, record)
    result = {"restored": sync_sources(manager, store, prefix / "sources", record["packages"]), **restored}
    return result | {"catalog_restored": align_catalog(prefix, manager, store)["catalog_updated"]}


def added_capabilities(before, after):
    return {identifier: added for identifier, package in after.items() if identifier in before
            and (added := sorted(set(package["capabilities"]) - set(before[identifier]["capabilities"])))}


def update_changes(manager, store, previous, record):
    selected = {item.get("path") for item in invoke(manager, "selection-status", store)["selections"] if item.get("selected")}
    newly = set(record["default_active"]) - set(previous.get("default_active", DEFAULT_ACTIVE))
    return {"retired": sorted(set(record["retired"]) - set(previous.get("retired", ()))),
            "left_off": sorted(identifier for identifier in newly if str(store / "sources" / identifier) not in selected),
            "capabilities": added_capabilities(previous["packages"], record["packages"])}


def apply_mods(prefix, bin_dir, bundle, applied, backup):
    record = load(prefix)
    lock_path, marker = prefix / "management/runtime/mods.lock.json", prefix / MODS_MARKER
    resuming = json.loads(marker.read_text()) if marker.is_file() else None
    if resuming and support.digest(lock_path) == resuming["lock"]:
        record["management"]["files"]["runtime/mods.lock.json"] = resuming["lock"]
        record["management"]["stamps"]["runtime/mods.lock.json"] = stamped(lock_path)
        write(prefix, record)
    _, manager = check(record, bin_dir)
    for leftover in (prefix / ".mods-previous.new", *(prefix / "sources").glob(".*")):
        shutil.rmtree(leftover, ignore_errors=True)
    lock = json.loads(lock_path.read_text())
    offered = json.loads((bundle / "mods.lock.json").read_text())
    if offered.get("mod_api") != lock["mod_api"]:
        raise ValueError(f"the mod bundle is for mod API {offered.get('mod_api')}; this installation hosts {lock['mod_api']}")
    forced = set(resuming["ids"]) if resuming else set()
    changed = {identifier: package for identifier, package in offered["packages"].items()
               if identifier in lock["packages"] and (identifier in forced
                                                      or package["package_sha256"] != lock["packages"][identifier]["package_sha256"])}
    added = {identifier: package for identifier, package in offered["packages"].items() if identifier not in lock["packages"]}
    store = Path(record["store"])
    held = catalog_installed(manager, store)
    removed = [identifier for identifier in offered.get("added", []) if identifier in lock["packages"]]
    kept_new = sorted(set(removed) & held)
    removed = [identifier for identifier in removed if identifier not in held]
    listed = offered.get("index")
    refused = {}
    for identifier, package in (changed | added).items():
        source = (bundle / "sources" / identifier).resolve()
        files = {path.relative_to(source).as_posix() for path in source.rglob("*") if path.is_file()}
        if files != set(package["files"]) or any(support.digest(source / name) != digest for name, digest in package["files"].items()):
            raise ValueError(f"mod bundle files differ from its lock: {identifier}")
        try:
            verify(manager, source, package["package_sha256"])
        except (RuntimeError, ValueError):
            refused[identifier] = package["package_sha256"]
    changed = {identifier: package for identifier, package in changed.items() if identifier not in refused}
    added = {identifier: package for identifier, package in added.items() if identifier not in refused}
    if record.get("mods_refused", {}) != refused:
        record["mods_refused"] = refused
        write(prefix, record)
    if not (changed or added or removed or listed):
        marker.unlink(missing_ok=True)
        return {"updated": [], "kept": kept_new, "refused": sorted(refused)}
    index = json.loads((store / "package-index.json").read_text())
    if backup:
        staged = prefix / ".mods-previous.new"
        for identifier in changed:
            shutil.copytree(prefix / "sources" / identifier, staged / "sources" / identifier)
        staged.mkdir(exist_ok=True)
        support.atomic_text(staged / "mods.lock.json", json.dumps({
            "mod_api": lock["mod_api"], "applied": record.get("mods_bundle"), "added": sorted(added),
            **({"index": directory_entries(index)} if listed is not None else {}),
            "packages": {identifier: lock["packages"][identifier] for identifier in changed}}, indent=2, sort_keys=True) + "\n")
        shutil.rmtree(prefix / "mods-previous", ignore_errors=True)
        staged.rename(prefix / "mods-previous")
    lock["packages"].update(changed | added)
    for identifier in removed:
        del lock["packages"][identifier]
    text = json.dumps(lock, indent=2, sort_keys=True) + "\n"
    identifiers = sorted(changed | added)
    support.atomic_text(marker, json.dumps({"lock": hashlib.sha256(text.encode()).hexdigest(), "ids": sorted(changed)}))
    for identifier in identifiers:
        replace_tree(bundle / "sources" / identifier, prefix / "sources" / identifier)
    for identifier in removed:
        shutil.rmtree(prefix / "sources" / identifier, ignore_errors=True)
        record["sources"].pop(identifier, None)
    support.atomic_text(lock_path, text)
    record["management"]["files"]["runtime/mods.lock.json"] = support.digest(lock_path)
    record["management"]["stamps"]["runtime/mods.lock.json"] = stamped(lock_path)
    before = {identifier: dict(package) for identifier, package in record["packages"].items()}
    installed = {}
    for identifier in identifiers:
        package = lock["packages"][identifier]
        record["sources"][identifier] = package["files"]
        if identifier in record["packages"]:
            installed[identifier] = record["packages"][identifier] = {
                "version": package["version"], "sha256": package["package_sha256"], "files": package["files"],
                "capabilities": package["capabilities"]}
    if applied:
        record["mods_bundle"] = applied
    else:
        record.pop("mods_bundle", None)
    write(prefix, record)
    point_index(prefix, store, {identifier: lock["packages"][identifier] for identifier in identifiers}, offered.get("catalog", {}))
    index = json.loads((store / "package-index.json").read_text())
    for identifier in removed:
        index["packages"].pop(identifier, None)
    if listed is not None:
        index["packages"] = {identifier: entries for identifier, entries in index["packages"].items()
                             if entries[0]["source"]["kind"] == "local"} | listed
    support.atomic_text(store / "package-index.json", json.dumps(index, indent=2) + "\n")
    if prefix.name == "prefix" and prefix.parent.parent.name == "releases":
        prune_shelves(prefix.parents[2])
    kept = kept_copies(store, {identifier: lock["packages"][identifier] for identifier in changed}, record["packages"])
    synced = sync_sources(manager, store, prefix / "sources", installed | kept)
    carried = update_catalog_copies(manager, store, {identifier: lock["packages"][identifier] for identifier in changed})
    marker.unlink()
    return {"updated": sorted(set(synced) | installed.keys() | set(carried["catalog_updated"])), "added": sorted(added),
            "kept": kept_new, "refused": sorted(refused), "needs_review": carried["needs_review"],
            "capabilities": added_capabilities(before, installed)}


def rollback_mods(prefix, bin_dir):
    backup = prefix / "mods-previous"
    if not backup.is_dir():
        raise ValueError("no first-party mod update to roll back")
    result = apply_mods(prefix, bin_dir, backup, json.loads((backup / "mods.lock.json").read_text()).get("applied"), False)
    retired = prefix / ".mods-previous.new"
    backup.rename(retired)
    shutil.rmtree(retired)
    return result


def update_mods(prefix, bin_dir, bundle, serial):
    if (prefix / MODS_MARKER).is_file():
        rollback_mods(prefix, bin_dir)
    try:
        return apply_mods(prefix, bin_dir, bundle, {"serial": serial}, True)
    except BaseException:
        if (prefix / MODS_MARKER).is_file():
            rollback_mods(prefix, bin_dir)
        raise


def paths(prefix, bin_dir, store):
    prefix, bin_dir = support.validate_locations(prefix, bin_dir)
    store = support.resolved(store)
    if store == Path(store.anchor) or support.within(store, ROOT):
        raise ValueError("mod store must be outside the source checkout")
    if any(support.within(store, value) or support.within(value, store)
           for value in (prefix, bin_dir, *support.state_roots())):
        raise ValueError("mod store must be separate from installation, launchers and Codex state")
    return prefix, bin_dir, store


def identity(binary):
    binary = support.resolved(binary)
    result = support.binary_identity(binary)
    version = json.loads((ROOT / "upstream.lock.json").read_text())["tag"].removeprefix("rust-v")
    if not support.compatible_upstream(result["version"], version):
        raise ValueError(f"this release requires a Codex {version.rsplit('.', 1)[0]}.x host")
    return result


def upstream_search_path(binary):
    target = support.host_target()
    if not target:
        return None
    package = Path(binary).parent.parent
    vendor = Path("vendor") / target
    npm = f"codex-{support.NPM_PLATFORMS[target]}"
    for root in (package, package / vendor, package / "node_modules/@openai" / npm / vendor, package.parent / npm / vendor):
        try:
            folder = root / json.loads((root / "codex-package.json").read_text())["pathDir"]
        except (OSError, ValueError, KeyError, TypeError):
            continue
        if (folder / "rg").is_file():
            return str(folder)
    return None


def release_lock(upstream, patch, mods):
    record = json.loads((ROOT / "runtime/release.lock.json").read_text())
    if (record.get("schema") != SCHEMA or record.get("product") != PRODUCT
            or record.get("upstream_commit") != upstream["commit"]
            or record.get("runtime_patch_sha256") != patch["patch"]["sha256"]
            or record.get("mod_api") != mods["mod_api"]
            or record.get("node") != mods["node"]):
        raise ValueError("release lock disagrees with pinned runtime sources")
    return record


def copy_plugins(destination):
    lock = support.plugin_sources()
    source = ROOT / lock["source"]
    for name in lock["files"]:
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source / name, target)
    return {"marketplace": str(destination), "plugins": sorted(lock["plugins"]), "files": lock["files"],
            "marketplace_sha256": lock["files"][".agents/plugins/marketplace.json"],
            "stamps": {name: stamped(destination / name) for name in lock["files"]},
            "installed_by_omd": [],
            "note": "available for explicit installation; no plugin is configured by this installer"}


def load(prefix):
    record = json.loads((prefix / "install.json").read_text())
    if record.get("schema") != SCHEMA or record.get("product") != PRODUCT:
        raise ValueError("unrecognized OMD installation")
    if support.resolved(record["prefix"]) != prefix:
        raise ValueError("installation prefix changed")
    return record


def write(prefix, record):
    support.atomic_text(prefix / "install.json", json.dumps(record, indent=2, sort_keys=True) + "\n")


def omd_text(record, tool, control):
    update = record.get("update")
    routed = (f"case \"$1\" in update|uninstall) command=$1; shift; OMD_PYTHON={shlex.quote(update['python'])} exec sh "
              f"{shlex.quote(update['installer'])} \"$command\" --root {shlex.quote(update['root'])} \"$@\";; esac\n" if update
              else f"if [ \"$1\" = uninstall ]; then shift; exec {shlex.quote(str(control))} uninstall \"$@\"; fi\n")
    mini = f"if [ \"$1\" = mini ]; then shift; exec {shlex.quote(str(control))} mini -- \"$@\"; fi\n"
    doctor = f"if [ \"$1\" = doctor ]; then shift; exec {shlex.quote(str(control))} doctor \"$@\"; fi\n"
    return (f"#!/bin/sh\n{omd_help(record, tool)}{mini}{doctor}{routed}export OMD_MOD_STORE={shlex.quote(record['store'])}\n"
            f"exec {shlex.quote(tool)} \"$@\"\n")


def omd_help(record, tool):
    mods = [("omd mods list", "Installed mods and whether each is on"),
            ("omd mods catalog [QUERY]", "Search the mod directory"),
            ("omd install MOD", "Install a mod and turn it on: a name, npm:PACKAGE, git+URL or ./folder"),
            ("omd mods enable MOD", "Turn on a mod that is off (disable turns it off)"),
            ("omd mods remove MOD", "Uninstall a mod")]
    update = [("omd update", "Install the newest release"),
              ("omd update status", "Check the install and update settings"),
              ("omd update rollback", "Undo the last update")]
    update_all = [update[0], update[1],
                  ("omd update check", "Check for a release or first-party mod updates without installing them"),
                  update[2],
                  ("omd update enable|disable", "Install updates automatically, or only when you run omd update"),
                  ("omd update checks on|off", "Turn update checks on or off"),
                  ("omd update cadence daily|weekly", "How often to check"),
                  ("omd update channel stable|prerelease|nightly", "Which releases to follow"),
                  ("omd update pin VERSION|none", "Stay on one version, or stop pinning")]
    oh_my_diff = [("omd doctor [--json]", "Check this install and codex doctor; each problem names its fix"),
                  ("omd uninstall [--purge]", "Remove OMD; --purge removes its mod data and sign-ins too; Codex data stays"),
                  ("omd help --all", "Every command and flag")]
    mods_json = shlex.quote(str(Path(record["store"]) / "mods.json"))

    def body(updates):
        sections = [("Mods", mods), ("Oh My Diff", [*(updates if record.get("update") else []), *oh_my_diff])]
        sessions = [("omd mini", "Start Codex in the minimal scrollback interface (omd_mini mod)")]
        width = max(len(name) for _, commands in (*sections, ("Sessions", sessions)) for name, _ in commands) + 2
        row = lambda name, text: f"  {name:<{width}}${{d}}{text}${{r}}"
        lines = ["", "${b}Oh My Diff${r}  Codex CLI, extended with mods", "",
                 "Run ${b}codex${r} as usual, and type ${b}/mods${r} inside it to turn mods on or off."]
        for title, commands in sections:
            lines += ["", f"${{b}}{title}${{r}}", *(row(name, text) for name, text in commands)]
        mini = ["", "${b}Sessions${r}", *(row(name, text) for name, text in sessions)]
        return ("  b= d= r=; if [ -t 1 ]; then b=$(printf '\\033[1m') d=$(printf '\\033[2m') r=$(printf '\\033[0m'); fi\n"
                "  cat <<EOF\n" + "\n".join(lines) + "\nEOF\n"
                f"  if grep -q '/omd_mini\"' {mods_json} 2>/dev/null; then cat <<EOF\n"
                + "\n".join(mini) + "\nEOF\n  fi\n")

    return (f"if [ \"$1\" = help ] && [ \"$2\" = --all ]; then\n{body(update_all)}  exec {shlex.quote(tool)} --help\nfi\n"
            "case \"$1\" in ''|help|-h|--help)\n"
            f"{body(update)}"
            "  printf '\\n%sDocs: https://github.com/dzkchen/oh-my-diff%s\\n\\n' \"$d\" \"$r\"\n  exit 0;;\nesac\n")


def selected_text(record):
    binary = record["binary"]["installed_path"]
    store = record["store"]
    selection = record["activation"]["selection"]
    lines = ["#!/bin/sh"]
    update = record.get("update")
    if update:
        root, installer = shlex.quote(update["root"]), f"OMD_PYTHON={shlex.quote(update['python'])} sh {shlex.quote(update['installer'])}"
        request = shlex.quote(str(Path(store) / "data/user/omd_update/store.json"))
        marker = f"{root}/sessions/$$"
        ready = f'{{ [ -e {root}/update/ready.json ] && {{ [ -z "$busy" ] || [ ! -e {root}/update/announced ] || [ {root}/update/ready.json -nt {root}/update/announced ] || [ -n "$(find {root}/update/announced -mmin +60 2>/dev/null)" ]; }}; }}'
        lines += [f"mkdir -p {root}/sessions", "busy=", "unattended=", "skip=",
                  f'for a; do if [ -n "$skip" ]; then skip=; continue; fi; case "$a" in -V|--version|-h|--help|{"|".join(UNATTENDED_COMMANDS)}) unattended=1; break;; {"|".join(sorted(CODEX_VALUE_OPTIONS | {"-i", "--image"}))}) skip=1;; -*) ;; *) break;; esac; done',
                  f'for m in {root}/sessions/*; do [ -e "$m" ] && {{ kill -0 "${{m##*/}}" 2>/dev/null && busy=1 || rm -f "$m"; }}; done',
                  f"echo {shlex.quote(Path(record['prefix']).parent.name)} > {marker}",
                  f'if [ -z "$OH_MY_DIFF_UPDATED" ] && {{ [ -e {root}/update/journal.json ] || {{ [ -z "$busy" ] && [ -e {root}/update/store-sync ]; }} || {{ [ -z "$unattended" ] && {{ {ready} || {{ [ -e {root}/update/state.json ] && {{ [ ! -e {root}/update/notice.json ] || [ {root}/update/state.json -nt {root}/update/notice.json ]; }}; }} || {{ [ -e {request} ] && {{ [ ! -e {root}/update/seen ] || [ {request} -nt {root}/update/seen ]; }} && grep -q \'"request":\' {request}; }}; }}; }}; }}; then',
                  f'  {installer} launch --root {root} --session $$ ${{unattended:+--unattended}}',
                  f'  OH_MY_DIFF_UPDATED=1 exec {root}/current/bin/codex "$@"',
                  "fi",
                  "unset OH_MY_DIFF_UPDATED",
                  f"[ {root}/update/next -nt {marker} ] || ({installer} tick --root {root} </dev/null >/dev/null 2>&1 &)",
                  f"OH_MY_DIFF_UPDATE=; [ -f {root}/update/notice.json ] && read -r OH_MY_DIFF_UPDATE < {root}/update/notice.json; export OH_MY_DIFF_UPDATE"]
    aside, control = shlex.quote(str(Path(store) / "mods.json.corrupt")), shlex.quote(str(Path(record["bin_dir"]) / "omd-package"))
    lines.append(f"if [ -e {aside} ]; then {control} reconcile --summary >&2"
                 " || echo 'Oh My Diff could not restore your mods after the reset; run omd doctor.' >&2; fi")
    if record.get("upstream_search_path"):
        lines.append(f'PATH="$PATH":{shlex.quote(record["upstream_search_path"])}; export PATH')
    lines.append("unset OMD_INSTALL_PROFILE OMD_MOD_STORE")
    lines.append(f"export OMD_INSTALL_PROFILE={'platform_only' if record['profile'] == 'platform' else 'full'}")
    if selection == "direct":
        lines.append("export OMD_MODE=upstream_direct")
    else:
        lines.extend(["export OMD_MODE=omd", f"export OMD_MOD_STORE={shlex.quote(store)}"])
    flags = ["--disable", "daemon_auto_start"]
    for provider in record.get("providers", {}).values() if selection != "direct" else ():
        key = provider["env_key"]
        lines.append(f'{key}="$(cat {shlex.quote(provider["token"])} 2>/dev/null)"; export {key}')
        settings = {"name": provider["name"], "base_url": provider["base_url"], "wire_api": "responses", "env_key": key,
                    "request_max_retries": 0, "stream_max_retries": 0, "supports_websockets": False}
        for field, value in settings.items():
            flags += ["-c", f"model_providers.{provider['id']}.{field}={json.dumps(value)}"]
    lines.append(f"exec {shlex.join([binary, *flags])} \"$@\"")
    return "\n".join(lines) + "\n"


def contract(prefix, action, key):
    record = load(prefix)
    tool = record["tools"]["omd-contract"]["installed_path"]
    if action in ("plan", "select") and not key:
        raise ValueError(f"contract {action} needs ID@VERSION; contract list shows them")
    arguments = [record["store"]] if action == "list" else [record["store"], str(Path.cwd()), *([key] if key else ["user"] if action == "clear" else [])]
    result = subprocess.run([tool, action, *arguments], stdin=subprocess.DEVNULL, capture_output=True, text=True)
    if result.returncode:
        raise ValueError((result.stderr or result.stdout).strip() or f"omd-contract {action} failed")
    return json.loads(result.stdout)


class Damaged(ValueError):
    pass


def check(record, bin_dir):
    binary = Path(record["binary"]["installed_path"])
    manager = Path(record["manager"]["installed_path"])
    for details in (record["binary"], record["code_mode_host"], record["runner"], *([record["sandbox"]] if "sandbox" in record else []),
                    record["manager"], *record.get("tools", {}).values()):
        if not unchanged(details):
            raise Damaged(f"managed artifact changed: {details['installed_path']}")
    for name, details in record["launcher_stamps"].items():
        if (bin_dir / name).is_symlink() or not unchanged(details):
            raise Damaged(f"managed launcher is absent or modified: {name}")
    if (bin_dir / "codex").read_text() != selected_text(record):
        raise Damaged("managed launcher differs from effective settings")
    bundle = record.get("plugin_bundle")
    if bundle:
        for name in bundle["files"]:
            if not unchanged(bundle["stamps"][name]):
                raise Damaged(f"managed plugin source changed: {name}")
    for key, label in (("author", "author package"), ("management", "package control")):
        for name in record[key]["files"]:
            if not unchanged(record[key]["stamps"][name]):
                raise Damaged(f"managed {label} changed: {name}")
    return binary, manager


def stamped(path):
    info = path.stat()
    return {"installed_path": str(path), "sha256": support.digest(path), "bytes": info.st_size, "mtime_ns": info.st_mtime_ns}


def unchanged(details):
    path = Path(details["installed_path"])
    if not path.is_file():
        return False
    info = path.stat()
    return (info.st_size, info.st_mtime_ns) == (details["bytes"], details["mtime_ns"])


def launchers(record):
    return {"codex": record["activation"]["sha256"], "omd-mod-author": record["author"]["launcher_sha256"],
            "omd-package": record["management"]["launcher_sha256"],
            **{name: details["launcher_sha256"] for name, details in record.get("tools", {}).items()}}


def ours(path, expected):
    return not path.is_symlink() and path.is_file() and support.digest(path) == expected


def quarantined(lock):
    installed = lock.get("packages", {})
    return {item["id"]: item["reason"] for item in lock.get("blocked", []) if item["id"] in installed
            and (item["version"] == installed[item["id"]]["version"] or item["integrity"] == installed[item["id"]]["integrity"])}


def status(prefix, bin_dir):
    record = load(prefix)
    if support.resolved(record["bin_dir"]) != bin_dir:
        raise ValueError("launcher directory changed")
    _, manager = check(record, bin_dir)
    store = Path(record["store"])
    host = invoke(manager, "status", store)
    if host["api"] != record["mod_api"]:
        raise ValueError("mod store API no longer matches the installation")
    selection = invoke(manager, "selection-status", store)
    lock = store / "packages.lock.json"
    blocked = quarantined(json.loads(lock.read_text()) if lock.is_file() else {})
    active = {item["id"]: item for item in host["mods"]}
    locked = support.mods_lock()["packages"]
    packages = []
    for identifier in profile_packages(record["profile"]):
        source = store / "sources" / identifier
        current = source.is_dir() and all(
            (source / name).is_file() and support.digest(source / name) == locked[identifier]["files"][name]
            for name in locked[identifier]["files"]
        )
        packages.append({"id": identifier, "installed": source.is_dir(), "pinned_source_current": current,
                         "enabled_in_store": identifier in active, "quarantined": blocked.get(identifier),
                         "active": identifier in active and not active[identifier].get("error")
                         and record["activation"]["selection"] != "direct",
                         "loaded_by_profile": identifier in active and record["activation"]["selection"] != "direct",
                         "error": active.get(identifier, {}).get("error")})
    return {"product": PRODUCT, "version": record["version"], "profile": record["profile"],
            "profile_label": PROFILE_LABELS[record["profile"]],
            "activation": record["activation"]["selection"],
            "host_mode": "upstream_direct" if record["activation"]["selection"] == "direct" else "omd",
            "binary_sha256": record["binary"]["sha256"], "runtime_patch_sha256": record["runtime_patch_sha256"],
            "store": str(store), "mod_api": host["api"], "packages": packages,
            "store_sync_pending": "store_pending" in record,
            "effective_mod_selection": selection,
            "plugin_bundle": record.get("plugin_bundle"),
            "author": record["author"],
            "package_control": str(bin_dir / "omd-package"),
            "installed_tools": sorted(record.get("tools", {})),
            "other_active_mods": [item for item in host["mods"] if item["id"] not in profile_packages(record["profile"])],
            "installer_configured_optional_services": [], "shared_state": record["shared_state"]}


def status_summary(result):
    lines = [f"{result['product']} {result['profile_label']} · mode {result['activation']} · mod API {result['mod_api']}",
             f"store {result['store']}"]
    for package in result["packages"]:
        state = "failed: " + package["error"] if package["error"] else "active" if package["active"] else (
            "quarantined: " + package["quarantined"] if package.get("quarantined") else "enabled" if package["enabled_in_store"]
            else "off" if package["installed"] else "missing")
        lines.append(f"  {package['id']}: {state}")
    if result.get("store_sync_pending"):
        lines.append(STORE_SYNC_PENDING)
    lines.append("omd-package status --json prints every detail")
    return "\n".join(lines)


def doctor_checks(prefix, bin_dir):
    checks = []

    def add(name, status, detail, fix=None):
        checks.append({"check": name, "status": status, "detail": detail, "fix": fix})

    record = load(prefix)
    store = Path(record["store"])
    reinstall = f"reinstall: {INSTALL_COMMAND} {record['profile']}"
    update = record.get("update")
    try:
        links = Path(json.loads((Path(update["root"]) / "current/receipt.json").read_text())["bin_dir"]) if update else bin_dir
    except (OSError, ValueError, KeyError):
        links = bin_dir
    first = shutil.which("codex")
    if first and Path(first).resolve() == (bin_dir / "codex").resolve():
        add("path", "ok", f"codex runs {links / 'codex'}")
    else:
        add("path", "fail", f"codex on PATH is {first}" if first else "codex isn't on PATH",
            f"put {links} first on PATH (export PATH=\"{links}:$PATH\" in your shell profile), then open a new terminal")
    try:
        check(record, bin_dir)
        selection = record["activation"]["selection"]
        add("launcher", "warn" if selection == "direct" else "ok",
            f"{PROFILE_LABELS[record['profile']]} {record['version']}" + (", direct mode: no mods" if selection == "direct" else ""),
            f"omd-package activate {record['profile']}" if selection == "direct" else None)
    except ValueError as error:
        add("launcher", "fail", str(error), reinstall)
    try:
        host = invoke(record["manager"]["installed_path"], "status", store)
    except (RuntimeError, ValueError, OSError) as error:
        host = None
        add("store", "fail", f"{store / 'mods.json'} can't be read: {str(error).splitlines()[-1]}",
            "type /omd in codex and choose Reset OMD state, then start codex again")
    if host is not None:
        failed = [f"{item['id']}: {item['error']}" for item in host["mods"] if item.get("error")]
        problems = [*failed, *(f"{item.get('id') or item.get('path')}: {item.get('reason')}" for item in host.get("rejected") or [])]
        if (store / "mods.json.corrupt").exists():
            add("store", "warn", "a reset left your mod choices in mods.json.corrupt",
                f"start codex once to restore them; if that keeps failing, {reinstall}")
        elif problems:
            add("store", "fail", "; ".join(problems), "turn the mod off in /mods, or omd mods disable ID")
        else:
            add("store", "ok", f"{store} · {len(host['mods'])} mods on")
    try:
        runner = subprocess.run([record["runner"]["installed_path"]], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        problem = None if runner.returncode == 0 else f"the mod runner exits {runner.returncode}: {(runner.stderr or runner.stdout).strip()[:200]}"
    except (OSError, subprocess.SubprocessError) as error:
        problem = f"the mod runner doesn't start: {error}"
    add("runner", "fail" if problem else "ok", problem or "the mod runner starts", reinstall if problem else None)
    if "sandbox" in record and APPARMOR_RESTRICT.is_file():
        restricted = APPARMOR_RESTRICT.read_text().strip() == "1"
        try:
            installed = APPARMOR_PROFILE.read_text()
        except OSError:
            installed = None
        if not restricted:
            add("namespaces", "ok", "AppArmor doesn't restrict unprivileged user namespaces")
        elif installed == sandbox_profile() and system_helper_current(prefix) and profile_loaded() is not False:
            add("namespaces", "ok", f"AppArmor restricts user namespaces; {APPARMOR_PROFILE} lets {SYSTEM_HELPER} create them"
                + ("" if profile_loaded() else "; whether AppArmor loaded it needs root to check"))
        else:
            add("namespaces", "warn",
                "kernel.apparmor_restrict_unprivileged_userns=1 and "
                + ("the system copy of the sandbox helper is out of date" if installed == sandbox_profile() and not system_helper_current(prefix)
                   else f"AppArmor hasn't loaded {APPARMOR_PROFILE}" if installed == sandbox_profile()
                   else "the installed profile isn't the one this version writes" if installed else "no AppArmor profile allows the sandbox helper")
                + ", so the sandbox uses its weaker layer", ENABLE_NAMESPACES)
    if "sandbox" in record:
        try:
            helper = subprocess.run([str(SYSTEM_HELPER) if system_helper_current(prefix) else record["sandbox"]["installed_path"], "--status"], stdin=subprocess.DEVNULL, capture_output=True,
                                    text=True, timeout=60)
            problem = None if helper.returncode == 0 else f"the sandbox helper exits {helper.returncode}: {(helper.stderr or helper.stdout).strip()[:200]}"
        except (OSError, subprocess.SubprocessError) as error:
            problem = f"the sandbox helper doesn't start: {error}"
        add("sandbox", "fail" if problem else "ok", problem or (helper.stdout.strip() or "the sandbox helper starts"), reinstall if problem else None)
    if update:
        root = Path(update["root"])
        try:
            entry = next((item for item in json.loads((store / "mods.json").read_text()).get("mods", [])
                          if Path(item.get("path", "")).name == "omd_update" and Path(item["path"]).parent == store / "sources"), {})
        except (OSError, ValueError):
            entry = {}
        try:
            schema = json.loads((store / "sources/omd_update/mod.json").read_text())["settings_schema"]["properties"]
        except (OSError, ValueError, KeyError) as error:
            add("updates", "fail", f"omd_update can't be read: {error}", reinstall)
            return checks
        settings = {name: spec.get("default") for name, spec in schema.items()} | (entry.get("settings") or {})
        checks_on = entry.get("enabled") and settings["checks"] == "on"
        rules = (f"{settings['channel']} channel, " + (f"{settings['cadence']} checks" if checks_on else "update checks off")
                 + (f", pinned to {settings['pin']}" if settings.get("pin") else ""))
        try:
            saved = json.loads((root / "update/state.json").read_text())
        except (OSError, ValueError):
            saved = {}
        if blocked := saved.get("blocked"):
            add("updates", "warn", f"{rules}; {blocked['version']} can't be installed: {'; '.join(blocked.get('reasons') or [])}",
                "fix what the reason names, then run omd update")
        elif failed := saved.get("failed"):
            add("updates", "warn", f"{rules}; the update to {failed['version']} failed: {failed.get('error')}", "omd update")
        elif saved.get("error"):
            add("updates", "warn", f"{rules}; the last check failed: {saved['error']}", "check your network, then omd update check")
        else:
            add("updates", "ok", rules)
    return checks


def profile_loaded():
    try:
        return any(line.startswith("oh-my-diff-sandbox ") for line in APPARMOR_LOADED.read_text().splitlines())
    except OSError:
        return None


def system_helper_current(prefix):
    try:
        return SYSTEM_HELPER.read_bytes() == (prefix / "artifacts/omd-sandbox").read_bytes()
    except OSError:
        return False


def sandbox_profile():
    return ("abi <abi/4.0>,\ninclude <tunables/global>\n\n"
            f'profile oh-my-diff-sandbox "{SYSTEM_HELPER}" flags=(unconfined) {{\n'
            "  userns,\n\n  include if exists <local/oh-my-diff-sandbox>\n}\n")


def namespace_plan(staged, source, enable, quiet=False):
    parser = shutil.which("apparmor_parser", path=APPARMOR_PATH)
    if not parser:
        raise ValueError("apparmor_parser isn't installed; this step is for systems that use AppArmor, such as Ubuntu")
    if os.geteuid() == 0:
        sudo = []
    elif shutil.which("sudo"):
        sudo = ["sudo", *(["-n"] if quiet else [])]
    else:
        raise ValueError("sudo isn't installed; run this command as root")
    target = str(APPARMOR_PROFILE)
    if enable:
        return [[*sudo, "install", "-D", "-m", "0755", "-o", "root", "-g", "root", str(source), str(SYSTEM_HELPER)],
                [*sudo, "install", "-m", "0644", "-o", "root", "-g", "root", str(staged), target], [*sudo, parser, "-r", target]]
    return [[*sudo, parser, "-R", target], [*sudo, "rm", "-f", target], [*sudo, "rm", "-f", str(SYSTEM_HELPER)]]


def run_plan(plan):
    for command in plan:
        result = subprocess.run(command, stdin=None if sys.stdin.isatty() else subprocess.DEVNULL, capture_output=True, text=True)
        if result.returncode and "-R" not in command:
            raise ValueError(f"{shlex.join(command)} failed ({result.returncode}): {(result.stderr or result.stdout).strip()[:300]}")


def sandbox_namespaces(prefix, enable, yes):
    if support.host_target() in (None, support.MACOS_TARGET):
        raise ValueError("user namespace profiles are for Linux with AppArmor")
    if enable:
        try:
            restricted = APPARMOR_RESTRICT.read_text().strip() == "1"
        except OSError:
            restricted = False
        if not restricted:
            raise ValueError("kernel.apparmor_restrict_unprivileged_userns isn't 1 on this system, so user namespaces need no AppArmor profile; "
                             "nothing was changed")
        record = load(prefix)
        if "sandbox" not in record:
            raise ValueError("this installation has no sandbox helper")
        source = prefix / "artifacts/omd-sandbox"
        if not source.is_file():
            raise ValueError(f"{source} is missing; reinstall Oh My Diff")
        text = sandbox_profile()
    elif not APPARMOR_PROFILE.is_file() and not SYSTEM_HELPER.is_file():
        return {"profile": str(APPARMOR_PROFILE), "installed": False}
    with tempfile.TemporaryDirectory(prefix="omd-apparmor-") as folder:
        staged = Path(folder) / "oh-my-diff-sandbox"
        if enable:
            staged.write_text(text)
        plan = namespace_plan(staged, source if enable else None, enable)
        if enable:
            print(f"This copies the sandbox helper to {SYSTEM_HELPER}, where only root can change it, and writes {APPARMOR_PROFILE} so that "
                  f"only that copy can create user namespaces. Oh My Diff uses the copy while it matches the helper of the installed release; "
                  f"after an update, run this again to refresh it.\n\n{text}", file=sys.stderr)
        print("Commands:\n" + "".join(f"  {shlex.join(command)}\n" for command in plan), file=sys.stderr)
        if not yes:
            if not sys.stdin.isatty():
                raise ValueError("pass --yes to run these commands without a prompt")
            if input("Run them? [y/N] ").strip().lower() not in ("y", "yes"):
                raise ValueError("Cancelled; nothing changed.")
        if enable:
            run_plan(plan[:1])
            if support.digest(SYSTEM_HELPER) != record["sandbox"]["sha256"]:
                run_plan([[*plan[0][:plan[0].index("install")], "rm", "-f", str(SYSTEM_HELPER)]])
                raise ValueError("the sandbox helper changed while it was copied; nothing was enabled. Reinstall Oh My Diff, then try again")
            plan = plan[1:]
        try:
            run_plan(plan)
        except ValueError as error:
            if not enable:
                raise
            undo = namespace_plan(None, None, False)
            try:
                run_plan(undo)
            except (OSError, ValueError):
                raise ValueError(f"{error}; undo it with: {' && '.join(shlex.join(command) for command in undo)}") from None
            raise ValueError(f"{error}; the profile and the helper copy were removed again") from None
    return {"profile": str(APPARMOR_PROFILE), "installed": enable}


def drop_namespace_profile(prefix, record):
    managed = prefix.name == "prefix" and prefix.parent.parent.name == "releases"
    try:
        if "sandbox" not in record or APPARMOR_PROFILE.read_text() != sandbox_profile():
            return None
    except OSError:
        return None
    if managed and any(path.parent.parent.parent != prefix.parent for path in prefix.parent.parent.glob("*/prefix/artifacts/omd-sandbox")):
        return None
    return str(APPARMOR_PROFILE) if system_helper_current(prefix) else None


def namespace_removal():
    return f"sudo apparmor_parser -R {APPARMOR_PROFILE} && sudo rm -f {APPARMOR_PROFILE} {SYSTEM_HELPER}"


def remove_namespace_profile():
    try:
        run_plan(namespace_plan(None, None, False, quiet=True))
        return None
    except (OSError, ValueError, subprocess.SubprocessError):
        return namespace_removal()


def doctor(prefix, bin_dir, codex_args, as_json):
    checks = doctor_checks(prefix, bin_dir)
    command = [bin_dir / "codex", "doctor", *codex_args, *(["--json"] if as_json else [])]
    upstream = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=as_json, text=True)
    failed = upstream.returncode != 0 or any(item["status"] == "fail" for item in checks)
    if as_json:
        try:
            codex = json.loads(upstream.stdout)
        except ValueError:
            codex = {"exit": upstream.returncode, "error": (upstream.stderr or upstream.stdout).strip()[-2000:]}
        print(json.dumps({"omd": {"ok": not any(item["status"] == "fail" for item in checks), "checks": checks}, "codex": codex},
                         indent=2, sort_keys=True))
    else:
        marks = {"ok": "✓", "warn": "⚠", "fail": "✗"}
        print("\nOh My Diff")
        for item in checks:
            print(f"  {marks[item['status']]} {item['check']:<12} {item['detail']}" + (f" - {item['fix']}" if item["fix"] else ""))
    return 1 if failed else 0


def activation_summary(result):
    if result["activation"] == "direct":
        return f"Direct mode: codex runs without mods. `omd-package activate {result['profile']}` brings them back."
    active = sum(1 for package in result["packages"] if package["active"])
    return f"{result['profile_label']} is active with {active} of {len(result['packages'])} mods on."


def uninstall_summary(result):
    purged = result.get("purged_mod_store")
    return "\n".join(["Oh My Diff is uninstalled. Codex data stays.",
                      "Mod data and saved sign-ins were removed." if purged else f"Mod data stays in {result['preserved_mod_store']}; {result['purge_option']}.",
                      f"codex now runs {result['upstream']}.",
                      *([f"Removed the AppArmor profile {result['sandbox_profile_removed']}."] if result.get("sandbox_profile_removed") else []),
                      *([f"The AppArmor profile {APPARMOR_PROFILE} is shared by every user on this machine and needs root to remove; "
                         f"run: {result['sandbox_profile_left']}"]
                        if result.get("sandbox_profile_left") else [])])


def activate(prefix, bin_dir, selection):
    record = load(prefix)
    check(record, bin_dir)
    if selection not in ("direct", record["profile"]):
        raise ValueError(f"{PROFILE_LABELS[selection]} isn't installed here; switch profiles with the install command and "
                         f"--profile {selection}: {INSTALL_COMMAND} {selection}")
    record["activation"] = {"selection": selection}
    launcher = bin_dir / "codex"
    support.atomic_text(launcher, selected_text(record), 0o755)
    record["activation"]["sha256"] = support.digest(launcher)
    record["launcher_stamps"]["codex"] = stamped(launcher)
    write(prefix, record)
    return status(prefix, bin_dir)


def select_mod(prefix, bin_dir, identifier, enabled):
    record = load(prefix)
    if identifier not in record["packages"]:
        raise ValueError("only installed first-party mods can be selected here")
    _, manager = check(record, bin_dir)
    source = Path(record["store"]) / "sources" / identifier
    def selection():
        current = invoke(manager, "selection-status", record["store"])
        matches = [item for item in current["selections"] if item.get("path") == str(source)]
        if len(matches) != 1 or matches[0].get("id") != identifier or not isinstance(matches[0].get("selected"), bool):
            if any(item.get("id") == identifier for item in current["selections"]):
                raise ValueError(f"{identifier} is no longer your profile's copy; use omd mods {'enable' if enabled else 'disable'} {identifier}")
            raise ValueError(f"managed mod selection is unavailable: {identifier}")
        return matches[0]

    def loaded():
        result = status(prefix, bin_dir)
        package = next((item for item in result["packages"] if item["id"] == identifier), None)
        if package is None or package["error"] or package["enabled_in_store"] != enabled:
            raise ValueError(f"managed mod selection did not load: {identifier}: {package['error'] if package else 'absent'}")
        return result

    previous = selection()
    if previous["selected"] == enabled:
        return loaded()
    invoke(manager, "enable" if enabled else "disable", record["store"], source)
    try:
        invoke(manager, "reload", record["store"])
        return loaded()
    except Exception as error:
        try:
            invoke(manager, "enable" if previous["selected"] else "disable", record["store"], source)
            invoke(manager, "reload", record["store"])
            restored = selection()
            if restored["selected"] != previous["selected"] or restored["settings_sha256"] != previous["settings_sha256"]:
                raise ValueError("managed mod selection or settings changed during rollback")
        except Exception as rollback_error:
            raise ValueError(f"managed mod selection failed: {error}; rollback failed: {rollback_error}") from rollback_error
        raise ValueError(f"managed mod selection failed and was restored: {error}") from error


def route_setup(prefix, record, name, identifier, options):
    setup = Path(record["store"]) / "sources" / identifier / "setup.mjs"
    node = record["author"]["node"] or shutil.which("node")
    if not node:
        raise ValueError(f"{name} setup needs Node.js on PATH")
    stripping = subprocess.run([node, "-p", "process.features.typescript"], stdout=subprocess.PIPE, text=True)
    if stripping.stdout.strip() not in {"strip", "transform"}:
        raise ValueError(f"{name} setup needs Node.js 22.18 or later: {node}")
    result = subprocess.run([node, str(setup), "setup", str(prefix / "install.json"), json.dumps(options)], stdout=subprocess.PIPE, text=True)
    if result.returncode:
        raise ValueError(f"{name} setup failed")
    return json.loads(result.stdout)


def add_package(prefix, record, identifier):
    package = support.mods_lock()["packages"][identifier]
    manager = record["manager"]["installed_path"]
    target = Path(record["store"]) / "sources" / identifier
    shutil.rmtree(target, ignore_errors=True)
    shutil.copytree(prefix / "sources" / identifier, target)
    verify(manager, target, package["package_sha256"])
    invoke(manager, "trust-all", record["store"], json.dumps([{"path": str(target), "sha256": package["package_sha256"],
                                                              "capabilities": package["capabilities"]}]))
    record["packages"][identifier] = {"version": package["version"], "sha256": package["package_sha256"],
                                      "files": package["files"], "capabilities": package["capabilities"]}
    write(prefix, record)


def route(prefix, bin_dir, name, args):
    record = load(prefix)
    check(record, bin_dir)
    identifier = ROUTES[name]
    if record["profile"] != "full":
        raise ValueError(f"the {name} route is available only in OMD+")
    if args.setup:
        if identifier not in record["packages"]:
            add_package(prefix, record, identifier)
        details = route_setup(prefix, record, name, identifier, {
            "add": {key: getattr(args, key) for key in ("credential", "protocol", "url", "window", "paid", "reasoning", "cache_control", "text_only", "max_output")} | {"name": args.add, "model": args.upstream_model} if args.add else None,
            "remove": args.remove, "allowance": args.allowance})
        record.setdefault("providers", {})[identifier] = details.pop("provider")
        launcher = bin_dir / "codex"
        support.atomic_text(launcher, selected_text(record), 0o755)
        record["activation"]["sha256"] = support.digest(launcher)
        record["launcher_stamps"]["codex"] = stamped(launcher)
        write(prefix, record)
        select_mod(prefix, bin_dir, identifier, True)
        return details
    provider = record.get("providers", {}).get(identifier)
    if not provider:
        raise ValueError(f"run `omd-package {name} --setup` first")
    if record["activation"]["selection"] == "direct":
        raise ValueError(f"activate OMD+ before using the {name} route")
    selections = invoke(record["manager"]["installed_path"], "selection-status", record["store"])["selections"]
    if not any(item.get("id") == identifier and item.get("effective") and not item.get("error") for item in selections):
        raise ValueError(f"the {name} route needs its mod enabled: {enable_hint(selections, identifier)}")
    host = Path(record["store"]) / "host.json"
    written = {route["model"] for route in (json.loads(host.read_text()).get("routes", []) if host.is_file() else [])
               if route.get("provider") == identifier and isinstance(route.get("data"), dict)}
    if written and written != {item["slug"] for item in json.loads(Path(provider["catalog"]).read_text())["models"]}:
        route_setup(prefix, record, name, identifier, {})
    models = json.loads(Path(provider["route"]).read_text())
    wanted = args.model or models["default"]
    model = next((item["slug"] for item in models["models"] if wanted in (item["slug"], item.get("family"))), None)
    if model is None:
        raise ValueError(f"unknown {name} model {wanted}; choose one of {', '.join(item['slug'] for item in models['models'])}")
    launcher = bin_dir / "codex"
    os.execv(launcher, [str(launcher), "-c", f"model_provider={json.dumps(identifier)}", "-c", f"model={json.dumps(model)}",
                        "-c", f"model_catalog_json={json.dumps(provider['catalog'])}",
                        *(["-c", 'web_search="disabled"'] if name == "profiles" else []), *args.codex])


def session_options(codex):
    kept, index = [], 0
    while index < len(codex) and codex[index] != "--":
        argument = codex[index]
        name = argument.split("=", 1)[0]
        if name in CODEX_FLAGS or (name in CODEX_VALUE_OPTIONS and "=" in argument) \
                or (argument[:2] in CODEX_VALUE_OPTIONS and len(argument) > 2 and argument[1] != "-"):
            kept.append(argument)
        elif name in CODEX_VALUE_OPTIONS and index + 1 < len(codex):
            kept += codex[index:index + 2]
            index += 1
        index += 1
    return kept


def author_launcher_text(node, cli):
    if node:
        return f"#!/bin/sh\nexec {shlex.quote(str(node))} {shlex.quote(str(cli))} \"$@\"\n"
    return ("#!/bin/sh\ncommand -v node >/dev/null 2>&1 || "
            "{ echo 'omd-mod-author needs Node.js 24.18 or a later 24.x on PATH' >&2; exit 127; }\n"
            f"exec node {shlex.quote(str(cli))} \"$@\"\n")


def enable_hint(selections, identifier):
    enable = f"omd mods enable {identifier}"
    return enable if any(item.get("id") == identifier for item in selections) else f"omd install {identifier}"


def mini(prefix, bin_dir, codex):
    record = load(prefix)
    check(record, bin_dir)
    if record["activation"]["selection"] == "direct":
        raise ValueError("activate OMD Core or OMD+ before using omd mini")
    selections = invoke(record["manager"]["installed_path"], "selection-status", record["store"])["selections"]
    if not any(item.get("id") == "omd_mini" and item.get("effective") and not item.get("error") for item in selections):
        raise ValueError(f"omd mini needs its mod enabled: {enable_hint(selections, 'omd_mini')}")
    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        raise ValueError("omd mini needs a terminal; use `codex exec` for piped or scripted runs")
    launch, run, mode, options = os.urandom(8).hex(), 0, "mini", session_options(codex)
    for name in (signal.SIGINT, signal.SIGQUIT):
        signal.signal(name, signal.SIG_IGN)
    while True:
        env = {**os.environ, "OH_MY_DIFF_PRESENTATION": mode, "OH_MY_DIFF_LAUNCH": f"{launch}.{run}",
               **({"OMD_TUI_MOD_UI": "omd_mini", "OMD_TUI_HEADER": "off", "OMD_TUI_COMPOSER": "plain"} if mode == "mini" else {})}
        code = subprocess.run([bin_dir / "codex", *(["--no-alt-screen", "-c", "tui.show_tooltips=false"] if mode == "mini" else []), *codex], env=env,
                              preexec_fn=lambda: [signal.signal(name, signal.SIG_DFL) for name in (signal.SIGINT, signal.SIGQUIT)]).returncode
        exported = subprocess.run([record["tools"]["omd"]["installed_path"], "store", "export", "--mod", "omd_mini",
                                   "--store", record["store"], "--scope", "user"], capture_output=True, text=True)
        try:
            entry = json.loads(exported.stdout)["entries"].get(f"switch_{launch}") if exported.returncode == 0 else None
        except (ValueError, KeyError, AttributeError):
            entry = None
        request = entry.get("value") if isinstance(entry, dict) else None
        if not (isinstance(request, dict) and request.get("run") == run and request.get("target") in ("mini", "full")
                and isinstance(request.get("thread"), str) and re.fullmatch(r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", request["thread"])):
            return code
        mode, codex, run = request["target"], [*options, "resume", request["thread"]], run + 1


def verify(manager, source, expected):
    if invoke(manager, "inspect", source)["sha256"] != expected:
        raise ValueError(f"package digest mismatch: {source.name}")


def shelve(source, destination):
    if not destination.is_dir():
        staged = destination.with_name(f".{destination.name}.new")
        shutil.rmtree(staged, ignore_errors=True)
        staged.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(source, staged, copy_function=link)
        staged.rename(destination)
    return destination


def attach_store(prefix, manager, store, installed, profile, retired_before, fresh):
    packages = support.mods_lock()["packages"]
    managed = prefix.name == "prefix" and prefix.parent.parent.name == "releases"
    sources = store / "sources"
    sources.mkdir(exist_ok=True)
    curated, catalog = support.catalog(json.loads((ROOT / "extensions/index.json").read_text()))
    for identifier in PACKAGES:
        package = packages[identifier]
        if identifier in curated:
            shelf = (shelve(prefix / "sources" / identifier, prefix.parents[2] / "catalog" / identifier / package["package_sha256"])
                     if managed else prefix / "sources" / identifier)
            catalog[identifier] = [{"version": package["version"], "integrity": package["package_sha256"],
                                    "source": {"kind": "local", "path": str(shelf)},
                                    "description": curated[identifier]["capability"],
                                    "support": curated[identifier]["support_status"]}]
    trusted, enabled = [], []
    for identifier, package in installed.items():
        target = sources / identifier
        if not target.is_dir():
            shutil.copytree(prefix / "sources" / identifier, target)
            trusted.append({"path": str(target), "sha256": package["sha256"], "capabilities": package["capabilities"]})
            if identifier in DEFAULT_ACTIVE and fresh:
                enabled.append(target)
    support.atomic_text(store / "package-index.json", json.dumps({"schema": 1, "packages": catalog}, indent=2) + "\n")
    granted = {Path(item["path"]).resolve(): item.get("capabilities")
               for item in invoke(manager, "selection-status", store)["selections"]}
    revoked = [identifier for identifier in PLATFORM_PACKAGES
               if not granted.get((sources / identifier).resolve())
               and all(item["path"] != str(sources / identifier) for item in trusted)]
    for item in trusted:
        verify(manager, Path(item["path"]), item["sha256"])
    if trusted:
        invoke(manager, "trust-all", store, json.dumps(trusted))
    for target in enabled:
        invoke(manager, "enable", store, target)
    sync_sources(manager, store, prefix / "sources", installed)
    keep_bundled_copies(manager, store)
    retire_packages(manager, store, profile, None if retired_before is None else {"retired": retired_before})
    refresh_kept_copies(manager, store, prefix / "sources", packages, installed)
    if revoked:
        invoke(manager, "trust-all", store, json.dumps([
            {"path": str(sources / identifier), "sha256": installed[identifier]["sha256"],
             "capabilities": installed[identifier]["capabilities"]} for identifier in revoked]))
    for identifier in revoked:
        invoke(manager, "enable", store, sources / identifier)
    for identifier in PLATFORM_PACKAGES:
        invoke(manager, "require", store, sources / identifier)
    for identifier in installed:
        verify(manager, sources / identifier, installed[identifier]["sha256"])


def store_sync(prefix, bin_dir, discard=False):
    record = load(prefix)
    pending = record.pop("store_pending", None)
    if pending is None:
        return {"synced": False}
    if not discard:
        _, manager = check(record, bin_dir)
        store = Path(record["store"])
        attach_store(prefix, manager, store, record["packages"], record["profile"], pending["retired"], False)
        record["changes"] = (record.get("changes") or {}) | update_catalog_copies(manager, store, support.mods_lock()["packages"])
    write(prefix, record)
    return {"synced": not discard, "changes": record.get("changes")}


def install(args):
    prefix, bin_dir, store = paths(args.prefix, args.bin_dir, args.store)
    if not support.host_target():
        raise ValueError(support.UNSUPPORTED)
    if prefix.exists() or any((bin_dir / name).exists() or (bin_dir / name).is_symlink() for name in LAUNCHERS):
        raise ValueError("managed prefix or launcher already exists")
    if store.exists() != args.attach_store:
        raise ValueError("use --attach-store for an existing mod store; omit it for a new store")
    if args.defer_store and not (args.attach_store and args.previous):
        raise ValueError("--defer-store needs --attach-store and --previous")
    upstream_lock = json.loads((ROOT / "upstream.lock.json").read_text())
    patch_lock = json.loads((ROOT / "runtime/patches/manifest.json").read_text())
    if support.digest(ROOT / patch_lock["patch"]["path"]) != patch_lock["patch"]["sha256"]:
        raise ValueError("active runtime patch hash mismatch")
    locked = support.mods_lock()
    if locked != mods_lock.build():
        raise ValueError("first-party mod lock differs from pinned sources")
    packages = locked["packages"]
    release = release_lock(upstream_lock, patch_lock, locked)
    binary = identity(args.binary)
    if binary["sha256"] != release["artifacts"]["codex"]["sha256"]:
        raise ValueError("Codex binary differs from the release lock")
    code_mode_host = Path(binary["path"]).parent / "codex-code-mode-host"
    if (not code_mode_host.is_file()
            or support.digest(code_mode_host) != release["artifacts"]["codex-code-mode-host"]["sha256"]):
        raise ValueError("code-mode host beside the Codex binary differs from the release lock")
    runner = Path(binary["path"]).parent / "omd-runner"
    if not runner.is_file() or support.digest(runner) != release["artifacts"]["omd-runner"]["sha256"]:
        raise ValueError("mod runner beside the Codex binary differs from the release lock")
    sandbox = Path(binary["path"]).parent / "omd-sandbox" if support.host_target() != support.MACOS_TARGET else None
    if sandbox and (not sandbox.is_file()
                    or support.digest(sandbox) != release["artifacts"].get("omd-sandbox", {}).get("sha256")):
        raise ValueError("sandbox helper beside the Codex binary differs from the release lock")
    manager = support.resolved(args.manager)
    node = support.resolved(args.node) if args.node else None
    if not manager.is_file() or not os.access(manager, os.X_OK):
        raise ValueError("mod manager executable is unavailable")
    if support.digest(manager) != release["artifacts"]["omd-mod"]["sha256"]:
        raise ValueError("mod manager differs from the release lock")
    author_archive = support.resolved(args.author_archive)
    if (not author_archive.is_file()
            or support.digest(author_archive) != release["artifacts"]["mod-api.tgz"]["sha256"]):
        raise ValueError("mod author archive differs from the release lock")
    fallback = shutil.which("codex", path=support.path_without(bin_dir))
    if not fallback:
        raise ValueError("no upstream Codex fallback resolves on PATH")
    fallback_id = identity(fallback)
    previous = load(support.resolved(args.previous)) if args.previous else None
    attached = (store / "mods.json").read_bytes() if args.attach_store else None
    bin_dir.mkdir(parents=True, exist_ok=True)
    prefix.mkdir(parents=True)
    managed = prefix.name == "prefix" and prefix.parent.parent.name == "releases"
    objects = prefix.parents[2] / "objects" if managed else None
    made_store = False
    made_launchers = []
    try:
        artifacts = prefix / "artifacts"
        artifacts.mkdir()
        for source, name in ((Path(binary["path"]), "codex"), (code_mode_host, "codex-code-mode-host"),
                             (runner, "omd-runner"), (manager, "omd-mod"), *([(sandbox, "omd-sandbox")] if sandbox else [])):
            shutil.copy2(source, artifacts / name)
        for command in (["codex", "--version"], ["codex-code-mode-host", "--help"], ["omd-runner"],
                        *([["omd-sandbox", "--status"]] if sandbox else [])):
            subprocess.run([artifacts / command[0], *command[1:]], stdin=subprocess.DEVNULL, capture_output=True, timeout=60,
                           check=True)
        author_root = prefix / "author"
        author_root.mkdir()
        with tarfile.open(author_archive, "r:gz") as archive:
            archive.extractall(author_root, filter="data")
        author_cli = author_root / "package/author/cli.mjs"
        if not author_cli.is_file():
            raise ValueError("packed mod author CLI is absent")
        author_files = {path.relative_to(prefix).as_posix(): support.digest(path)
                        for path in author_root.rglob("*") if path.is_file()}
        management_root = prefix / "management"
        management_files = {}
        for name in MANAGEMENT_FILES:
            management_files[name] = place(ROOT / name, management_root / name, objects)
        installed_manager = artifacts / "omd-mod"
        if not args.attach_store:
            store.parent.mkdir(parents=True, exist_ok=True)
            invoke(installed_manager, "init", store)
            made_store = True
        host = invoke(installed_manager, "status", store)
        if host["api"] != locked["mod_api"]:
            raise ValueError("mod store API does not match the source lock")
        installed = {}
        plugin_bundle = None
        tools = {}
        for name in HOST_TOOLS:
            source = support.resolved(getattr(args, name.replace("-", "_")))
            if not source.is_file() or not os.access(source, os.X_OK):
                raise ValueError(f"host tool binary is unavailable: {name}")
            if support.digest(source) != release["artifacts"][name]["sha256"]:
                raise ValueError(f"host tool differs from the release lock: {name}")
            target = artifacts / name
            shutil.copy2(source, target)
            tools[name] = stamped(target)
        tools["omd-mod"] = stamped(installed_manager)
        if args.profile == "full":
            plugin_bundle = copy_plugins(prefix / "bundles/oh-my-diff")
        routed = previous.get("providers", {}) if previous and previous["profile"] == args.profile else {}
        wanted = set(profile_packages(args.profile)) | {identifier for identifier in ROUTES.values() if identifier in routed}
        for identifier in PACKAGES:
            package = packages[identifier]
            for name in package["files"]:
                place(ROOT / package["source"] / name, prefix / "sources" / identifier / name, objects)
            if identifier in wanted:
                installed[identifier] = {"version": package["version"], "sha256": package["package_sha256"],
                                         "files": package["files"], "capabilities": package["capabilities"]}
        retired_before = (previous.get("store_pending") or previous).get("retired", []) if previous else None
        if not args.defer_store:
            attach_store(prefix, installed_manager, store, installed, args.profile, retired_before, not args.attach_store)
        home, sqlite = support.state_roots()
        record = {"schema": SCHEMA, "product": PRODUCT,
                  "installed_at": datetime.now(timezone.utc).isoformat(),
                  "prefix": str(prefix), "bin_dir": str(bin_dir), "store": str(store),
                  "profile": args.profile, "profile_label": PROFILE_LABELS[args.profile],
                  "version": release["version"], "mod_api": host["api"], "packages": installed,
                  "sources": {identifier: packages[identifier]["files"] for identifier in PACKAGES},
                  "plugin_bundle": plugin_bundle,
                  "binary": {**binary, **stamped(artifacts / "codex")},
                  "code_mode_host": stamped(artifacts / "codex-code-mode-host"),
                  "runner": stamped(artifacts / "omd-runner"),
                  **({"sandbox": stamped(artifacts / "omd-sandbox")} if sandbox else {}),
                  "manager": stamped(installed_manager),
                  "author": {"archive_sha256": support.digest(author_archive),
                             "node": str(node) if node else None, "files": author_files,
                             "stamps": {name: stamped(prefix / name) for name in author_files}},
                  "management": {"files": management_files,
                                 "stamps": {name: stamped(management_root / name) for name in management_files}},
                  "tools": tools,
                  "upstream_fallback": fallback_id,
                  "upstream_search_path": upstream_search_path(fallback_id["path"]),
                  "upstream_commit": upstream_lock["commit"],
                  "runtime_patch_sha256": patch_lock["patch"]["sha256"],
                  "shared_state": {"codex_home": str(home), "codex_sqlite_home": str(sqlite),
                                   "policy": "inherited unchanged; never removed by uninstall"},
                  "activation": {"selection": args.profile}, "retired": sorted(retired_packages(args.profile, previous)),
                  "default_active": sorted(set(DEFAULT_ACTIVE) & set(installed))}
        if previous:
            record["changes"] = update_changes(installed_manager, store, previous, record)
        if args.defer_store:
            record["store_pending"] = {"retired": retired_before}
        if managed:
            record["update"] = {"root": str(prefix.parents[2]), "installer": str(management_root / "install.sh"),
                                "python": sys.executable}
        if previous and previous["profile"] == args.profile:
            record["activation"]["selection"] = previous["activation"]["selection"]
            providers = {key: value for key, value in previous.get("providers", {}).items() if key in ROUTES.values()}
            if providers:
                record["providers"] = providers
        launcher = bin_dir / "codex"
        support.atomic_text(launcher, selected_text(record), 0o755)
        made_launchers.append(launcher)
        record["activation"]["sha256"] = support.digest(launcher)
        author_launcher = bin_dir / "omd-mod-author"
        support.atomic_text(author_launcher, author_launcher_text(node, author_cli), 0o755)
        made_launchers.append(author_launcher)
        record["author"]["launcher_sha256"] = support.digest(author_launcher)
        control_launcher = bin_dir / "omd-package"
        support.atomic_text(control_launcher,
                            f"#!/bin/sh\nexport PYTHONDONTWRITEBYTECODE=1 OMD_PACKAGE_CWD=\"$PWD\"\n"
                            f"cd {shlex.quote(str(management_root))} || exit 1\n"
                            f"for python in {shlex.quote(sys.executable)} python3.14 python3.13 python3.12 python3; do\n"
                            "  command -v \"$python\" >/dev/null 2>&1 && \"$python\" -c 'import sys; raise SystemExit(sys.version_info < (3, 12))' 2>/dev/null && break\n"
                            "done\n"
                            f"exec \"$python\" -m scripts.profiles "
                            f"--prefix {shlex.quote(str(prefix))} --bin-dir {shlex.quote(str(bin_dir))} \"$@\"\n",
                            0o755)
        made_launchers.append(control_launcher)
        record["management"]["launcher_sha256"] = support.digest(control_launcher)
        for name, details in tools.items():
            tool_launcher = bin_dir / name
            launcher_text = (omd_text(record, details["installed_path"], control_launcher) if name == "omd"
                             else f"#!/bin/sh\nexec {shlex.quote(details['installed_path'])} \"$@\"\n")
            support.atomic_text(tool_launcher, launcher_text, 0o755)
            made_launchers.append(tool_launcher)
            details["launcher_sha256"] = support.digest(tool_launcher)
        record["launcher_stamps"] = {name: stamped(bin_dir / name) for name in launchers(record)}
        write(prefix, record)
        result = status(prefix, bin_dir)
        failed = [(package["id"], package["error"]) for package in result["packages"] if package["error"]]
        if failed:
            raise ValueError(f"first-party mod failed to load during installation: {failed}")
        if previous and not args.defer_store:
            record["changes"] |= update_catalog_copies(installed_manager, store, packages)
            write(prefix, record)
        if managed:
            deduplicate(prefix.parents[2])
        return result
    except BaseException:
        for launcher in made_launchers:
            if launcher.is_file() and not launcher.is_symlink():
                launcher.unlink()
        shutil.rmtree(prefix, ignore_errors=True)
        if made_store:
            shutil.rmtree(store, ignore_errors=True)
        if attached is not None:
            (store / "mods.json").write_bytes(attached)
        raise


def register_plugins(prefix, bin_dir):
    record = load(prefix)
    binary, _ = check(record, bin_dir)
    bundle = record.get("plugin_bundle")
    if not bundle:
        raise ValueError("OMD Core stages no plugins; install --profile full first")
    root = Path(bundle["marketplace"])
    link = prefix.parents[2] / "current"
    source = link / prefix.name / root.relative_to(prefix) if support.resolved(link) == prefix.parent else root
    name = json.loads((root / ".agents/plugins/marketplace.json").read_text())["name"]
    home = Path(record["shared_state"]["codex_home"])
    config = home / "config.toml"
    env = {**os.environ, "CODEX_HOME": str(home)}

    def configured():
        entry = tomllib.loads(config.read_text()).get("marketplaces", {}).get(name) if config.is_file() else None
        return entry.get("source") if isinstance(entry, dict) else None

    if configured() != str(source):
        home.mkdir(mode=0o700, parents=True, exist_ok=True)
        if configured() is not None:
            support.run([binary, "plugin", "marketplace", "remove", name], env=env)
        support.run([binary, "plugin", "marketplace", "add", source], env=env)
        text = config.read_text()
        written = f"source = {json.dumps(str(support.resolved(source)))}"
        if text.count(written) != 1:
            raise ValueError(f"Codex did not record marketplace {name} as expected")
        support.atomic_text(config, text.replace(written, f"source = {json.dumps(str(source))}"),
                            config.stat().st_mode & 0o777)
        if configured() != str(source):
            raise ValueError(f"Codex marketplace {name} source was not recorded")
    return {"marketplace": name, "source": str(source), "plugins": bundle["plugins"],
            "next": f"codex plugin add PLUGIN@{name}"}


def plugin_mod(prefix, bin_dir, action, plugin):
    record = load(prefix)
    binary, manager = check(record, bin_dir)
    bundle = record.get("plugin_bundle")
    if not bundle:
        raise ValueError("OMD Core stages no plugins; install --profile full first")
    name, _, marketplace = plugin.partition("@")
    marketplace = marketplace or json.loads((Path(bundle["marketplace"]) / ".agents/plugins/marketplace.json").read_text())["name"]
    home = Path(record["shared_state"]["codex_home"])
    listed = json.loads(support.output([binary, "plugin", "list", "--json", "--marketplace", marketplace],
                                       env={**os.environ, "CODEX_HOME": str(home)}))
    version = next((item["version"] for item in listed.get("installed", []) if item.get("pluginId") == f"{name}@{marketplace}"), None)
    if version is None:
        raise ValueError(f"{name}@{marketplace} is not added; run `codex plugin add {name}@{marketplace}` first")
    component = invoke(manager, "plugin-component", home / "plugins/cache" / marketplace / name / version)["component"]
    identifier = json.loads((Path(component) / "mod.json").read_text())["id"]
    omd, store = record["tools"]["omd"]["installed_path"], record["store"]
    if action == "enable":
        support.run([omd, "install", component, "--store", store], capture=False)
    support.run([omd, "mods", action, identifier, "--store", store], capture=False)


def purge_accounts(record):
    stores = [Path(record["store"])]
    if update := record.get("update"):
        root = support.resolved(update["root"])
        if support.resolved(record["prefix"]).parents[2] != root:
            raise ValueError("managed installation root changed")
        directory = root / "stores"
        stores = list(directory.iterdir()) if directory.is_dir() and not directory.is_symlink() else []
    accounts = []
    for store in stores:
        directory = store / "routes/claude/accounts"
        if not directory.is_dir() or directory.resolve() != directory:
            continue
        accounts.extend(path for path in sorted(directory.iterdir()) if path.is_dir() and not path.is_symlink()
                        and re.fullmatch(r"[a-z][a-z0-9_-]{0,23}", path.name) and path.name not in ("default", "api"))
    claude = shutil.which("claude") if accounts else None
    if accounts and not claude:
        raise ValueError("Claude CLI is required to sign out OMD's isolated accounts; install claude and retry --purge")
    env = {name: value for name, value in os.environ.items() if not name.startswith(("ANTHROPIC_", "CLAUDE_"))}
    for account in accounts:
        try:
            result = subprocess.run([claude, "auth", "logout"], env={**env, "CLAUDE_CONFIG_DIR": str(account)},
                                    capture_output=True, text=True, timeout=10)
        except (OSError, subprocess.TimeoutExpired) as error:
            raise ValueError(f"Could not sign out OMD Claude account {account.name}; its store is kept for retry") from error
        if result.returncode:
            raise ValueError(f"Could not sign out OMD Claude account {account.name}; its store is kept for retry")
    if CURSOR_DATA.is_symlink():
        CURSOR_DATA.unlink()
    elif CURSOR_DATA.exists():
        info = CURSOR_DATA.stat()
        if not CURSOR_DATA.is_dir() or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError(f"Cursor's OMD data directory is not private to this user: {CURSOR_DATA}")
        shutil.rmtree(CURSOR_DATA)
    return {"signed_out_claude_accounts": len(accounts)}


def uninstall(prefix, bin_dir, purge=False):
    journal = prefix / UNINSTALL_JOURNAL
    resuming = journal.is_file()
    record = json.loads(journal.read_text()) if resuming else load(prefix)
    if not resuming:
        check(record, bin_dir)
    purge = purge or record.get("purge_mod_store", False)
    if purge:
        if record.get("update"):
            raise ValueError("use omd uninstall --purge to remove all managed installations and their stores")
        _, _, store = paths(prefix, bin_dir, record["store"])
        shared = [support.resolved(record["shared_state"][key]) for key in ("codex_home", "codex_sqlite_home")
                  if record["shared_state"].get(key)]
        if any(support.within(store, state) or support.within(state, store) for state in shared):
            raise ValueError("mod store must be separate from shared Codex state")
        record = {**record, "purge_mod_store": True}
    managed = {prefix / "install.json", journal, Path(record["binary"]["installed_path"]),
               Path(record["code_mode_host"]["installed_path"]),
               Path(record["runner"]["installed_path"]),
               Path(record["manager"]["installed_path"])}
    if "sandbox" in record:
        managed.add(Path(record["sandbox"]["installed_path"]))
    managed.update(Path(details["installed_path"]) for details in record.get("tools", {}).values())
    managed.update(prefix / name for name in record["author"]["files"])
    managed.update(prefix / "management" / name for name in record["management"]["files"])
    managed.update(prefix / "sources" / identifier / name
                   for identifier, files in record["sources"].items() for name in files)
    managed.update(path for root in (prefix / "mods-previous", prefix / ".mods-previous.new", *(prefix / "sources").glob(".*"))
                   for path in root.rglob("*") if path.is_file())
    managed.update(path for path in (prefix / MODS_MARKER,) if path.is_file())
    bundle = record.get("plugin_bundle")
    if bundle:
        root = Path(bundle["marketplace"])
        managed.add(root / ".agents/plugins/marketplace.json")
        managed.update(root / name for name in bundle["files"])
    actual = {path for path in prefix.rglob("*") if (path.is_file() or path.is_symlink())
              and path.name != ".DS_Store" and "__pycache__" not in path.relative_to(prefix).parts}
    if stray := sorted(actual - managed):
        raise ValueError(f"installation prefix contains unmanaged files; move them before uninstall: {', '.join(map(str, stray))}")
    if not resuming and (absent := sorted(managed - {journal} - actual)):
        raise ValueError(f"installation prefix is missing managed files: {', '.join(map(str, absent))}")
    if resuming:
        return removed(prefix, bin_dir, record)
    found = shutil.which("codex", path=support.path_without(bin_dir))
    if not found:
        raise ValueError("no upstream codex remains on PATH; refusing to remove the launcher")
    support.binary_identity(found)
    if purge:
        purge_accounts(record)
    plugins = remove_plugins(record, prefix)
    record = {**record, "upstream": str(support.resolved(found))}
    support.atomic_text(journal, json.dumps(record))
    return removed(prefix, bin_dir, record) | ({"removed_plugins": plugins} if plugins else {})


def remove_plugins(record, prefix):
    home = Path(record["shared_state"]["codex_home"])
    config = home / "config.toml"
    env = {**os.environ, "CODEX_HOME": str(home)}

    def ours():
        settings = tomllib.loads(config.read_text()) if config.is_file() else {}
        names = [name for name, details in settings.get("marketplaces", {}).items()
                 if isinstance(details, dict) and isinstance(details.get("source"), str)
                 and support.within(support.resolved(details["source"]), prefix)]
        return names, [plugin for plugin in settings.get("plugins", {}) if plugin.rsplit("@", 1)[-1] in names]

    names, plugins = ours()
    for plugin in plugins:
        support.run([record["binary"]["installed_path"], "plugin", "remove", plugin], env=env)
    for name in names:
        support.run([record["binary"]["installed_path"], "plugin", "marketplace", "remove", name], env=env)
    if any(ours()):
        raise ValueError("Codex still lists OMD plugins from this installation; remove them with codex plugin remove")
    return plugins


def removed(prefix, bin_dir, record):
    journal = prefix / UNINSTALL_JOURNAL
    profile = drop_namespace_profile(prefix, record)
    shared = not profile and "sandbox" in record and APPARMOR_PROFILE.is_file()
    for name, expected in launchers(record).items():
        if ours(bin_dir / name, expected):
            (bin_dir / name).unlink()
    if record.get("purge_mod_store"):
        store = Path(record["store"])
        if store.is_symlink():
            store.unlink()
        elif store.exists():
            shutil.rmtree(store)
    for path in prefix.iterdir():
        if path.is_dir() and not path.is_symlink():
            shutil.rmtree(path)
        elif path != journal:
            path.unlink()
    journal.unlink()
    prefix.rmdir()
    left = remove_namespace_profile() if profile else namespace_removal() if shared else None
    return {"uninstalled": True, "purged_mod_store" if record.get("purge_mod_store") else "preserved_mod_store": record["store"],
            **({"sandbox_profile_left": left} if left else {"sandbox_profile_removed": profile} if profile else {}),
            "shared_state": record["shared_state"], "upstream": record["upstream"],
            **({} if record.get("purge_mod_store") else {"purge_option": "omd uninstall --purge removes OMD mod data and saved sign-ins too"})}


def main():
    parser = argparse.ArgumentParser(prog="omd-package", description="Install, inspect and switch the OMD Core and OMD+ profiles")
    parser.add_argument("--prefix", type=Path, required=True, help=argparse.SUPPRESS)
    parser.add_argument("--bin-dir", type=Path, required=True, help=argparse.SUPPRESS)
    commands = parser.add_subparsers(dest="command", required=True, metavar="COMMAND")
    install_parser = commands.add_parser("install", help="install a profile (used by install.sh)")
    install_parser.add_argument("--profile", choices=PROFILE_LABELS, required=True,
                                help="platform: OMD Core; full: OMD+")
    install_parser.add_argument("--binary", type=Path, required=True)
    install_parser.add_argument("--manager", type=Path, required=True)
    for name in HOST_TOOLS:
        install_parser.add_argument(f"--{name}", type=Path, required=True)
    install_parser.add_argument("--author-archive", type=Path, required=True)
    install_parser.add_argument("--node", type=Path, help="Node.js for omd-mod-author and route setup (default: node on PATH)")
    install_parser.add_argument("--store", type=Path, required=True)
    install_parser.add_argument("--attach-store", action="store_true")
    install_parser.add_argument("--previous", type=Path, help="prefix of the installation this one replaces")
    install_parser.add_argument("--defer-store", action="store_true",
                                help="leave the attached mod store unchanged and record its update for store-sync (used by install.sh)")
    store_sync_parser = commands.add_parser("store-sync", help="apply the mod store update an install deferred (used by install.sh)")
    store_sync_parser.add_argument("--discard", action="store_true", help="drop the deferred update without applying it")
    reconcile_parser = commands.add_parser("reconcile", help="restore this installation's first-party mod sources in its store (used by install.sh)")
    align_parser = commands.add_parser("catalog-align", help="move catalog-installed first-party mods to another installation's versions (used by install.sh)")
    align_parser.add_argument("--to", type=Path, required=True)
    reconcile_parser.add_argument("--summary", action="store_true", help="print one line instead of JSON (used by the codex launcher)")
    commands.add_parser("purge-accounts", help="sign out isolated accounts before uninstall (used by install.sh)")
    mods_parser = commands.add_parser("mods-update", help="apply a verified first-party mod bundle (used by install.sh)")
    mods_parser.add_argument("--bundle", type=Path, required=True)
    mods_parser.add_argument("--serial", type=int, required=True)
    commands.add_parser("mods-rollback", help="undo the last first-party mod bundle (used by install.sh)")
    status_parser = commands.add_parser("status", help="show the installed profile and its mods")
    status_parser.add_argument("--json", action="store_true", help="print the full status as JSON")
    activate_parser = commands.add_parser("activate", help="turn the installed profile's mods back on, or run codex without mods (direct)")
    activate_parser.add_argument("selection", choices=("platform", "full", "direct"),
                                 help="the installed profile (platform: OMD Core; full: OMD+) or direct; "
                                      "switching profiles needs the install command with --profile")
    activate_parser.add_argument("--json", action="store_true", help="print the full status as JSON")
    mod_parser = commands.add_parser("mod", help="enable or disable one profile mod")
    mod_parser.add_argument("action", choices=("enable", "disable"))
    mod_parser.add_argument("identifier", choices=PACKAGES)
    mod_parser.add_argument("--json", action="store_true", help="print the full status as JSON")
    for name in ROUTES:
        route_parser = commands.add_parser(name, help=f"set up or launch the opt-in {name} route")
        route_parser.add_argument("--setup", action="store_true")
        route_parser.add_argument("--model", help="model slug or family shortcut")
        for flag in ("add", "remove", "credential", "protocol", "url", "upstream-model", "window", "max-output", "paid", "allowance"):
            route_parser.add_argument(f"--{flag}")
        route_parser.add_argument("--reasoning", action="store_true")
        route_parser.add_argument("--cache-control", action="store_true")
        route_parser.add_argument("--text-only", action="store_true")
        route_parser.add_argument("codex", nargs=argparse.REMAINDER, help="arguments passed to codex")
    mini_parser = commands.add_parser("mini", help="launch the scrollback-first mini interface (omd mini)")
    mini_parser.add_argument("codex", nargs=argparse.REMAINDER, help="arguments passed to codex")
    contract_parser = commands.add_parser("contract", help="list, show or select the workflow contract for this repository")
    contract_parser.add_argument("action", choices=("list", "status", "plan", "select", "clear"))
    contract_parser.add_argument("contract", nargs="?", help="ID@VERSION for plan and select")
    commands.add_parser("plugins", help="add the OMD+ plugin marketplace to Codex at a path that survives updates")
    sandbox_parser = commands.add_parser("sandbox", help="Linux: let the sandbox helper create user namespaces under AppArmor (uses sudo)")
    sandbox_parser.add_argument("action", choices=("enable-namespaces", "disable-namespaces"))
    sandbox_parser.add_argument("--yes", action="store_true", help="run the commands without asking")
    doctor_parser = commands.add_parser("doctor", help="check this installation, then run codex doctor (omd doctor)")
    doctor_parser.add_argument("--json", action="store_true", help="print both reports as JSON; other flags go to codex doctor")
    plugin_mod_parser = commands.add_parser("plugin-mod", help="review and turn on, or turn off, the mod component of a plugin you added")
    plugin_mod_parser.add_argument("action", choices=("enable", "disable"))
    plugin_mod_parser.add_argument("plugin", metavar="PLUGIN[@MARKETPLACE]", help="marketplace defaults to oh-my-diff")
    uninstall_parser = commands.add_parser("uninstall", help="remove this installation and its launchers")
    uninstall_parser.add_argument("--json", action="store_true", help="print the result as JSON")
    removal = uninstall_parser.add_mutually_exclusive_group()
    removal.add_argument("--keep-broker", action="store_true", help=argparse.SUPPRESS)
    removal.add_argument("--purge", action="store_true", help="also remove this installation's mod data and saved sign-ins; Codex data stays")
    args, extra = parser.parse_known_args()
    if extra and args.command != "doctor":
        parser.error(f"unrecognized arguments: {' '.join(extra)}")
    os.chdir(os.environ.pop("OMD_PACKAGE_CWD", "."))
    prefix, bin_dir = support.validate_locations(args.prefix, args.bin_dir)
    if args.command == "install":
        result = install(args)
    elif args.command == "status":
        result = status(prefix, bin_dir)
        if not args.json:
            print(status_summary(result))
            return
    elif args.command == "reconcile":
        result = reconcile(prefix, bin_dir)
        if args.summary:
            others = result.get("not_restored")
            print("Oh My Diff restored your mod choices after the reset."
                  + (f" Turn these back on in /mods: {', '.join(others)}." if others else ""))
            return
    elif args.command == "store-sync":
        result = store_sync(prefix, bin_dir, args.discard)
    elif args.command == "catalog-align":
        target = load(args.to)
        result = align_catalog(args.to, Path(target["manager"]["installed_path"]), Path(target["store"]))
    elif args.command == "purge-accounts":
        record = load(prefix)
        check(record, bin_dir)
        result = purge_accounts(record)
    elif args.command == "mods-update":
        result = update_mods(prefix, bin_dir, args.bundle.resolve(), args.serial)
    elif args.command == "mods-rollback":
        result = rollback_mods(prefix, bin_dir)
    elif args.command == "activate":
        result = activate(prefix, bin_dir, args.selection)
        if not args.json:
            print(activation_summary(result))
            return
    elif args.command == "mod":
        result = select_mod(prefix, bin_dir, args.identifier, args.action == "enable")
        if not args.json:
            print(f"{args.identifier} is {args.action}d.")
            return
    elif args.command in ROUTES:
        result = route(prefix, bin_dir, args.command, args)
    elif args.command == "mini":
        raise SystemExit(mini(prefix, bin_dir, args.codex[1:] if args.codex[:1] == ["--"] else args.codex))
    elif args.command == "contract":
        result = contract(prefix, args.action, args.contract)
    elif args.command == "plugins":
        result = register_plugins(prefix, bin_dir)
    elif args.command == "sandbox":
        result = sandbox_namespaces(prefix, args.action == "enable-namespaces", args.yes)
        print(f"AppArmor profile {result['profile']} is " + ("installed." if result["installed"] else "removed."))
        return
    elif args.command == "doctor":
        raise SystemExit(doctor(prefix, bin_dir, extra, args.json))
    elif args.command == "plugin-mod":
        plugin_mod(prefix, bin_dir, args.action, args.plugin)
        return
    else:
        result = uninstall(prefix, bin_dir, args.purge)
        if not args.json:
            print(uninstall_summary(result))
            return
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except Damaged as error:
        print(error, file=sys.stderr)
        raise SystemExit(DAMAGED_EXIT) from error
    except (OSError, RuntimeError, ValueError) as error:
        raise SystemExit(str(error)) from error
