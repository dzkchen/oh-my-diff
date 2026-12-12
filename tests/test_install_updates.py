import argparse
import contextlib
import errno
import importlib.util
import io
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import types
import urllib.error
import unittest
from unittest.mock import patch

from scripts import install_support

ROOT = Path(__file__).resolve().parents[1]
MACOS = "aarch64-apple-darwin"
LINUX_X86 = "x86_64-unknown-linux-musl"
LINUX_ARM = "aarch64-unknown-linux-musl"


def signing_key(directory):
    Path(directory).mkdir(exist_ok=True)
    key = Path(directory) / "release-key"
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", key], check=True)
    return key, key.with_suffix(".pub").read_text().strip()


def signed(key, path, body, namespace="oh-my-diff-release"):
    path.parent.mkdir(exist_ok=True)
    path.write_bytes(body)
    path.with_name(path.name + ".sig").unlink(missing_ok=True)
    subprocess.run(["ssh-keygen", "-Y", "sign", "-q", "-f", key, "-n", namespace, path], check=True)
    return path


def installer():
    spec = importlib.util.spec_from_file_location("omd_installer", ROOT / "scripts/omd_installer.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def release(version, prerelease=False, host=MACOS, **manifest):
    name = f"oh-my-diff-{version}.tar.xz" if host == MACOS else f"oh-my-diff-{version}-{host}.tar.xz"
    document = "omd-release.json" if host == MACOS else f"omd-release-{host}.json"
    return {"tag_name": f"v{version}", "draft": False, "prerelease": prerelease, "body": f"notes {version}",
            "html_url": f"https://example.test/{version}", "assets": [
                {"name": document, "browser_download_url": f"https://example.test/{version}/{document}"},
                {"name": document + ".sig", "browser_download_url": f"https://example.test/{version}/{document}.sig"},
                {"name": name, "browser_download_url": f"https://example.test/{version}/{name}",
                 "digest": f"sha256:{manifest.get('sha256', 'a' * 64)}"}],
            "manifest": {"schema": 1, "version": version, "target": host, "upstream_tag": "rust-v0.162.0",
                         "mod_api": "1.0.0", "node": "24.18.0", "archive": name, "sha256": "a" * 64,
                         "artifacts": {"codex": "c" * 64}, **manifest}}


def mods(serial, omd="0.1.0", **manifest):
    name = f"omd-mods-{omd}-{serial}.tar.xz"
    base = f"https://example.test/mods-{omd}-{serial}"
    return {"tag_name": f"mods-{omd}-{serial}", "draft": False, "body": f"mods {serial}", "html_url": base, "assets": [
                {"name": "omd-mods.json", "browser_download_url": f"{base}/omd-mods.json"},
                {"name": "omd-mods.json.sig", "browser_download_url": f"{base}/omd-mods.json.sig"},
                {"name": name, "browser_download_url": f"{base}/{name}", "digest": f"sha256:{'b' * 64}"}],
            "manifest": {"schema": 1, "omd": omd, "serial": serial, "commit": "c" * 40, "mod_api": "1.0.0", "archive": name,
                         "sha256": "b" * 64, "packages": {"omd_btw": "1" * 64, "omd_new": "2" * 64}, **manifest}}


class UpdateSelection(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.keys = tempfile.TemporaryDirectory(prefix="omd-release-keys-")
        cls.key, cls.public = signing_key(Path(cls.keys.name) / "release")
        cls.forger = signing_key(Path(cls.keys.name) / "forger")[0]
        cls.successor, cls.successor_public = signing_key(Path(cls.keys.name) / "successor")

    @classmethod
    def tearDownClass(cls):
        cls.keys.cleanup()

    def setUp(self):
        self.module = installer()
        self.temporary = tempfile.TemporaryDirectory(prefix="omd-update-test-", dir=install_support.scratch_root())
        self.root = Path(self.temporary.name).resolve()
        self.current = self.root / "releases" / ("0" * 32)
        store = self.root / "stores/platform"
        (store / "sources/omd_update").mkdir(parents=True)
        shutil.copy2(ROOT / "mods/first-party/omd_update/mod.json", store / "sources/omd_update/mod.json")
        self.settings = {}
        self.enabled = True
        self.write_settings()
        (self.current / "prefix").mkdir(parents=True)
        (self.root / "current").symlink_to(self.current)
        (self.current / "receipt.json").write_text(json.dumps({"schema": 1, "generation": self.current.name, "profile": "platform",
                                                               "releases_url": "https://localhost/releases"}))
        (self.current / "prefix/install.json").write_text(json.dumps({"version": "0.1.0", "mod_api": "1.0.0", "store": str(store), "packages": {},
                                                                      "author": {"node": "/usr/bin/true"}}))
        self.published = []
        self.mods_namespace = self.module.MODS_NAMESPACE
        self.module.RELEASE_KEYS = (self.public,)
        self.signing = self.key
        self.module.fetch_json = self.fetch
        self.module.fetch_bytes = self.fetch_bytes
        self.module.user_mods = lambda record, store, mod_api: []
        self.module.node_binary = lambda *arguments: Path("/usr/bin/true")
        self.module.upstream_binary = self.upstream
        self.pin(MACOS)
        self.home = Path(tempfile.mkdtemp(prefix="omd-home-", dir=install_support.scratch_root())).resolve()
        self.addCleanup(shutil.rmtree, self.home, True)
        patch.dict(os.environ, {"HOME": str(self.home)}).start()
        self.addCleanup(patch.stopall)
        for name in ("SHELL", "ZDOTDIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_BIN_HOME", "XDG_CACHE_HOME"):
            os.environ.pop(name, None)

    def tearDown(self):
        self.temporary.cleanup()

    def pin(self, target):
        patch.object(self.module, "host_target", return_value=target).start()

    def write_settings(self):
        store = self.root / "stores/platform"
        (store / "mods.json").write_text(json.dumps({"mods": [{"path": str(store / "sources/omd_update"), "enabled": self.enabled, "settings": self.settings}]}))

    def upstream(self, args, current, minor=None):
        if minor and minor != "0.162":
            raise ValueError(f"upstream Codex {minor}.x is required; found codex-cli 0.162.0")
        return {"path": "/usr/bin/true", "version": "codex-cli 0.162.0"}

    def fetch(self, url, limit):
        if url == "https://localhost/releases":
            if isinstance(self.published, Exception):
                raise self.published
            return [{key: value for key, value in item.items() if key != "manifest"} for item in self.published]
        self.fail(f"unexpected metadata fetch: {url}")

    def fetch_bytes(self, url, limit):
        manifest = url.removesuffix(".sig")
        body = json.dumps(next(item["manifest"] for item in self.published
                               if manifest == item["assets"][0]["browser_download_url"])).encode()
        if url == manifest:
            return body
        namespace = self.mods_namespace if manifest.endswith("/omd-mods.json") else self.module.SIGNING_NAMESPACE
        return signed(self.signing, Path(self.keys.name) / "manifest.json", body, namespace).with_suffix(".json.sig").read_bytes()

    def check(self, **settings):
        self.settings = settings
        self.write_settings()
        return self.module.check(types.SimpleNamespace(), self.root, self.current)

    def test_required_upstream_minor_matches_the_pin_and_the_docs(self):
        minor = json.loads((ROOT / "upstream.lock.json").read_text())["tag"].removeprefix("rust-v").rsplit(".", 1)[0]
        self.assertEqual(installer().UPSTREAM_MINOR, minor)
        for name in ("README.md", "docs/install.md", "docs/support.md", "docs/troubleshooting.md", "docs/commands.md"):
            text = (ROOT / name).read_text()
            self.assertEqual(set(re.findall(r"Codex `?(\d+\.\d+)|codex@(\d+\.\d+)", text)) - {(minor, ""), ("", minor)}, set(), name)
        self.assertIn(f"npm install -g @openai/codex@{minor}", (ROOT / "docs/install.md").read_text())

    def test_versions_order_by_semantic_precedence(self):
        ordered = ["0.1.0-alpha.1", "0.1.0-alpha.2", "0.1.0-alpha.10", "0.1.0-beta", "0.1.0", "0.1.1", "0.10.0"]
        self.assertEqual(sorted(reversed(ordered), key=self.module.version_key), ordered)
        self.assertIsNone(self.module.version_key("v1.0"))

    def test_nightly_is_explicit_and_cached_nightlies_follow_channel_changes(self):
        self.published = [release("0.1.0-nightly.20261009070000.100.1", prerelease=True),
                          release("0.1.0-nightly.20261008070000.99.1", prerelease=True),
                          release("0.2.0-rc.1", prerelease=True), release("0.1.1")]
        self.assertEqual(self.check()["available"]["version"], "0.1.1")
        self.assertEqual(self.check(channel="nightly")["available"]["version"], "0.1.0-nightly.20261009070000.100.1")

    def test_install_keeps_saved_channel_and_explicit_stable_replaces_it(self):
        self.published = [release("0.1.0-nightly.20261008070000.99.1", prerelease=True), release("0.1.1")]
        self.settings = {"channel": "nightly"}
        self.write_settings()
        for channel, selected, saved in ((None, "nightly", []), ("stable", "stable", [("channel", "stable")])):
            with self.subTest(channel=channel):
                args = types.SimpleNamespace(asset_url=None, asset_sha256=None, releases_url="https://localhost/releases",
                                             channel=channel, session=None, json=True, bin_dir=self.root / "bin")
                with patch.object(self.module, "profile_choice", return_value="platform"), \
                        patch.object(self.module, "path_plan", return_value={"shadowing": None, "profile": None, "write": False, "present": False}), \
                        patch.object(self.module, "refuse_sessions"), patch.object(self.module, "download", return_value=0) as download, \
                        patch.object(self.module, "transaction", return_value={}), patch.object(self.module, "set_policy") as policy, \
                        patch("builtins.print"):
                    self.module.install(args, self.root, self.current)
                expected = self.published[0 if selected == "nightly" else 1]
                self.assertEqual(download.call_args.args[0], expected["assets"][-1]["browser_download_url"])
                self.assertEqual([call.args[-2:] for call in policy.call_args_list], saved)

    def test_channel_changes_reject_older_bases_and_allow_same_base_transitions(self):
        for channel, candidate, installed, expected in (
                ("nightly", "0.1.0-nightly.20261008.99.1", "0.2.0", False),
                ("nightly", "0.2.0-nightly.20261008.99.1", "0.2.0", True),
                ("prerelease", "0.2.0-rc.1", "0.2.0-nightly.20261008.99.1", True),
                ("prerelease", "0.1.0-rc.1", "0.2.0-nightly.20261008.99.1", False),
                ("stable", "0.2.0", "0.2.0-nightly.20261008.99.1", True),
                ("nightly", "0.2.0-nightly.20261008.99.1", "0.2.0-nightly.20261009.100.1", False)):
            with self.subTest(channel=channel, candidate=candidate, installed=installed):
                self.assertEqual(self.module.eligible({"channel": channel},
                                                     {"version": candidate, "prerelease": "-" in candidate}, installed), expected)

    def test_old_pins_and_beta_releases_are_not_hidden_by_stable_or_nightly_history(self):
        url = "https://api.github.com/repos/example/omd/releases?per_page=20"
        versions = ["0.3.0-rc.1", "0.2.0", "0.1.0"]
        refs = [{"ref": f"refs/tags/v0.4.0-nightly.20261008.{number}.1"} for number in range(300)]
        refs += [{"ref": f"refs/tags/v{version}"} for version in versions]
        def fetch(address, limit):
            if "/git/matching-refs/" in address:
                return refs
            if "/releases/tags/" in address:
                version = address.rsplit("/v", 1)[1]
                if version == "0.9.9":
                    raise urllib.error.HTTPError(address, 404, "not found", {}, None)
                return release(version, prerelease="-" in version)
            self.fail(f"unexpected history scan: {address}")
        with patch.object(self.module, "fetch_json", side_effect=fetch) as fetched:
            self.assertEqual([item["version"] for item in self.module.releases(url, channel="prerelease")], versions)
            self.assertEqual(fetched.call_count, 4)
            fetched.reset_mock()
            self.assertEqual(next(self.module.releases(url, channel="prerelease"))["version"], versions[0])
            self.assertEqual(fetched.call_count, 2)
            fetched.reset_mock()
            self.assertEqual(next(self.module.releases(url, pin="0.1.0"))["version"], "0.1.0")
            self.assertEqual(fetched.call_count, 1)
            self.assertEqual(list(self.module.releases(url, pin="0.9.9")), [])
            with self.assertRaisesRegex(ValueError, "pinned version is malformed"):
                list(self.module.releases(url, pin="bad pin"))

    def test_unpublished_newer_tags_do_not_hide_an_older_release_or_mod_bundle(self):
        url = "https://api.github.com/repos/example/omd/releases"
        refs = [{"ref": f"refs/tags/v0.{minor}.0"} for minor in range(1, 8)] + [{"ref": f"refs/tags/mods-0.1.0-{serial}"} for serial in range(2, 9)]
        def fetch(address, limit):
            if "/git/matching-refs/tags/" in address:
                prefix = address.rsplit("/tags/", 1)[1]
                return [item for item in refs if item["ref"].startswith("refs/tags/" + prefix)]
            if address.endswith("/tags/v0.1.0"):
                return release("0.1.0")
            if address.endswith("/tags/mods-0.1.0-2"):
                return {key: value for key, value in mods(2).items() if key != "manifest"}
            raise urllib.error.HTTPError(address, 404, "not found", {}, None)
        self.published = [mods(2)]
        with patch.object(self.module, "fetch_json", side_effect=fetch):
            self.assertEqual([item["version"] for item in self.module.releases(url)], ["0.1.0"])
            self.assertEqual(self.module.mod_bundle(url, "0.1.0")["serial"], 2)

    def test_installer_accepts_the_pinned_upstream_minor(self):
        module = installer()
        version = json.loads((ROOT / "upstream.lock.json").read_text())["tag"].removeprefix("rust-v")
        major, minor, _ = map(int, version.split("."))
        codex = self.root / "codex"
        args = types.SimpleNamespace(upstream=codex, bin_dir=self.root / "bin", root=self.root / "omd")
        for candidate, accepted in ((version, True), (f"{major}.{minor}.99", True),
                                    (f"{major}.{minor - 1}.0", False), (f"{major}.{minor + 1}.0", False)):
            with self.subTest(version=candidate):
                codex.write_text(f"#!/bin/sh\nprintf '%s\\n' 'codex-cli {candidate}'\n")
                codex.chmod(0o755)
                if accepted:
                    self.assertEqual(module.upstream_binary(args, None, module.UPSTREAM_MINOR)["version"],
                                     f"codex-cli {candidate}")
                else:
                    with self.assertRaisesRegex(ValueError, f"npm install -g @openai/codex@{module.UPSTREAM_MINOR}"):
                        module.upstream_binary(args, None, module.UPSTREAM_MINOR)

    def test_upstream_accepts_the_npm_layout_and_refuses_the_omd_launcher(self):
        module = installer()
        version = json.loads((ROOT / "upstream.lock.json").read_text())["tag"].removeprefix("rust-v")
        script = self.root / "lib/node_modules/@openai/codex/bin/codex.js"
        launcher = self.root / "omd/releases" / ("1" * 32) / "bin/codex"
        for path in (script, launcher):
            path.parent.mkdir(parents=True)
            path.write_text(f"#!/bin/sh\nprintf '%s\\n' 'codex-cli {version}'\n")
            path.chmod(0o755)
        npm, bin_dir = self.root / "npm-bin", self.root / "bin"
        for directory, target in ((npm, script), (bin_dir, launcher)):
            directory.mkdir()
            (directory / "codex").symlink_to(target)
        args = types.SimpleNamespace(upstream=npm / "codex", bin_dir=bin_dir, root=self.root / "omd")
        self.assertEqual(module.upstream_binary(args, None, module.UPSTREAM_MINOR)["path"], str(npm / "codex"))
        args.upstream = None
        with patch.dict(os.environ, {"PATH": f"{bin_dir}:{npm}"}):
            self.assertEqual(module.upstream_binary(args, None, module.UPSTREAM_MINOR)["path"], str(npm / "codex"))
        for upstream in (bin_dir / "codex", launcher):
            with self.subTest(upstream=upstream), self.assertRaisesRegex(ValueError, "OMD launcher"):
                module.upstream_binary(types.SimpleNamespace(**vars(args) | {"upstream": upstream}), None, module.UPSTREAM_MINOR)

    def test_a_stock_codex_in_the_bin_folder_is_found_and_kept_runnable_while_it_is_moved_aside(self):
        module = installer()
        version = json.loads((ROOT / "upstream.lock.json").read_text())["tag"].removeprefix("rust-v")
        bin_dir, root = self.root / "bin", self.root / "omd"
        bin_dir.mkdir()
        real = self.root / "lib/codex-real"
        real.parent.mkdir()
        real.write_text(f"#!/bin/sh\nprintf '%s\\n' 'codex-cli {version}'\n")
        real.chmod(0o755)
        args = types.SimpleNamespace(upstream=None, bin_dir=bin_dir, root=root)
        for link in (False, True):
            with self.subTest(link=link):
                (bin_dir / "codex").unlink(missing_ok=True)
                if link:
                    (bin_dir / "codex").symlink_to(real)
                else:
                    shutil.copy2(real, bin_dir / "codex")
                with patch.dict(os.environ, {"PATH": str(self.root / "empty")}):
                    found = module.upstream_binary(args, None, module.UPSTREAM_MINOR)
                self.assertEqual(found["path"], str(bin_dir / "codex"))
                kept = module.retain(root, bin_dir / "codex")
                self.assertEqual(module.set_links(root, bin_dir), [str(bin_dir / "codex")])
                self.assertEqual(module.run([kept, "--version"]).strip(), f"codex-cli {version}")
                module.restore_links(root, bin_dir)
                self.assertEqual(module.run([bin_dir / "codex", "--version"]).strip(), f"codex-cli {version}")
                self.assertFalse((bin_dir / "codex.before-omd").exists())
                self.assertEqual(module.run([kept, "--version"]).strip(), f"codex-cli {version}")
        (bin_dir / "codex").unlink()
        shutil.copy2(real, bin_dir / "codex")
        with patch.object(module.os, "link", side_effect=OSError(module.errno.EXDEV, "cross-device link")):
            kept = module.retain(root, bin_dir / "codex")
        self.assertEqual(module.run([kept, "--version"]).strip(), f"codex-cli {version}")
        module.set_links(root, bin_dir)
        (bin_dir / "codex.before-omd").unlink()
        module.restore_links(root, bin_dir)
        module.uninstalled(root, bin_dir)
        self.assertEqual(module.run([bin_dir / "codex", "--version"]).strip(), f"codex-cli {version}")
        self.assertFalse((root / "upstream").exists())
        with patch.dict(os.environ, {"PATH": str(self.root / "empty")}):
            (bin_dir / "codex").unlink()
            (bin_dir / "codex").symlink_to(root / "current/bin/codex")
            with self.assertRaisesRegex(ValueError, "executable is required"):
                module.upstream_binary(args, None, module.UPSTREAM_MINOR)

    def terminal(self, answer):
        def opened(path, mode="r", *arguments, **keywords):
            if path != "/dev/tty":
                return open(path, mode, *arguments, **keywords)
            if answer is None:
                raise OSError("no controlling terminal")
            return io.StringIO(answer) if mode == "r" else io.StringIO()
        return patch.object(self.module, "open", opened, create=True)

    def test_shadowing_codex_follows_path_order(self):
        upstream, bin_dir, empty = self.root / "upstream", self.root / "bin", self.root / "empty"
        for directory in (upstream, bin_dir, empty):
            directory.mkdir()
        for directory in (upstream, bin_dir):
            (directory / "codex").write_text("#!/bin/sh\n")
            (directory / "codex").chmod(0o755)
        plain = self.root / "plain"
        plain.mkdir()
        (plain / "codex").write_text("not executable")
        for path, expected in ((f"{upstream}:{bin_dir}", str(upstream / "codex")), (f"{bin_dir}:{upstream}", None),
                               (f"{empty}:{bin_dir}:{upstream}", None), (f"{empty}:{plain}:{upstream}:{bin_dir}", str(upstream / "codex")),
                               (f"{plain}:{bin_dir}", None), (f"{empty}:{plain}", "missing"), ("", "missing"), (f"{upstream}", str(upstream / "codex"))):
            with self.subTest(path=path), patch.dict(os.environ, {"PATH": path}):
                self.assertEqual(self.module.shadowing_codex(bin_dir), expected)

    @patch("sys.platform", "darwin")
    def test_path_setup_asks_once_edits_one_marked_block_and_uninstall_removes_it(self):
        other, bin_dir, elsewhere = self.root / "other", self.root / "bin", self.root / "elsewhere"
        for directory in (other, bin_dir, elsewhere):
            directory.mkdir()
        (other / "codex").write_text("#!/bin/sh\n")
        (other / "codex").chmod(0o755)
        args = types.SimpleNamespace(bin_dir=bin_dir)
        for shell, relative, line in (("zsh", ".zshrc", f'export PATH={bin_dir}:"$PATH"'),
                                      ("bash", ".bash_profile", f'export PATH={bin_dir}:"$PATH"'),
                                      ("fish", ".config/fish/config.fish", f"fish_add_path --global --move --path {bin_dir}")):
            with self.subTest(shell=shell), patch.dict(os.environ, {"PATH": str(other), "SHELL": f"/bin/{shell}"}):
                profile = self.home / relative
                profile.parent.mkdir(parents=True, exist_ok=True)
                foreign = self.module.path_block(elsewhere, profile)
                before = f"alias ll='ls -l'\n{foreign}set -x EDITOR vim\n"
                profile.write_text(before)
                for answer in (None, "n\n", "no\n", ""):
                    with self.terminal(answer):
                        plan = self.module.path_plan(args)
                    self.assertEqual((plan["write"], plan["shadowing"], plan["profile"]), (False, str(other / "codex"), profile))
                self.assertEqual(profile.read_text(), before)
                with self.terminal("\n"):
                    plan = self.module.path_plan(args)
                self.assertTrue(plan["write"])
                self.module.add_path(bin_dir, plan["profile"])
                self.assertEqual(profile.read_text(), before + self.module.path_block(bin_dir, profile))
                self.assertEqual(profile.read_text().count(line), 1)
                with self.terminal(None):
                    again = self.module.path_plan(args)
                self.assertEqual((again["write"], again["present"]), (False, True))
                root = self.root / f"uninstall-{shell}"
                (root / "releases").mkdir(parents=True)
                self.module.update_dir(root)
                self.assertEqual(self.module.uninstalled(root, bin_dir)["path_removed_from"], [str(profile)])
                self.assertEqual(profile.read_text(), before)
                self.assertEqual(self.module.remove_path(bin_dir), [])
        with patch.dict(os.environ, {"PATH": str(other), "SHELL": "/bin/tcsh"}), self.terminal("\n"):
            self.assertEqual(self.module.path_plan(args)["write"], False)

    @patch("sys.platform", "darwin")
    def test_bash_keeps_its_existing_startup_file_and_odd_folders_are_quoted(self):
        (self.home / ".profile").write_text("export LANG=C\n")
        with patch.dict(os.environ, {"SHELL": "/bin/bash"}):
            self.assertEqual(self.module.shell_profiles()["bash"], self.home / ".profile")
        odd = Path("/opt/it's $HOME")
        self.assertEqual(self.module.path_line(odd, self.home / ".zshrc"), "export PATH='/opt/it'\"'\"'s $HOME':\"$PATH\"")
        script = f"{self.module.path_line(odd, self.home / '.zshrc')}; printf %s \"${{PATH%%:*}}\""
        self.assertEqual(subprocess.run(["/bin/sh", "-c", script], capture_output=True, text=True).stdout, str(odd))

    def test_linux_keeps_omd_folders_under_the_xdg_directories_and_macos_ignores_them(self):
        data, bin_home, cache, config = (self.root / name for name in ("data", "bin-home", "cache", "config"))
        xdg = {"XDG_DATA_HOME": str(data), "XDG_BIN_HOME": str(bin_home), "XDG_CACHE_HOME": str(cache), "XDG_CONFIG_HOME": str(config)}
        with patch.dict(os.environ, xdg), patch("sys.platform", "linux"):
            self.assertEqual((self.module.default_root(), self.module.default_bin_dir()), (data / "oh-my-diff", bin_home))
            self.assertEqual(self.module.shell_profiles(), {"zsh": self.home / ".zshrc", "bash": self.home / ".bashrc",
                                                            "fish": config / "fish/conf.d/oh-my-diff.fish"})
            with self.module.staging("omd-test-") as staged:
                self.assertEqual(Path(staged).parent, cache / "oh-my-diff")
        with patch.dict(os.environ, {name: "relative" for name in xdg}), patch("sys.platform", "linux"):
            self.assertEqual((self.module.default_root(), self.module.default_bin_dir()),
                             (self.home / ".local/share/oh-my-diff", self.home / ".local/bin"))
            self.assertEqual(self.module.shell_profiles()["fish"], self.home / ".config/fish/conf.d/oh-my-diff.fish")
            with self.module.staging("omd-test-") as staged:
                self.assertEqual(Path(staged).parent, self.home / ".cache/oh-my-diff")
        with patch.dict(os.environ, xdg), patch("sys.platform", "darwin"):
            self.assertEqual((self.module.default_root(), self.module.default_bin_dir()),
                             (self.home / ".local/share/oh-my-diff", self.home / ".local/bin"))
            self.assertEqual(self.module.shell_profiles(), {"zsh": self.home / ".zshrc", "bash": self.home / ".bash_profile",
                                                            "fish": config / "fish/config.fish"})
            with self.module.staging("omd-test-") as staged:
                self.assertEqual(Path(staged).parent.resolve(), Path(tempfile.gettempdir()).resolve())

    def test_linux_path_setup_uses_bashrc_and_a_fish_file_that_uninstall_deletes(self):
        other, bin_dir = self.root / "other", self.root / "bin"
        for directory in (other, bin_dir):
            directory.mkdir()
        (other / "codex").write_text("#!/bin/sh\n")
        (other / "codex").chmod(0o755)
        args = types.SimpleNamespace(bin_dir=bin_dir)
        (self.home / ".bash_profile").write_text("export LANG=C\n")
        for shell, profile, line in (("bash", self.home / ".bashrc", f'export PATH={bin_dir}:"$PATH"'),
                                     ("zsh", self.home / ".zshrc", f'export PATH={bin_dir}:"$PATH"'),
                                     ("fish", self.home / ".config/fish/conf.d/oh-my-diff.fish", f"fish_add_path --global --move --path {bin_dir}")):
            with self.subTest(shell=shell), patch.dict(os.environ, {"PATH": str(other), "SHELL": f"/bin/{shell}"}), patch("sys.platform", "linux"):
                with self.terminal("y\n"):
                    plan = self.module.path_plan(args)
                self.assertEqual((plan["write"], plan["profile"]), (True, profile))
                self.assertTrue(self.module.add_path(bin_dir, profile))
                self.assertEqual(profile.read_text().count(line), 1)
                self.assertEqual(self.module.remove_path(bin_dir), [str(profile)])
                self.assertEqual(profile.exists(), shell != "fish")
                self.assertEqual(profile.read_text() if profile.exists() else "", "")
        self.assertEqual((self.home / ".bash_profile").read_text(), "export LANG=C\n")

    def test_path_setup_does_not_ask_when_omd_comes_first_and_a_missing_profile_is_created(self):
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        args = types.SimpleNamespace(bin_dir=bin_dir)
        with patch.dict(os.environ, {"PATH": str(bin_dir), "SHELL": "/bin/zsh"}), self.terminal(None):
            self.assertEqual(self.module.path_plan(args)["write"], False)
        with patch.dict(os.environ, {"PATH": str(self.root), "SHELL": "/bin/zsh"}), self.terminal("y\n"):
            plan = self.module.path_plan(args)
        self.assertEqual((plan["write"], plan["shadowing"]), (True, "missing"))
        self.module.add_path(bin_dir, plan["profile"])
        self.assertEqual((self.home / ".zshrc").read_text(), self.module.path_block(bin_dir, self.home / ".zshrc"))

    def test_summary_names_the_next_step(self):
        result = {"profile_label": "OMD+", "version": "1.0.0", "bin_dir": str(self.root / "bin"), "moved_aside": [],
                  "prune_failures": [], "store_sync_pending": False}
        def summary(**extra):
            lines = []
            with patch.object(self.module, "say", lambda line="": lines.append(line)):
                self.module.installed(result | extra)
            return "\n".join(lines)
        self.assertIn("(OMD+) is installed.", summary())
        self.assertIn("run codex", summary())
        start = "Start    open a new terminal, then run codex"
        for extra in ({"path_added_to": str(self.home / ".zshrc")}, {"path_in": str(self.home / ".zshrc")}):
            opened = summary(**extra)
            self.assertIn(start, opened)
            self.assertEqual("Added to PATH" in opened, "path_added_to" in extra)
        line = f'export PATH="{self.root}/bin:$PATH"'
        shadowed = summary(codex_on_path="/opt/homebrew/bin/codex", path_line=line, shell_profile=str(self.home / ".zshrc"))
        self.assertIn("codex on your PATH is /opt/homebrew/bin/codex", shadowed)
        self.assertIn(f"      {line}", shadowed)
        self.assertIn("end of ~/.zshrc", shadowed)
        self.assertNotIn("Start", shadowed)
        missing = summary(codex_on_path="missing", path_line=line, shell_profile=None)
        self.assertIn("OMD isn't on your PATH", missing)
        self.assertIn("your shell's startup file", missing)

    def test_first_install_restores_launchers_after_partial_failure_and_interruption(self):
        for interrupted in (False, True):
            for failed_name in (list(self.module.LINKS)[0], list(self.module.LINKS)[-1]):
                with self.subTest(interrupted=interrupted, failed_name=failed_name), tempfile.TemporaryDirectory(dir=self.root) as temporary:
                    root = Path(temporary)
                    bin_dir = root / "bin"
                    bin_dir.mkdir()
                    originals = {}
                    for index, name in enumerate(self.module.LINKS):
                        path = bin_dir / name
                        if index == 5:
                            originals[name] = None
                            continue
                        body = f"#!/bin/sh\nprintf '%s' 'original {name}'\n"
                        if index % 2:
                            target = root / f"original-{name}"
                            target.write_text(body)
                            target.chmod(0o755)
                            path.symlink_to(target)
                        else:
                            path.write_text(body)
                            path.chmod(0o755)
                        originals[name] = (path.is_symlink(), os.readlink(path) if path.is_symlink() else path.read_text())
                    args = types.SimpleNamespace(bin_dir=bin_dir, session=None, releases_url=None)
                    generation = root / "releases" / ("1" * 32)
                    real_link = self.module.atomic_symlink

                    def link(path, target):
                        real_link(path, target)
                        if path == bin_dir / failed_name:
                            raise OSError("launcher creation failed")

                    def installed(*arguments, **keywords):
                        command = arguments[0]
                        installed_generation = Path(command[command.index("--prefix") + 1])
                        installed_generation.mkdir()
                        (installed_generation / "install.json").write_text('{"version":"0.2.0"}')

                    with patch.object(self.module, "extract", return_value=root), patch.object(self.module, "run", side_effect=installed), \
                            patch.object(self.module, "status", return_value={}), patch.object(self.module, "atomic_symlink", side_effect=link):
                        if interrupted:
                            generation.mkdir(parents=True)
                            self.module.journaled(root, generation, None)
                            with self.assertRaisesRegex(OSError, "launcher creation failed"):
                                self.module.set_links(root, bin_dir)
                        else:
                            with self.assertRaisesRegex(OSError, "launcher creation failed"):
                                self.module.transaction(args, root, None, root / "archive", "https://example.test/archive", "a" * 64,
                                                        "platform", {"path": "/usr/bin/true"})
                    if interrupted:
                        self.module.recover(args, root, None)
                    for name, original in originals.items():
                        path = bin_dir / name
                        if original is None:
                            self.assertFalse(path.exists() or path.is_symlink())
                        else:
                            self.assertEqual((path.is_symlink(), os.readlink(path) if path.is_symlink() else path.read_text()), original)
                            self.assertEqual(subprocess.run([path], capture_output=True, text=True, check=True).stdout, f"original {name}")
                        self.assertFalse((bin_dir / f"{name}.before-omd").is_symlink())
                        self.assertFalse((bin_dir / f"{name}.before-omd").exists())
                    self.assertFalse((root / "current").is_symlink())
                    self.assertFalse((root / "update/journal.json").exists())
        with tempfile.TemporaryDirectory(dir=self.root) as temporary:
            root = Path(temporary)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            (bin_dir / "codex").write_text("original codex")
            args = types.SimpleNamespace(bin_dir=bin_dir)
            self.module.journaled(root, None, None)
            self.module.set_links(root, bin_dir)
            with patch.object(self.module, "restore_displaced", side_effect=OSError("restore failed")):
                self.module.abandon(root, None, None, bin_dir)
            self.assertTrue((root / "update/journal.json").exists(), "failed cleanup keeps recovery pending")
            self.module.recover(args, root, None)
            self.assertEqual((bin_dir / "codex").read_text(), "original codex")
            self.assertFalse((root / "update/journal.json").exists())

    def test_channel_pin_compatibility_and_failures(self):
        self.published = [release("0.3.0-rc.1", prerelease=True), release("0.2.1", upstream_tag="rust-v0.163.0"),
                          release("0.2.0"), release("0.1.0"), release("0.1.5"),
                          {"tag_name": "nightly", "assets": []}, {**release("0.4.0"), "draft": True}]
        stable = self.check()
        self.assertEqual(stable["available"]["version"], "0.2.0")
        self.assertEqual(stable["blocked"]["version"], "0.2.1")
        self.assertIn("0.163.x", stable["blocked"]["reasons"][0])
        self.assertEqual(stable["available"]["manifest"]["url"], "https://example.test/0.2.0/oh-my-diff-0.2.0.tar.xz")
        self.assertEqual(self.check(channel="prerelease")["available"]["version"], "0.3.0-rc.1")
        self.assertEqual(self.check(pin="0.1.0")["available"], None)
        self.assertEqual(self.check(pin="0.9.9")["error"], "pinned version 0.9.9 is not published")
        self.settings = {}
        self.published[2]["manifest"]["sha256"] = "b" * 64
        skipped = self.check()
        self.assertIn("digest disagrees", skipped["error"])
        self.assertEqual(skipped["available"]["version"], "0.1.5")
        self.published[2]["manifest"]["sha256"] = "a" * 64
        self.check()
        self.published = OSError("network is unreachable")
        offline = self.check()
        self.assertEqual((offline["available"]["version"], offline["error"]), ("0.2.0", "network is unreachable"))
        self.assertEqual(json.loads((self.root / "update/state.json").read_text())["installed"], "0.1.0")

    def test_a_release_for_another_target_is_reported_blocked_not_up_to_date(self):
        self.published = [release("0.2.0", target="x86_64-apple-darwin")]
        args = types.SimpleNamespace(action=None, value=None, session=None, yes=False)
        with self.assertRaisesRegex(ValueError, r"^Oh My Diff 0\.2\.0 can't be installed: built for x86_64-apple-darwin"):
            self.module.manual(args, self.root, self.current)
        summary = self.module.latest_summary(self.module.manual(types.SimpleNamespace(action="status", value=None), self.root, self.current))
        self.assertEqual(summary, "0.2.0 can't be installed: built for x86_64-apple-darwin")

    def test_linux_reads_its_own_targets_manifest_and_archive(self):
        for target in (LINUX_X86, LINUX_ARM):
            with self.subTest(target=target):
                self.pin(target)
                self.published = [release("0.2.0", host=target), release("0.1.5")]
                available = self.check()["available"]
                self.assertEqual(available["version"], "0.2.0")
                self.assertEqual(available["manifest"]["url"], f"https://example.test/0.2.0/oh-my-diff-0.2.0-{target}.tar.xz")

    def test_a_release_without_this_targets_manifest_is_not_offered(self):
        for host, published in ((MACOS, LINUX_X86), (LINUX_X86, MACOS), (LINUX_X86, LINUX_ARM)):
            with self.subTest(host=host, published=published):
                self.pin(host)
                self.published = [release("0.2.0", host=published)]
                self.assertIsNone(self.check()["available"])

    def test_linux_refuses_a_forged_manifest_and_reports_a_release_built_for_another_target(self):
        self.pin(LINUX_X86)
        self.published = [release("0.2.0", host=LINUX_X86)]
        self.signing = self.forger
        self.assertIn("release 0.2.0 manifest signature does not verify", self.check()["error"])
        self.signing = self.key
        self.published = [release("0.2.0", host=LINUX_X86, target=LINUX_ARM)]
        blocked = self.check()["blocked"]
        self.assertEqual((blocked["version"], blocked["reasons"][0]), ("0.2.0", f"built for {LINUX_ARM}"))

    def test_install_checks_ssh_keygen_and_the_sandbox_before_downloading_on_linux_only(self):
        args = types.SimpleNamespace(asset_url="https://example.test/a.tar.xz", asset_sha256="a" * 64, releases_url=None,
                                     channel=None, session=None, json=True, bin_dir=self.root / "bin")
        for target, linux in ((LINUX_X86, True), (LINUX_ARM, True), (MACOS, False)):
            with self.subTest(target=target):
                self.pin(target)
                with patch.object(self.module, "ssh_keygen") as keygen, \
                        patch.object(self.module, "sandbox_preflight", side_effect=ValueError("sandbox refused")) as preflight, \
                        patch.object(self.module, "profile_choice", side_effect=ValueError("stopped")), \
                        patch.object(self.module, "download", return_value=0) as download, \
                        contextlib.redirect_stderr(io.StringIO()), \
                        self.assertRaisesRegex(ValueError, "sandbox refused" if linux else "stopped"):
                    self.module.install(args, self.root, self.current)
                self.assertEqual((keygen.called, preflight.called), (linux, linux))
                self.assertEqual(download.called, not linux)

    def test_the_launcher_notice_fits_an_environment_read(self):
        manifest = {"mod_api": "1.0.0", "body": "b" * 60_000, "signature": "s" * 4000}
        self.module.save(self.root, installed="0.1.0", error="e" * 300, failed={"version": "0.2.0", "error": "é" * 300, "at": 1},
                         blocked={"version": "0.3.0", "reasons": ["r" * 2000] * 4}, available={
                             "version": "0.2.0", "prerelease": False, "notes": "—" * 1500, "page": "p", "user_mods": ["m"] * 50,
                             "manifest": manifest})
        text = (self.root / "update/notice.json").read_text().rstrip("\n")
        self.assertLessEqual(len(text.encode()), 4096)
        self.assertEqual(json.loads(text)["available"], {"version": "0.2.0", "prerelease": False, "page": "p", "mod_api": "1.0.0",
                                                          "user_mods": ["m"] * 50})
        (self.root / "update/notice.json").unlink()
        (self.root / "update/state.json").write_text(json.dumps({"schema": 1, "installed": "0.1.0"}))
        self.module.mod_request = lambda *arguments: None
        self.module.launch(types.SimpleNamespace(session=os.getpid()), self.root, self.current)
        self.assertTrue((self.root / "update/notice.json").is_file())

    def test_a_withdrawn_installed_release_is_reported(self):
        (self.current / "receipt.json").write_text(json.dumps({"schema": 1, "generation": self.current.name, "profile": "platform",
                                                               "releases_url": "https://api.github.com/repos/example/omd/releases"}))
        older = release("0.0.9")
        self.published, fetched = [older], []
        def fetch(address, limit):
            fetched.append(address)
            if address.endswith("/git/matching-refs/tags/v"):
                return [{"ref": "refs/tags/v0.1.0"}]
            if address.endswith("/tags/v0.0.9"):
                return {key: value for key, value in older.items() if key != "manifest"}
            raise urllib.error.HTTPError(address, 404, "not found", {}, None)
        self.module.fetch_json = fetch
        summary = lambda: self.module.update_summary(self.module.manual(types.SimpleNamespace(action="status", value=None),
                                                                        self.root, self.current))
        self.assertIsNone(self.check()["withdrawn"], "an --asset-url install was never published")
        (self.current / self.module.RELEASE_MANIFEST).write_text("{}")
        fetched.clear()
        self.assertEqual(self.check()["withdrawn"], {"version": "0.1.0", "run": None})
        self.assertEqual(sum(address.endswith("/tags/v0.1.0") for address in fetched), 1)
        self.assertTrue(summary().endswith(". 0.1.0 was withdrawn"), summary())
        (self.root / "releases" / ("1" * 32)).mkdir()
        (self.root / "previous").symlink_to(self.root / "releases" / ("1" * 32))
        self.check()
        self.assertTrue(summary().endswith(". 0.1.0 was withdrawn; run omd update rollback"), summary())
        self.assertEqual(self.check(pin="0.0.9")["withdrawn"], {"version": "0.1.0", "run": "omd update"})

    def test_a_manifest_signed_by_any_listed_release_key_verifies(self):
        self.module.RELEASE_KEYS = (self.public, self.successor_public)
        self.published = [release("0.2.0")]
        for key in (self.key, self.successor):
            with self.subTest(key=key.parent.name):
                self.signing = key
                self.assertEqual(self.check()["available"]["version"], "0.2.0")

    def test_unsigned_or_forged_manifests_are_refused_before_any_download(self):
        self.module.download = lambda *arguments: self.fail("downloaded an unverified release")
        self.settings = {"auto": "on"}
        self.write_settings()
        unsigned = release("0.2.0")
        unsigned["assets"] = [asset for asset in unsigned["assets"] if not asset["name"].endswith(".sig")]
        for published, error in (([unsigned], "release 0.2.0 is unsigned"),
                                 ([release("0.2.0")], "signature does not verify")):
            with self.subTest(error=error):
                self.published = published
                self.signing = self.forger if "verify" in error else self.key
                result = self.check()
                self.assertIsNone(result["available"])
                self.assertIn(error, result["error"])
                self.module.tick(types.SimpleNamespace(session=os.getpid()), self.root, self.current)
                self.assertFalse((self.root / "update/ready.json").exists())
                self.assertFalse((self.root / "update/staged").exists())
        self.signing = self.key
        self.assertEqual(self.check()["available"]["version"], "0.2.0")
        manifest = self.check()["available"]["manifest"]
        tampered = manifest | {"body": manifest["body"].replace('"a' , '"b', 1)}
        for bad in (tampered, {key: value for key, value in manifest.items() if key != "signature"}):
            with self.assertRaisesRegex(ValueError, "no longer verifies"):
                self.module.transaction(None, self.root, self.current, None, manifest["url"], manifest["sha256"],
                                        "platform", None, bad)

    def bundled(self):
        record = json.loads((self.current / "prefix/install.json").read_text()) | {
            "mod_api": "1.0.0", "packages": {"omd_btw": {}, "omd_files": {}}, "mods_bundle": {"serial": 1}}
        (self.current / "prefix/install.json").write_text(json.dumps(record))
        (self.current / "prefix/management/runtime").mkdir(parents=True, exist_ok=True)
        (self.current / "prefix/management/runtime/mods.lock.json").write_text(json.dumps({"packages": {
            "omd_btw": {"package_sha256": "0" * 64}, "omd_files": {"package_sha256": "2" * 64}}}))

    def test_mod_bundles_verify_in_their_own_namespace_and_offer_changed_and_new_mods(self):
        self.bundled()
        self.published = [release("0.0.9"), mods(1), mods(2), mods(3, omd="0.0.9")]
        found = self.check()["mods"]
        self.assertEqual((found["serial"], found["changed"], found["notes"]), (2, ["omd_btw", "omd_new"], "mods 2"))
        self.assertEqual(self.module.notice(self.module.state(self.root))["mods"]["changed"], ["omd_btw", "omd_new"])
        self.published = [mods(1)]
        self.assertIsNone(self.check()["mods"])
        for published, settings, error in (([mods(2, mod_api="2.0.0")], {}, None),
                                           ([mods(2, packages={"omd_btw": "0" * 64})], {}, None),
                                           ([mods(2)], {"pin": "0.1.0"}, None),
                                           ([mods(2, omd="0.1.1") | {"tag_name": "mods-0.1.0-2"}], {}, "malformed"),
                                           ([mods(2)], {}, "signature does not verify")):
            with self.subTest(error=error, settings=settings):
                self.published = published
                self.mods_namespace = self.module.SIGNING_NAMESPACE if error == "signature does not verify" else self.module.MODS_NAMESPACE
                result = self.check(**settings)
                self.assertIsNone(result["mods"])
                if error:
                    self.assertIn(error, result["error"])

    def test_mod_bundle_checks_skip_known_serials_and_fall_back_past_deleted_or_broken_releases(self):
        refs = [{"ref": f"refs/tags/mods-0.1.0-{serial}"} for serial in (2, 3, 4)]
        bad = mods(3)
        bad["assets"] = bad["assets"][::2]

        def fetch(address, limit):
            if "/git/matching-refs/tags/mods-0.1.0-" in address:
                return refs
            if address.endswith("/releases/tags/mods-0.1.0-4"):
                raise urllib.error.HTTPError(address, 404, "not found", {}, None)
            for item in (bad, mods(2)):
                if address.endswith("/releases/tags/" + item["tag_name"]):
                    return {key: value for key, value in item.items() if key != "manifest"}
            self.fail(f"unexpected fetch: {address}")
        self.published = [mods(2)]
        url = "https://api.github.com/repos/example/omd/releases"
        with patch.object(self.module, "fetch_json", side_effect=fetch) as fetched:
            self.assertEqual(self.module.mod_bundle(url, "0.1.0")["serial"], 2)
            fetched.reset_mock()
            self.assertIsNone(self.module.mod_bundle(url, "0.1.0", after=4))
            self.assertEqual(fetched.call_count, 1)
            with self.assertRaisesRegex(ValueError, "mods-0.1.0-3 is unsigned"):
                self.module.mod_bundle(url, "0.1.0", after=2)

    def test_mod_updates_follow_auto_requests_release_precedence_and_roll_back(self):
        self.bundled()
        self.published = [mods(2)]
        calls, failing = [], []
        payload = self.root / "payload"
        payload.mkdir()
        (payload / "mods.lock.json").write_text(json.dumps({"packages": {
            "omd_btw": {"package_sha256": "1" * 64}, "omd_new": {"package_sha256": "2" * 64}}}))
        self.module.download = lambda url, expected, destination: (calls.append(("download", url)), Path(destination).write_bytes(b"bundle"))
        self.module.extract = lambda archive, destination: payload
        real_digest = self.module.digest
        self.module.digest = lambda path: "b" * 64 if str(path).endswith(".tar.xz") else real_digest(path)
        held = []

        def package(generation, upstream, bin_dir, *arguments):
            calls.append(arguments[:1])
            if arguments[0] == "mods-rollback":
                held.append(self.module.state(self.root).get("held_mods"))
            if failing:
                raise ValueError(failing.pop())
            return json.dumps({"updated": ["omd_btw"]})
        self.module.package = package
        self.module.prune = lambda *arguments: None
        args = types.SimpleNamespace(json=True, session=os.getpid(), bin_dir=self.root / "bin", action=None, value=None, yes=False)
        self.settings = {"auto": "off"}
        self.write_settings()
        self.module.tick(args, self.root, self.current)
        self.assertEqual(calls, [])
        self.settings = {"auto": "on"}
        self.write_settings()
        failing.append("missing_host_features")
        with self.assertRaisesRegex(ValueError, "missing_host_features"):
            self.module.apply_mods(args, self.root, self.current, self.module.state(self.root)["mods"])
        calls.clear()
        self.module.tick(args, self.root, self.current)
        self.assertEqual(calls, [])
        self.module.save(self.root, failed_mods=None)
        self.module.mod_request = lambda *arguments: None
        self.module.tick(args, self.root, self.current)
        url = self.published[0]["assets"][2]["browser_download_url"]
        self.assertEqual((calls, self.module.state(self.root)["pending_mods"]), ([("download", url)], {"omd": "0.1.0", "serial": 2, "automatic": True}))
        calls.clear()
        other = self.root / "sessions/1"
        other.parent.mkdir(exist_ok=True)
        other.touch()
        self.module.launch(args, self.root, self.current)
        self.assertEqual(calls, [])
        gated = []
        seen = self.module.sessions
        with patch.object(self.module, "sessions", side_effect=lambda *arguments: gated.append((self.root / "update/journal.json").exists()) or seen(*arguments)):
            with self.assertRaises(self.module.SessionsOpen):
                self.module.apply_mods(args, self.root, self.current, self.module.state(self.root)["mods"])
        self.assertEqual((calls, gated[-1], (self.root / "update/journal.json").exists()), ([], True, False))
        other.unlink()
        self.settings = {"auto": "off"}
        self.write_settings()
        self.module.launch(args, self.root, self.current)
        self.assertEqual(calls, [])
        self.settings = {"auto": "on"}
        self.write_settings()
        self.module.launch(args, self.root, self.current)
        self.assertEqual(calls, [("mods-update",)])
        saved = self.module.state(self.root)
        self.assertEqual((saved["mods"], saved["pending_mods"], saved["last_mods"]["changed"]), (None, None, ["omd_btw"]))
        calls.clear()
        self.module.mod_request = lambda *arguments: {"id": "mods-0.1.0-2#1", "mods": 2, "omd": "0.1.0"}
        self.module.check(args, self.root, self.current)
        self.module.launch(args, self.root, self.current)
        self.assertEqual(calls[-1], ("mods-update",))
        applied = []
        self.module.apply = lambda args, root, current, available: applied.append(available["version"])
        self.published = [release("0.2.0"), mods(2)]
        calls.clear()
        self.module.manual(args, self.root, self.current)
        self.assertEqual((applied, calls), (["0.2.0"], []))
        self.published = [mods(2)]
        self.assertEqual(self.module.manual(args, self.root, self.current)["mods_updated"], ["omd_btw"])
        self.module.check(args, self.root, self.current)
        failing.append("killed")
        with self.assertRaisesRegex(ValueError, "killed"):
            self.module.apply_mods(args, self.root, self.current, self.module.state(self.root)["mods"])
        self.assertIsNone(self.module.state(self.root)["last_mods"])
        self.module.manual(args, self.root, self.current)
        (self.current / "prefix/mods-previous").mkdir()
        record = json.loads((self.current / "prefix/install.json").read_text()) | {"mods_bundle": {"serial": 2}}
        (self.current / "prefix/install.json").write_text(json.dumps(record))
        calls.clear()
        other.touch()
        gated.clear()
        with patch.object(self.module, "sessions", side_effect=lambda *arguments: gated.append((self.root / "update/journal.json").exists()) or seen(*arguments)):
            with self.assertRaises(self.module.SessionsOpen):
                self.module.rollback(args, self.root, args.bin_dir, self.current)
        other.unlink()
        self.assertEqual((calls, gated, (self.root / "update/journal.json").exists()), ([], [True], False))
        with contextlib.redirect_stdout(io.StringIO()):
            self.module.rollback(args, self.root, args.bin_dir, self.current)
        self.assertEqual((calls, held), ([("mods-rollback",)], [{"omd": "0.1.0", "serial": 2}]))
        self.assertEqual(self.module.state(self.root)["held_mods"], {"omd": "0.1.0", "serial": 2})
        calls.clear()
        self.module.tick(args, self.root, self.current)
        self.assertEqual(calls, [])
        with self.assertRaisesRegex(ValueError, "No previous installation"):
            self.module.rollback(args, self.root, args.bin_dir, self.current)
        self.assertEqual(calls, [])

    def test_a_built_mod_bundle_extracts_with_the_installer_and_matches_its_manifest(self):
        from scripts import mods_bundle
        planned = {"omd": "0.1.0", "serial": 4, "changed": ["omd_update"], "bundle": ["omd_update"], "new": ["omd_update"],
                   "added": [], "needs_host": {}, "needs_manifest": {}, "needs_api": {}, "needs_runtime": {}, "needs_release": [],
                   "api_changed": [], "commits": ["abc fix"], "features": []}
        with patch.object(mods_bundle, "plan", return_value=planned), patch.object(
                mods_bundle, "directory", side_effect=lambda _version, _features, listed, first_party: {
                    identifier: entries for identifier, entries in listed.items() if identifier not in first_party}):
            manifest = mods_bundle.build(self.root / "bundle", "c" * 40)
        self.assertEqual(list(manifest["packages"]), ["omd_update"])
        archive = self.root / "bundle" / manifest["archive"]
        self.assertEqual((manifest["archive"], manifest["sha256"]), ("omd-mods-0.1.0-4.tar.xz", self.module.digest(archive)))
        payload = self.module.extract(archive, self.root / "unpacked")
        lock = json.loads((payload / "mods.lock.json").read_text())
        self.assertEqual({identifier: package["package_sha256"] for identifier, package in lock["packages"].items()}, manifest["packages"])
        self.assertEqual(sorted(lock["catalog"]["omd_update"]), ["description", "support"])
        self.assertTrue(lock["index"] and all(entries[0]["source"]["kind"] == "repository" for entries in lock["index"].values()))
        for identifier, package in lock["packages"].items():
            for name, sha256 in package["files"].items():
                self.assertEqual(self.module.digest(payload / "sources" / identifier / name), sha256)

    def test_release_lists_come_only_from_github_or_a_loopback_server(self):
        for url in ("https://api.github.com/repos/dzkchen/oh-my-diff/releases?per_page=20", "https://127.0.0.1:8443/releases"):
            self.assertEqual(self.module.release_source(url), url)
        for url in ("https://evil.test/releases", "http://127.0.0.1/releases", "https://api.github.com/gists"):
            with self.subTest(url=url), self.assertRaisesRegex(ValueError, "--releases-url must be"):
                self.module.release_source(url)

    def test_launch_rechecks_staged_release_policy_and_compatibility(self):
        applied = []
        self.module.stage = lambda *arguments: None
        self.module.mod_request = lambda *arguments: None
        self.module.apply = lambda args, root, current, available: applied.append(available["version"]) or {"store_sync_pending": False}
        args = types.SimpleNamespace(session=os.getpid())
        for changes in ({"auto": "off"}, {"pin": "0.1.0"}, {"auto": "off", "pin": "0.1.0"}, {"channel": "stable"},
                        {"incompatible": True}, {"user_mods": True}, {"held": True}, {"failed": True}, {}):
            with self.subTest(changes=changes):
                self.settings = {"auto": "on", "channel": "prerelease"}
                self.write_settings()
                prerelease = "channel" in changes
                version = "0.2.0-rc.1" if prerelease else "0.2.0"
                self.published = [release(version, prerelease=prerelease)]
                self.module.save(self.root, held=None, failed=None)
                self.module.tick(args, self.root, self.current)
                self.assertTrue((self.root / "update/ready.json").is_file())
                self.settings.update({key: value for key, value in changes.items() if key in self.settings or key == "pin"})
                self.write_settings()
                self.module.upstream_binary = (lambda *arguments: self.upstream(args, self.current, "0.163")) if changes.get("incompatible") else self.upstream
                self.module.user_mods = lambda *arguments: ["custom"] if changes.get("user_mods") else []
                for key in ("held", "failed"):
                    if changes.get(key):
                        self.module.save(self.root, **{key: {"version": version}})
                applied.clear()
                self.module.launch(args, self.root, self.current)
                self.assertEqual(applied, [] if changes else [version])
                if changes:
                    self.assertFalse((self.root / "update/ready.json").exists())
                    self.assertIsNone(self.module.state(self.root)["pending"])
                self.module.upstream_binary = self.upstream
                self.module.user_mods = lambda *arguments: []

    def test_launch_installs_a_release_beside_open_sessions_unless_it_changes_the_mod_api(self):
        applied = []
        self.module.stage = lambda *arguments: None
        self.module.mod_request = lambda *arguments: None
        self.module.apply = lambda args, root, current, available: applied.append(available["version"]) or {"store_sync_pending": False}
        self.settings = {"auto": "on"}
        self.write_settings()
        (self.root / "sessions").mkdir()
        (self.root / "sessions/1").write_text(self.current.name)
        args = types.SimpleNamespace(session=os.getpid())
        for mod_api, installed in (("1.0.0", ["0.2.0"]), ("2.0.0", [])):
            with self.subTest(mod_api=mod_api):
                self.published = [release("0.2.0", mod_api=mod_api)]
                self.module.tick(args, self.root, self.current)
                applied.clear()
                with contextlib.redirect_stderr(io.StringIO()) as said:
                    self.module.launch(args, self.root, self.current)
                self.assertEqual(applied, installed)
                self.assertEqual("changes the mod API" in said.getvalue(), not installed)

    def test_a_same_api_release_installs_beside_open_sessions_and_defers_only_the_store_update(self):
        payload = self.root / "payload"
        (payload / "runtime").mkdir(parents=True)
        bin_dir = self.root / "bin"
        args = types.SimpleNamespace(bin_dir=bin_dir, session=None, releases_url=None)
        record = json.loads((self.current / "prefix/install.json").read_text())
        (self.current / "prefix/install.json").write_text(json.dumps(record | {"store_pending": {"retired": []}}))
        (self.root / "sessions").mkdir()
        session = self.root / "sessions" / str(os.getpid())
        seen = []

        def install(command, **keywords):
            seen.append((command, self.module.read_json(self.root / "update/journal.json", {}).get("deferred")))
            prefix = Path(command[command.index("--prefix") + 1])
            prefix.mkdir(parents=True)
            (prefix / "install.json").write_text(json.dumps({"version": "0.2.0", "mod_api": "1.0.0"}))

        for open_session, mod_api, deferred in ((True, "1.0.0", True), (False, "1.0.0", False), (True, "2.0.0", None)):
            with self.subTest(open_session=open_session, mod_api=mod_api):
                seen.clear()
                if open_session:
                    session.write_text(self.current.name)
                else:
                    session.unlink(missing_ok=True)
                (payload / "runtime/release.lock.json").write_text(json.dumps({"mod_api": mod_api}))
                transaction = lambda: self.module.transaction(args, self.root, self.current, self.root / "archive",
                                                              "https://example.test/archive", "a" * 64, "platform",
                                                              {"path": "/usr/bin/true"})
                with patch.object(self.module, "extract", return_value=payload), patch.object(self.module, "status"), \
                        patch.object(self.module, "run", side_effect=install), patch.object(self.module, "package") as packaged:
                    if deferred is None:
                        self.assertRaises(self.module.SessionsOpen, transaction)
                        self.assertEqual(seen, [])
                        continue
                    result = transaction()
                [(command, journaled)] = seen
                self.assertEqual(("--defer-store" in command, journaled, result["store_sync_pending"]), (deferred,) * 3)
                self.assertEqual(command[command.index("--previous") + 1], self.current / "prefix")
                self.assertEqual((self.root / "update/store-sync").exists(), deferred)
                self.assertEqual([(call.args[0], call.args[3:]) for call in packaged.call_args_list],
                                 [(self.current, ("store-sync", "--discard"))])
                self.assertEqual(self.module.pointer(self.root, "current"), Path(result["active"]))

    def test_a_deferred_store_update_applies_at_the_first_launch_with_no_other_session(self):
        record = json.loads((self.current / "prefix/install.json").read_text())
        (self.current / "prefix/install.json").write_text(json.dumps(record | {"store_pending": {"retired": []}}))
        marker = self.module.update_dir(self.root) / "store-sync"
        marker.touch()
        (self.root / "sessions").mkdir()
        other = self.root / "sessions" / str(os.getpid())
        other.write_text(self.current.name)
        args = types.SimpleNamespace(session=None, bin_dir=self.root / "bin")
        journals = []

        def package(generation, upstream, bin_dir, *arguments):
            journals.append((arguments, self.module.read_json(self.root / "update/journal.json", None)))
            (generation / "prefix/install.json").write_text(json.dumps(record))

        with patch.object(self.module, "package", side_effect=package):
            self.module.sync_store(args, self.root, self.current)
            self.assertEqual(journals, [])
            self.assertTrue(marker.exists())
            other.unlink()
            with contextlib.redirect_stderr(io.StringIO()) as said:
                self.module.sync_store(args, self.root, self.current)
        self.assertEqual(journals, [(("store-sync",), {"generation": None, "created": None, "deferred": False})])
        self.assertFalse(marker.exists() or (self.root / "update/journal.json").exists())
        self.assertIn("Applied this release's first-party mod changes", said.getvalue())

    def test_recovery_finishes_an_interrupted_store_sync_but_leaves_the_store_of_a_deferred_install(self):
        args = types.SimpleNamespace(bin_dir=self.root / "bin", upstream=None)
        for deferred, calls in ((False, [("reconcile",)]), (True, [])):
            with self.subTest(deferred=deferred):
                self.module.write_json(self.module.update_dir(self.root) / "journal.json",
                                       {"generation": "1" * 32 if deferred else None, "created": None, "deferred": deferred})
                with patch.object(self.module, "package") as packaged:
                    self.module.recover(args, self.root, self.current)
                self.assertEqual([call.args[3:] for call in packaged.call_args_list], calls)
                self.assertFalse((self.root / "update/journal.json").exists())

    def test_rollback_while_a_store_update_waits_keeps_the_previous_store_and_drops_the_wait(self):
        bin_dir = self.root / "bin"
        older = self.root / "releases" / ("1" * 32)
        (older / "prefix").mkdir(parents=True)
        (older / "receipt.json").write_text(json.dumps({"schema": 1, "generation": older.name, "profile": "platform", "version": "0.0.9"}))
        (self.current / "receipt.json").write_text(json.dumps(json.loads((self.current / "receipt.json").read_text()) | {"version": "0.1.0"}))
        record = json.loads((self.current / "prefix/install.json").read_text())
        (self.current / "prefix/install.json").write_text(json.dumps(record | {"store_pending": {"retired": []}}))
        (self.root / "previous").symlink_to(older)
        (self.module.update_dir(self.root) / "store-sync").touch()
        with patch.object(self.module, "status", return_value={"profile": "platform"}), \
                patch.object(self.module, "package") as packaged, patch("builtins.print"):
            self.module.rollback(types.SimpleNamespace(json=True, session=None, upstream=None), self.root, bin_dir, self.current)
        self.assertEqual([(call.args[0], call.args[3:]) for call in packaged.call_args_list],
                         [(older, ("reconcile",)), (self.current, ("catalog-align", "--to", older / "prefix")),
                          (self.current, ("store-sync", "--discard"))])
        self.assertEqual(self.module.pointer(self.root, "current"), older)
        self.assertFalse((self.root / "update/store-sync").exists())

    def test_rollback_notes_a_system_sandbox_helper_that_differs_from_the_restored_release(self):
        older = self.root / "releases" / ("1" * 32)
        (older / "prefix/artifacts").mkdir(parents=True)
        (older / "prefix/artifacts/omd-sandbox").write_text("older")
        (older / "receipt.json").write_text(json.dumps({"schema": 1, "generation": older.name, "profile": "platform", "version": "0.0.9"}))
        (self.current / "receipt.json").write_text(json.dumps(json.loads((self.current / "receipt.json").read_text()) | {"version": "0.1.0"}))
        (self.root / "previous").symlink_to(older)
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        profile, system = Path(scratch.name) / "profile", Path(scratch.name) / "system-helper"
        profile.write_text("x")
        system.write_text("newer")
        printed = []
        with patch.object(self.module, "APPARMOR_PROFILE", profile), patch.object(self.module, "SYSTEM_HELPER", system), \
                patch.object(self.module, "status", return_value={"profile": "platform"}), patch.object(self.module, "package"), \
                patch("builtins.print", side_effect=lambda *line, **keywords: printed.append(line[0])):
            self.module.rollback(types.SimpleNamespace(json=False, session=None, upstream=None), self.root, self.root / "bin", self.current)
        self.assertIn(self.module.STALE_HELPER, printed[0])

    def test_recovery_removes_only_a_store_the_interrupted_install_created(self):
        for existing in (False, True):
            with self.subTest(existing=existing), tempfile.TemporaryDirectory(dir=self.root) as temporary:
                root = Path(temporary)
                store = root / "stores/platform"
                if existing:
                    store.mkdir(parents=True)
                args = types.SimpleNamespace(bin_dir=root / "bin", session=None, releases_url=None)

                def killed(*arguments, **keywords):
                    command = arguments[0]
                    self.assertEqual((command[command.index("--payload") + 1], keywords["cwd"]), (root, root))
                    self.assertNotIn("--archive", command)
                    Path(command[command.index("--prefix") + 1]).mkdir()
                    store.mkdir(parents=True, exist_ok=True)
                    raise KeyboardInterrupt

                with patch.object(self.module, "extract", return_value=root), patch.object(self.module, "run", side_effect=killed), \
                        patch.object(self.module, "discard"), patch.object(self.module, "abandon"):
                    with self.assertRaises(KeyboardInterrupt):
                        self.module.transaction(args, root, None, root / "archive", "https://example.test/archive", "a" * 64,
                                                "platform", {"path": "/usr/bin/true"})
                self.assertEqual(self.module.read_json(root / "update/journal.json", {})["created"], None if existing else "platform")
                self.module.recover(args, root, None)
                self.assertEqual(store.exists(), existing)
                self.assertFalse((root / "update/journal.json").exists())

    def test_sessions_read_process_names_from_proc_on_linux_without_running_ps(self):
        (self.root / "sessions").mkdir()
        proc = self.root / "proc"
        for pid, name in {"1": "codex\n", "3": "vim\n", "4": "vim\n"}.items():
            (proc / pid).mkdir(parents=True)
            (proc / pid / "comm").write_text(name)
        for pid in ("1", "2", "3", "4"):
            (self.root / "sessions" / pid).write_text(f"release-{pid}")
        os.utime(self.root / "sessions/3", (0, 0))
        with patch("sys.platform", "linux"), patch.object(self.module, "PROC", proc), \
                patch.object(self.module.subprocess, "run", side_effect=AssertionError("ps must not run")):
            self.assertEqual(self.module.sessions(self.root, None), {1: "release-1", 4: "release-4"})
        self.assertEqual(sorted(path.name for path in (self.root / "sessions").iterdir()), ["1", "4"])

    @unittest.skipUnless(sys.platform.startswith("linux"), "reads the kernel's /proc")
    def test_sessions_name_a_real_linux_process_from_proc(self):
        (self.root / "sessions").mkdir()
        (self.root / "bin").mkdir()
        (self.root / "bin/codex").symlink_to(shutil.which("sleep"))
        running = subprocess.Popen([self.root / "bin/codex", "60"])
        self.addCleanup(running.wait)
        self.addCleanup(running.kill)
        finished = subprocess.Popen(["true"])
        finished.wait()
        for pid in (running.pid, finished.pid):
            marker = self.root / "sessions" / str(pid)
            marker.write_text(f"release-{pid}")
            os.utime(marker, (0, 0))
        self.assertEqual(self.module.sessions(self.root, None), {running.pid: f"release-{running.pid}"})
        self.assertEqual([path.name for path in (self.root / "sessions").iterdir()], [str(running.pid)])

    @patch("sys.platform", "darwin")
    def test_sessions_count_codex_processes_and_collect_drops_unlinked_objects(self):
        (self.root / "sessions").mkdir()
        listing = {"1": "/x/artifacts/codex", "2": "codex", "3": "vim", "4": "vim", "5": ""}
        for pid in listing:
            (self.root / "sessions" / pid).touch()
        os.utime(self.root / "sessions/4", (time.time(), time.time()))
        ran = lambda arguments, **keywords: types.SimpleNamespace(stdout=listing[arguments[-1]])
        os.utime(self.root / "sessions/3", (0, 0))
        with patch.object(self.module.subprocess, "run", side_effect=ran):
            self.assertEqual(sorted(self.module.sessions(self.root, None)), [1, 2, 4])
        self.assertEqual(sorted(path.name for path in (self.root / "sessions").iterdir()), ["1", "2", "4"])
        objects = self.root / "objects"
        objects.mkdir()
        (objects / "orphan").write_text("x")
        (objects / "shared").write_text("y")
        os.link(objects / "shared", self.root / "shared")
        self.module.collect(self.root)
        self.assertEqual([path.name for path in objects.iterdir()], ["shared"])

    def test_background_prune_keeps_the_current_and_previous_generations_and_those_open_sessions_run(self):
        releases = self.root / "releases"
        previous, stale, running = releases / ("1" * 32), releases / ("2" * 32), releases / ("4" * 32)
        for generation in (previous, stale, running):
            generation.mkdir()
            (generation / "receipt.json").write_text("{}")
        (self.root / "sessions").mkdir()
        (self.root / "sessions" / str(os.getpid())).write_text(running.name + "\n")
        (releases / ("failed-" + "3" * 32)).mkdir()
        (self.root / "previous").symlink_to(previous)
        removed = []
        args = types.SimpleNamespace(bin_dir=self.root / "bin")
        with patch.object(self.module, "remove_generation", side_effect=lambda old, *rest: removed.append(old.name)):
            self.module.prune(self.root, self.current, args)
        self.assertEqual(removed, [stale.name])
        self.assertFalse((releases / ("failed-" + "3" * 32)).exists())

    def test_downloads_retry_transient_errors_then_explain_the_failure(self):
        body, attempts = b"archive", []
        expected = self.module.hashlib.sha256(body).hexdigest()

        class Response:
            headers = {"Content-Length": str(len(body))}
            def __init__(self, data): self.data = data
            def __enter__(self): return self
            def __exit__(self, *arguments): return False
            def read(self, size):
                data, self.data = self.data, b""
                return data

        def opened(url, timeout):
            attempts.append(url)
            if len(attempts) < 3:
                raise urllib.error.URLError("connection reset")
            return Response(body)
        target = self.root / "archive"
        with patch.object(self.module, "opened", opened), patch.object(self.module.time, "sleep"):
            self.assertEqual(self.module.download("https://example.test/a", expected, target), len(body))
            self.assertEqual((len(attempts), target.read_bytes()), (3, body))
            target.unlink()
            with patch.object(self.module, "opened", side_effect=urllib.error.URLError("no route")), \
                    self.assertRaisesRegex(ValueError, r"Network error while contacting GitHub \(no route\); check your connection"):
                self.module.download("https://example.test/a", expected, target)
            missing = urllib.error.HTTPError("https://example.test/a", 404, "Not Found", {}, None)
            with patch.object(self.module, "opened", side_effect=missing), self.assertRaisesRegex(
                    ValueError, r"^https://example.test/a returned HTTP 404 \(Not Found\); check the version and release URL\.$"):
                self.module.download("https://example.test/a", expected, target)
            attempts.clear()
            def untrusted(url, timeout):
                attempts.append(url)
                raise urllib.error.URLError(ssl.SSLCertVerificationError("certificate verify failed"))
            with patch.object(self.module, "opened", untrusted), self.assertRaisesRegex(ValueError, "Install Certificates.command"):
                self.module.download("https://example.test/a", expected, target)
            self.assertEqual(len(attempts), 1)
        self.assertFalse(target.exists())

    def test_release_metadata_retries_transient_errors_but_not_missing_files(self):
        module, attempts = installer(), []

        class Response:
            def __enter__(self): return self
            def __exit__(self, *arguments): return False
            def read(self, size): return b'{"ok": true}'

        def opened(url, timeout):
            attempts.append(url)
            if len(attempts) == 1:
                raise ssl.SSLError("record layer failure")
            if len(attempts) == 2:
                raise module.http.client.IncompleteRead(b"")
            return Response()
        with patch.object(module, "opened", opened), patch.object(module.time, "sleep"):
            self.assertEqual(module.fetch_json("https://example.test/m", 100), {"ok": True})
            self.assertEqual(len(attempts), 3)
            missing = urllib.error.HTTPError("https://example.test/m", 404, "Not Found", {}, None)
            with patch.object(module, "opened", side_effect=missing) as refused, self.assertRaises(urllib.error.HTTPError):
                module.fetch_json("https://example.test/m", 100)
            self.assertEqual(refused.call_count, 1)

    def test_http_errors_name_the_requested_url_not_the_signed_redirect(self):
        signed = "https://objects.githubusercontent.com/asset?X-Amz-Signature=secret"
        forbidden = urllib.error.HTTPError(signed, 403, "Forbidden", {}, None)
        with patch.object(self.module.urllib.request, "urlopen", side_effect=forbidden), self.assertRaises(urllib.error.HTTPError) as caught:
            self.module.opened("https://github.com/dzkchen/oh-my-diff/releases/download/v1/a.tgz", 1)
        message = self.module.unreachable(caught.exception)
        self.assertIn("https://github.com/dzkchen/oh-my-diff/releases/download/v1/a.tgz returned HTTP 403", message)
        self.assertNotIn("secret", message)

    def test_downloads_retry_short_reads_and_stop_when_cancelled(self):
        body = b"archive"
        expected = self.module.hashlib.sha256(body).hexdigest()
        attempts = []

        class Response:
            def __init__(self, data): self.data, self.headers = data, {"Content-Length": str(len(body))}
            def __enter__(self): return self
            def __exit__(self, *arguments): return False
            def read(self, size):
                data, self.data = self.data, b""
                return data

        def opened(url, timeout):
            attempts.append(url)
            return Response(body[:3] if len(attempts) == 1 else body)
        target = self.root / "archive"
        with patch.object(self.module, "opened", opened), patch.object(self.module.time, "sleep"):
            self.assertEqual(self.module.download("https://example.test/a", expected, target), len(body))
        self.assertEqual(len(attempts), 2)
        stopped = self.module.threading.Event()
        stopped.set()
        target.unlink()
        with patch.object(self.module, "opened", side_effect=urllib.error.URLError("no route")) as refused, \
                self.assertRaisesRegex(ValueError, "download cancelled"):
            self.module.download("https://example.test/a", expected, target, stopped=stopped)
        refused.assert_not_called()

    def test_uninstall_removes_older_generations_before_current_and_cleans_leftovers(self):
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        older = self.root / "releases" / ("1" * 32)
        for generation in (self.current, older):
            (generation / "bin").mkdir(parents=True, exist_ok=True)
            (generation / "prefix").mkdir(exist_ok=True)
            (generation / "prefix/install.json").touch()
            (generation / "receipt.json").write_text("{}")
            (generation / self.module.RELEASE_MANIFEST).write_text("{}")
            (generation / self.module.RELEASE_SIGNATURE).write_text("sig")
        (older / "prefix/install.json").write_text(json.dumps({"broker": {"installed_path": "omd-broker"}}))
        (older / "prefix/personal.txt").write_text("keep")
        (self.root / "previous").symlink_to(older)
        (self.root / "releases/failed-stranded/prefix").mkdir(parents=True)
        (self.root / "releases" / ("2" * 32)).mkdir()
        (self.root / "releases" / ("2" * 32) / ".DS_Store").touch()
        (self.root / "update/staged").mkdir(parents=True)
        (self.root / "update/staged/package.tar.xz").touch()
        (self.root / "sessions").mkdir()
        (self.root / "catalog").mkdir()

        def package(generation, upstream, directory, *arguments):
            self.assertEqual(arguments, ("uninstall", "--keep-broker") if generation == older else ("uninstall",))
            if (generation / "prefix/personal.txt").exists():
                raise ValueError("installation prefix contains unmanaged files")
            shutil.rmtree(generation / "prefix")

        args = types.SimpleNamespace(json=True, session=None)
        holder = self.module.flocked(self.root / ".install.lock")
        waiter = open(self.root / ".install.lock", "a+")
        waited = threading.Thread(target=self.module.fcntl.flock, args=(waiter, self.module.fcntl.LOCK_EX))
        waited.start()
        try:
            with patch.object(self.module, "package", side_effect=package), patch.object(self.module, "status"), \
                    patch("builtins.print"):
                with self.assertRaisesRegex(ValueError, "unmanaged files"):
                    self.module.uninstall(args, self.root, bin_dir, self.current)
                self.assertTrue((self.root / "current").is_symlink() and (self.current / "receipt.json").is_file())
                self.assertEqual(self.module.pointer(self.root, "previous"), older)
                (older / "prefix/personal.txt").unlink()
                self.module.uninstall(args, self.root, bin_dir, self.current)
            self.assertIsNone(self.module.flocked(self.root / ".install.lock"), "a fresh entrant waits for the holder")
            holder.close()
            waited.join(5)
            self.assertFalse(waited.is_alive())
            self.assertIsNone(self.module.flocked(self.root / ".install.lock"), "a fresh entrant waits for the waiter")
            self.assertEqual(os.fstat(waiter.fileno()).st_ino, (self.root / ".install.lock").stat().st_ino)
        finally:
            holder.close()
            waiter.close()
            waited.join(5)
        self.assertEqual(sorted(path.name for path in self.root.iterdir()), [".install.lock", "bin", "stores"])
        self.assertFalse((self.root / "releases").exists())
        self.assertTrue((self.root / "stores/platform/mods.json").is_file())

    def test_a_waiter_on_a_removed_install_lock_retries_and_never_recreates_the_root(self):
        root = self.root / "fresh"
        root.mkdir()
        lock = root / ".install.lock"
        for removed in ((lock,), (lock, root)):
            holder = self.module.flocked(lock)
            acquired = []
            with patch.object(self.module, "say"):
                waiting = threading.Thread(target=lambda: acquired.append(self.module.flocked(lock, "waiting")))
                waiting.start()
                time.sleep(0.2)
                lock.unlink()
                if root in removed:
                    root.rmdir()
                holder.close()
                waiting.join(5)
            self.assertFalse(waiting.is_alive())
            if root in removed:
                self.assertEqual((acquired, root.exists()), ([None], False))
                continue
            with acquired[0]:
                self.assertEqual(os.fstat(acquired[0].fileno()).st_ino, lock.stat().st_ino)
                self.assertIsNone(self.module.flocked(lock), "a fresh entrant waits for the retried holder")

    def test_an_uninstall_that_waited_for_another_uninstall_succeeds(self):
        root = self.root / "fresh"
        argv = ["install.sh", "uninstall", "--root", str(root), "--bin-dir", str(self.root / "bin")]
        with patch.object(sys, "argv", argv), patch.object(self.module, "flocked", return_value=None), \
                patch.object(self.module, "say") as said, patch.object(self.module, "uninstall") as removed:
            self.module.main()
        said.assert_called_once_with("Oh My Diff was uninstalled while this command waited.")
        removed.assert_not_called()

    def test_uninstall_succeeds_when_a_new_caller_recreates_the_lock_before_the_root_is_removed(self):
        root = self.root / "fresh"
        root.mkdir()
        remove = Path.rmdir

        def rmdir(path):
            (path / ".install.lock").touch()
            remove(path)

        with patch.object(sys, "argv", ["install.sh", "uninstall", "--root", str(root), "--bin-dir", str(self.root / "bin")]), \
                patch.object(self.module, "recover"), patch.object(self.module, "uninstall"), \
                patch.object(self.module.Path, "rmdir", rmdir):
            self.module.main()
        self.assertEqual([path.name for path in root.iterdir()], [".install.lock"])

    def test_uninstall_publishes_its_launch_gate_before_checking_for_sessions(self):
        bin_dir = self.root / "bin"
        (self.root / "sessions").mkdir()
        (self.root / "sessions/1").touch()
        gated = []
        seen = self.module.sessions
        with patch.object(self.module, "sessions", side_effect=lambda *arguments: gated.append((self.root / "update/journal.json").exists()) or seen(*arguments)), \
                patch.object(self.module, "package", side_effect=AssertionError("removed under a session")), patch.object(self.module, "status"), \
                patch.object(self.module, "set_links"):
            with self.assertRaises(self.module.SessionsOpen):
                self.module.uninstall(types.SimpleNamespace(json=True, session=None), self.root, bin_dir, self.current)
        self.assertEqual((gated, (self.root / "update/journal.json").exists()), ([True], False))
        self.assertTrue((self.current / "receipt.json").is_file())

    def test_uninstall_removes_catalog_and_purge_removes_stores_without_touching_codex(self):
        for purge in (False, True):
            with self.subTest(purge=purge), tempfile.TemporaryDirectory(dir=self.root) as temporary:
                root = Path(temporary)
                current = root / "releases" / ("1" * 32)
                (current / "prefix").mkdir(parents=True)
                (current / "prefix/install.json").write_text("{}")
                (current / "receipt.json").write_text("{}")
                (root / "current").symlink_to(current)
                for relative in ("catalog/mod/source.ts", "stores/full/credentials.json", "objects/source"):
                    path = root / relative
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text("owned")
                codex = root / "codex"
                codex.mkdir()
                (codex / "config.toml").write_text("user settings")
                (root / "stores/full/external-source").symlink_to(codex, target_is_directory=True)
                (root / "personal.txt").write_text("user file")
                printed = []
                calls = []

                def package(generation, upstream, bin_dir, action, *args):
                    calls.append(action)
                    if action != "purge-accounts":
                        shutil.rmtree(generation / "prefix")

                with patch.object(self.module, "package", side_effect=package), patch.dict(os.environ, {"PATH": str(root / "bin")}), \
                        patch.object(self.module, "status"), \
                        patch("builtins.print", side_effect=printed.append):
                    self.module.uninstall(types.SimpleNamespace(json=True, session=None, purge=purge), root, root / "bin", current)
                result = json.loads(printed[0])
                self.assertTrue(result["uninstalled"])
                self.assertFalse((root / "catalog").exists())
                self.assertFalse((root / "objects").exists())
                self.assertFalse((root / "releases").exists())
                self.assertEqual((root / "stores/full/credentials.json").exists(), not purge)
                self.assertIn("purged_stores" if purge else "preserved_stores", result)
                if not purge:
                    self.assertIn("--purge", result["purge_option"])
                self.assertEqual((codex / "config.toml").read_text(), "user settings")
                self.assertEqual((root / "personal.txt").read_text(), "user file")
                self.assertEqual(calls, ["purge-accounts", "uninstall"] if purge else ["uninstall"])

    def test_a_new_profile_store_keeps_the_update_settings_of_the_one_it_replaces(self):
        self.settings = {"checks": "off", "pin": "0.1.0"}
        self.write_settings()
        install = json.loads((self.current / "prefix/install.json").read_text())
        (self.current / "prefix/install.json").write_text(json.dumps(install | {"manager": {"installed_path": "/manager"}}))
        args = types.SimpleNamespace(asset_url="https://example.test/a.tar.xz", asset_sha256="a" * 64, releases_url=None,
                                     channel=None, session=None, json=True, bin_dir=self.root / "bin")
        for profile, carried in (("platform", False), ("full", True)):
            with self.subTest(profile=profile), \
                    patch.object(self.module, "profile_choice", return_value=profile), \
                    patch.object(self.module, "path_plan", return_value={"shadowing": None, "profile": None, "write": False, "present": False}), \
                    patch.object(self.module, "refuse_sessions"), patch.object(self.module, "download", return_value=0), \
                    patch.object(self.module, "transaction", return_value={}), patch.object(self.module, "run") as ran, \
                    patch.object(self.module, "upstream_binary", return_value={"path": "/usr/bin/true", "version": "codex-cli 0.167.0"}), \
                    patch("builtins.print"):
                self.module.install(args, self.root, self.current)
            settings = [json.loads(call.args[0][-1]) for call in ran.call_args_list if call.args[0][1] == "settings"]
            self.assertEqual(settings, [{"checks": "off", "auto": "off", "channel": "stable", "cadence": "daily", "pin": "0.1.0"}]
                             if carried else [])

    def test_update_uninstall_and_status_print_text_unless_json_is_asked_for(self):
        self.assertEqual(self.module.update_text("now", {"mods_updated": [], "added": ["omd_new"]}),
                         "New mods, off until you install them (omd install ID or /mods): omd_new.")
        self.assertEqual(self.module.update_text("now", {"mods_updated": [], "refused": ["omd_new"]}),
                         "These mods need a newer Oh My Diff and wait for the next release: omd_new.")
        self.assertEqual(self.module.update_text("now", {"mods_updated": []}), "Updated the mod directory.")
        changes = {"retired": ["omd_old"], "left_off": ["omd_new"], "capabilities": {"omd_git": ["exec", "network"]}}
        self.assertEqual(self.module.update_text("now", {"active": "/g", "version": "0.2.0", "profile_label": "OMD+", "changes": changes}),
                         "Oh My Diff 0.2.0 (OMD+) is installed. Restart codex to use it.\nRetired and turned off: omd_old.\n"
                         "New default mods, left off (turn them on in /mods): omd_new.\nNew permissions: omd_git (exec, network).")
        self.assertEqual(self.module.update_text("now", {"mods_updated": ["omd_logo"], "capabilities": {}}), "Updated first-party mods: omd_logo.")
        carried = {"catalog_updated": ["omd_usage"], "needs_review": ["omd_git"]}
        lines = ["Updated mods you installed from the catalog: omd_usage.",
                 "These installed mods need your review before they update; run omd mods update ID for each: omd_git."]
        self.assertEqual(self.module.change_lines(carried), lines)
        self.assertEqual(self.module.update_text("now", {"mods_updated": ["omd_logo"], "needs_review": ["omd_git"]}).splitlines(),
                         ["Updated first-party mods: omd_logo.", lines[1]])
        self.assertEqual(self.module.update_text("checks", {"checks": "off", "profiles": ["full", "platform"]}),
                         "Update checks: off (OMD+, OMD Core).")
        self.assertEqual(self.module.update_text("now", {"installed": "0.1.0", "up_to_date": False, "error": "offline"}),
                         "Oh My Diff 0.1.0: the check failed: offline")
        removed = {"uninstalled": True, "preserved_stores": str(self.home / "s"),
                   "purge_option": "omd uninstall --purge removes OMD mod data and saved sign-ins too",
                   "path_removed_from": [str(self.home / ".zshrc")], "restored_upstream": "/opt/homebrew/bin/codex"}
        self.assertEqual(self.module.uninstall_text(removed).splitlines(), [
            "Oh My Diff is uninstalled. Codex data stays.",
            "Mod data stays in ~/s; omd uninstall --purge removes OMD mod data and saved sign-ins too.",
            "Removed OMD from PATH in ~/.zshrc.", "codex now runs /opt/homebrew/bin/codex."])
        printed = []
        with patch("builtins.print", side_effect=printed.append):
            self.module.report(types.SimpleNamespace(json=False), {"a": 1}, "text")
            self.module.report(types.SimpleNamespace(json=True), {"a": 1}, "text")
        self.assertEqual(printed, ["text", '{\n  "a": 1\n}'])

    def test_update_reports_check_results_and_bad_actions_in_one_line(self):
        status = {"installed": "0.1.0", "available": None, "mods": None, "error": None, "checked_at": 1}
        self.assertEqual(self.module.latest_summary(status), "up to date")
        self.assertEqual(self.module.latest_summary(status | {"available": {"version": "0.2.0"}}),
                         "0.2.0 is available: run omd update")
        blocked = {"version": "0.2.0", "reasons": ["put node on PATH"]}
        self.assertEqual(self.module.latest_summary(status | {"blocked": blocked}), "0.2.0 can't be installed: put node on PATH")
        self.assertEqual(self.module.latest_summary(status | {"installed": "0.2.0", "blocked": blocked}), "up to date")
        self.assertEqual(self.module.latest_summary(status | {"held": {"version": "0.2.0"}}), "rolled back from 0.2.0")
        self.published = [release("0.2.0", upstream_tag="rust-v0.163.0"), release("0.1.0")]
        with self.assertRaisesRegex(ValueError, r"^Oh My Diff 0\.2\.0 can't be installed: upstream Codex 0\.163\.x is required"):
            self.module.manual(types.SimpleNamespace(action=None, value=None), self.root, self.current)
        with patch.object(self.module.sys, "argv", ["install.sh", "update", "bogus"]), \
                self.assertRaisesRegex(ValueError, "^omd update: argument action: invalid choice: 'bogus'"):
            self.module.Parser(prog="install.sh").error("argument action: invalid choice: 'bogus'")

    def test_uninstall_cleanup_failure_is_reported_and_the_purge_journal_resumes(self):
        bin_dir = self.root / "bin"
        (self.root / "catalog").mkdir()
        (self.root / "catalog/source.ts").write_text("cached")
        original = shutil.rmtree

        def remove(path, *args, **kwargs):
            if Path(path) == self.root / "catalog":
                raise PermissionError("catalog is locked")
            return original(path, *args, **kwargs)

        def package(generation, *args):
            if "purge-accounts" not in args:
                shutil.rmtree(generation / "prefix")

        with patch.object(self.module, "package", side_effect=package), patch.object(self.module, "status"), \
                patch.object(self.module.shutil, "rmtree", side_effect=remove), \
                self.assertRaisesRegex(PermissionError, "catalog is locked"):
            self.module.uninstall(types.SimpleNamespace(json=True, session=None, purge=True), self.root, bin_dir, self.current)
        journal = self.root / "update/journal.json"
        self.assertTrue(json.loads(journal.read_text())["purge"])
        args = types.SimpleNamespace(bin_dir=bin_dir)
        result = self.module.resume_uninstall(args, self.root)
        self.assertTrue(result["uninstalled"])
        self.assertFalse((self.root / "stores").exists())
        self.assertFalse((self.root / "catalog").exists())
        self.assertFalse(journal.exists())

    def test_uninstall_purge_unlinks_a_replaced_store_without_following_it(self):
        with tempfile.TemporaryDirectory(dir=self.root) as temporary:
            root = Path(temporary)
            (root / "releases").mkdir()
            self.module.update_dir(root)
            (root / "update/journal.json").write_text("{}")
            (root / "stores").symlink_to(self.root / "stores", target_is_directory=True)
            self.module.uninstalled(root, root / "bin", purge=True)
            self.assertFalse((root / "stores").is_symlink())
            self.assertTrue((self.root / "stores/platform/mods.json").is_file())

    def test_uninstall_purge_keeps_the_current_install_when_account_signout_fails(self):
        with patch.object(self.module, "package", side_effect=ValueError("Could not sign out OMD Claude account work")) as called, \
                patch.object(self.module, "status"), \
                self.assertRaisesRegex(ValueError, "Could not sign out"):
            self.module.uninstall(types.SimpleNamespace(json=True, session=None, purge=True), self.root, self.root / "bin", self.current)
        self.assertEqual(called.call_args.args[-1], "purge-accounts")
        self.assertTrue((self.current / "prefix/install.json").is_file())
        self.assertTrue((self.root / "stores/platform/mods.json").is_file())
        self.assertFalse((self.root / "update/journal.json").exists())

    def test_uninstall_waits_for_an_inflight_download_before_removing_its_cache(self):
        update = self.module.update_dir(self.root)
        (update / "journal.json").write_text("{}")
        held = self.module.flocked(update / ".stage.lock")
        done = threading.Event()
        errors = []

        def cleanup():
            try:
                self.module.uninstalled(self.root, self.root / "bin", purge=True)
            except BaseException as error:
                errors.append(error)
            finally:
                done.set()

        worker = threading.Thread(target=cleanup)
        worker.start()
        try:
            self.assertFalse(done.wait(0.1), "cleanup removed a download's cache while it was still locked")
            self.assertTrue((update / "journal.json").is_file())
        finally:
            held.close()
            worker.join(5)
        self.assertFalse(worker.is_alive())
        self.assertEqual(errors, [])
        self.assertFalse(update.exists())

    def test_background_tick_does_not_recreate_update_files_during_or_after_uninstall(self):
        with self.module.flocked(self.root / ".install.lock"), \
                patch.object(self.module, "probe", side_effect=AssertionError("started a check while uninstalling")):
            self.module.tick(types.SimpleNamespace(), self.root, self.current)
        self.assertFalse((self.root / "update").exists())
        self.module.tick(types.SimpleNamespace(), self.root, None)
        self.assertFalse((self.root / "update").exists())

    def test_rollback_recovers_a_damaged_current_installation(self):
        bin_dir = self.root / "bin"
        older = self.root / "releases" / ("1" * 32)
        (older / "prefix").mkdir(parents=True)
        (older / "receipt.json").write_text(json.dumps({"schema": 1, "generation": older.name, "profile": "platform", "version": "0.0.9"}))
        receipt = json.loads((self.current / "receipt.json").read_text()) | {"version": "0.1.0"}
        (self.current / "receipt.json").write_text(json.dumps(receipt))
        (self.root / "previous").symlink_to(older)

        def status(generation, upstream, directory):
            if generation == self.current:
                raise ValueError(f"managed artifact changed: {generation}/codex")
            return {"profile": "platform"}

        with patch.object(self.module, "status", side_effect=status), patch.object(self.module, "package") as packaged, \
                patch("builtins.print"):
            self.module.rollback(types.SimpleNamespace(json=True, session=None, upstream=None), self.root, bin_dir, self.current)
        self.assertEqual([(call.args[0], call.args[3:]) for call in packaged.call_args_list],
                         [(older, ("reconcile",)), (self.current, ("catalog-align", "--to", older / "prefix"))])
        self.assertEqual(self.module.pointer(self.root, "current"), older)
        self.assertEqual(self.module.pointer(self.root, "previous"), self.current)
        self.assertEqual(os.readlink(bin_dir / "codex"), str(self.root / "current/bin/codex"))

    def test_status_and_rollback_work_after_the_upstream_codex_is_removed(self):
        older = self.root / "releases" / ("1" * 32)
        (older / "prefix").mkdir(parents=True)
        (older / "receipt.json").write_text(json.dumps({"schema": 1, "generation": older.name, "profile": "platform", "version": "0.0.9"}))
        receipt = json.loads((self.current / "receipt.json").read_text()) | {
            "version": "0.1.0", "upstream": {"path": str(self.root / "removed/codex")}}
        (self.current / "receipt.json").write_text(json.dumps(receipt))
        (self.root / "previous").symlink_to(older)
        self.module.upstream_binary = lambda *arguments, **keywords: self.module.fail("no upstream codex")
        self.assertEqual(self.module.recorded_upstream(self.current), Path("/nonexistent/codex"))
        upstream = Path(tempfile.mkdtemp(dir=self.root)) / "codex"
        upstream.write_text("")
        (self.current / "receipt.json").write_text(json.dumps(receipt | {"upstream": {"path": str(upstream)}}))
        self.assertEqual(self.module.recorded_upstream(self.current), upstream)
        upstream.unlink()
        with patch.object(self.module, "status", return_value={"profile": "platform"}) as checked, \
                patch.object(self.module, "package") as packaged, patch("builtins.print"):
            self.module.rollback(types.SimpleNamespace(json=True, session=None, upstream=None), self.root,
                                 self.root / "bin", self.current)
        self.assertEqual({call.args[1] for call in checked.call_args_list + packaged.call_args_list},
                         {Path("/nonexistent/codex")})
        self.assertEqual(self.module.pointer(self.root, "current"), older)

    def test_interrupted_uninstall_finishes_on_the_next_start(self):
        real_unlink, real_rmdir = Path.unlink, Path.rmdir
        for point in ("launcher", "receipt", "pointer"):
            with self.subTest(point=point), tempfile.TemporaryDirectory(dir=self.root) as temporary:
                root = Path(temporary)
                bin_dir = root / "bin"
                bin_dir.mkdir()
                (bin_dir / "codex").write_text("upstream codex")
                (bin_dir / "omd-mod").symlink_to(root / "upstream-omd-mod")
                current = root / "releases" / ("1" * 32)
                (current / "bin").mkdir(parents=True)
                (current / "prefix/management").mkdir(parents=True)
                (current / "prefix/install.json").write_text("{}")
                for name in self.module.LINKS:
                    (current / "bin" / name).write_text(name)
                (current / "receipt.json").write_text(json.dumps({"schema": 1, "generation": current.name, "bin_dir": str(bin_dir)}))
                (root / "current").symlink_to(current)
                (root / "stores/platform").mkdir(parents=True)
                (root / "stores/platform/mods.json").write_text("{}")
                self.module.set_links(root, bin_dir)

                def package(generation, upstream, directory, *arguments):
                    prefix = generation / "prefix"
                    (prefix / ".uninstall.json").write_text("{}")
                    (generation / "bin/codex").unlink()
                    if point == "launcher":
                        raise OSError("interrupted")
                    shutil.rmtree(prefix)

                def unlink(path, *arguments, **keywords):
                    if point == "receipt" and path.name == "receipt.json" or point == "pointer" and path == root / "current":
                        raise OSError("interrupted")
                    real_unlink(path, *arguments, **keywords)

                def rmdir(path):
                    if point == "prefix" and path.name == "bin" or point == "generation" and path == current:
                        raise OSError("interrupted")
                    real_rmdir(path)

                args = types.SimpleNamespace(json=True, session=None, upstream=None, bin_dir=None, root=root, command="uninstall",
                                             action=None, value=None)
                with patch.object(self.module, "package", side_effect=package), patch.object(self.module, "status"), \
                        patch.object(Path, "unlink", unlink), patch.object(Path, "rmdir", rmdir), \
                        self.assertRaisesRegex(OSError, "interrupted"):
                    self.module.uninstall(args, root, bin_dir, current)
                self.assertTrue((root / "update/journal.json").is_file())
                self.assertEqual((bin_dir / "codex").read_text(), "upstream codex")
                printed = []
                with patch.object(sys, "argv", ["install.sh", "uninstall", "--json", "--root", str(root)]), \
                        patch.object(self.module, "package", side_effect=AssertionError("package code is not needed")), \
                        patch("builtins.print", side_effect=printed.append):
                    self.module.main()
                self.assertTrue(json.loads(printed[0])["uninstalled"])
                self.assertEqual(sorted(path.name for path in root.iterdir()), [".install.lock", "bin", "stores"])
                self.assertFalse((root / "releases").exists())
                self.assertEqual((root / "stores/platform/mods.json").read_text(), "{}")
                self.assertEqual(sorted(path.name for path in bin_dir.iterdir()), ["codex", "omd-mod"])
                self.assertEqual((bin_dir / "codex").read_text(), "upstream codex")
                self.assertEqual(os.readlink(bin_dir / "omd-mod"), str(root / "upstream-omd-mod"))

    def test_uninstall_journal_for_an_unjournaled_nonempty_prefix_relinks_instead_of_retrying(self):
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        (bin_dir / "codex").write_text("upstream codex")
        (self.current / "bin").mkdir(parents=True, exist_ok=True)
        (self.current / "prefix/install.json").unlink()
        (self.current / "prefix/stray.txt").write_text("stray")
        for name in self.module.LINKS:
            (self.current / "bin" / name).write_text(name)
        self.module.write_json(self.module.update_dir(self.root) / "journal.json",
                               {"uninstall": self.current.name, "bin_dir": str(bin_dir)})
        args = types.SimpleNamespace(bin_dir=bin_dir)
        self.assertIsNone(self.module.resume_uninstall(args, self.root))
        self.assertFalse((self.root / "update/journal.json").exists())
        self.assertTrue(self.module.managed(self.root, bin_dir / "codex", "codex"))
        self.assertEqual((self.current / "prefix/stray.txt").read_text(), "stray")

    def test_a_damaged_installation_is_reported_and_replaced_or_removed_only_when_confirmed(self):
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        for name in self.module.LINKS:
            (bin_dir / name).symlink_to(self.root / "current/bin" / name)
        (bin_dir / "codex.before-omd").write_text("upstream codex")
        argv = lambda command, *flags: ["install.sh", command, "--root", str(self.root), *flags]

        def main(command, *flags):
            printed = []
            with patch.object(sys, "argv", argv(command, *flags)), patch("builtins.print", side_effect=lambda *line, file=None, **keywords: file or printed.append(line[0])), \
                    patch.object(self.module, "package", side_effect=AssertionError("package code is not trusted")), \
                    self.terminal(None):
                self.module.main()
            return printed

        folder = ("--bin-dir", str(bin_dir))
        with patch.object(self.module, "status", side_effect=self.module.Damaged("managed file differs")):
            with self.assertRaises(SystemExit):
                main("status", *folder)
            with self.assertRaisesRegex(ValueError, "needs a terminal; pass --yes"):
                main("uninstall", *folder)
            self.assertTrue((self.current / "receipt.json").is_file())
        with patch.object(self.module, "status", side_effect=ValueError("mod store API no longer matches the installation")):
            for command in ("status", "uninstall"):
                with self.subTest(command=command), self.assertRaisesRegex(ValueError, "mod store API"):
                    main(command, "--yes", *folder)
            self.assertTrue((self.current / "receipt.json").is_file())
        (self.current / "receipt.json").unlink()
        shutil.rmtree(self.current)
        for kind in ("status", "update"):
            with self.subTest(kind=kind), self.assertRaises(SystemExit if kind == "status" else ValueError):
                main(kind, *folder)
        with self.assertRaisesRegex(ValueError, "pass --bin-dir"):
            main("uninstall", "--yes")
        self.module.save(self.root, bin_dir=str(bin_dir))
        with tempfile.TemporaryDirectory() as scratch:
            profile = Path(scratch) / "left-profile"
            profile.write_text("x")
            with patch.object(self.module, "APPARMOR_PROFILE", profile):
                printed = main("uninstall", "--yes")
        self.assertIn("Oh My Diff is uninstalled", printed[0])
        self.assertIn(f"The AppArmor profile {profile} is still installed", printed[0])
        self.assertTrue((self.root / "stores").is_dir())
        self.assertFalse((self.root / "current").is_symlink() or (self.root / "releases").exists())
        self.assertEqual((bin_dir / "codex").read_text(), "upstream codex")

    def test_install_replaces_a_damaged_installation_only_after_confirmation(self):
        args = types.SimpleNamespace(asset_url=None, asset_sha256=None, releases_url="https://localhost/releases", channel="stable",
                                     session=None, json=True, bin_dir=self.root / "bin", yes=False)
        self.published = [release("0.1.1")]
        with patch.object(self.module, "profile_choice", return_value="platform"), \
                patch.object(self.module, "path_plan", return_value={"shadowing": None, "profile": None, "write": False, "present": False}), \
                patch.object(self.module, "refuse_sessions"), patch.object(self.module, "download", return_value=0), \
                patch.object(self.module, "set_policy"), patch("builtins.print"):
            with self.terminal("n\n"), self.assertRaisesRegex(ValueError, "Cancelled; nothing changed"):
                self.module.install(args, self.root, None, "current points nowhere")
            with patch.object(self.module, "transaction", side_effect=[self.module.Damaged("managed file differs"), {}]) as run, \
                    self.terminal("y\n"):
                self.module.install(args, self.root, self.current)
            self.assertEqual([call.args[2] for call in run.call_args_list], [self.current, None])

    def test_install_requires_asset_url_and_sha256_together(self):
        self.module.download = lambda *arguments: self.fail("downloaded without a pinned pair")
        for url, sha256 in (("https://example.invalid/x", None), (None, "a" * 64)):
            with self.assertRaisesRegex(ValueError, "together"):
                self.module.install(types.SimpleNamespace(asset_url=url, asset_sha256=sha256), self.root, self.current)

    def test_installer_ignores_modules_in_the_working_directory(self):
        planted = self.root / "planted.txt"
        (self.root / "argparse.py").write_text(f"open({str(planted)!r}, 'w').close()\n")
        result = subprocess.run(["sh", ROOT / "install.sh", "--help"], cwd=self.root, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(planted.exists())

    def test_installer_skips_a_python_that_fails_the_arm64_probe(self):
        tools = self.root / "tools"
        tools.mkdir()
        ran = self.root / "ran.txt"
        (tools / "python3.14").write_text(f'#!/bin/sh\n[ "$1" = -c ] && exit 1\necho run >> "{ran}"\n')
        (tools / "python3.14").chmod(0o755)
        result = subprocess.run(["sh", ROOT / "install.sh", "--help"], capture_output=True, text=True,
                                env=os.environ | {"PATH": f"{tools}{os.pathsep}{os.environ['PATH']}", "OMD_PYTHON": ""})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("usage: install.sh", result.stdout)
        self.assertFalse(ran.exists())

    def test_a_refused_install_leaves_only_the_install_lock(self):
        fresh = self.root / "fresh"
        result = subprocess.run(["sh", ROOT / "install.sh", "--root", fresh, "--asset-url", "https://example.invalid/x"],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("together", result.stderr)
        self.assertEqual([path.name for path in fresh.iterdir()], [".install.lock"])


class Targets(unittest.TestCase):
    def setUp(self):
        self.module = installer()

    def test_the_target_follows_the_system_and_machine(self):
        for system, machine, target, label in (("darwin", "arm64", MACOS, "Apple Silicon macOS"),
                                               ("linux", "x86_64", LINUX_X86, "Linux x86_64"), ("linux", "amd64", LINUX_X86, "Linux x86_64"),
                                               ("linux", "aarch64", LINUX_ARM, "Linux aarch64"), ("linux", "arm64", LINUX_ARM, "Linux aarch64")):
            with self.subTest(system=system, machine=machine), patch("sys.platform", system), \
                    patch("platform.machine", return_value=machine):
                self.assertEqual(self.module.current_target(), target)
                self.assertEqual(install_support.host_target(), target)
                self.assertEqual(self.module.platform_label(), label)

    def test_other_systems_and_machines_fail_with_the_supported_list(self):
        for system, machine in (("darwin", "x86_64"), ("linux", "riscv64"), ("linux", "s390x"), ("win32", "AMD64"), ("freebsd14", "amd64")):
            with self.subTest(system=system, machine=machine), patch("sys.platform", system), \
                    patch("platform.machine", return_value=machine):
                self.assertIsNone(install_support.host_target())
                with self.assertRaisesRegex(ValueError, r"^Oh My Diff supports Apple Silicon macOS and 64-bit Linux \(x86_64 or aarch64\); this is "):
                    self.module.current_target()
                with self.assertRaisesRegex(ValueError, "supports Apple Silicon macOS and 64-bit Linux"):
                    self.module.install(types.SimpleNamespace(asset_url=None, asset_sha256=None), Path("/nonexistent"), None)

    def test_the_installer_and_the_package_manager_agree_on_the_targets(self):
        self.assertEqual(self.module.TARGETS, install_support.TARGETS)

    def test_macos_keeps_its_manifest_name_and_each_linux_target_has_its_own(self):
        self.assertEqual(self.module.release_asset(MACOS), "omd-release.json")
        self.assertEqual(self.module.release_asset(LINUX_X86), "omd-release-x86_64-unknown-linux-musl.json")
        self.assertEqual(self.module.release_asset(LINUX_ARM), "omd-release-aarch64-unknown-linux-musl.json")


class LinuxPreflight(unittest.TestCase):
    def setUp(self):
        self.module = installer()
        self.temporary = tempfile.TemporaryDirectory(prefix="omd-preflight-test-")
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name)
        patch.object(self.module, "host_target", return_value=LINUX_X86).start()
        patch.object(self.module, "OS_RELEASE", (str(self.base / "missing"),)).start()
        patch.object(self.module, "LSM_LIST", self.base / "no-lsm").start()
        patch.object(self.module, "PROC_SYS", self.base / "proc-sys").start()
        patch.object(self.module.os, "geteuid", return_value=1000).start()
        self.addCleanup(patch.stopall)

    def sysctls(self, **values):
        for name, value in values.items():
            path = self.base / "proc-sys" / name.replace("__", "/")
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"{value}\n")

    def preflight(self, **found):
        shown = io.StringIO()
        with patch.object(self.module, "sandbox_probe", return_value={"landlock": 6, "notification": 0, "namespaces": True} | found), \
                contextlib.redirect_stderr(shown):
            try:
                self.module.sandbox_preflight()
            except ValueError as error:
                return shown.getvalue(), str(error)
        return shown.getvalue(), None

    def test_a_working_sandbox_prints_one_line(self):
        shown, error = self.preflight()
        self.assertIsNone(error)
        self.assertRegex(shown, r"Sandbox +Landlock 6, seccomp notifications, user namespaces\n")
        self.assertNotIn("User namespaces", shown)

    def test_a_kernel_without_landlock_fails_with_the_kernel_requirement(self):
        shown, error = self.preflight(landlock=-errno.ENOSYS)
        self.assertRegex(" ".join(error.split()), r"nothing was installed\. - Landlock is missing: Linux \S+ has none \(it needs Linux 5\.13 or later built with CONFIG_SECURITY_LANDLOCK\)")
        self.assertEqual(shown, "")

    def test_disabled_landlock_names_the_lsm_boot_parameter_for_the_distribution(self):
        self.base.joinpath("no-lsm").write_text("lockdown,capability,landlock,yama,apparmor\n")
        for ids, expected in ((["ubuntu", "debian"], "add lsm=landlock,lockdown,yama,apparmor to GRUB_CMDLINE_LINUX in /etc/default/grub and run sudo update-grub. Then reboot."),
                              (["rocky", "rhel", "centos", "fedora"], 'sudo grubby --update-kernel=ALL --args="lsm=landlock,lockdown,yama,apparmor". Then reboot.'),
                              (["arch"], "add lsm=landlock,lockdown,yama,apparmor to your boot loader's kernel command line. Then reboot.")):
            with self.subTest(ids=ids), patch.object(self.module, "distro_ids", return_value=ids):
                error = self.preflight(landlock=-errno.EOPNOTSUPP)[1]
                self.assertIn("is built into Linux", " ".join(error.split()))
                self.assertIn(expected, " ".join(error.split()))
        self.base.joinpath("no-lsm").unlink()
        self.assertIn("lsm=landlock,<the modules listed by: cat /sys/kernel/security/lsm>", " ".join(self.preflight(landlock=-errno.EOPNOTSUPP)[1].split()))

    def test_wsl_gets_windows_side_landlock_fixes_instead_of_kernel_or_grub_advice(self):
        self.base.joinpath("no-lsm").write_text("lockdown,capability,landlock,yama\n")
        uname = lambda release: patch.object(self.module.os, "uname", return_value=types.SimpleNamespace(release=release, machine="x86_64"))
        with uname("4.4.0-19041-Microsoft"):
            self.assertIn("wsl --set-version <distro> 2", " ".join(self.preflight(landlock=-errno.ENOSYS)[1].split()))
        with uname("5.15.153.1-microsoft-standard-WSL2"), patch.object(self.module, "distro_ids", return_value=["ubuntu", "debian"]):
            missing = " ".join(self.preflight(landlock=-errno.ENOSYS)[1].split())
            self.assertIn("wsl --update", missing)
            self.assertNotIn("newer kernel", missing)
            disabled = " ".join(self.preflight(landlock=-errno.EOPNOTSUPP)[1].split())
            self.assertIn("kernelCommandLine = lsm=landlock,lockdown,yama under [wsl2] in %UserProfile%\\.wslconfig", disabled)
            self.assertIn("wsl --shutdown", disabled)
            self.assertNotIn("grub", disabled)

    def test_root_gets_commands_without_sudo(self):
        with patch.object(self.module, "distro_ids", return_value=["debian"]), patch.object(self.module.os, "geteuid", return_value=0):
            self.assertIn("in /etc/default/grub and run update-grub.", " ".join(self.preflight(landlock=-errno.EOPNOTSUPP)[1].split()))

    def test_blocked_landlock_and_missing_user_notification_are_both_reported(self):
        error = " ".join(self.preflight(landlock=-errno.EPERM, notification=-errno.ENOSYS)[1].split())
        self.assertIn("- Landlock is blocked here (Operation not permitted). A container's seccomp profile can hide it", error)
        self.assertIn("- seccomp user notification is unavailable (Function not implemented). It needs Linux 5.0 or later", error)

    def test_missing_user_namespaces_warn_with_their_effect_and_the_matching_fix(self):
        cases = (({"kernel__apparmor_restrict_unprivileged_userns": 1}, "Ubuntu 23.10 and later", "omd-package sandbox enable-namespaces: it asks before it uses sudo to add a root-owned copy of the Oh My Diff sandbox helper and a profile that lets only that copy create user namespaces, as Ubuntu allows for bwrap"),
                 ({"kernel__unprivileged_userns_clone": 0}, "kernel.unprivileged_userns_clone=0", "sudo sysctl -w kernel.unprivileged_userns_clone=1"),
                 ({"user__max_user_namespaces": 0}, "user.max_user_namespaces=0", "sudo sysctl -w user.max_user_namespaces=15000"),
                 ({"kernel__apparmor_restrict_unprivileged_userns": 0, "user__max_user_namespaces": 1000}, "Docker's default does", "allows unshare and clone"))
        for values, cause, fix in cases:
            with self.subTest(values=values):
                shutil.rmtree(self.base / "proc-sys", ignore_errors=True)
                self.sysctls(**values)
                shown, error = self.preflight(namespaces=False)
                text = " ".join(shown.split())
                self.assertIsNone(error)
                self.assertIn("Landlock 6, seccomp notifications", text)
                self.assertNotIn("Landlock 6, seccomp notifications, user namespaces", text)
                self.assertRegex(shown, r"User namespaces +unavailable")
                for part in ("a mod command can't create entries directly in the top folder of a workspace that holds .git",
                             "programs that open terminals, such as tmux or script, fail inside it", cause, fix):
                    self.assertIn(part, text)

    def test_missing_ssh_keygen_names_the_distributions_install_command(self):
        table = ((["ubuntu", "debian"], "apt install openssh-client"), (["rocky", "rhel", "centos", "fedora"], "dnf install openssh-clients"),
                 (["fedora"], "dnf install openssh-clients"), (["alpine"], "apk add openssh-keygen"),
                 (["manjaro", "arch"], "pacman -S openssh"), (["opensuse-leap", "suse", "opensuse"], "zypper install openssh-clients"))
        for ids, command in table:
            for user, prefix in ((1000, "sudo "), (0, "")):
                with self.subTest(ids=ids, user=user), patch.object(self.module, "distro_ids", return_value=ids), \
                        patch.object(self.module.shutil, "which", return_value=None), patch.object(self.module.os, "geteuid", return_value=user):
                    with self.assertRaises(ValueError) as caught:
                        self.module.ssh_keygen()
                    self.assertEqual(str(caught.exception), "ssh-keygen is missing, and Oh My Diff needs it to verify the release signature. "
                                     f"Install the OpenSSH client:\n\n      {prefix}{command}\n\n    then run the installer again.")
        with patch.object(self.module, "distro_ids", return_value=["nixos"]), patch.object(self.module.shutil, "which", return_value=None):
            with self.assertRaisesRegex(ValueError, "Install your distribution's OpenSSH client package, which provides ssh-keygen, then run the installer again"):
                self.module.ssh_keygen()

    def test_uninstall_text_names_the_apparmor_profile_it_could_not_remove(self):
        base = {"preserved_stores": "/s", "purge_option": "omd uninstall --purge removes it"}
        self.assertNotIn("AppArmor", self.module.uninstall_text(base))
        text = self.module.uninstall_text(base | {"sandbox_profile_left": "sudo apparmor_parser -R P && sudo rm -f P H"})
        self.assertIn("The AppArmor profile /etc/apparmor.d/oh-my-diff-sandbox is still installed, shared by every user on this machine, and needs root "
                      "to remove; run: sudo apparmor_parser -R P && sudo rm -f P H", text)

    def test_install_and_update_note_a_system_sandbox_helper_that_differs_from_the_release(self):
        generation = self.base / "generation"
        (generation / "prefix/artifacts").mkdir(parents=True)
        (generation / "prefix/artifacts/omd-sandbox").write_text("new")
        profile, system = self.base / "profile", self.base / "system-helper"
        with patch.object(self.module, "APPARMOR_PROFILE", profile), patch.object(self.module, "SYSTEM_HELPER", system):
            self.assertFalse(self.module.stale_system_helper(generation))
            profile.write_text("x")
            self.assertTrue(self.module.stale_system_helper(generation))
            system.write_text("old")
            self.assertTrue(self.module.stale_system_helper(generation))
            system.write_text("new")
            self.assertFalse(self.module.stale_system_helper(generation))
            self.assertFalse(self.module.stale_system_helper(self.base))
        text = self.module.update_text("now", {"version": "1", "profile_label": "OMD+", "active": "x", "changes": {}, "system_helper_stale": True})
        self.assertIn("The system copy of the sandbox helper is out of date; run omd-package sandbox enable-namespaces", text)

    def test_a_user_owned_ssh_keygen_on_path_is_refused(self):
        planted = self.base / "bin/ssh-keygen"
        planted.parent.mkdir()
        planted.write_text("#!/bin/sh\n")
        planted.chmod(0o755)
        with patch.object(self.module, "distro_ids", return_value=["nixos"]), \
                patch.object(self.module.shutil, "which", side_effect=lambda name, path=None: None if path else str(planted)):
            with self.assertRaisesRegex(ValueError, "ssh-keygen is missing"):
                self.module.ssh_keygen()

    def test_an_interactive_update_offers_to_refresh_a_stale_system_helper(self):
        generation = self.base / "generation"
        result = {"active": str(generation), "upstream": str(self.base / "codex"), "system_helper_stale": True}
        args = types.SimpleNamespace(json=False, bin_dir=self.base / "bin")
        for tty, stale, called in ((True, True, True), (False, True, False), (True, False, False)):
            with self.subTest(tty=tty, stale=stale), patch.object(self.module.sys.stdin, "isatty", return_value=tty), \
                    patch.object(self.module.subprocess, "run") as ran:
                self.module.refresh_system_helper(args, result | {"system_helper_stale": stale})
                self.assertEqual(ran.called, called)
                if called:
                    self.assertEqual(ran.call_args.args[0][-6:], ["--prefix", str(generation / "prefix"), "--bin-dir", str(generation / "bin"),
                                                                  "sandbox", "enable-namespaces"])

    def test_ssh_keygen_is_found_on_linux_and_fixed_on_macos(self):
        with patch.object(self.module.shutil, "which", side_effect=lambda name, path=None: "/usr/bin/ssh-keygen" if path else None):
            self.assertEqual(self.module.ssh_keygen(), "/usr/bin/ssh-keygen")
        with patch.object(self.module, "host_target", return_value=MACOS), patch.object(self.module.shutil, "which", side_effect=AssertionError):
            self.assertEqual(self.module.ssh_keygen(), "/usr/bin/ssh-keygen")

    def test_distribution_ids_come_from_os_release_id_then_id_like(self):
        release_file = self.base / "os-release"
        release_file.write_text('NAME="Rocky Linux"\nID="rocky"\nID_LIKE="rhel centos fedora"\n# ID=ignored\n')
        with patch.object(self.module, "OS_RELEASE", (str(self.base / "missing"), str(release_file))):
            self.assertEqual(self.module.distro_ids(), ["rocky", "rhel", "centos", "fedora"])

    @unittest.skipUnless(sys.platform.startswith("linux"), "probes the running Linux kernel")
    def test_the_real_probe_reports_an_abi_or_an_errno_for_each_check(self):
        found = installer().sandbox_probe()
        self.assertEqual(set(found), {"landlock", "notification", "namespaces"})
        self.assertTrue(all(isinstance(found[key], int) for key in ("landlock", "notification")))
        self.assertIsInstance(found["namespaces"], bool)


class ProfilePrompt(unittest.TestCase):
    def test_piped_install_reads_the_profile_from_the_terminal(self):
        module = installer()
        pid, leader = pty.fork()
        if pid == 0:
            try:
                os.write(1, f"\nresult={module.profile_choice(types.SimpleNamespace(profile=None))}\n".encode())
            finally:
                os._exit(0)
        screen, deadline = b"", time.monotonic() + 20
        while b"result=" not in screen and time.monotonic() < deadline:
            if select.select([leader], [], [], 0.5)[0]:
                try:
                    screen += os.read(leader, 4096)
                except OSError:
                    break
            if screen.endswith(b"Profile [1/2]: "):
                os.write(leader, b"1\n")
        os.waitpid(pid, 0)
        self.assertIn(b"result=full", screen)

    def test_prompt_asks_again_after_invalid_input_and_fails_at_end_of_input(self):
        module = installer()
        pid, leader = pty.fork()
        if pid == 0:
            try:
                module.profile_choice(types.SimpleNamespace(profile=None))
            except ValueError as error:
                os.write(1, f"\nerror={error}\n".encode())
            finally:
                os._exit(0)
        screen, answers, deadline = b"", [b"3\n", b"\x04"], time.monotonic() + 20
        while b"error=" not in screen and time.monotonic() < deadline:
            if select.select([leader], [], [], 0.5)[0]:
                try:
                    screen += os.read(leader, 4096)
                except OSError:
                    break
            if answers and screen.endswith(b"Profile [1/2]: "):
                os.write(leader, answers.pop(0))
        os.waitpid(pid, 0)
        self.assertEqual(screen.count(b"Profile [1/2]: "), 2)
        self.assertIn(b"error=No profile was chosen", screen)


class CommandLine(unittest.TestCase):
    def test_update_action_may_follow_options_on_every_python(self):
        module, calls = installer(), []
        record = lambda args, root, current: calls.append((args.action, args.value)) or {}
        with tempfile.TemporaryDirectory(prefix="omd-argv-", dir=install_support.scratch_root()) as root, \
                patch.object(sys, "argv", ["install.sh", "update", "--root", root, "channel", "prerelease"]), \
                patch.object(argparse.ArgumentParser, "parse_args", side_effect=AssertionError("options before positionals fail on Python 3.12.0-3.12.6")), \
                patch.object(module, "manual", record), patch.object(module, "report"), patch.object(module, "update_text"), \
                patch.object(module, "refresh_system_helper"):
            module.main()
        self.assertEqual(calls, [("channel", "prerelease")])

    def test_interrupt_exits_quietly(self):
        with tempfile.TemporaryDirectory(prefix="omd-sigint-", dir=install_support.scratch_root()) as root, \
                socket.socket() as server:
            server.bind(("127.0.0.1", 0))
            server.listen()
            process = subprocess.Popen([sys.executable, "-I", ROOT / "scripts/omd_installer.py", "install", "--root", Path(root) / "omd",
                                        "--releases-url", f"https://127.0.0.1:{server.getsockname()[1]}/"],
                                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            server.settimeout(20)
            connection, _ = server.accept()
            process.send_signal(signal.SIGINT)
            output = process.communicate(timeout=20)
            connection.close()
        self.assertEqual(process.returncode, 130)
        self.assertNotIn("Traceback", output[1])
        self.assertEqual(output[1].strip().splitlines()[-1], "Cancelled.")


if __name__ == "__main__":
    unittest.main()
