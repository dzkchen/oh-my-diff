#!/usr/bin/env python3
import argparse
import dataclasses
import datetime
import functools
import http.server
import json
import os
import re
from pathlib import Path
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
import build
from scripts import acceptance_environment, install_support as support, mods_bundle, package as release_package, profile_acceptance, release_artifacts, release_lock
from scripts.release_signing import MODS_NAMESPACE, SIGNING_NAMESPACE, verified
from scripts.release import REPOSITORY, rollback as withdraw

MAX_DOWNLOAD_BYTES = 300_000_000
WORK = Path(os.environ.get("OMD_NIGHTLY_ROOT", str(support.scratch_root() / "omd-nightly")))
TREE = "nightly"
CRATES = ["codex-omd", "codex-omd-runner", "codex-omd-extension", "codex-tui", "codex-core-plugins", "codex-git-utils"]
HELPERS = ["codex-omd-runner", "codex-rmcp-client", "codex-cli", "codex-code-mode-host", "codex-message-board-mcp"]
HELPER_BINS = ["omd-runner", "codex", "codex-code-mode-host", "codex-message-board-mcp", "rmcp_test_server",
               "test_stdio_server", "test_streamable_http_server", "test_mcp_2026_stdio_server",
               "test_mcp_2026_discovery_stdio_server"]
SUITE_CRATES = {"native": CRATES, "core": ["codex-core"], "core-integration": ["codex-core"]}
WINDOWS = sys.platform == "win32"
PYTHON = sys.executable if WINDOWS else "python3"
CLIPPY_CRATES = [*CRATES, "codex-omd-sandbox"] if WINDOWS else CRATES
LINUX_CRATES = ["codex-omd", "codex-omd-extension", "codex-omd-sandbox"]
DARWIN = release_artifacts.DARWIN
SOURCE_PATH = re.compile(r"--> ([^:\s]+):\d")
FAILURE = re.compile(r"\.\.\. FAILED|panicked at|^\s*(?:FAIL|TIMEOUT|SIG[A-Z]+) \[|\berror(?:\[E\d+\])?:|\bexit=[1-9]|^\s*✖ ")


@dataclasses.dataclass(frozen=True)
class Step:
    name: str
    argv: list
    env: dict = dataclasses.field(default_factory=dict)
    fatal: bool = False
    advisory: bool = False
    check: object = None


def cargo_step(log, *args):
    if args[0] in ("build", "test", "clippy"):
        args = (args[0], "--locked", *args[1:])
    return [PYTHON, ".github/scripts/build.py", "cargo", TREE, str(WORK / "logs" / f"{log}.cargo.log"), *args]


def packages(names):
    return [flag for name in names for flag in ("-p", name)]


def scope(suite):
    return list(dict.fromkeys([*SUITE_CRATES[suite], *HELPERS]))


def drift(*paths):
    return ["sh", "-c", 'git add --intent-to-add -- "$@" && git diff --exit-code --stat -- "$@"', "drift", *paths]


def own_paths_only(status, text):
    cargo_log = WORK / "logs" / "clippy.cargo.log"
    files = json.loads((build.ROOT / "runtime/patches/manifest.json").read_text())["files"]
    paths = {path.removeprefix("codex-rs/") for path in files if path.endswith(".rs")}
    warnings = [line for line in (cargo_log.read_text(errors="replace") if cargo_log.is_file() else text).splitlines()
                if (match := SOURCE_PATH.search(line)) and match[1].replace("\\", "/") in paths]
    return status or (1 if warnings else 0), text + "\n" + "\n".join(warnings)


def core_env():
    home = WORK / "core-test-home"
    home.mkdir(parents=True, exist_ok=True)
    return {"HOME": str(home),
            "PATH": os.pathsep.join([str(Path(sys.executable).parent), str(Path(build.node()).parent), os.environ["PATH"]]),
            "CARGO_HOME": os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
            "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
            "MISE_DATA_DIR": os.environ.get("MISE_DATA_DIR", str(Path.home() / ".local/share/mise"))}


def tree_steps(target=DARWIN):
    cross = [] if target == DARWIN else ["--target", target]
    return [Step("setup", [PYTHON, ".github/scripts/build.py", "setup", TREE], fatal=True),
            *([Step("musl tools", ["python3", ".github/scripts/build.py", "musl-tools", TREE, *cross], fatal=True)] if cross else []),
            Step("verified V8", [PYTHON, ".github/scripts/build.py", "v8", TREE, *cross], fatal=True)]


