from pathlib import Path
import subprocess
import tempfile


RELEASE_KEYS = ("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGhcSdBwdX2rgdAjg2JwbF7A1KCswnSZpwbdFsaLKo6G",)
SIGNING_NAMESPACE = "oh-my-diff-release"
MODS_NAMESPACE = "oh-my-diff-mods"


def verified(body, signature, namespace=SIGNING_NAMESPACE):
    with tempfile.TemporaryDirectory(prefix="omd-signature-") as temporary:
        signers, detached = Path(temporary) / "signers", Path(temporary) / "manifest.sig"
        signers.write_text("".join(f'release namespaces="{namespace}" {key}\n' for key in RELEASE_KEYS))
        detached.write_bytes(signature)
        return subprocess.run(["/usr/bin/ssh-keygen", "-Y", "verify", "-f", signers, "-I", "release", "-n", namespace,
                               "-s", detached], input=body, capture_output=True).returncode == 0
