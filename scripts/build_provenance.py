import json
import hashlib
from pathlib import Path
import shutil
import tomllib

from scripts import install_support as support, release_artifacts

ROOT = Path(__file__).resolve().parents[1]
RECORD = "build-provenance.json"
OVERRIDES = ("RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_TARGET",
             "CARGO_BUILD_RUSTC", "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER")


def cached_build(environment):
    return environment.get("RUSTC_WRAPPER") == "sccache" and not environment.get("OMD_RELEASE_VERSION")


def cargo_configs(tree, environment):
    if any(environment.get(key) for key in OVERRIDES if key != "RUSTC_WRAPPER" or not cached_build(environment)):
        raise ValueError("build provenance refuses compiler or target overrides")
    names = ("config", "config.toml")
    paths = {(path.relative_to(tree) if path.is_relative_to(tree) else path).as_posix(): path
             for parent in (tree / "codex-rs", *(tree / "codex-rs").parents) for path in (parent / ".cargo" / name for name in names)}
    cargo_home = Path(environment.get("CARGO_HOME", Path.home() / ".cargo"))
    paths |= {f"$CARGO_HOME/{name}": cargo_home / name for name in names}
    config = {}
    for key, path in paths.items():
        if not path.is_file():
            continue
        value = tomllib.loads(path.read_text())
        if (set(value.get("build", {})) & {"rustc", "rustc-wrapper", "rustc-workspace-wrapper", "target"}
                or set(value.get("env", {})) & set(OVERRIDES)):
            raise ValueError(f"build provenance refuses compiler or target overrides: {path}")
        config[key] = support.digest(path)
    return config


def identity(target):
    pin = json.loads((ROOT / "upstream.lock.json").read_text())
    if target not in pin["verified_targets"]:
        raise ValueError(f"build provenance target is not verified: {target}")
    manifest = json.loads((ROOT / "runtime/patches/manifest.json").read_text())
    if support.digest(ROOT / manifest["patch"]["path"]) != manifest["patch"]["sha256"]:
        raise ValueError("build provenance patch hash mismatch")
    dependency = manifest["files"].get("codex-rs/Cargo.lock", {})
    if dependency.get("before", pin["normalized_cargo_lock_sha256"]) != pin["normalized_cargo_lock_sha256"]:
        raise ValueError("build provenance dependency lock baseline differs")
    return {"upstream_commit": pin["commit"], "runtime_patch_sha256": manifest["patch"]["sha256"],
            "normalized_cargo_lock_sha256": pin["normalized_cargo_lock_sha256"],
            "cargo_lock_sha256": dependency.get("after", pin["normalized_cargo_lock_sha256"]),
            "rust_toolchain": pin["rust_toolchain"], "target": target}


def declared_target(arguments):
    flags = [index for index, argument in enumerate(arguments) if argument.startswith("--target")]
    if not flags:
        return None
    index = flags[0]
    if (len(flags) != 1 or arguments[index] != "--target" or index + 1 >= len(arguments)
            or arguments[index + 1] not in release_artifacts.LINUX):
        raise ValueError("build provenance refuses target overrides")
    return arguments[index + 1]


def compiler_host(compiler):
    return next((line.removeprefix("host: ") for line in compiler.splitlines() if line.startswith("host: ")), None)


def cross_host(target):
    return target.replace("-musl", "-gnu")


def cross_toolchain(target, environment):
    linker = environment.get(f"CARGO_TARGET_{target.upper().replace('-', '_')}_LINKER")
    zig = shutil.which("zig", path=environment.get("PATH"))
    if not linker or not Path(linker).is_file() or not zig:
        raise ValueError(f"build provenance needs the musl linker and Zig for {target}; run build.py musl-tools")
    return {"linker": linker, "linker_sha256": support.digest(Path(linker)),
            "zig": support.output([zig, "version"], env=environment)}