def helpers(suite):
    bins = [flag for name in HELPER_BINS for flag in ("--bin", name)]
    return Step("test helper binaries", cargo_step("test-helpers", "build", *packages(scope(suite)), *bins))


def expected_namespaces(status, text):
    missing = os.environ.get("OMD_EXPECT_NAMESPACES") == "1" and "private mounts, terminals and processes" not in text
    return (1 if missing else status), text


def job_steps(job, target=DARWIN):
    artifact_dir = build.work_dir(TREE) / "artifacts"
    manager = str(artifact_dir / "omd-mod")
    if job == "build":
        return [*tree_steps(target),
                Step("host binaries", ["python3", ".github/scripts/build.py", "artifacts", TREE, "--target", target])]
    if job == "linux":
        sandbox = str(build.work_dir(TREE) / "target/debug/omd-sandbox")
        return [*tree_steps(), Step("cargo test omd crates and sandbox", cargo_step("linux", "test", *packages(LINUX_CRATES))),
                Step("sandboxed job control", ["python3", "-m", "unittest", "tests.test_linux_sandbox"], env={"OMD_SANDBOX_BIN": sandbox}),
                Step("sandbox layers", [sandbox, "--status"], check=expected_namespaces)]
    tests = ["python3", ".github/scripts/ci.py", "tests", "--suite"]
    if job == "native":
        return [*tree_steps(), helpers("native"), Step("cargo test native crates", [*tests, "native"])]
    if job == "core":
        return [*tree_steps(), helpers("core"),
                Step("cargo test core", [*tests, "core"], env=core_env()),
                Step("cargo test core integration", [*tests, "core-integration"], env=core_env(), advisory=True)]
    clippy = Step("clippy omd paths", cargo_step("clippy", "clippy", *packages(CLIPPY_CRATES), "--tests"), check=own_paths_only)
    if job == "clippy":
        return [*tree_steps(), clippy]
    if job == "lint":
        return [
            *tree_steps(),
            Step("patch sync", ["python3", ".github/scripts/build.py", "sync", TREE]),
            Step("patch matches checkout", drift("runtime", "upstream.lock.json")),
            clippy,
            Step("check pull request crates", ["python3", ".github/scripts/build.py", "check", TREE]),
            Step("rustfmt", cargo_step("fmt", "fmt", *packages([*CRATES, "codex-core"]), "--", "--check")),
            Step("native ownership", ["mise", "run", "native:ownership"]),
            Step("locks", ["python3", ".github/scripts/build.py", "locks"]),
            Step("locks match checkout", drift(".", ":(exclude)runtime/release.lock.json")),
            Step("mods install", ["pnpm", "--dir", "mods", "install", "--frozen-lockfile", "--prefer-offline"]),
            Step("mods typecheck", ["mise", "run", "mods:check"]),
        ]
    return [
        Step("mods install", ["pnpm", "--dir", "mods", "install", "--frozen-lockfile", "--prefer-offline"]),
        Step("mods tests", ["mise", "run", "mods:test"], env={"OMD_MOD_BIN": manager}),
        Step("python tests", ["python3", "-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py"],
             env={"OMD_TEST_MOD_BIN": manager}),
        Step("host check with scenarios", ["python3", "scripts/mod_host_check.py", "--omd-mod", manager, "--scenarios"]),
        Step("client acceptance", ["python3", "-m", "scripts.client_acceptance", "--binaries", str(artifact_dir)]),
    ]


def raise_file_limit():
    if WINDOWS:
        return
    import resource

    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    target = 8192 if hard == resource.RLIM_INFINITY else min(8192, hard)
    if soft != resource.RLIM_INFINITY and soft < target:
        resource.setrlimit(resource.RLIMIT_NOFILE, (target, hard))


def run_step(step):
    log = WORK / "logs" / (re.sub(r"\W+", "-", step.name) + ".log")
    started = time.monotonic()
    with log.open("w") as output:
        status = subprocess.run(step.argv, cwd=build.ROOT, env=os.environ | {"TMPDIR": f"{support.scratch_root()}/"} | step.env,
                                stdout=output, stderr=subprocess.STDOUT).returncode
    text = log.read_text(errors="replace")
    if step.check:
        status, text = step.check(status, text)
    lines = [line for line in text.splitlines() if line.strip()]
    failures = list(dict.fromkeys(line for line in lines[:-6] if FAILURE.search(line)))[:40]
    return {"status": status, "seconds": round(time.monotonic() - started), "log": str(log), "tail": [*failures, *lines[-6:]]}


