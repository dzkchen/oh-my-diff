from dataclasses import dataclass
import platform


@dataclass(frozen=True)
class Artifact:
    name: str
    crate: str
    signed: bool


DARWIN = "aarch64-apple-darwin"
LINUX = ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl")
TARGETS = (DARWIN, *LINUX)
PLATFORMS = {DARWIN: "macOS on Apple Silicon", "x86_64-unknown-linux-musl": "Linux x86-64",
             "aarch64-unknown-linux-musl": "Linux Arm64"}
ARTIFACTS = (
    Artifact("codex", "codex-cli", True),
    Artifact("codex-code-mode-host", "codex-code-mode-host", False),
    Artifact("omd-mod", "codex-omd-extension", True),
    Artifact("omd", "codex-omd", True),
    Artifact("omd-contract", "codex-omd", True),
    Artifact("omd-runner", "codex-omd-runner", False),
)
SANDBOX = Artifact("omd-sandbox", "codex-omd-sandbox", False)


def checked(target):
    if target not in TARGETS:
        raise ValueError(f"not a release target: {target}")
    return target


def artifacts(target):
    return ARTIFACTS if checked(target) == DARWIN else (*ARTIFACTS, SANDBOX)


def binaries(target):
    return tuple(artifact.name for artifact in artifacts(target))


def build_arguments(target):
    selected = artifacts(target)
    return ["build", "--locked", "--release",
            *(flag for crate in dict.fromkeys(artifact.crate for artifact in selected) for flag in ("-p", crate)),
            *(flag for artifact in selected for flag in ("--bin", artifact.name)),
            *(["--target", target] if target != DARWIN else [])]


def manifest_name(target):
    return "omd-release.json" if checked(target) == DARWIN else f"omd-release-{target}.json"


def archive_name(version, target):
    return f"oh-my-diff-{version}-{checked(target)}.tar.xz"


def upstream_asset(target):
    return f"codex-{checked(target)}.tar.gz"


def host_target():
    system, machine = platform.system(), platform.machine().lower()
    if system == "Darwin" and machine == "arm64":
        return DARWIN
    if system == "Linux" and machine in ("x86_64", "amd64", "aarch64", "arm64"):
        return f"{'x86_64' if machine in ('x86_64', 'amd64') else 'aarch64'}-unknown-linux-musl"
    raise ValueError(f"no release target for {system} {machine}")
