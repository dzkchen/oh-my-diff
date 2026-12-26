import importlib.util
import hashlib
import json
from pathlib import Path
import os
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from scripts import apply_runtime_patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("omd_build", ROOT / ".github/scripts/build.py")
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)


class ScratchRepoTests(unittest.TestCase):
    def test_rebuilding_an_empty_scratch_cache_fetches_only_the_pin(self):
        def git(tree, *args):
            return subprocess.check_output(["git", "-C", tree, *args], text=True).strip()

        with tempfile.TemporaryDirectory() as temporary:
            upstream, scratch = Path(temporary) / "upstream", Path(temporary) / "scratch"
            upstream.mkdir()
            (scratch / ".git/objects").mkdir(parents=True)
            git(upstream, "init", "--quiet")
            for message in ("old", "pin"):
                git(upstream, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "--allow-empty", "-m", message)
            git(upstream, "tag", "rust-v0.0.1")
            lock = {"tag": "rust-v0.0.1", "commit": git(upstream, "rev-parse", "HEAD"), "repository": upstream.as_uri()}
            with patch.object(build, "SCRATCH", scratch), patch.object(build, "pin", return_value=lock):
                self.assertEqual(build.scratch_repo(), lock["commit"])
            self.assertEqual(git(scratch, "rev-list", "--count", lock["tag"]), "1")

    def test_scratch_repo_survives_the_tmp_cleaner_purging_head_and_config(self):
        with tempfile.TemporaryDirectory() as temporary:
            upstream, scratch = Path(temporary) / "upstream", Path(temporary) / "scratch"
            git = lambda tree, *args: subprocess.run(["git", *args], cwd=tree, check=True, capture_output=True, text=True).stdout.strip()
            upstream.mkdir()
            git(upstream, "init", "--quiet")
            (upstream / "file").write_text("x")
            git(upstream, "add", "file")
            git(upstream, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "-m", "pin")
            git(upstream, "tag", "rust-v0.0.1")
            commit = git(upstream, "rev-parse", "HEAD")
            lock = {"tag": "rust-v0.0.1", "commit": commit, "repository": str(upstream)}
            original = build.SCRATCH, build.pin
            build.SCRATCH, build.pin = scratch, lambda: lock
            try:
                self.assertEqual(build.scratch_repo(), commit)
                for purged in ("HEAD", "config"):
                    (scratch / ".git" / purged).unlink()
                self.assertEqual(build.scratch_repo(), commit)
                self.assertEqual(git(scratch, "tag", "-l", "rust-v0.0.1"), "rust-v0.0.1")
                self.assertEqual(git(scratch, "config", "core.ignorecase"), "true")
            finally:
                build.SCRATCH, build.pin = original


class PatchManifestTests(unittest.TestCase):
    def test_batched_blob_digests_use_exact_git_objects_and_keep_missing_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            checkout = Path(temporary)
            git = lambda *args: subprocess.check_output(["git", *args], cwd=checkout)
            git("init", "--quiet")
            name = "raw blob.bin" if os.name == "nt" else "raw\nblob.bin"
            contents = b"\x00\n\xff\x00"
            (checkout / name).write_bytes(contents)
            git("add", "--", name)
            git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "-m", "source")
            (checkout / name).write_bytes(b"worktree edit")
            self.assertEqual(apply_runtime_patch.git_blob_digests(checkout, "HEAD", [name, "missing\nblob"]),
                             {name: hashlib.sha256(contents).hexdigest(), "missing\nblob": None})

    def test_deleted_file_replays_and_is_idempotent(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve()
            checkout = root / "checkout"
            checkout.mkdir()
            git = lambda *args: subprocess.check_output(["git", *args], cwd=checkout)
            git("init", "--quiet")
            contents = b"to be deleted\n"
            source = checkout / "old.rs"
            source.write_bytes(contents)
            git("add", "--", source.name)
            git("-c", "user.name=t", "-c", "user.email=t@t", "commit", "--quiet", "-m", "source")
            source.unlink()
            patch_bytes = git("diff", "--binary")
            source.write_bytes(contents)
            patches = root / "runtime/patches"
            patches.mkdir(parents=True)
            (patches / "fixture.patch").write_bytes(patch_bytes)
            (patches / "manifest.json").write_text(json.dumps({
                "patch": {"path": "runtime/patches/fixture.patch", "sha256": hashlib.sha256(patch_bytes).hexdigest()},
                "files": {source.name: {"before": hashlib.sha256(contents).hexdigest(), "after": None}},
            }))
            (root / "upstream.lock.json").write_text(json.dumps({"commit": git("rev-parse", "HEAD").decode().strip()}))
            with patch.object(apply_runtime_patch, "ROOT", root):
                self.assertEqual(apply_runtime_patch.apply(checkout), "Applied and verified the pinned runtime patch")
                self.assertFalse(source.exists())
                self.assertEqual(apply_runtime_patch.apply(checkout), "Pinned runtime patch already applied")


if __name__ == "__main__":
    unittest.main()