def validate(job, release, target=DARWIN):
    raise_file_limit()
    shutil.rmtree(WORK / "logs", ignore_errors=True)
    (WORK / "logs").mkdir(parents=True)
    commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=build.ROOT, capture_output=True, text=True, check=True).stdout.strip()
    subprocess.run(["mise", "trust", build.ROOT / "mise.toml"], cwd=build.ROOT, capture_output=True)
    steps = job_steps(job, target)
    results = []
    for step in steps:
        results.append((step, run_step(step)))
        if step.fatal and results[-1][1]["status"]:
            break
    failed = [step for step, result in results if result["status"]]
    advisory = [step.name for step in failed if release and step.advisory]
    skipped = [step.name for step in steps[len(results):]]
    stamp = datetime.datetime.now().strftime("%Y-%m-%d %H:%M")
    lines = [f"# OMD validation ({job}{'' if target == DARWIN else ', ' + target}): {stamp} at `{commit}`", "",
             f"{len(results) - len(failed)}/{len(steps)} steps passed."
             + (f" Failed: {', '.join(step.name for step in failed)}." if failed else "")
             + (f" Skipped: {', '.join(skipped)}." if skipped else ""), "",
             "| Step | Result | Time | Log |", "| --- | --- | --- | --- |"]
    lines += [f"| {step.name} | {'FAIL' if result['status'] else 'pass'} | {result['seconds']} s | `{result['log']}` |"
              for step, result in results]
    lines += [f"| {name} | skipped | | |" for name in skipped]
    for step, result in results:
        if result["status"]:
            lines += ["", f"## {step.name}", "", "```", *result["tail"], "```"]
    if job == "core":
        lines += ["", "Known upstream baseline excluded: `filtered_host_additional_permissions`."]
    if advisory:
        lines += [f"Not required for a release: {', '.join(advisory)}."]
    report = "\n".join(lines) + "\n"
    (WORK / "report.md").write_text(report)
    print(report)
    return 1 if len(failed) > len(advisory) else 0


def cargo_tests(suite):
    work = build.work_dir(TREE)
    names = SUITE_CRATES[suite]
    metadata = json.loads(build.run("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1", cwd=work / "codex/codex-rs"))
    targets = set()
    for package in metadata["packages"]:
        if package["name"] in names:
            for target in package["targets"]:
                if target["test"]:
                    if "lib" in target["kind"]:
                        targets.add(("--lib",))
                    elif target["kind"][0] in ("bin", "test"):
                        targets.add((f"--{target['kind'][0]}", target["name"]))
    targets.add(("--doc",))
    if suite == "core-integration":
        targets = {("--test", "all")}
    elif suite == "core":
        targets.discard(("--test", "all"))
    failed = False
    only = " | ".join(f"package(={name})" for name in names)
    for index, flags in enumerate(sorted(targets)):
        if flags == ("--doc",):
            args = ["test", "--locked", "--no-fail-fast", *packages(names), *flags, "--message-format=json-render-diagnostics", "--"]
        else:
            args = ["nextest", "run", "--locked", "--no-fail-fast", "--no-tests=pass", "--tool-config-file",
                    f"omd:{build.ROOT / '.github/nextest.toml'}", *packages(scope(suite)), "-E", only, *flags,
                    "--cargo-message-format=json-render-diagnostics", "--"]
        if suite.startswith("core"):
            args += ["--skip", "shell_startup_credentials_are_brokered::filtered_host_additional_permissions"]
        log = WORK / "logs" / f"{suite}-{index}.cargo.log"
        failed |= build.cargo_run(work, log, args) != 0
        for line in log.read_text(errors="replace").splitlines():
            try:
                item = json.loads(line)
            except ValueError:
                continue
            if isinstance(item, dict) and item.get("reason") == "build-finished":
                break
            if (isinstance(item, dict) and item.get("reason") == "compiler-artifact"
                    and item.get("profile", {}).get("test") and item.get("executable")):
                path = Path(item["executable"])
                if path.resolve().parent == (work / "target/debug/deps").resolve():
                    path.unlink(missing_ok=True)
    raise SystemExit(int(failed))


def nightly_base(frozen):
    base, _, prerelease = frozen.partition("-")
    if not prerelease:
        major, minor, patch = base.split(".")
        base = f"{major}.{minor}.{int(patch) + 1}"
    return base


