import shlex
from typing import ClassVar, override

from harbor.agents.installed.base import PackageSpec
from harbor.agents.installed.codex import Codex
from harbor.environments.base import BaseEnvironment

CODEX_VERSION = "0.174.0"
RELEASES_URL = "https://github.com/dzkchen/oh-my-diff/releases"
NVM_INSTALL_URL = "https://raw.githubusercontent.com/nvm-sh/nvm/v0.40.2/install.sh"
PROFILE_LABELS = {"full": "OMD+", "platform": "OMD Core"}


class OmdCodex(Codex):
    SYSTEM_PACKAGES: ClassVar[dict[str, PackageSpec]] = {
        **Codex.SYSTEM_PACKAGES,
        "ssh_keygen": PackageSpec(
            commands=("ssh-keygen",),
            packages={
                "apt-get": ("openssh-client",),
                "dnf": ("openssh-clients",),
                "yum": ("openssh-clients",),
                "apk": ("openssh-keygen",),
            },
        ),
    }

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self._codex_version = self._version or CODEX_VERSION
        self._version = None

    @staticmethod
    @override
    def name() -> str:
        return "omd-codex"

    def _installer_url(self) -> str:
        url = self._get_env("OMD_INSTALL_URL")
        version = self._get_env("OMD_VERSION")
        if url and version:
            raise ValueError("Set OMD_INSTALL_URL or OMD_VERSION, not both")
        if url:
            return url
        if version:
            return f"{RELEASES_URL}/download/v{version.removeprefix('v')}/install.sh"
        return f"{RELEASES_URL}/latest/download/install.sh"

    def _profile(self) -> str:
        profile = self._get_env("OMD_PROFILE") or "full"
        if profile not in PROFILE_LABELS:
            raise ValueError(f"OMD_PROFILE must be full or platform, got {profile!r}")
        return profile

    @override
    async def install(self, environment: BaseEnvironment) -> None:
        profile = self._profile()
        url = self._installer_url()
        channel = self._get_env("OMD_CHANNEL")
        logs = shlex.quote(self.environment_logs_dir.as_posix())
        await self.ensure_system_dependencies(
            environment,
            ("curl", "bash", "nodejs", "npm", "ripgrep", "python3", "ssh_keygen"),
        )
        installer_args = f"--profile {profile} --bin-dir \"$BIN_DIR\" --yes --json"
        if channel:
            installer_args += f" --channel {shlex.quote(channel)}"
        await self.exec_as_agent(
            environment,
            command=(
                "set -euo pipefail; "
                "if ldd --version 2>&1 | grep -qi musl || [ -f /etc/alpine-release ]; then"
                f"  npm install -g @openai/codex@{self._codex_version};"
                " else"
                f"  curl -o- {NVM_INSTALL_URL} | bash &&"
                '  export NVM_DIR="$HOME/.nvm" &&'
                '  \\. "$NVM_DIR/nvm.sh" || true &&'
                "  command -v nvm &>/dev/null || { echo 'Error: NVM failed to load' >&2; exit 1; } &&"
                "  nvm install 22 && nvm alias default 22 && npm -v &&"
                f"  npm install -g @openai/codex@{self._codex_version};"
                " fi; "
                f"mkdir -p {logs}; "
                f"codex --version | tee {logs}/upstream-codex-version.txt; "
                'BIN_DIR="$(dirname "$(command -v codex)")"; '
                f"curl --proto '=https' --tlsv1.2 -fsSL {shlex.quote(url)} "
                f"| sh -s -- {installer_args} | tee {logs}/omd-install.json; "
                f"omd update status 2>&1 | tee {logs}/omd-status.txt "
                f"| grep -F {shlex.quote('(' + PROFILE_LABELS[profile] + ')')}; "
                f"codex --version | tee {logs}/omd-codex-version.txt"
            ),
            env={"NVM_NODEJS_ORG_MIRROR": "https://nodejs.org/dist"},
        )