def inputs(tree, arguments, environment):
    config = cargo_configs(tree, environment)
    cross = declared_target(arguments)
    compiler = support.output(["rustc", "-vV"], cwd=tree / "codex-rs", env=environment)
    host = compiler_host(compiler)
    expected = identity(cross or host)
    if f"release: {expected['rust_toolchain']}" not in compiler or host != (cross_host(cross) if cross else expected["target"]):
        raise ValueError("build provenance compiler or target differs")
    git = lambda *args: support.output(["git", *args], cwd=tree)
    if git("rev-parse", "HEAD") != expected["upstream_commit"]:
        raise ValueError("build provenance requires the pinned checkout")
    manifest = json.loads((ROOT / "runtime/patches/manifest.json").read_text())
    changed = set(git("diff", "HEAD", "--name-only", "--", "codex-rs").splitlines())
    changed |= set(git("ls-files", "--others", "--exclude-standard", "--", "codex-rs").splitlines())
    if changed != set(manifest["files"]) | {"codex-rs/Cargo.lock"}:
        raise ValueError("build provenance source inventory differs from the patch")
    for name, hashes in manifest["files"].items():
        path = tree / name
        actual = support.digest(path) if path.is_file() else None
        if path.is_symlink() or actual != hashes["after"]:
            raise ValueError(f"build provenance source differs: {name}")
    if support.digest(tree / "codex-rs/Cargo.lock") != expected["cargo_lock_sha256"]:
        raise ValueError("build provenance dependency lock differs")
    wrapper = {"name": "sccache", "version": support.output(["sccache", "--version"], env=environment)} if cached_build(environment) else None
    prefixes = ("CARGO_PROFILE_", "CARGO_TARGET_", "CARGO_BUILD_", "CARGO_ENCODED_RUSTFLAGS", "RUST", "CC", "CXX", "AR_", "CFLAGS", "CXXFLAGS")
    if cross:
        prefixes += ("TARGET_C", "CMAKE_", "PKG_CONFIG", "AWS_LC_SYS_", "BORING_BSSL_", cross.upper().replace("-", "_") + "_OPENSSL_")
    variables = {key: value for key, value in environment.items() if key.startswith(prefixes) and key != "CARGO_TARGET_DIR"}
    for key in ("RUSTY_V8_ARCHIVE", "RUSTY_V8_SRC_BINDING_PATH"):
        if key in variables and Path(variables[key]).is_file():
            variables[key] = support.digest(Path(variables[key]))
    return {**expected, "configuration": {"cargo_arguments": list(arguments), "environment": variables,
                                         "environment_sha256": hashlib.sha256(json.dumps(
                                             dict(environment), sort_keys=True).encode()).hexdigest(),
                                         "cargo_configs": config, "compiler": compiler, "rustc_wrapper": wrapper,
                                         **({"cross": cross_toolchain(cross, environment)} if cross else {})}}


def hashes(directory, target):
    return {name: support.digest(directory / name) for name in release_artifacts.binaries(target)}


def record_build(directory, before, after):
    if before != after:
        raise ValueError("build inputs changed during compilation")
    record = {"schema": 1, "inputs": before, "unsigned": hashes(directory, before["target"])}
    support.atomic_text(directory / RECORD, json.dumps(record, indent=2, sort_keys=True) + "\n")
    return record


def verify(directory, target, signed=True, expected_inputs=None):
    try:
        record = json.loads((directory / RECORD).read_text())
    except (OSError, ValueError) as error:
        raise ValueError("missing or invalid artifact build provenance; rebuild binaries") from error
    expected = identity(target)
    if record.get("schema") != 1 or any(record.get("inputs", {}).get(key) != value for key, value in expected.items()):
        raise ValueError("artifact build provenance differs from pinned inputs")
    configuration = record["inputs"].get("configuration", {})
    arguments = configuration.get("cargo_arguments", [])
    compiler = configuration.get("compiler", "")
    cross = declared_target(arguments) if isinstance(arguments, list) else None
    if (not all(option in arguments for option in ("build", "--locked", "--release"))
            or f"release: {expected['rust_toolchain']}" not in compiler
            or cross != (None if target == release_artifacts.DARWIN else target)
            or compiler_host(compiler) != (cross_host(cross) if cross else target)
            or (cross and not all(configuration.get("cross", {}).get(key) for key in ("linker", "linker_sha256", "zig")))
            or not isinstance(configuration.get("environment"), dict)
            or not isinstance(configuration.get("cargo_configs"), dict)):
        raise ValueError("artifact build configuration is missing")
    if expected_inputs is not None and record["inputs"] != expected_inputs:
        raise ValueError("artifact build configuration changed; rebuild binaries")
    if set(record.get("unsigned", {})) != set(release_artifacts.binaries(target)):
        raise ValueError("artifact build provenance inventory differs")
    if record.get("signed" if signed else "unsigned") != hashes(directory, target):
        raise ValueError("artifact bytes differ from build provenance")
    return record


def record_signing(directory, unsigned):
    if unsigned.get("signed") is not None:
        raise ValueError("build provenance already signed")
    record = {**unsigned, "signed": hashes(directory, unsigned["inputs"]["target"])}
    support.atomic_text(directory / RECORD, json.dumps(record, indent=2, sort_keys=True) + "\n")
    return record