def nightly_version(frozen):
    return (f"{nightly_base(frozen)}-nightly.{datetime.datetime.now(datetime.UTC):%Y%m%d%H%M%S}."
            f"{os.environ['GITHUB_RUN_ID']}.{os.environ['GITHUB_RUN_ATTEMPT']}")


def package_version(version=None):
    frozen = json.loads(release_lock.OUTPUT.read_text())["version"]
    if version is None:
        return nightly_version(frozen)
    if version != frozen and not re.fullmatch(re.escape(nightly_base(frozen)) + r"-nightly\.\d{14}\.\d+\.\d+", version):
        raise ValueError(f"release {version} does not match the committed release lock version {frozen}")
    return version


def package(version, target=DARWIN):
    work = build.work_dir(TREE)
    artifact_dir = work / "artifacts"
    version = package_version(version)
    support.output([sys.executable, "-m", "scripts.release_lock", "--artifact-dir", artifact_dir, "--write", "--version", version,
                    "--target", target])
    output = WORK / "release" / target
    output.mkdir(parents=True, exist_ok=True)
    archive = output / release_artifacts.archive_name(version, target)
    support.output([sys.executable, "-m", "scripts.package", "pack", "--artifact-dir", artifact_dir, "--output", archive,
                    "--target", target])
    if archive.stat().st_size > MAX_DOWNLOAD_BYTES:
        raise ValueError("nightly archive exceeds the curl installer download limit")
    upstream = upstream_codex(build.pin()["tag"], work / "upstream-bin", target)
    support.output([sys.executable, "-m", "scripts.profile_acceptance", "--artifact-dir", artifact_dir,
                    "--upstream", upstream, "--output", WORK / "profile-acceptance.json"])
    archive_acceptance(archive, upstream)
    update_acceptance(archive, version, upstream, target)
    shutil.copy2(artifact_dir / "mod-api.tgz", output / "mod-api.tgz")


def assemble(parts, output):
    manifests = {}
    output.mkdir(parents=True)
    for target in release_artifacts.TARGETS:
        directory = parts / target
        name = release_artifacts.manifest_name(target)
        manifest = json.loads((directory / name).read_text())
        if (manifest.get("target") != target or manifest.get("archive") != release_artifacts.archive_name(manifest.get("version"), target)
                or support.digest(directory / manifest["archive"]) != manifest["sha256"]):
            raise ValueError(f"the {target} package disagrees with {name}")
        manifests[target] = manifest
        shutil.copy2(directory / name, output / name)
        shutil.copy2(directory / manifest["archive"], output / manifest["archive"])
    (version,) = {manifest["version"] for manifest in manifests.values()}
    pin = build.pin()
    provenance = {"schema": 1, "version": version, "commit": support.output(["git", "rev-parse", "HEAD"]),
                  "upstream_commit": pin["commit"], "upstream_tag": pin["tag"],
                  "patch_sha256": json.loads((build.ROOT / "runtime/patches/manifest.json").read_text())["patch"]["sha256"], "profile": "release",
                  "run_url": f"https://github.com/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}",
                  "targets": list(release_artifacts.TARGETS)}
    (output / "provenance.json").write_text(json.dumps(provenance, indent=2) + "\n")
    shutil.copy2(build.ROOT / "install.sh", output / "install.sh")
    support.output(["git", "archive", "--format=tar.gz", f"--prefix=oh-my-diff-{version}/",
                    "--output", output / f"oh-my-diff-{version}-source.tar.gz", "HEAD"], cwd=build.ROOT)
    shutil.copy2(parts / DARWIN / "mod-api.tgz", output / "mod-api.tgz")
    checksums = [f"{support.digest(path)}  {path.name}" for path in sorted(output.iterdir()) if path.is_file()]
    (output / "SHA256SUMS").write_text("\n".join(checksums) + "\n")


def upstream_codex(tag, directory, target=DARWIN):
    pins = json.loads((build.ROOT / "upstream-binaries.lock.json").read_text())
    asset = release_artifacts.upstream_asset(target)
    expected = pins[tag][asset]
    directory.mkdir(parents=True)
    support.output(["curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3",
                    f"https://github.com/openai/codex/releases/download/{tag}/{asset}",
                    "--output", directory / "codex.tar.gz"])
    if support.digest(directory / "codex.tar.gz") != expected:
        raise ValueError("upstream Codex archive checksum mismatch")
    support.output(["tar", "-xzf", directory / "codex.tar.gz", "-C", directory])
    return (directory / f"codex-{target}").rename(directory / "codex")


