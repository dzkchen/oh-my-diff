import ast
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from scripts import install_bundle, install_support, release_signing

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / '.github/scripts'))
import ci


class ReleaseReviewFixes(unittest.TestCase):
    def test_installer_pins_the_release_signing_keys(self):
        code = (Path(__file__).resolve().parents[1] / 'scripts/omd_installer.py').read_text()
        assigned = {target.id: node.value for node in ast.parse(code).body if isinstance(node, ast.Assign)
                    for target in node.targets if isinstance(target, ast.Name)}
        for name in ('RELEASE_KEYS', 'SIGNING_NAMESPACE', 'MODS_NAMESPACE'):
            self.assertEqual(ast.literal_eval(assigned[name]), getattr(release_signing, name))

    def test_upstream_checksum_mismatch_is_rejected_before_extraction(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary) / 'upstream'
            def output(argv):
                if argv[0] == 'curl':
                    (directory / 'codex.tar.gz').write_bytes(b'tampered')
                else:
                    self.fail('extracted an unverified archive')
            with mock.patch.object(ci.support, 'output', side_effect=output):
                with self.assertRaisesRegex(ValueError, 'checksum mismatch'):
                    ci.upstream_codex('rust-v0.167.0', directory)

    def test_package_digest_frames_binary_asset_boundaries(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'mod.json').write_text(json.dumps({'entrypoint': 'index.ts', 'assets': ['a', 'b']}))
            (root / 'index.ts').write_text('export default () => {}')
            (root / 'a').write_bytes(b'x\0b\0y')
            (root / 'b').write_bytes(b'z')
            first = install_support.package_digest(root)
            (root / 'a').write_bytes(b'x')
            (root / 'b').write_bytes(b'y\0b\0z')
            self.assertNotEqual(first, install_support.package_digest(root))

    def test_install_sh_carries_the_installer_module(self):
        self.assertEqual((Path(__file__).resolve().parents[1] / 'install.sh').read_text(), install_bundle.bundled())

    @unittest.skipUnless(shutil.which("sh"), "needs sh")
    def test_truncated_curl_installer_fails_before_running_python(self):
        source = (Path(__file__).resolve().parents[1] / 'install.sh').read_text()
        for end in (source.index('import argparse'), source.rindex('install_main "$@"')):
            with self.subTest(end=end):
                result = subprocess.run(['sh'], input=source[:end], text=True, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