def published(url):
    try:
        with urllib.request.urlopen(urllib.request.Request(url, method="HEAD"), timeout=60):
            return True
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return False
        raise


def update_acceptance(archive, version, upstream, target=DARWIN):
    archive, upstream = archive.resolve(), upstream.resolve()
    manifest = release_artifacts.manifest_name(target)
    latest_url = f"https://github.com/{REPOSITORY}/releases/latest/download"
    if target != DARWIN and not published(f"{latest_url}/{manifest}"):
        print(f"The latest release has no {target} package; update acceptance starts with the first one.")
        return
    with tempfile.TemporaryDirectory(prefix="omd-nightly-update-", dir=support.scratch_root()) as temporary:
        base = Path(temporary)
        home = base / "home"
        home.mkdir()
        for name in (manifest, manifest + ".sig"):
            support.output(["curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3",
                            f"{latest_url}/{name}", "--output", base / name])
        body = (base / manifest).read_bytes()
        if not verified(body, (base / (manifest + ".sig")).read_bytes()):
            raise ValueError("the latest release manifest is not signed by the Oh My Diff release key")
        latest = json.loads(body)
        download = f"https://github.com/{REPOSITORY}/releases/download/v{latest['version']}"
        support.output(["curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3",
                        f"{download}/install.sh", "--output", base / "previous-install.sh"])
        previous = upstream_codex(latest["upstream_tag"], base / "previous-upstream", target)
        cert, key = base / "cert.pem", base / "key.pem"
        support.output(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=localhost",
                        "-addext", "subjectAltName=DNS:localhost", "-keyout", key, "-out", cert])
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(
            http.server.SimpleHTTPRequestHandler, directory=archive.parent))
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        environment = acceptance_environment.isolated_environment(base, home, upstream)

        def installer(codex, *arguments, env=environment, script=build.ROOT / "install.sh"):
            return support.output(["sh", script, *arguments, "--root", base / "managed",
                                   "--bin-dir", base / "bin", "--upstream", codex], env=env)

        def installed(codex, expected):
            status = json.loads(installer(codex, "status", "--json"))["profile"]
            if status["version"] != expected or any(item["error"] or not item["pinned_source_current"] for item in status["packages"]):
                raise ValueError(f"expected a healthy {expected} installation:\n{json.dumps(status, indent=2)}")

        try:
            installer(previous, "install", "--profile", "full", "--asset-url", f"{download}/{latest['archive']}",
                      "--asset-sha256", latest["sha256"], script=base / "previous-install.sh")
            installed(previous, latest["version"])
            installer(upstream, "install", "--profile", "full", "--asset-url", f"https://localhost:{server.server_port}/{archive.name}",
                      "--asset-sha256", support.digest(archive), env=environment | {"SSL_CERT_FILE": str(cert)})
            installed(upstream, version)
            if not (base / "managed/update/notice.json").is_file():
                raise ValueError("the update wrote no update/notice.json")
            installer(previous, "rollback")
            installed(previous, latest["version"])
        finally:
            server.shutdown()
            server.server_close()


def smoke(version, target=DARWIN, dry_run=False):
    download = f"https://github.com/{REPOSITORY}/releases/download/v{version}"
    fetch = ["curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3"]
    name = release_artifacts.manifest_name(target)
    with tempfile.TemporaryDirectory(prefix="omd-release-smoke-", dir=support.scratch_root()) as temporary:
        base = Path(temporary).resolve()
        for asset in (name, name + ".sig", "install.sh"):
            support.output([*fetch, f"{download}/{asset}", "--output", base / asset])
        body = (base / name).read_bytes()
        manifest = json.loads(body)
        support.output([*fetch, f"{download}/{manifest['archive']}", "--output", base / "release.tar.xz"])
        upstream = upstream_codex(manifest["upstream_tag"], base / "upstream", target)

        def withdrawn(error):
            print(f"v{version} failed the post-publish install check: {error}", file=sys.stderr)
            withdraw(version, dry_run)
            return SystemExit(1)

        if (not verified(body, (base / (name + ".sig")).read_bytes()) or manifest.get("version") != version
                or manifest.get("target") != target):
            raise withdrawn(f"{name} is not the signed {target} manifest of {version}")
        if support.digest(base / "release.tar.xz") != manifest["sha256"]:
            raise withdrawn(f"{manifest['archive']} disagrees with {name}")
        flags = ["--profile", "full", "--upstream", str(upstream), "--asset-url", f"{download}/{manifest['archive']}",
                 "--asset-sha256", manifest["sha256"]]
        for attempt in (1, 2):
            work = base / f"attempt-{attempt}"
            home = work / "home"
            home.mkdir(parents=True)
            environment = {name: value for name, value in acceptance_environment.isolated_environment(work, home, upstream).items()
                           if name not in ("GH_TOKEN", "GITHUB_TOKEN")} | {
                "CODEX_HOME": str(home / ".codex"), "CODEX_SQLITE_HOME": str(home / ".codex")}
            try:
                with (base / "install.sh").open() as script:
                    subprocess.run(["sh", "-s", "--", *flags], env=environment, stdin=script, start_new_session=True, check=True)
                installed = json.loads(support.output([home / ".local/bin/omd-package", "status", "--json"], env=environment))["version"]
                if installed != version:
                    raise ValueError(f"the published installer installed {installed}, not {version}")
                break
            except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
                if attempt == 2:
                    raise withdrawn(error) from error
                print(f"v{version} install attempt {attempt} failed, retrying: {error}", file=sys.stderr)
    print(f"v{version} installs on {target} with the published install.sh")


def archive_acceptance(archive, upstream):
    archive, upstream = archive.resolve(), upstream.resolve()
    with tempfile.TemporaryDirectory(prefix="omd-nightly-install-", dir=support.scratch_root()) as temporary:
        base = Path(temporary)
        home = base / "home"
        home.mkdir()
        sentinel = home / "config.toml"
        sentinel.write_text('model = "preserve-user-choice"\n')
        environment = acceptance_environment.isolated_environment(base, home, upstream)
        digest = support.digest(archive)
        payload = release_package.checked_extract(archive, digest, base)
        for profile in ("platform", "full"):
            prefix, bin_dir = base / f"{profile}-prefix", base / f"{profile}-bin"
            install = [sys.executable, "-m", "scripts.package", "install", "--archive", archive,
                       "--sha256", digest, "--profile", profile, "--prefix", prefix, "--bin-dir", bin_dir,
                       "--store", base / f"{profile}-store", "--upstream", upstream]
            subprocess.run(list(map(str, install)), cwd=payload, env=environment, check=True)
            next_prefix, next_bin = base / f"{profile}-next-prefix", base / f"{profile}-next-bin"
            reinstall = list(install)
            reinstall[reinstall.index("--prefix") + 1] = next_prefix
            reinstall[reinstall.index("--bin-dir") + 1] = next_bin
            subprocess.run(list(map(str, [*reinstall, "--attach-store", "--previous", prefix])), cwd=payload, env=environment, check=True)
            for installed, launchers in ((next_prefix, next_bin), (prefix, bin_dir)):
                subprocess.run([sys.executable, "-m", "scripts.profiles", "--prefix", str(installed),
                                "--bin-dir", str(launchers), "uninstall"], cwd=payload, env=environment, check=True)
            if sentinel.read_text() != 'model = "preserve-user-choice"\n':
                raise ValueError("archive installation changed shared Codex configuration")


def sign(manifest, namespace=SIGNING_NAMESPACE):
    key = os.environ.get("OMD_RELEASE_SIGNING_KEY")
    if not key:
        raise ValueError(f"OMD_RELEASE_SIGNING_KEY is required to sign {manifest.name}")
    with tempfile.TemporaryDirectory() as temporary:
        private = Path(temporary) / "key"
        private.write_text(key.strip() + "\n")
        private.chmod(0o600)
        support.output(["ssh-keygen", "-Y", "sign", "-q", "-f", private, "-n", namespace, manifest])
    signature = manifest.with_name(manifest.name + ".sig")
    if not verified(manifest.read_bytes(), signature.read_bytes(), namespace):
        raise ValueError(f"{manifest} is not signed by the Oh My Diff release key")
    return signature


def platform_list():
    labels = [release_artifacts.PLATFORMS[target] for target in release_artifacts.TARGETS]
    return ", ".join(labels[:-1]) + " and " + labels[-1]


def released_host(version, target, directory):
    download = f"https://github.com/{REPOSITORY}/releases/download/v{version}"
    name = release_artifacts.manifest_name(target)

    def fetch(asset):
        support.output(["curl", "--fail", "--silent", "--show-error", "--location", "--retry", "3",
                        f"{download}/{asset}", "--output", directory / asset])
        return directory / asset
    body = fetch(name).read_bytes()
    manifest = json.loads(body)
    if not verified(body, fetch(name + ".sig").read_bytes()) or (manifest["version"], manifest["target"]) != (version, target):
        raise ValueError(f"{name} is not the signed {target} manifest of {version}")
    return release_package.checked_extract(fetch(release_artifacts.archive_name(version, target)), manifest["sha256"], directory) / "artifacts"


def test_released_mods(target, exclude=()):
    """Names the mods the next bundle would add or change whose own tests fail on the release it is for."""
    version, new = mods_bundle.candidates(exclude)
    failing = []
    live = not new or published(f"https://github.com/{REPOSITORY}/releases/download/v{version}/{release_artifacts.manifest_name(target)}")
    if not live:
        print(f"::warning::OMD {version} is tagged but not published, so no mods ship; run the Mods workflow once it is live")
        new = []
    with tempfile.TemporaryDirectory(prefix="omd-released-host-", dir=support.scratch_root()) as temporary:
        base = Path(temporary).resolve()
        host = released_host(version, target, base) if new else None
        source = base / "mods.rs"
        source.write_text(mods_bundle.git("show", f"v{version}:runtime/omd/src/mods.rs") if new else "")
        for identifier in new:
            tests = mods_bundle.git("ls-files", f"mods/first-party/{identifier}/*.test.mjs").split()
            optional = json.loads((build.ROOT / "tests/suites.json").read_text())["optional"]
            if tests := [test for test in tests if test not in optional]:
                print(f"{identifier} on OMD {version}", flush=True)
                status = subprocess.run(["node", "scripts/mod_test_suite.mjs", "--only", *tests], cwd=build.ROOT, env=os.environ | {
                    "OMD_MOD_BIN": str(host / "omd-mod"), "OMD_TEST_RUNNER": str(host / "omd-runner"), "OMD_TEST_HOST_SOURCE": str(source)})
                failing += [identifier] * bool(status.returncode)
    print(f"Need a newer host than OMD {version}: {', '.join(failing) or 'none'}")
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a") as written:
            written.write(f"failing={' '.join(failing)}\npublished={str(live).lower()}\n")


def publish_mods(directory, dry_run=False):
    manifest = json.loads((directory / "omd-mods.json").read_text())
    if manifest["commit"] != os.environ["GITHUB_SHA"] or Path(manifest["archive"]).name != manifest["archive"]:
        raise ValueError("mod bundle does not match the workflow commit")
    if not dry_run and os.environ.get("GITHUB_REF") != "refs/heads/main":
        raise ValueError("mod bundles are published from main only")
    if support.digest(directory / manifest["archive"]) != manifest["sha256"]:
        raise ValueError("mod bundle archive disagrees with its manifest")
    tag = f"mods-{manifest['omd']}-{manifest['serial']}"
    assets = [directory / manifest["archive"], directory / "omd-mods.json", sign(directory / "omd-mods.json", MODS_NAMESPACE)]
    create = ["gh", "release", "create", tag, *assets, "--repo", os.environ["GITHUB_REPOSITORY"], "--target", manifest["commit"],
              "--title", f"First-party mods for Oh My Diff {manifest['omd']} ({manifest['serial']})",
              "--notes-file", directory / "notes.md", "--latest=false"]
    if dry_run:
        print("dry run verified", ", ".join(path.name for path in assets))
        print(*map(str, create))
        return
    support.output(create)


def publish(directory, notes=None, dry_run=False, expected_version=None):
    provenance = json.loads((directory / "provenance.json").read_text())
    names = [release_artifacts.manifest_name(target) for target in release_artifacts.TARGETS]
    manifests = [json.loads((directory / name).read_text()) for name in names]
    version = manifests[0]["version"]
    if expected_version is not None and version != expected_version:
        raise ValueError(f"release package version {version} does not match {expected_version}")
    pattern = r"\d+\.\d+\.\d+(?:-rc\.\d+)?" if notes else r"\d+\.\d+\.\d+-nightly\.\d+\.\d+\.\d+"
    if (provenance["commit"] != os.environ["GITHUB_SHA"] or provenance["version"] != version
            or not re.fullmatch(pattern, version) or provenance["profile"] != "release"
            or provenance.get("targets") != list(release_artifacts.TARGETS)
            or any(manifest["version"] != version or manifest["target"] != target
                   or manifest["archive"] != release_artifacts.archive_name(version, target)
                   for target, manifest in zip(release_artifacts.TARGETS, manifests))):
        raise ValueError("release provenance does not match the validated workflow commit")
    tag = "v" + version
    if notes and not dry_run and os.environ.get("GITHUB_REF") != f"refs/tags/{tag}":
        raise ValueError(f"release {version} must be published from tag {tag}")
    sums = [line.split("  ", 1) for line in (directory / "SHA256SUMS").read_text().splitlines()]
    for digest, name in sums:
        if Path(name).name != name or support.digest(directory / name) != digest:
            raise ValueError(f"release asset checksum mismatch: {name}")
    listed = {name for _, name in sums}
    for name, manifest in zip(names, manifests):
        if (name not in listed or manifest["archive"] not in listed
                or support.digest(directory / manifest["archive"]) != manifest["sha256"]):
            raise ValueError(f"release archive disagrees with the installer manifest {name}")
    signatures = [sign(directory / name) if not dry_run else directory / (name + ".sig") for name in names]
    assets = [directory / name for _, name in sums] + [directory / "SHA256SUMS", *signatures]
    if not notes:
        notes = directory.parent / "notes.md"
        notes.write_text(f"Nightly from `{provenance['commit']}`; pinned {provenance['upstream_tag']}.\n\n"
                         f"[Hosted validation]({provenance['run_url']}) passed on macOS and Linux. "
                         f"The archives for {platform_list()} each install either OMD Core or OMD+.\n\n"
                         "Opt in with `sh install.sh --channel nightly` or `omd update channel nightly`. "
                         "Stable releases remain tag-only.\n")
        title = f"Nightly {version}"
    else:
        stable = directory.parent / "release-notes.md"
        stable.write_text(notes.read_text().rstrip("\n") + f"\n\nArchives for {platform_list()}.\n")
        notes = stable
        title = f"Oh My Diff {version}"
    prerelease = "-" in version
    create = ["gh", "release", "create", tag, *assets, "--repo", os.environ["GITHUB_REPOSITORY"],
              "--target", provenance["commit"], "--title", title, "--notes-file", notes, "--draft",
              *(["--prerelease"] if prerelease else [])]
    edit = ["gh", "release", "edit", tag, "--repo", os.environ["GITHUB_REPOSITORY"], "--draft=false", "--latest=false" if prerelease else "--latest"]
    if dry_run:
        print("dry run verified", ", ".join(path.name for path in assets))
        print(*map(str, create))
        print(*map(str, edit))
        return
    support.output(create)
    support.output(edit)


def main():
    parser = argparse.ArgumentParser(description="Hosted validation, packaging and publication for nightlies and tagged releases")
    parser.add_argument("command", choices=("validate", "tests", "version", "package", "assemble", "publish", "test-released-mods",
                                            "publish-mods", "smoke"))
    parser.add_argument("--job", choices=("build", "native", "core", "lint", "clippy", "acceptance", "linux"), help="validate: the job's steps")
    parser.add_argument("--target", choices=release_artifacts.TARGETS, default=DARWIN,
                        help="validate --job build, package, test-released-mods and smoke: the release target")
    parser.add_argument("--exclude", nargs="+", default=[], metavar="ID", help="test-released-mods: mods the bundle leaves out")
    parser.add_argument("--directory", type=Path, default=Path("release"))
    parser.add_argument("--parts", type=Path, help="assemble: the per-target package directories")
    parser.add_argument("--suite", choices=("native", "core", "core-integration"))
    parser.add_argument("--release", action="store_true", help="validate: the core integration suite reports but does not gate")
    parser.add_argument("--version", help="package this stable release version, require it when publishing, or smoke-test it")
    parser.add_argument("--notes", type=Path, help="publish a stable release with these notes")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    if args.command == "validate":
        if not args.job:
            parser.error("validate requires --job")
        raise SystemExit(validate(args.job, args.release, args.target))
    if args.command == "publish":
        publish(args.directory, args.notes, args.dry_run, args.version)
    elif args.command == "smoke":
        if not args.version:
            parser.error("smoke requires --version")
        smoke(args.version, args.target, args.dry_run)
    elif args.command == "test-released-mods":
        test_released_mods(args.target, args.exclude)
    elif args.command == "publish-mods":
        publish_mods(args.directory, args.dry_run)
    elif args.command == "version":
        print(f"version={package_version(args.version)}")
    elif args.command == "package":
        package(args.version, args.target)
    elif args.command == "assemble":
        if not args.parts:
            parser.error("assemble requires --parts")
        assemble(args.parts, args.directory)
    else:
        if not args.suite:
            parser.error("tests requires --suite")
        cargo_tests(args.suite)


if __name__ == "__main__":
    main()
