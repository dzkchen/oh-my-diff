#!/bin/sh
trap 'echo "omd installer: incomplete download" >&2; exit 1' 0
install_main() {
trap - 0
usable() {
  [ -n "$1" ] && located=$(command -v "$1" 2>/dev/null) || return 1
  if [ "$located" = /usr/bin/python3 ] && command -v xcode-select >/dev/null 2>&1 && ! xcode-select -p >/dev/null 2>&1; then
    return 1
  fi
  "$1" -c 'import platform, sys; raise SystemExit(sys.version_info < (3, 12) or sys.platform == "darwin" and platform.machine() != "arm64")' 2>/dev/null
}
preferred=$OMD_PYTHON
OMD_PYTHON=
for candidate in "$preferred" python3.14 python3.13 python3.12 python3 /opt/homebrew/bin/python3; do
  if usable "$candidate"; then
    OMD_PYTHON=$candidate
    break
  fi
done
if [ -z "$OMD_PYTHON" ] && command -v mise >/dev/null 2>&1; then
  candidate=$(mise which python3 2>/dev/null)
  usable "$candidate" && OMD_PYTHON=$candidate
fi
case "$(uname -s)/$(uname -m)" in
  Darwin/arm64|Linux/x86_64|Linux/aarch64|Linux/arm64) supported=1 ;;
  *) supported= ;;
esac
if [ -z "$OMD_PYTHON" ] && [ -z "$supported" ]; then
  echo "omd installer: Oh My Diff supports Apple Silicon macOS and 64-bit Linux (x86_64 or aarch64)" >&2
  exit 1
fi
if [ -z "$OMD_PYTHON" ] && [ "$(uname -s)" = Linux ]; then
  echo "omd installer: Python 3.12 or newer is required; install it with 'mise use -g python@3.12' or 'uv python install 3.12' (Fedora and RHEL 9: 'sudo dnf install python3.12'), or set OMD_PYTHON to a Python 3.12 or newer, and retry" >&2
  exit 1
fi
if [ -z "$OMD_PYTHON" ]; then
  echo "omd installer: Python 3.12 or newer is required (macOS ships 3.9; Intel and Rosetta builds don't count); install an arm64 one, for example with 'brew install python@3.12' or mise, and retry" >&2
  exit 1
fi
exec "$OMD_PYTHON" -I - "$@" <<'PY'
import argparse
import codecs
import contextlib
from concurrent.futures import ThreadPoolExecutor
import errno
import fcntl
import functools
import hashlib
import http.client
import itertools
import json
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import ssl
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid


RELEASES_URL = "https://api.github.com/repos/dzkchen/oh-my-diff/releases?per_page=20"
RELEASE_MANIFEST = "omd-release.json"
RELEASE_SIGNATURE = RELEASE_MANIFEST + ".sig"
RELEASE_KEYS = ("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGhcSdBwdX2rgdAjg2JwbF7A1KCswnSZpwbdFsaLKo6G",)
SIGNING_NAMESPACE = "oh-my-diff-release"
MODS_MANIFEST = "omd-mods.json"
MODS_NAMESPACE = "oh-my-diff-mods"
MODS_MARKER = ".mods-applying.json"
RELEASE_HOSTS = ("api.github.com", "localhost", "127.0.0.1")
MACOS_TARGET = "aarch64-apple-darwin"
TARGETS = {("darwin", "arm64"): MACOS_TARGET,
           ("linux", "x86_64"): "x86_64-unknown-linux-musl", ("linux", "amd64"): "x86_64-unknown-linux-musl",
           ("linux", "aarch64"): "aarch64-unknown-linux-musl", ("linux", "arm64"): "aarch64-unknown-linux-musl"}
SYSTEM_PATH = "/usr/bin:/bin:/usr/local/bin"
OS_RELEASE = ("/etc/os-release", "/usr/lib/os-release")
LSM_LIST = Path("/sys/kernel/security/lsm")
PROC_SYS = Path("/proc/sys")
APPARMOR_PROFILE = Path("/etc/apparmor.d/oh-my-diff-sandbox")
SYSTEM_HELPER = Path("/usr/local/libexec/oh-my-diff/omd-sandbox")
STALE_HELPER = "The system copy of the sandbox helper is out of date; run omd-package sandbox enable-namespaces to refresh it."
SECCOMP_SYSCALLS = {"x86_64": 317, "aarch64": 277}
LANDLOCK_CREATE_RULESET = 444
LANDLOCK_CREATE_RULESET_VERSION = 1
SECCOMP_GET_ACTION_AVAIL = 2
SECCOMP_RET_USER_NOTIF = 0x7FC00000
PR_GET_SECCOMP = 21
OPENSSH_INSTALL = {"debian": "apt install openssh-client", "ubuntu": "apt install openssh-client",
                   "fedora": "dnf install openssh-clients", "rhel": "dnf install openssh-clients", "centos": "dnf install openssh-clients",
                   "alpine": "apk add openssh-keygen", "arch": "pacman -S openssh",
                   "suse": "zypper install openssh-clients", "opensuse": "zypper install openssh-clients"}
USERNS_PROBE = """import ctypes, os
libc = ctypes.CDLL(None, use_errno=True)
uid, gid = os.getuid(), os.getgid()
NEWUSER_NEWNS, REC_PRIVATE, BIND_REC = 0x10020000, 0x4000 | 0x40000, 0x1000 | 0x4000


def mount(source, flags):
    return libc.mount(source, b"/", None, ctypes.c_ulong(flags), None) == 0


def write(path, text):
    with open(path, "w") as handle:
        handle.write(text)
    return True


ok = (libc.unshare(NEWUSER_NEWNS) == 0 and write("/proc/self/setgroups", "deny") and write("/proc/self/uid_map", f"{uid} {uid} 1")
      and write("/proc/self/gid_map", f"{gid} {gid} 1") and mount(None, REC_PRIVATE) and mount(b"/", BIND_REC))
raise SystemExit(0 if ok else 1)
"""
UPDATE_MOD = "omd_update"
CADENCES = {"daily": 86_400, "weekly": 604_800}
POLICY = {"checks": ("on", "off"), "auto": ("off", "on"), "channel": ("stable", "prerelease", "nightly"), "cadence": ("daily", "weekly")}
LINKS = ("codex", "omd-package", "omd-mod-author", "omd", "omd-contract", "omd-mod")
UNINSTALL_JOURNAL = ".uninstall.json"
STORE_SYNC_PENDING = "This release's first-party mod changes apply the next time codex starts with no other OMD session open."
DAMAGED_EXIT = 3
UPSTREAM_MINOR = "0.177"
PATH_MARKS = ("# >>> oh my diff >>>", "# <<< oh my diff <<<")
PROFILE_LABELS = {"platform": "OMD Core", "full": "OMD+"}
MAX_UNPACKED_BYTES = 1_200_000_000
MAX_DOWNLOAD_BYTES = 300_000_000
NOTICE_BYTES = 4096
MAX_MEMBER_BYTES = 1_000_000_000
NETWORK_ERRORS = (urllib.error.URLError, TimeoutError, ConnectionError, ssl.SSLError, http.client.HTTPException)
DOWNLOAD_ATTEMPTS = 3
DOWNLOAD_WAIT = "Waiting for the background update check or download to finish…"
WEBSITE = "https://www.ohmydiff.me"
DOCS = "https://github.com/dzkchen/oh-my-diff/blob/v{}/docs/install.md"
MARK = ("╭─╮ ╭╮╭╮ ┌─╮", "│ │ │╰╯│ │ │", "╰─╯ ╵  ╵ └─╯")
MARK_ASCII = (".-. |\\/| |-.", "| | |  | | |", "'-' |  | |-'")
LIVE = sys.stderr.isatty() and os.environ.get("TERM") != "dumb"
COLOR = LIVE and not os.environ.get("NO_COLOR")
UNICODE = codecs.lookup(sys.stderr.encoding or "ascii").name == "utf-8"
ASCII = str.maketrans({"✓": "+", "✗": "x", "…": "...", "█": "#", "░": "-", "·": "-"})


def fail(message):
    raise ValueError(message)


def paint(text, code):
    return f"\033[{code}m{text}\033[0m" if COLOR and text else text


def say(line=""):
    print(("\r\033[K" if LIVE else "") + (line if UNICODE else line.translate(ASCII)), file=sys.stderr, flush=True)


def step(label, detail="", mark="✓"):
    say(f"  {paint(mark, {'✓': '32', '!': '33', '✗': '31'}[mark])} {label:<22}{paint(detail, '2')}".rstrip())


def pending(label, detail=""):
    if LIVE:
        line = f"\r\033[K  {paint('…', '2')} {label:<22}{paint(detail, '2')}"
        sys.stderr.write(line if UNICODE else line.translate(ASCII))
        sys.stderr.flush()


def tilde(path):
    path = Path(path)
    return f"~/{path.relative_to(Path.home())}" if path.is_relative_to(Path.home()) else str(path)


def megabytes(count):
    return f"{count / 1_000_000:.0f}"


def banner(manifest):
    version = f" {manifest['version']}" if manifest else ""
    minor = minor_of(manifest) if manifest else UPSTREAM_MINOR
    side = (paint(f"oh my diff{version}", "1") + paint(" · beta", "2"),
            paint(f"Codex {minor} with TypeScript mods", "2"), paint(platform_label(), "2"))
    say()
    for mark, text in zip(MARK if UNICODE else MARK_ASCII, side):
        say(f"  {paint('+', '36')} {paint(mark, '1')}   {text}")
    say()


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def run(arguments, *, cwd=None, env=None, damaged=False):
    result = subprocess.run([str(item) for item in arguments], cwd=cwd, env=env,
                            capture_output=True, text=True)
    if result.returncode:
        message = (result.stderr or result.stdout or "command failed").strip()
        raise Damaged(message) if damaged and result.returncode == DAMAGED_EXIT else ValueError(message)
    return result.stdout


def management(generation, *arguments):
    return [sys.executable, "-m", "scripts.profiles", "--prefix", generation / "prefix", "--bin-dir", generation / "bin", *arguments]


def package(generation, upstream, bin_dir, *arguments):
    return run(management(generation, *arguments), cwd=generation / "prefix/management", env=environment(upstream, bin_dir), damaged=True)


def refresh_system_helper(args, result):
    if not result.get("system_helper_stale") or args.json or not sys.stdin.isatty():
        return
    generation = Path(result["active"])
    subprocess.run([str(item) for item in management(generation, "sandbox", "enable-namespaces")], cwd=generation / "prefix/management",
                   env=environment(Path(result["upstream"]), args.bin_dir))


def atomic_symlink(path, target):
    temporary = path.with_name(f".{path.name}.{uuid.uuid4().hex}")
    try:
        temporary.symlink_to(target)
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def pointer(root, name):
    link = root / name
    if not link.is_symlink():
        return None
    result = link.resolve()
    if result.parent != root / "releases" or not result.is_dir():
        fail(f"{link} points to {os.readlink(link)}, which is not an installation")
    return result


def receipt(generation):
    record = json.loads((generation / "receipt.json").read_text())
    if record.get("schema") != 1 or record.get("generation") != generation.name:
        fail("unrecognized installation receipt")
    return record


def recorded_upstream(current):
    path = Path(receipt(current).get("upstream", {}).get("path") or "/nonexistent/codex")
    return path if path.is_file() else Path("/nonexistent/codex")


def environment(upstream, bin_dir):
    values = os.environ.copy()
    current = [item for item in values.get("PATH", "").split(os.pathsep)
               if item and Path(item).expanduser().resolve() != bin_dir]
    values["PATH"] = os.pathsep.join((str(upstream.parent), *current))
    values["PYTHONDONTWRITEBYTECODE"] = "1"
    return values


def first_passing(candidates, accept):
    errors = []
    for candidate in candidates:
        try:
            return accept(candidate())
        except (OSError, ValueError) as error:
            errors.append(error)
    raise errors[0]


def upstream_binary(args, current, minor=None):
    def accept(path):
        if path.name != "codex" or not path.is_file() or not os.access(path, os.X_OK):
            fail("--upstream must name an executable called codex")
        if path.resolve().is_relative_to(args.root / "releases"):
            fail(f"{path} is the OMD launcher; pass an upstream codex with --upstream")
        try:
            version = run([path, "--version"]).strip()
        except (OSError, ValueError) as error:
            fail(f"{path} --version failed: {error}. Put node on PATH (the npm Codex needs it) or pass --upstream /path/to/codex")
        if minor and not re.fullmatch(rf"codex-cli {re.escape(minor)}\.\d+", version):
            fail(f"upstream Codex {minor}.x is required; found {version}. Install it with npm install -g @openai/codex@{minor}")
        return {"path": str(path), "version": version}

    def found():
        located = shutil.which("codex", path=environment(Path("/nonexistent/codex"), args.bin_dir)["PATH"])
        stock = args.bin_dir / "codex"
        if not located and not (stock.is_file() and os.access(stock, os.X_OK) and not managed(args.root, stock, "codex")):
            fail(f"An upstream Codex {minor or UPSTREAM_MINOR}.x executable is required; install it with "
                 f"npm install -g @openai/codex@{minor or UPSTREAM_MINOR}, or pass --upstream /path/to/codex")
        return Path(os.path.abspath(located or stock))

    if args.upstream:
        return first_passing([lambda: Path(os.path.abspath(args.upstream.expanduser()))], accept)
    recorded = Path(receipt(current)["upstream"]["path"]) if current else None
    return first_passing(([lambda: recorded] if recorded and recorded.is_file() else []) + [found], accept)


def retain(root, stock):
    kept = root / "upstream" / "codex"
    kept.parent.mkdir(parents=True, exist_ok=True)
    kept.unlink(missing_ok=True)
    if stock.is_symlink():
        kept.symlink_to(stock.resolve())
        return kept
    try:
        os.link(stock, kept)
    except OSError as error:
        if error.errno != errno.EXDEV:
            raise
        shutil.copy2(stock, kept)
    return kept


def profile_choice(args):
    if args.profile:
        return args.profile
    try:
        with open("/dev/tty", "w") as output, open("/dev/tty") as terminal:
            output.write(f"  {paint('Pick a profile', '1')}\n\n"
                         f"    {paint('1', '36')}  {paint('OMD+', '1')}       Core plus the first-party mod collection and bundled plugins.\n"
                         "                  On from the start: the logo, /mods, status line, grouped tool\n"
                         "                  lines and update notices. Turn on the rest in /mods.\n\n"
                         f"    {paint('2', '36')}  {paint('OMD Core', '1')}   Patched Codex, mod manager, typed author tools,\n"
                         "                  and the logo, /mods and update mods.\n\n")
            while True:
                output.write("  Profile [1/2]: ")
                output.flush()
                line = terminal.readline()
                if not line:
                    fail("No profile was chosen. Pass --profile full or --profile platform.")
                if line.strip() in ("1", "2"):
                    output.write("\n")
                    return "full" if line.strip() == "1" else "platform"
    except OSError:
        fail("No terminal is available. Pass --profile full or --profile platform.")


def opened(url, timeout):
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password:
        fail("release URLs must use HTTPS without embedded credentials")
    request = urllib.request.Request(url, headers={"User-Agent": "oh-my-diff-installer/1",
                                                   "Accept": "application/vnd.github+json"})
    try:
        response = urllib.request.urlopen(request, timeout=timeout)
    except urllib.error.HTTPError as error:
        raise urllib.error.HTTPError(url, error.code, error.reason, error.headers, None) from None
    if urllib.parse.urlparse(response.url).scheme != "https":
        response.close()
        fail("release URL redirected away from HTTPS")
    return response


def untrusted(error):
    return isinstance(getattr(error, "reason", error), ssl.SSLCertVerificationError)


def unreachable(error):
    if untrusted(error):
        return ("Python could not verify GitHub's certificate; if this Python came from python.org, run Install Certificates.command "
                "in its Applications folder (or point SSL_CERT_FILE at certifi's bundle) and try again.")
    if isinstance(error, urllib.error.HTTPError):
        hint = "check the version and release URL" if error.code == 404 else "try again later"
        return f"{error.url} returned HTTP {error.code} ({error.reason}); {hint}."
    return f"Network error while contacting GitHub ({getattr(error, 'reason', None) or error}); check your connection and try again."


def retryable(error):
    return error.code in (429, 500, 502, 503, 504) if isinstance(error, urllib.error.HTTPError) else not untrusted(error)


def download(url, expected, destination, progress=None, stopped=threading.Event()):
    if not re.fullmatch(r"[0-9a-f]{64}", expected):
        fail("release asset needs a pinned lowercase SHA-256")
    for attempt in range(1, DOWNLOAD_ATTEMPTS + 1):
        if stopped.is_set():
            fail("download cancelled")
        try:
            return fetch_archive(url, expected, destination, progress)
        except NETWORK_ERRORS as error:
            destination.unlink(missing_ok=True)
            if attempt == DOWNLOAD_ATTEMPTS or not retryable(error):
                fail(unreachable(error))
            if stopped.wait(attempt):
                fail("download cancelled")


def fetch_archive(url, expected, destination, progress):
    copied = 0
    checksum = hashlib.sha256()
    with opened(url, 60) as response, destination.open("xb") as output:
        total = int(response.headers.get("Content-Length") or 0)
        while chunk := response.read(1024 * 1024):
            copied += len(chunk)
            if copied > MAX_DOWNLOAD_BYTES:
                fail(f"release asset exceeds the {megabytes(MAX_DOWNLOAD_BYTES)} MB download limit")
            checksum.update(chunk)
            output.write(chunk)
            if progress:
                progress(copied, total)
    if total and copied < total:
        raise http.client.IncompleteRead(b"", total - copied)
    if checksum.hexdigest() != expected:
        fail("release asset SHA-256 mismatch; no profile was activated")
    return copied


def download_progress(copied, total):
    if not total:
        return pending("Downloading", f"{megabytes(copied)} MB")
    filled = min(20, copied * 20 // total)
    pending("Downloading", f"{'█' * filled}{'░' * (20 - filled)}  {megabytes(copied)} / {megabytes(total)} MB")


def fetch_bytes(url, limit):
    for attempt in range(1, DOWNLOAD_ATTEMPTS + 1):
        try:
            with opened(url, 15) as response:
                body = response.read(limit + 1)
            break
        except NETWORK_ERRORS as error:
            if attempt == DOWNLOAD_ATTEMPTS or not retryable(error):
                raise
            time.sleep(attempt)
    if len(body) > limit:
        fail("release metadata exceeds its size limit")
    return body


def fetch_json(url, limit):
    body = fetch_bytes(url, limit)
    try:
        return json.loads(body)
    except ValueError:
        fail("release metadata is not JSON")


def extract(archive_path, destination):
    count = total = 0
    with tarfile.open(archive_path, "r:xz") as archive:
        for item in archive:
            count += 1
            total += item.size
            if count > 1000:
                fail("release archive has an invalid file count")
            if total > MAX_UNPACKED_BYTES:
                fail("release archive exceeds unpacked byte limit")
            if (not item.isfile() or not item.name.startswith("payload/")
                    or any(part in ("", ".", "..") for part in item.name.split("/"))):
                fail("release archive contains an unsafe member")
            if item.size > MAX_MEMBER_BYTES:
                fail("release archive member exceeds byte limit")
            archive.extract(item, destination, filter="data")
    if not count:
        fail("release archive has an invalid file count")
    return destination / "payload"


def link_target(root, name):
    return root / "current" / "bin" / name


def managed(root, path, name):
    return path.is_symlink() and os.readlink(path) == str(link_target(root, name))


def check_links(root, bin_dir):
    for name in LINKS:
        path = bin_dir / name
        aside = path.with_name(f"{name}.before-omd")
        if (path.exists() or path.is_symlink()) and not managed(root, path, name) and (aside.exists() or aside.is_symlink()):
            fail(f"{path} is not managed by this installer and {aside} already exists; move one of them")


def set_links(root, bin_dir):
    bin_dir.mkdir(parents=True, exist_ok=True)
    check_links(root, bin_dir)
    displaced = []
    for name in LINKS:
        path = bin_dir / name
        if (path.exists() or path.is_symlink()) and not managed(root, path, name):
            os.rename(path, path.with_name(f"{name}.before-omd"))
            displaced.append(str(path))
        if not path.is_symlink():
            atomic_symlink(path, link_target(root, name))
    return displaced


def shadowing_codex(bin_dir):
    for item in os.environ.get("PATH", "").split(os.pathsep):
        folder = Path(item).expanduser() if item else None
        if folder and folder.resolve() == bin_dir:
            return None
        if folder and (folder / "codex").is_file() and os.access(folder / "codex", os.X_OK):
            return str(folder / "codex")
    return "missing"


BASH_PROFILES = (".bash_profile", ".bash_login", ".profile")
PROC = Path("/proc")


def on_linux():
    return sys.platform.startswith("linux")


def host_target():
    return TARGETS.get(("linux" if on_linux() else sys.platform, platform.machine().lower()))


def current_target():
    found = host_target()
    if not found:
        fail(f"Oh My Diff supports Apple Silicon macOS and 64-bit Linux (x86_64 or aarch64); this is {platform.system()} {platform.machine()}.")
    return found


def platform_label():
    found = host_target()
    if not found:
        return "Apple Silicon macOS and 64-bit Linux"
    return "Apple Silicon macOS" if found == MACOS_TARGET else f"Linux {found.split('-')[0]}"


def release_asset(target):
    return RELEASE_MANIFEST if target == MACOS_TARGET else f"omd-release-{target}.json"


def distro_ids():
    for name in OS_RELEASE:
        try:
            lines = Path(name).read_text().splitlines()
        except OSError:
            continue
        values = dict(line.split("=", 1) for line in lines if "=" in line and not line.startswith("#"))
        return [word for key in ("ID", "ID_LIKE") for item in shlex.split(values.get(key, "")) for word in item.split()]
    return []


def as_root(command):
    return command if os.geteuid() == 0 else f"sudo {command}"


def ssh_keygen():
    if host_target() == MACOS_TARGET:
        return "/usr/bin/ssh-keygen"
    found = shutil.which("ssh-keygen", path=SYSTEM_PATH) or root_owned(shutil.which("ssh-keygen"))
    if found:
        return found
    command = next((OPENSSH_INSTALL[item] for item in distro_ids() if item in OPENSSH_INSTALL), None)
    fail("ssh-keygen is missing, and Oh My Diff needs it to verify the release signature. "
         + (f"Install the OpenSSH client:\n\n      {as_root(command)}\n\n    " if command
            else "Install your distribution's OpenSSH client package, which provides ssh-keygen, ")
         + "then run the installer again.")


def root_owned(path):
    if not path:
        return None
    real = os.path.realpath(path)
    try:
        if any(info.st_uid != 0 or info.st_mode & 0o022 for info in (os.stat(real), os.stat(os.path.dirname(real)))):
            return None
    except OSError:
        return None
    return real


def sandbox_probe():
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    abi = libc.syscall(LANDLOCK_CREATE_RULESET, None, 0, LANDLOCK_CREATE_RULESET_VERSION)
    landlock = abi if abi >= 1 else -ctypes.get_errno()
    action = ctypes.c_uint32(SECCOMP_RET_USER_NOTIF)
    number = SECCOMP_SYSCALLS.get(os.uname().machine)
    if libc.prctl(PR_GET_SECCOMP, 0, 0, 0, 0) < 0 or number is None:
        notification = -errno.ENOSYS
    else:
        notification = 0 if libc.syscall(number, SECCOMP_GET_ACTION_AVAIL, 0, ctypes.byref(action)) == 0 else -ctypes.get_errno()
    try:
        namespaces = subprocess.run([sys.executable, "-I", "-c", USERNS_PROBE], capture_output=True, timeout=15).returncode == 0
    except (OSError, subprocess.SubprocessError):
        namespaces = False
    return {"landlock": landlock, "notification": notification, "namespaces": namespaces}


def sysctl(name):
    try:
        return (PROC_SYS / name.replace(".", "/")).read_text().strip()
    except OSError:
        return None


def lsm_line():
    try:
        listed = [item for item in LSM_LIST.read_text().strip().split(",") if item not in ("capability", "landlock")]
    except OSError:
        listed = []
    return "lsm=" + ",".join(["landlock", *listed]) if listed else "lsm=landlock,<the modules listed by: cat /sys/kernel/security/lsm>"


def landlock_problem(code):
    release = os.uname().release
    wsl = "microsoft" in release.lower()
    if wsl and release.endswith("-Microsoft"):
        return (f"Landlock is missing: WSL 1 (Linux {release}) has no Linux kernel of its own. Convert this distribution to WSL 2 "
                "from Windows with wsl --set-version <distro> 2, then run the installer again.")
    if wsl and code == -errno.ENOSYS:
        return (f"Landlock is missing: the WSL 2 kernel Linux {release} has none. Update it from Windows with wsl --update, "
                "then run wsl --shutdown and run the installer again.")
    if wsl and code == -errno.EOPNOTSUPP:
        return (f"Landlock is built into Linux {release} but turned off. Enable it in the kernel's lsm list: add "
                f"kernelCommandLine = {lsm_line()} under [wsl2] in %UserProfile%\\.wslconfig on Windows, then run wsl --shutdown.")
    if code == -errno.ENOSYS:
        return (f"Landlock is missing: Linux {release} has none (it needs Linux 5.13 or later built with CONFIG_SECURITY_LANDLOCK). "
                "Install a newer kernel, then reboot.")
    if code == -errno.EOPNOTSUPP:
        ids = distro_ids()
        fix = (as_root(f'grubby --update-kernel=ALL --args="{lsm_line()}"') if {"fedora", "rhel", "centos"} & set(ids)
                else f"add {lsm_line()} to GRUB_CMDLINE_LINUX in /etc/default/grub and run {as_root('update-grub')}"
                if {"debian", "ubuntu"} & set(ids) else f"add {lsm_line()} to your boot loader's kernel command line")
        return f"Landlock is built into Linux {release} but turned off. Enable it in the kernel's lsm list: {fix}. Then reboot."
    return (f"Landlock is blocked here ({os.strerror(-code)}). A container's seccomp profile can hide it: run the installer on the host, "
            "or allow landlock_create_ruleset, landlock_add_rule and landlock_restrict_self in the container's seccomp profile.")


def notification_problem(code):
    return (f"seccomp user notification is unavailable ({os.strerror(-code)}). It needs Linux 5.0 or later, and a container's seccomp "
            "profile can block it: run the installer on the host, or allow the seccomp system call in the container's seccomp profile.")


def namespace_note():
    if sysctl("kernel.apparmor_restrict_unprivileged_userns") == "1":
        why = ("kernel.apparmor_restrict_unprivileged_userns=1 (Ubuntu 23.10 and later) lets a program use user namespaces only when an "
               "AppArmor profile allows it. After the install, run omd-package sandbox enable-namespaces: it asks before it uses sudo to add "
               "a root-owned copy of the Oh My Diff sandbox helper and a profile that lets only that copy create user namespaces, as Ubuntu allows for bwrap.")
    elif sysctl("kernel.unprivileged_userns_clone") == "0":
        why = f"kernel.unprivileged_userns_clone=0 turns them off. Run {as_root('sysctl -w kernel.unprivileged_userns_clone=1')}."
    elif sysctl("user.max_user_namespaces") == "0":
        why = f"user.max_user_namespaces=0 turns them off. Run {as_root('sysctl -w user.max_user_namespaces=15000')}."
    else:
        why = ("A container's seccomp profile blocks them (Docker's default does). Run the installer on the host, or use a profile that "
               "allows unshare and clone with CLONE_NEWUSER.")
    return ("Unprivileged user namespaces don't work here, so the sandbox falls back to a weaker layer: a mod command can't create entries "
            "directly in the top folder of a workspace that holds .git, and programs that open terminals, such as tmux or script, fail "
            f"inside it. {why}")


def sandbox_preflight():
    found = sandbox_probe()
    problems = [problem(found[key]) for key, problem in (("landlock", landlock_problem), ("notification", notification_problem)) if found[key] < 0]
    if problems:
        fail("The Linux sandbox can't run here, so Oh My Diff can't run mod commands safely; nothing was installed.\n"
             + "\n".join(textwrap.fill(problem, 100, initial_indent="    - ", subsequent_indent="      ") for problem in problems))
    step("Sandbox", f"Landlock {found['landlock']}, seccomp notifications" + (", user namespaces" if found["namespaces"] else ""))
    if not found["namespaces"]:
        step("User namespaces", "unavailable", "!")
        say(textwrap.fill(namespace_note(), 100, initial_indent="      ", subsequent_indent="      "))


def xdg(name, fallback):
    value = os.environ.get(name, "")
    return Path(value) if Path(value).is_absolute() else Path.home() / fallback


def default_root():
    return (xdg("XDG_DATA_HOME", ".local/share") if on_linux() else Path.home() / ".local/share") / "oh-my-diff"


def default_bin_dir():
    return xdg("XDG_BIN_HOME", ".local/bin") if on_linux() else Path.home() / ".local/bin"


def staging(prefix):
    folder = xdg("XDG_CACHE_HOME", ".cache") / "oh-my-diff" if on_linux() else None
    try:
        if folder:
            folder.mkdir(parents=True, exist_ok=True)
    except OSError:
        folder = None
    return tempfile.TemporaryDirectory(prefix=prefix, dir=folder)


def shell_profiles():
    if on_linux():
        return {"zsh": Path(os.environ.get("ZDOTDIR") or Path.home()) / ".zshrc", "bash": Path.home() / ".bashrc",
                "fish": xdg("XDG_CONFIG_HOME", ".config") / "fish/conf.d/oh-my-diff.fish"}
    bash = next((Path.home() / name for name in BASH_PROFILES if (Path.home() / name).exists()), Path.home() / BASH_PROFILES[0])
    return {"zsh": Path(os.environ.get("ZDOTDIR") or Path.home()) / ".zshrc", "bash": bash,
            "fish": Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "fish/config.fish"}


def path_line(bin_dir, profile):
    folder = shlex.quote(str(bin_dir))
    return f"fish_add_path --global --move --path {folder}" if profile and profile.suffix == ".fish" else f'export PATH={folder}:"$PATH"'


def has_path(bin_dir, profile):
    try:
        return profile.is_file() and path_block(bin_dir, profile) in profile.read_text()
    except (OSError, ValueError):
        return None


def path_block(bin_dir, profile):
    return f"{PATH_MARKS[0]}\n{path_line(bin_dir, profile)}\n{PATH_MARKS[1]}\n"


def path_plan(args):
    shadowing = shadowing_codex(args.bin_dir)
    profile = shell_profiles().get(Path(os.environ.get("SHELL", "")).name)
    present = has_path(args.bin_dir, profile) if profile else False
    profile = None if present is None else profile
    plan = {"shadowing": shadowing, "profile": profile, "write": False, "present": bool(present)}
    if not shadowing or not profile or present:
        return plan
    question = (f"codex on your PATH is {tilde(shadowing)}, not OMD's." if shadowing != "missing" else "OMD's codex isn't on your PATH yet.")
    try:
        with open("/dev/tty", "w") as output, open("/dev/tty") as terminal:
            output.write(f"  {question}\n  Put {tilde(args.bin_dir)} first on PATH in {tilde(profile)}? [Y/n] ")
            output.flush()
            while (answer := terminal.readline()) and answer.strip().lower() not in ("", "y", "yes", "n", "no"):
                output.write("  Type y or n: ")
                output.flush()
            output.write("\n")
    except OSError:
        return plan
    return plan | {"write": bool(answer) and answer.strip().lower() in ("", "y", "yes")}


def add_path(bin_dir, profile):
    try:
        profile.parent.mkdir(parents=True, exist_ok=True)
        with profile.open("a+") as output:
            output.seek(0)
            existing = output.read()
            output.write(("\n" if existing and not existing.endswith("\n") else "") + path_block(bin_dir, profile))
    except (OSError, ValueError):
        return False
    return True


def remove_path(bin_dir):
    home, config = Path.home(), Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    candidates = {*shell_profiles().values(), home / ".zshrc", home / ".config/fish/config.fish", config / "fish/config.fish",
                  *(home / name for name in BASH_PROFILES)}
    changed = []
    for profile in sorted(candidates):
        if has_path(bin_dir, profile):
            try:
                remaining = profile.read_text().replace(path_block(bin_dir, profile), "")
                if on_linux() and profile.name == "oh-my-diff.fish" and not remaining.strip():
                    profile.unlink()
                else:
                    profile.write_text(remaining)
            except (OSError, ValueError):
                continue
            changed.append(str(profile))
    return changed


def restore_displaced(bin_dir):
    for name in LINKS:
        aside = bin_dir / f"{name}.before-omd"
        if (aside.exists() or aside.is_symlink()) and not (bin_dir / name).exists() and not (bin_dir / name).is_symlink():
            os.rename(aside, bin_dir / name)


def restore_links(root, bin_dir):
    for name in LINKS:
        if managed(root, bin_dir / name, name):
            (bin_dir / name).unlink()
    restore_displaced(bin_dir)


def status(generation, upstream, bin_dir):
    try:
        details = receipt(generation)
    except (OSError, ValueError) as error:
        raise Damaged(f"installation receipt is missing or invalid: {error}") from error
    result = json.loads(package(generation, upstream, bin_dir, "status", "--json"))
    if result["profile"] != details["profile"]:
        raise Damaged("installed profile differs from its receipt")
    return result


class Damaged(ValueError):
    pass


def replace_anyway(args, problem, action):
    step("Damaged install", str(problem), "!")
    if not confirmed(args, f"{action} anyway? [y/N] ", f"{action} anyway needs a terminal; pass --yes."):
        fail("Cancelled; nothing changed.")


def install(args, root, current, damage=None):
    if bool(args.asset_url) != bool(args.asset_sha256):
        fail("Pass --asset-url and --asset-sha256 together; nothing was installed.")
    target = current_target()
    if damage:
        replace_anyway(args, damage, "Replace it")
    if target != MACOS_TARGET:
        ssh_keygen()
    url, expected = args.asset_url, args.asset_sha256
    carried = policy(installation(root, current)[2]) if current else {}
    channel = args.channel or (policy(installation(root, current)[2])["channel"] if current else "stable")
    manifest = None
    if not url:
        pending(f"Finding the {channel} release")
        newest = next((item for item in releases(release_source(args.releases_url or RELEASES_URL), channel=channel)
                       if on_channel(channel, item)), None)
        if not newest:
            fail(f"No Oh My Diff {channel} release is published yet; nothing was installed.")
        manifest = release_manifest(newest)
        if manifest["target"] != target:
            fail(f"release is built for {manifest['target']}")
        url, expected = manifest["url"], manifest["sha256"]
    banner(manifest)
    if target != MACOS_TARGET:
        sandbox_preflight()
    stopped, shown = threading.Event(), threading.Event()

    def progress(copied, total):
        if stopped.is_set():
            fail("download cancelled")
        if shown.is_set():
            download_progress(copied, total)
    with staging("omd-https-install-") as temporary, ThreadPoolExecutor(1) as pool:
        archive = Path(temporary) / "package.tar.xz"
        downloading = pool.submit(download, url, expected, archive, progress, stopped)
        try:
            profile = profile_choice(args)
            fresh = not (root / "stores" / profile).exists()
            if manifest:
                step(f"Release {manifest['version']}", "signature verified")
            upstream = upstream_binary(args, current, minor_of(manifest) if manifest else UPSTREAM_MINOR)
            step(f"Codex {upstream['version'].removeprefix('codex-cli ')}", tilde(upstream["path"]))
            path = path_plan(args)
            shown.set()
            size = downloading.result()
        finally:
            stopped.set()
        step(f"Downloaded {megabytes(size)} MB", "checksum matches")
        pending(f"Installing {PROFILE_LABELS[profile]}")
        try:
            result = transaction(args, root, current, archive, url, expected, profile, upstream, manifest)
        except Damaged as error:
            replace_anyway(args, error, "Replace it")
            result = transaction(args, root, None, archive, url, expected, profile, upstream, manifest)
        _, record, store = installation(root, pointer(root, "current"))
        if fresh and carried:
            source, entry = selected_settings(store)
            run([record["manager"]["installed_path"], "settings", store, source, json.dumps((entry.get("settings") or {}) | carried)])
            run([record["manager"]["installed_path"], "reload", store])
        if policy(store)["channel"] != channel:
            set_policy(root, record, "channel", channel)
        if path["write"] and add_path(args.bin_dir, path["profile"]):
            result["path_added_to"] = str(path["profile"])
        elif path["present"] and path["shadowing"]:
            result["path_in"] = str(path["profile"])
        elif path["shadowing"]:
            result["codex_on_path"] = path["shadowing"]
            result["path_line"] = path_line(args.bin_dir, path["profile"])
            result["shell_profile"] = str(path["profile"]) if path["profile"] else None
        if args.json:
            print(json.dumps(result, indent=2))
        else:
            installed(result)


def installed(result):
    step(f"Installed {result['profile_label']}")
    step("Linked commands", f"{tilde(result['bin_dir'])} ({', '.join(LINKS)})")
    for moved in result["moved_aside"]:
        step("Moved aside", moved, "!")
    if result["store_sync_pending"]:
        step("Mod changes waiting", "they apply when codex starts with no other OMD session open", "!")
    if result.get("system_helper_stale"):
        step("Sandbox helper", "the system copy is out of date; run omd-package sandbox enable-namespaces", "!")
    if added := result.get("path_added_to"):
        step("Added to PATH", tilde(added))
    say()
    headline = f"Oh My Diff {result['version']} ({result['profile_label']}) is installed."
    say(f"  {paint('+', '36')} {paint(headline, '1')}")
    say()
    rows = [("Mods", "/mods and /omd inside codex"), ("Update", "omd update"), ("Website", WEBSITE),
            ("Docs", DOCS.format(result["version"]))]
    if shadowing := result.get("codex_on_path"):
        say(f"  {paint('!', '33')} " + (f"codex on your PATH is {tilde(shadowing)}, not OMD's." if shadowing != "missing"
                                         else f"OMD isn't on your PATH: {tilde(result['bin_dir'])} is missing from it."))
        profile = tilde(result["shell_profile"]) if result["shell_profile"] else "your shell's startup file"
        say(f"    Add this line to the end of {profile}, then open a new terminal and run codex:")
        say()
        say(f"      {result['path_line']}")
        say()
    elif result.get("path_added_to") or result.get("path_in"):
        rows.insert(0, ("Start", "open a new terminal, then run codex"))
    else:
        rows.insert(0, ("Start", "run codex (run hash -r first in this terminal)"))
    for label, text in rows:
        say(f"    {paint(f'{label:<9}', '2')}{text}")
    say()


class SessionsOpen(ValueError):
    pass


def refuse_sessions(root, own):
    if live := sessions(root, own):
        raise SessionsOpen(f"{len(live)} OMD session(s) are open (process {', '.join(map(str, live))}); close them and retry")


def journaled(root, generation, own, created=None, waits=True, deferred=False):
    update_dir(root)
    write_json(root / "update/journal.json", {"generation": generation.name if generation else None, "created": created,
                                               "deferred": deferred})
    try:
        if waits:
            refuse_sessions(root, own)
    except SessionsOpen:
        (root / "update/journal.json").unlink()
        raise


def transaction(args, root, current, archive, url, expected, profile, upstream, manifest=None):
    if manifest and not (signed(manifest.get("body", "").encode(), manifest.get("signature", "").encode())
                         and json.loads(manifest["body"]).get("sha256") == expected):
        fail("the release manifest no longer verifies; run omd update check")
    check_links(root, args.bin_dir)
    if current:
        status(current, Path(upstream["path"]), args.bin_dir)
    if Path(upstream["path"]).parent.resolve() == args.bin_dir:
        upstream = upstream | {"path": str(retain(root, Path(upstream["path"])))}
    previous = receipt(current) if current else {}
    releases_url = release_source(args.releases_url or previous.get("releases_url") or RELEASES_URL)
    with staging("omd-https-install-") as temporary:
        pending("Unpacking")
        payload = extract(archive, Path(temporary) / "unpacked")
        step("Unpacked package")
        generation = root / "releases" / uuid.uuid4().hex
        store = root / "stores" / profile
        api = json.loads((payload / "runtime/release.lock.json").read_text())["mod_api"] if current else None
        changes_api = bool(current) and api != installation(root, current)[1]["mod_api"]
        deferred = bool(current) and store.exists() and not changes_api and bool(sessions(root, args.session))
        journaled(root, generation, args.session, None if store.exists() else profile, waits=changes_api, deferred=deferred)
        generation.mkdir(parents=True)
        if manifest:
            (generation / RELEASE_MANIFEST).write_text(manifest["body"])
            (generation / RELEASE_SIGNATURE).write_text(manifest["signature"])
        command = [sys.executable, "-m", "scripts.package", "install",
                   "--payload", payload, "--upstream", upstream["path"],
                   "--profile", profile, "--prefix", generation / "prefix",
                   "--bin-dir", generation / "bin", "--store", store]
        if store.exists():
            command.append("--attach-store")
        if current:
            command += ["--previous", current / "prefix"]
        if deferred:
            command.append("--defer-store")
        try:
            pending("Installing files")
            run(command, cwd=payload, env=environment(Path(upstream["path"]), args.bin_dir))
            step("Installed files", "checked against the release")
            installed = json.loads((generation / "prefix/install.json").read_text())
            record = {"schema": 1, "generation": generation.name, "profile": profile, "version": installed["version"],
                      "asset_url": url, "asset_sha256": expected, "bin_dir": str(args.bin_dir),
                      "upstream": upstream | {"sha256": digest(Path(upstream["path"]))},
                      "releases_url": releases_url,
                      "previous": current.name if current else None}
            (generation / "receipt.json").write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
            status(generation, Path(upstream["path"]), args.bin_dir)
            step("Verified install")
        except BaseException:
            discard(generation, Path(upstream["path"]), args.bin_dir)
            abandon(root, current, Path(upstream["path"]), args.bin_dir)
            raise
        if current:
            atomic_symlink(root / "previous", current)
        atomic_symlink(root / "current", generation)
        try:
            displaced = set_links(root, args.bin_dir)
        except BaseException:
            if current:
                atomic_symlink(root / "current", current)
            else:
                (root / "current").unlink()
                restore_links(root, args.bin_dir)
            discard(generation, Path(upstream["path"]), args.bin_dir)
            abandon(root, current, Path(upstream["path"]), args.bin_dir)
            raise
        (root / "update/journal.json").unlink(missing_ok=True)
        (update_dir(root) / "next").unlink(missing_ok=True)
        if deferred:
            (root / "update/store-sync").touch()
        else:
            (root / "update/store-sync").unlink(missing_ok=True)
        if current and "store_pending" in installation(root, current)[1]:
            with contextlib.suppress(OSError, ValueError):
                package(current, Path(upstream["path"]), args.bin_dir, "store-sync", "--discard")
        settled(root, record["version"], held=None, bin_dir=str(args.bin_dir))
        return {"installed": profile, "profile_label": PROFILE_LABELS[profile], "version": record["version"],
                "active": str(generation), "previous": str(current) if current else None, "changes": installed.get("changes"),
                "upstream": upstream["path"], "bin_dir": str(args.bin_dir), "store_sync_pending": deferred,
                "moved_aside": [f"{path} -> {path}.before-omd" for path in displaced],
                **({"system_helper_stale": True} if stale_system_helper(generation) else {})}


def stale_system_helper(generation):
    helper = generation / "prefix/artifacts/omd-sandbox"
    if not APPARMOR_PROFILE.is_file() or not helper.is_file():
        return False
    try:
        return digest(SYSTEM_HELPER) != digest(helper)
    except OSError:
        return True


def prune(root, current, args):
    kept = {current, pointer(root, "previous"), *(root / "releases" / name for name in sessions(root, None).values())}
    stale = [old for old in sorted((root / "releases").iterdir())
             if old not in kept and (old.name.startswith("failed-") or (old / "receipt.json").is_file())]
    if not stale:
        return
    upstream = Path(upstream_binary(args, current)["path"])
    for old in stale:
        if old.name.startswith("failed-"):
            shutil.rmtree(old, ignore_errors=True)
            continue
        try:
            remove_generation(old, upstream, args.bin_dir)
        except (OSError, ValueError):
            pass
    collect(root)


def collect(root):
    for path in (root / "objects").glob("*"):
        try:
            if path.stat().st_nlink == 1:
                path.unlink()
        except OSError:
            pass


def restore_store(generation, upstream, bin_dir):
    if generation:
        package(generation, upstream, bin_dir, "reconcile")


def abandon(root, generation, upstream, bin_dir):
    try:
        if not read_json(root / "update/journal.json", {}).get("deferred"):
            restore_store(generation, upstream, bin_dir)
        if not generation:
            restore_links(root, bin_dir)
    except (OSError, ValueError):
        return
    (root / "update/journal.json").unlink(missing_ok=True)


def recover(args, root, current):
    if current and (current / "prefix" / MODS_MARKER).is_file():
        try:
            package(current, recorded_upstream(current), args.bin_dir, "mods-rollback")
            forget_backup(root, current)
        except (OSError, ValueError, RuntimeError) as error:
            print(f"An interrupted first-party mod update could not be undone yet: {error}", file=sys.stderr)
    journal = root / "update/journal.json"
    if not journal.exists():
        return
    entry = read_json(journal, {})
    name, created = entry.get("generation"), entry.get("created")
    upstream = recorded_upstream(current) if current else None
    interrupted = root / "releases" / name if isinstance(name, str) and re.fullmatch(r"[0-9a-f]{32}", name) else None
    if not current:
        restore_links(root, args.bin_dir)
    if interrupted and interrupted != current and interrupted.is_dir():
        discard(interrupted, upstream or Path("/nonexistent/codex"), args.bin_dir)
    if interrupted and interrupted != current and created in PROFILE_LABELS:
        shutil.rmtree(root / "stores" / created, ignore_errors=True)
    if not entry.get("deferred"):
        restore_store(current, upstream, args.bin_dir)
    if current:
        set_links(root, args.bin_dir)
    journal.unlink()


def removing(generation):
    prefix = generation / "prefix"
    return (prefix / UNINSTALL_JOURNAL).is_file() or not prefix.is_dir() or not any(prefix.iterdir())


def uninstall_generation(generation, upstream, bin_dir):
    installed = read_json(generation / "prefix/install.json", {})
    flags = ["--keep-broker"] if installed.get("broker") else []
    package(generation, upstream, bin_dir, "uninstall", *flags)


def remove_generation(generation, upstream, bin_dir):
    prefix = generation / "prefix"
    if not removing(generation):
        uninstall_generation(generation, upstream, bin_dir)
    if (prefix / UNINSTALL_JOURNAL).is_file():
        shutil.rmtree(prefix)
    elif prefix.is_dir():
        prefix.rmdir()
    for name in LINKS:
        (generation / "bin" / name).unlink(missing_ok=True)
    for name in ("receipt.json", RELEASE_MANIFEST, RELEASE_SIGNATURE):
        (generation / name).unlink(missing_ok=True)
    for directory in (generation / "bin", generation):
        if directory.is_dir():
            directory.rmdir()


def discard(generation, upstream, bin_dir):
    if (generation / "bin/omd-package").is_file():
        try:
            uninstall_generation(generation, upstream, bin_dir)
        except (OSError, ValueError):
            pass
    (generation / "receipt.json").unlink(missing_ok=True)
    if (generation / "prefix").exists():
        generation.rename(generation.with_name(f"failed-{generation.name}"))
    else:
        shutil.rmtree(generation)


def rollback(args, root, bin_dir, current):
    if current and (current / "prefix/mods-previous").is_dir() and state(root).get("last_mods"):
        return rollback_mods(args, root, current)
    previous = pointer(root, "previous")
    if previous == current and current:
        prior_name = receipt(current).get("previous")
        if isinstance(prior_name, str) and re.fullmatch(r"[0-9a-f]{32}", prior_name):
            prior = root / "releases" / prior_name
            if prior.is_dir():
                previous = prior
    if not current or not previous:
        fail("No previous installation is available for rollback.")
    upstream = recorded_upstream(current)
    status(previous, upstream, bin_dir)
    check_links(root, bin_dir)
    journaled(root, None, args.session)
    atomic_symlink(root / "previous", current)
    atomic_symlink(root / "current", previous)
    try:
        set_links(root, bin_dir)
        restore_store(previous, upstream, bin_dir)
        with contextlib.suppress(OSError, ValueError, RuntimeError):
            package(current, upstream, bin_dir, "catalog-align", "--to", previous / "prefix")
        target = status(previous, upstream, bin_dir)
        if "store_pending" in installation(root, current)[1]:
            package(current, upstream, bin_dir, "store-sync", "--discard")
    except BaseException:
        atomic_symlink(root / "previous", previous)
        atomic_symlink(root / "current", current)
        abandon(root, current, upstream, bin_dir)
        raise
    (root / "update/journal.json").unlink()
    (root / "update/store-sync").unlink(missing_ok=True)
    settled(root, receipt(previous)["version"], held={"version": receipt(current)["version"]})
    (root / "update/ready.json").unlink(missing_ok=True)
    restored = {"restored": str(previous), "version": receipt(previous).get("version"), "profile": target["profile"],
                "profile_label": PROFILE_LABELS[target["profile"]],
                **({"system_helper_stale": True} if stale_system_helper(previous) else {})}
    report(args, restored, f"Rolled back to Oh My Diff {restored['version']} ({restored['profile_label']})."
           + (f"\n{STALE_HELPER}" if restored.get("system_helper_stale") else ""))


def uninstall(args, root, bin_dir, current, damage=None):
    if not (current or damage):
        fail("No managed OMD installation is active.")
    purge = getattr(args, "purge", False)
    if current:
        upstream = Path(upstream_binary(args, current)["path"])
        check_links(root, bin_dir)
        if not removing(current):
            try:
                status(current, upstream, bin_dir)
            except Damaged as error:
                damage = str(error)
    if damage:
        replace_anyway(args, damage, "Remove it")
        refuse_sessions(root, args.session)
        restore_links(root, bin_dir)
        result = left_profile(uninstalled(root, bin_dir, purge))
        return report(args, result, uninstall_text(result))
    write_json(update_dir(root) / "journal.json", {"uninstall": current.name, "bin_dir": str(bin_dir), "purge": purge})
    try:
        refuse_sessions(root, args.session)
        generations = sorted((root / "releases").iterdir())
        generations = [item for item in generations if (item / "receipt.json").is_file()]
        failures = []
        for generation in [item for item in generations if item != current]:
            try:
                remove_generation(generation, upstream, bin_dir)
            except (OSError, ValueError) as error:
                failures.append(f"{generation.name}: {error}")
        kept = (root / "previous").resolve()
        if not failures or not kept.is_dir() or removing(kept):
            (root / "previous").unlink(missing_ok=True)
        if failures:
            fail(f"Could not remove older installations; the current one is untouched, fix these and retry: {'; '.join(failures)}")
        if purge:
            package(current, upstream, bin_dir, "purge-accounts")
        restore_links(root, bin_dir)
        remove_generation(current, upstream, bin_dir)
    except BaseException:
        if not removing(current):
            set_links(root, bin_dir)
            (root / "update/journal.json").unlink()
        raise
    restored = bin_dir / "codex" if upstream.parent == root / "upstream" else upstream
    result = left_profile(uninstalled(root, bin_dir, purge) | {"restored_upstream": str(restored)})
    report(args, result, uninstall_text(result))


def left_profile(result):
    if APPARMOR_PROFILE.is_file():
        result["sandbox_profile_left"] = f"sudo apparmor_parser -R {APPARMOR_PROFILE} && sudo rm -f {APPARMOR_PROFILE} {SYSTEM_HELPER}"
    return result


def uninstalled(root, bin_dir, purge=False):
    kept = root / "upstream/codex"
    if (kept.exists() or kept.is_symlink()) and not ((bin_dir / "codex").exists() or (bin_dir / "codex").is_symlink()):
        shutil.move(kept, bin_dir / "codex")
    with flocked(update_dir(root) / ".stage.lock", DOWNLOAD_WAIT):
        return finish_uninstall(root, purge) | {"path_removed_from": remove_path(bin_dir)}


def finish_uninstall(root, purge):
    journal = root / "update/journal.json"
    leftovers = [*(root / "releases").glob("*"), root / "catalog", root / "sessions", root / "objects", root / "upstream"]
    if purge:
        leftovers.append(root / "stores")
    for leftover in leftovers:
        if leftover.is_symlink() or not leftover.is_dir():
            leftover.unlink(missing_ok=True)
        else:
            shutil.rmtree(leftover)
    for name in ("current", "previous"):
        (root / name).unlink(missing_ok=True)
    for leftover in (root / "update").iterdir():
        if leftover == journal:
            continue
        if leftover.is_dir() and not leftover.is_symlink():
            shutil.rmtree(leftover)
        else:
            leftover.unlink()
    journal.unlink(missing_ok=True)
    (root / "update").rmdir()
    with contextlib.suppress(OSError):
        (root / "releases").rmdir()
    return {"uninstalled": True, "purged_stores" if purge else "preserved_stores": str(root / "stores"),
            **({} if purge else {"purge_option": "omd uninstall --purge removes OMD mod data and saved sign-ins too"})}


def resume_uninstall(args, root):
    journal = root / "update/journal.json"
    entry = read_json(journal, {}) if journal.exists() else {}
    name = entry.get("uninstall")
    if name is None:
        return None
    if not (isinstance(name, str) and re.fullmatch(r"[0-9a-f]{32}", name)):
        fail("unrecognized uninstall journal")
    generation = root / "releases" / name
    if not removing(generation):
        set_links(root, args.bin_dir)
        journal.unlink()
        return None
    restore_links(root, args.bin_dir)
    remove_generation(generation, None, args.bin_dir)
    return uninstalled(root, args.bin_dir, entry.get("purge", False))


def update_dir(root):
    (root / "update").mkdir(exist_ok=True)
    return root / "update"


def write_json(path, value):
    temporary = path.with_name(f".{path.name}.{uuid.uuid4().hex}")
    temporary.write_text(json.dumps(value, sort_keys=True) + "\n")
    os.replace(temporary, path)


def read_json(path, default):
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return default


def stamp(path, at):
    path.touch()
    os.utime(path, (at, at))


def text(value, limit):
    return value[:limit] if isinstance(value, str) else ""


def process_name(pid):
    if on_linux():
        try:
            return (PROC / str(pid) / "comm").read_text().strip()
        except OSError:
            return ""
    return subprocess.run(["ps", "-o", "comm=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()


def sessions(root, own):
    live = {}
    for marker in (root / "sessions").iterdir() if (root / "sessions").is_dir() else ():
        pid = int(marker.name) if marker.name.isdigit() else 0
        if not pid or pid == own:
            continue
        name = process_name(pid)
        if name and (Path(name).name == "codex" or time.time() - marker.stat().st_mtime < 60):
            try:
                live[pid] = marker.read_text().strip()
            except OSError:
                live[pid] = ""
        else:
            marker.unlink(missing_ok=True)
    return live


def version_key(value):
    found = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?", value) if isinstance(value, str) else None
    if not found:
        return None
    pre = tuple((0, int(part), "") if part.isdigit() else (1, 0, part) for part in found[4].split(".")) if found[4] else ()
    return int(found[1]), int(found[2]), int(found[3]), not found[4], pre


def releases(url, channel="stable", pin="", installed=None, missing=None):
    if pin and not version_key(pin):
        fail("pinned version is malformed")
    parsed = urllib.parse.urlsplit(url)
    matching = re.fullmatch(r"/repos/[^/]+/[^/]+/releases/?", parsed.path)
    if matching:
        base = urllib.parse.urlunsplit(parsed._replace(path=parsed.path.rstrip("/"), query="", fragment=""))
        versions = [pin] if pin else []
        if not pin:
            refs = fetch_json(base.removesuffix("/releases") + "/git/matching-refs/tags/v", 2_000_000)
            if not isinstance(refs, list):
                fail("release tags are malformed")
            for item in refs:
                tag = item.get("ref") if isinstance(item, dict) else None
                version = tag.removeprefix("refs/tags/v") if isinstance(tag, str) and tag.startswith("refs/tags/v") else None
                if version_key(version) and on_channel(channel, {"version": version, "prerelease": "-" in version}):
                    versions.append(version)
        usable = 0
        for version in sorted({*versions, installed} - {None}, key=version_key, reverse=True):
            if usable >= 5 and version != installed:
                if not installed or version_key(version) < version_key(installed):
                    return
                continue
            for item in tag_documents(base, [version], missing):
                if entry := release_entry(item):
                    usable += 1
                    yield entry
        return
    listed = fetch_json(url, 2_000_000)
    if not isinstance(listed, list):
        fail("release list is malformed")
    yield from sorted((entry for item in listed if (entry := release_entry(item))), key=lambda item: version_key(item["version"]), reverse=True)


def tag_documents(base, versions, missing=None, prefix="v"):
    for version in versions:
        try:
            yield fetch_json(base + "/tags/" + prefix + urllib.parse.quote(version, safe=""), 2_000_000)
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
            if missing is not None:
                missing.append(version)
            error.close()


def release_entry(item):
    tag = item.get("tag_name") if isinstance(item, dict) else None
    version = tag[1:] if isinstance(tag, str) and tag.startswith("v") else None
    if not version_key(version) or item.get("draft"):
        return None
    assets = {asset.get("name"): asset for asset in item.get("assets") or [] if isinstance(asset, dict)}
    if release_asset(current_target()) in assets:
        return {"version": version, "prerelease": bool(item.get("prerelease")), "notes": text(item.get("body"), 1500),
                "page": text(item.get("html_url"), 300), "assets": assets}


def on_channel(channel, item):
    is_nightly = "-nightly." in item["version"]
    return is_nightly if channel == "nightly" else not is_nightly and (channel == "prerelease" or not item.get("prerelease"))


def channel_newer(channel, version, installed):
    candidate, current = version_key(version), version_key(installed)
    if candidate[:3] != current[:3]:
        return candidate[:3] > current[:3]
    if (channel == "nightly" and "-nightly." not in installed
            or channel == "prerelease" and "-nightly." in installed):
        return version != installed
    return candidate > current


@functools.cache
def signed(body, signature, namespace=SIGNING_NAMESPACE):
    if not RELEASE_KEYS:
        return False
    with tempfile.TemporaryDirectory(prefix="omd-signature-") as temporary:
        signers, detached = Path(temporary) / "signers", Path(temporary) / "manifest.sig"
        signers.write_text("".join(f'release namespaces="{namespace}" {key}\n' for key in RELEASE_KEYS))
        detached.write_bytes(signature)
        return subprocess.run([ssh_keygen(), "-Y", "verify", "-f", signers, "-I", "release",
                               "-n", namespace, "-s", detached], input=body, capture_output=True).returncode == 0


def signed_record(label, assets, manifest, namespace, valid):
    if manifest not in assets or manifest + ".sig" not in assets:
        fail(f"{label} is unsigned")
    body = fetch_bytes(str(assets[manifest].get("browser_download_url")), 65_536)
    signature = fetch_bytes(str(assets[manifest + ".sig"].get("browser_download_url")), 4096)
    if not signed(body, signature, namespace):
        fail(f"{label} manifest signature does not verify against the Oh My Diff release key")
    try:
        record = json.loads(body)
    except ValueError:
        record = None
    archive = assets.get(record.get("archive")) if isinstance(record, dict) else None
    if not archive or record.get("schema") != 1 or not re.fullmatch(r"[0-9a-f]{64}", str(record.get("sha256"))) or not valid(record):
        fail(f"{label} has a malformed {manifest}")
    if archive.get("digest") not in (None, f"sha256:{record['sha256']}"):
        fail(f"{label} archive digest disagrees with its manifest")
    return record, {"url": str(archive.get("browser_download_url")), "body": body.decode(), "signature": signature.decode()}


def release_manifest(release):
    record, located = signed_record(
        f"release {release['version']}", release["assets"], release_asset(current_target()), SIGNING_NAMESPACE,
        lambda record: record.get("version") == release["version"] and isinstance(record.get("artifacts"), dict)
        and all(isinstance(record.get(name), str) for name in ("target", "upstream_tag", "mod_api")))
    return {key: record[key] for key in ("version", "target", "upstream_tag", "mod_api", "sha256")} | located


def mod_bundle(url, version, after=0):
    pattern = re.compile(rf"mods-{re.escape(version)}-([1-9][0-9]{{0,8}})")

    def serial(tag):
        return int(found[1]) if isinstance(tag, str) and (found := pattern.fullmatch(tag)) else 0
    parsed = urllib.parse.urlsplit(url)
    if re.fullmatch(r"/repos/[^/]+/[^/]+/releases/?", parsed.path):
        base = urllib.parse.urlunsplit(parsed._replace(path=parsed.path.rstrip("/"), query="", fragment=""))
        refs = fetch_json(f"{base.removesuffix('/releases')}/git/matching-refs/tags/mods-{urllib.parse.quote(version, safe='')}-",
                          2_000_000)
        if not isinstance(refs, list):
            fail("mod bundle tags are malformed")
        tags = {ref.removeprefix("refs/tags/") for item in refs if isinstance(item, dict) and isinstance(ref := item.get("ref"), str)}
        listed = itertools.islice((item for item in tag_documents(base, sorted((tag for tag in tags if serial(tag) > after), key=serial, reverse=True), prefix="")
                                   if isinstance(item, dict) and not item.get("draft")), 5)
    else:
        listed = fetch_json(url, 2_000_000)
        if not isinstance(listed, list):
            fail("release list is malformed")
        listed = sorted((item for item in listed if isinstance(item, dict)), key=lambda item: serial(item.get("tag_name")), reverse=True)
    errors = []
    for item in listed:
        tag = item.get("tag_name") if isinstance(item, dict) else None
        if serial(tag) <= after or item.get("draft"):
            continue
        assets = {asset.get("name"): asset for asset in item.get("assets") or [] if isinstance(asset, dict)}
        try:
            record, located = signed_record(
                f"mod bundle {tag}", assets, MODS_MANIFEST, MODS_NAMESPACE,
                lambda record: record.get("omd") == version and record.get("serial") == serial(tag)
                and isinstance(record.get("mod_api"), str) and isinstance(record.get("packages"), dict)
                and all(re.fullmatch(r"[0-9a-f]{64}", str(value)) for value in record["packages"].values()))
        except ValueError as error:
            errors.append(error)
            continue
        return {key: record[key] for key in ("omd", "serial", "mod_api", "packages", "sha256")} | located | {
            "notes": text(item.get("body"), 1500), "page": text(item.get("html_url"), 300)}
    if errors:
        raise errors[0]
    return None


def mod_changes(current, record, bundle):
    if bundle["mod_api"] != record.get("mod_api"):
        return []
    locked = read_json(current / "prefix/management/runtime/mods.lock.json", {}).get("packages", {})
    refused = record.get("mods_refused") or {}
    return sorted(identifier for identifier, sha256 in bundle["packages"].items()
                  if locked.get(identifier, {}).get("package_sha256") != sha256 and refused.get(identifier) != sha256)


def mod_key(mods):
    return mods and {"omd": mods["omd"], "serial": mods["serial"]}


def release_source(url):
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme != "https" or parsed.hostname not in RELEASE_HOSTS or (
            parsed.hostname == "api.github.com" and not re.fullmatch(r"/repos/[^/]+/[^/]+/releases/?", parsed.path)):
        fail("--releases-url must be the GitHub releases API or a loopback test server")
    return url


def minor_of(manifest):
    return manifest["upstream_tag"].removeprefix("rust-v").rsplit(".", 1)[0]


def installation(root, current):
    if not current:
        fail("No managed OMD installation is active.")
    record = json.loads((current / "prefix/install.json").read_text())
    return receipt(current), record, Path(record["store"])


def selected_settings(store):
    source = (store / "sources" / UPDATE_MOD).resolve()
    entries = json.loads((store / "mods.json").read_text()).get("mods", [])
    return source, next((item for item in entries if Path(item.get("path", "")).resolve() == source), {})


def policy(store):
    source, entry = selected_settings(store)
    schema = json.loads((source / "mod.json").read_text())["settings_schema"]["properties"]
    settings = {name: spec.get("default") for name, spec in schema.items()} | (entry.get("settings") or {})
    return settings if entry.get("enabled") else settings | {"checks": "off", "auto": "off"}


def set_policy(root, record, name, value):
    changed = []
    for store in sorted((root / "stores").iterdir()):
        if (store / "sources" / UPDATE_MOD).is_dir():
            source, entry = selected_settings(store)
            run([record["manager"]["installed_path"], "settings", store, source, json.dumps((entry.get("settings") or {}) | {name: value})])
            run([record["manager"]["installed_path"], "reload", store])
            changed.append(store.name)
    (update_dir(root) / "next").unlink(missing_ok=True)
    return {name: value, "profiles": changed}


def state(root):
    return read_json(root / "update/state.json", {})


def notice(saved):
    value = {key: saved.get(key) for key in ("installed", "checked_at", "blocked", "error", "pending", "failed", "last", "held",
                                             "request_done", "withdrawn", "last_mods", "failed_mods", "held_mods", "pending_mods")}
    available, mods = saved.get("available"), saved.get("mods")
    value["available"] = available and {key: available.get(key) for key in ("version", "prerelease", "notes", "page", "user_mods")} | {
        "mod_api": available["manifest"]["mod_api"]}
    value["mods"] = mods and {key: mods.get(key) for key in ("omd", "serial", "changed", "added", "notes", "page")}
    value["last"], value["last_mods"] = (value["last"] and dict(value["last"])), (value["last_mods"] and dict(value["last_mods"]))
    for owner, key in ((value["last"] or {}, "capabilities"), (value["last_mods"] or {}, "capabilities"),
                       (value["available"] or {}, "notes"), (value["mods"] or {}, "notes"), (value, "blocked"), (value, "failed"),
                       (value["available"] or {}, "user_mods"), (value, "error")):
        if len(json.dumps(value, sort_keys=True)) <= NOTICE_BYTES:
            break
        owner.pop(key, None)
    return value


def save(root, **changes):
    saved = state(root) | changes
    write_json(update_dir(root) / "state.json", saved)
    write_json(root / "update/notice.json", notice(saved))


def blockers(args, current, manifest):
    reasons = [] if manifest["target"] == current_target() else [f"built for {manifest['target']}"]
    try:
        upstream_binary(args, current, minor_of(manifest))
    except (OSError, ValueError) as error:
        reasons.append(str(error))
    return reasons


def user_mods(record, store, mod_api):
    first_party = {(store / "sources" / name).resolve() for name in record["packages"]}
    listed = json.loads(run([record["manager"]["installed_path"], "selection-status", store]))["selections"]
    return sorted(item.get("id") or item["path"] for item in listed
                  if item.get("effective") and item.get("path") and Path(item["path"]).resolve() not in first_party
                  and read_json(Path(item["path"]) / "mod.json", {}).get("api") != mod_api)


def probe(args, root, current):
    details, record, store = installation(root, current)
    settings = policy(store)
    result = {"available": None, "blocked": None, "error": None}
    try:
        pin = str(settings.get("pin") or "").strip()
        published = "-" not in record["version"] and (current / RELEASE_MANIFEST).is_file()
        missing = []
        listed = releases(release_source(details.get("releases_url") or RELEASES_URL), channel=settings["channel"], pin=pin,
                          installed=record["version"] if published else None, missing=missing)
        if pin:
            listed = list(listed)
            if not any(item["version"] == pin for item in listed):
                result["error"] = f"pinned version {pin} is not published"
        candidates = (item for item in listed if item["version"] == pin != record["version"]) if pin else (
            item for item in listed if on_channel(settings["channel"], item)
            and channel_newer(settings["channel"], item["version"], record["version"]))
        for item in itertools.islice(candidates, 5):
            try:
                manifest = release_manifest(item)
            except ValueError as error:
                result["error"] = result["error"] or text(str(error), 300)
                continue
            if reasons := blockers(args, current, manifest):
                result["blocked"] = result["blocked"] or {"version": item["version"], "reasons": reasons}
                continue
            result["available"] = {key: item[key] for key in ("version", "prerelease", "notes", "page")} | {
                "manifest": manifest, "user_mods": user_mods(record, store, manifest["mod_api"])}
            break
        result["withdrawn"] = {"version": record["version"], "run": "omd update" if result["available"] else
                               "omd update rollback" if (root / "previous").resolve() not in (current, root / "previous") else None
                               } if published and record["version"] in missing else None
    except (OSError, ValueError, *NETWORK_ERRORS) as error:
        return {"error": text(str(error), 300)}
    try:
        bundle = None if pin else mod_bundle(release_source(details.get("releases_url") or RELEASES_URL), record["version"],
                                             record.get("mods_bundle", {}).get("serial", 0))
        changed = bundle and mod_changes(current, record, bundle)
        locked = read_json(current / "prefix/management/runtime/mods.lock.json", {}).get("packages", {}) if changed else {}
        result["mods"] = bundle | {"changed": changed, "added": [identifier for identifier in changed if identifier not in locked]} if changed else None
    except (OSError, ValueError, *NETWORK_ERRORS) as error:
        result["error"] = result["error"] or text(str(error), 300)
    return result


def eligible(settings, available, installed):
    if not available or not version_key(available.get("version")):
        return False
    pin = str(settings.get("pin") or "").strip()
    return (available["version"] == pin != installed if pin else
            on_channel(settings["channel"], available)
            and channel_newer(settings["channel"], available["version"], installed))


def recorded_check(root, version, result, settings):
    if "available" not in result:
        saved = state(root)
        cached = saved.get("available")
        result = result | {"available": cached if eligible(settings, cached, version) else None, "blocked": saved.get("blocked"),
                           "mods": saved.get("mods") if (saved.get("mods") or {}).get("omd") == version and not settings.get("pin") else None}
    save(root, schema=1, installed=version, checked_at=int(time.time()), command="omd update", **result)
    return state(root)


def check(args, root, current):
    _, record, store = installation(root, current)
    return recorded_check(root, record["version"], probe(args, root, current), policy(store))


def newer(known, version):
    return known if known and (version_key(known.get("version")) or ()) > version_key(version) else None


def settled(root, version, **changes):
    save(root, schema=1, command="omd update", installed=version, available=newer(state(root).get("available"), version),
         pending=None, withdrawn=None, mods=None, pending_mods=None, last_mods=None, held_mods=None, failed_mods=None, **changes)


def flocked(path, waiting=None):
    while True:
        lock = path.open("a+")
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            if not waiting:
                lock.close()
                return None
            say(waiting)
            fcntl.flock(lock, fcntl.LOCK_EX)
        with contextlib.suppress(FileNotFoundError):
            if os.fstat(lock.fileno()).st_ino == path.stat().st_ino:
                return lock
        lock.close()
        if not waiting or not path.parent.is_dir():
            return None


def staged(root, manifest):
    archive = update_dir(root) / "staged" / f"{manifest['sha256']}.tar.xz"
    return archive if archive.is_file() and digest(archive) == manifest["sha256"] else None


def stage(root, available):
    manifest = available["manifest"]
    if archive := staged(root, manifest):
        return archive
    folder = update_dir(root) / "staged"
    folder.mkdir(exist_ok=True)
    partial = folder / f"{manifest['sha256']}.part"
    partial.unlink(missing_ok=True)
    download(manifest["url"], manifest["sha256"], partial)
    archive = folder / f"{manifest['sha256']}.tar.xz"
    os.replace(partial, archive)
    return archive


def pend(root, available, automatic=False):
    write_json(update_dir(root) / "ready.json", {"version": available["version"], "automatic": automatic})
    save(root, pending={"version": available["version"]})


def apply(args, root, current, available):
    details, record, _ = installation(root, current)
    manifest = available["manifest"]
    try:
        if not (archive := staged(root, manifest)):
            with flocked(update_dir(root) / ".stage.lock", DOWNLOAD_WAIT):
                archive = stage(root, available)
        upstream = upstream_binary(args, current, minor_of(manifest))
        result = transaction(args, root, current, archive, manifest["url"], manifest["sha256"], details["profile"], upstream, manifest)
    except SessionsOpen:
        raise
    except BaseException as error:
        (root / "update/ready.json").unlink(missing_ok=True)
        save(root, pending=None, failed={"version": available["version"], "error": text(str(error), 300), "at": int(time.time())})
        raise
    archive.unlink(missing_ok=True)
    if lock := flocked(update_dir(root) / ".stage.lock"):
        with lock:
            shutil.rmtree(update_dir(root) / "staged", ignore_errors=True)
    (root / "update/ready.json").unlink(missing_ok=True)
    save(root, installed=result["version"], available=None, pending=None, failed=None,
         last={"from": record["version"], "to": result["version"], "at": int(time.time())} | (result["changes"] or {}))
    return result


def apply_mods(args, root, current, mods):
    try:
        manifest = json.loads(mods["body"])
        if not (signed(mods["body"].encode(), mods["signature"].encode(), MODS_NAMESPACE)
                and manifest.get("sha256") == mods["sha256"] and manifest.get("omd") == installation(root, current)[1]["version"]):
            fail("the mod bundle manifest no longer verifies for this installation; run omd update check")
        upstream = Path(upstream_binary(args, current)["path"])
        with staging("omd-mods-") as temporary:
            if not (archive := staged(root, mods)):
                archive = Path(temporary) / "bundle.tar.xz"
                download(mods["url"], mods["sha256"], archive)
            payload = extract(archive, Path(temporary) / "unpacked")
            offered = json.loads((payload / "mods.lock.json").read_text())["packages"]
            if {identifier: package.get("package_sha256") for identifier, package in offered.items()} != manifest["packages"]:
                fail("the mod bundle disagrees with its signed manifest")
            journaled(root, None, args.session)
            try:
                if "store_pending" in installation(root, current)[1]:
                    package(current, upstream, args.bin_dir, "store-sync")
                    (root / "update/store-sync").unlink(missing_ok=True)
                result = json.loads(package(current, upstream, args.bin_dir, "mods-update", "--bundle", payload,
                                            "--serial", str(mods["serial"])))
            finally:
                (root / "update/journal.json").unlink(missing_ok=True)
    except SessionsOpen:
        raise
    except BaseException as error:
        save(root, pending_mods=None, failed_mods=mod_key(mods) | {"error": text(str(error), 300), "at": int(time.time())})
        forget_backup(root, current)
        raise
    (update_dir(root) / "staged" / f"{mods['sha256']}.tar.xz").unlink(missing_ok=True)
    save(root, mods=None, pending_mods=None, failed_mods=None, held_mods=None,
         last_mods={"serial": mods["serial"], "changed": result["updated"], "at": int(time.time())} | carried(result))
    return {"mods_updated": result["updated"], "version": mods["omd"], "serial": mods["serial"]} | carried(result)


def carried(result):
    return {key: result.get(key) or ({} if key == "capabilities" else []) for key in ("capabilities", "needs_review", "added", "kept", "refused")}


def forget_backup(root, current):
    if not (current / "prefix/mods-previous").is_dir():
        save(root, last_mods=None)


def install_mods(args, root, current, mods, automatic=False):
    if not sessions(root, args.session):
        with contextlib.suppress(SessionsOpen):
            return apply_mods(args, root, current, mods)
    with flocked(update_dir(root) / ".stage.lock", DOWNLOAD_WAIT):
        stage(root, {"manifest": mods})
    save(root, pending_mods=mod_key(mods) | ({"automatic": True} if automatic else {}))
    return {"staged_mods": mods["changed"], "applies": "the next time OMD starts while no other OMD session is open"}


def rollback_mods(args, root, current):
    upstream = recorded_upstream(current)
    record = installation(root, current)[1]
    journaled(root, None, args.session)
    try:
        serial = record.get("mods_bundle", {}).get("serial")
        save(root, mods=None, pending_mods=None, held_mods={"omd": record["version"], "serial": serial} if serial else None)
        result = json.loads(package(current, upstream, args.bin_dir, "mods-rollback"))
    finally:
        (root / "update/journal.json").unlink(missing_ok=True)
    save(root, last_mods=None)
    report(args, {"restored_mods": result["updated"]}, "\n".join(
        [f"Restored the previous first-party mods: {', '.join(result['updated'])}." if result["updated"] else "Undid the last first-party mod update.",
         *change_lines({key: result.get(key) for key in ("kept",)})]))


def confirmed(args, question, refusal):
    if args.yes:
        return True
    try:
        with open("/dev/tty", "w") as output, open("/dev/tty") as terminal:
            output.write(question)
            output.flush()
            return terminal.readline().strip().lower() in ("y", "yes")
    except OSError:
        fail(refusal)


def deferred(root, available):
    with flocked(update_dir(root) / ".stage.lock", DOWNLOAD_WAIT):
        stage(root, available)
    pend(root, available)
    return {"staged": available["version"], "applies": "the next time OMD starts while no other OMD session is open, because it changes the mod API"}


def manual(args, root, current):
    details, record, store = installation(root, current)
    action, value = args.action or "now", args.value
    if action in ("enable", "disable"):
        return set_policy(root, record, "auto", "on" if action == "enable" else "off")
    if action in POLICY:
        if value not in POLICY[action]:
            fail(f"omd update {action} takes {' or '.join(POLICY[action])}")
        return set_policy(root, record, action, value)
    if action == "pin":
        if value != "none" and not version_key(value):
            fail("omd update pin takes an exact version such as 0.2.0 or 0.2.0-rc.1, or none")
        return set_policy(root, record, "pin", "" if value == "none" else value)
    if action == "status":
        saved = state(root)
        available = saved.get("available")
        return {"installed": record["version"], "profile": details["profile"], "policy": policy(store),
                "open_sessions": len(sessions(root, None))} | {
            key: saved.get(key) for key in ("checked_at", "blocked", "error", "pending", "failed", "held", "last", "withdrawn",
                                            "last_mods", "failed_mods", "held_mods", "pending_mods")} | {
            "available": available and available | {"manifest": {key: value for key, value in available["manifest"].items()
                                                                 if key not in ("body", "signature")}},
            "mods": saved.get("mods") and {key: value for key, value in saved["mods"].items() if key not in ("body", "signature")}}
    result = check(args, root, current)
    if action == "check":
        return result
    available = result["available"]
    if not available and result.get("mods"):
        return install_mods(args, root, current, result["mods"])
    if not available and newer(result["blocked"], record["version"]):
        fail(f"Oh My Diff {latest_summary(result)}")
    if not available:
        return {"installed": record["version"], "up_to_date": not result["error"], "error": result["error"]}
    if available["user_mods"] and not confirmed(
            args, f"These enabled mods do not support mod API {available['manifest']['mod_api']} and will stop loading: "
                  f"{', '.join(available['user_mods'])}\nUpdate to {available['version']} anyway? [y/N] ",
            "Incompatible mods are enabled; pass --yes to update anyway."):
        fail("Update cancelled; nothing changed.")
    if available["manifest"]["mod_api"] != record["mod_api"] and sessions(root, None):
        return deferred(root, available)
    try:
        return apply(args, root, current, available)
    except SessionsOpen:
        return deferred(root, available)


def committed(root, current, action):
    lock = flocked(root / ".install.lock")
    if not lock:
        return None
    with lock:
        return action() if pointer(root, "current") == current and not (root / "update/journal.json").exists() else None


def tick(args, root, current):
    if not current or not current.is_dir():
        return
    gate = flocked(root / ".install.lock")
    if not gate:
        return
    with gate:
        if pointer(root, "current") != current or (root / "update/journal.json").exists():
            return
        lock = flocked(update_dir(root) / ".stage.lock")
    if not lock:
        return
    with lock:
        _, record, store = installation(root, current)
        settings = policy(store)
        result = probe(args, root, current) if settings["checks"] == "on" else None

        def checked():
            stamp(root / "update/next", time.time() + CADENCES.get(settings["cadence"], CADENCES["daily"]))
            return recorded_check(root, record["version"], result, policy(store)) if result else None
        saved = committed(root, current, checked)
        try:
            committed(root, current, lambda: prune(root, current, args))
        except (OSError, ValueError):
            pass
        available, mods = (saved or {}).get("available"), (saved or {}).get("mods")
        if (settings["auto"] == "on" and not available and mods
                and mod_key(mods) not in (mod_key(saved.get("failed_mods")), mod_key(saved.get("held_mods")))):
            try:
                stage(root, {"manifest": mods})
            except (OSError, ValueError) as error:
                committed(root, current, lambda: save(root, failed_mods=mod_key(mods) | {"error": text(str(error), 300),
                                                                                         "at": int(time.time())}))
                return
            committed(root, current, lambda: save(root, pending_mods=mod_key(mods) | {"automatic": True}))
            return
        if (settings["auto"] != "on" or not available or available["user_mods"]
                or available["version"] in ((saved.get("failed") or {}).get("version"), (saved.get("held") or {}).get("version"))):
            return
        try:
            stage(root, available)
        except (OSError, ValueError) as error:
            committed(root, current, lambda: save(root, failed={"version": available["version"], "error": text(str(error), 300),
                                                                "at": int(time.time())}))
            return
        committed(root, current, lambda: pend(root, available, automatic=True))


def sync_store(args, root, current):
    marker = root / "update/store-sync"
    if "store_pending" not in installation(root, current)[1]:
        marker.unlink(missing_ok=True)
        return
    try:
        journaled(root, None, args.session)
    except SessionsOpen:
        return
    try:
        package(current, Path(upstream_binary(args, current)["path"]), args.bin_dir, "store-sync")
    except (OSError, ValueError) as error:
        print(f"Oh My Diff could not apply this release's first-party mod changes yet: {error}", file=sys.stderr)
        return
    finally:
        (root / "update/journal.json").unlink(missing_ok=True)
    marker.unlink(missing_ok=True)
    print("Applied this release's first-party mod changes.", file=sys.stderr)


def mod_request(record, store):
    exported = subprocess.run([record["tools"]["omd"]["installed_path"], "store", "export", "--mod", UPDATE_MOD,
                               "--store", store, "--scope", "user"], capture_output=True, text=True)
    try:
        value = json.loads(exported.stdout)["entries"]["request"]["value"] if exported.returncode == 0 else None
    except (ValueError, KeyError, TypeError):
        return None
    return value if isinstance(value, dict) and isinstance(value.get("id"), str) else None


def launch(args, root, current):
    stamp(update_dir(root) / "seen", time.time())
    _, record, store = installation(root, current)
    saved = state(root)
    available = saved.get("available") or {}
    staged = read_json(root / "update/ready.json", {})
    ready = staged.get("version")
    request = mod_request(record, store)
    requested = None
    if request and request["id"] != saved.get("request_done"):
        save(root, request_done=request["id"])
        requested = request.get("version")
        if "mods" in request:
            if available or mod_key(saved.get("mods")) != {"omd": request.get("omd"), "serial": request["mods"]}:
                print("The first-party mod update is no longer available; open /update or run omd update.", file=sys.stderr)
                return
            saved |= {"pending_mods": mod_key(saved["mods"])}
    mods, pending_mods = saved.get("mods"), saved.get("pending_mods") or {}
    if (mods and mod_key(pending_mods) == mod_key(mods) and not requested and not available
            and (not pending_mods.get("automatic") or policy(store)["auto"] == "on")):
        try:
            result = install_mods(args, root, current, mods, automatic=bool(pending_mods.get("automatic")))
        except (OSError, ValueError, RuntimeError, tarfile.TarError) as error:
            print(f"The first-party mod update failed and nothing changed: {error}", file=sys.stderr)
            return
        print(update_text("now", result) if "mods_updated" in result else
              "First-party mod updates are ready and install when OMD starts while no other session is open.", file=sys.stderr)
        return
    automatic = staged.get("automatic", True) and requested != available.get("version")
    settings = policy(store)
    allowed = eligible(settings, available, record["version"])
    if allowed:
        allowed = (not blockers(args, current, available["manifest"])
                   and (not automatic or settings["auto"] == "on"
                        and available["version"] not in ((saved.get("failed") or {}).get("version"),
                                                          (saved.get("held") or {}).get("version"))
                        and not user_mods(record, store, available["manifest"]["mod_api"])))
    if not allowed or available["version"] not in (ready, requested):
        (root / "update/ready.json").unlink(missing_ok=True)
        save(root, pending=None)
        if requested:
            print(f"Oh My Diff {requested} was not installed because it is no longer the newest release for your settings; "
                  "open /update or run omd update.", file=sys.stderr)
        return
    ready = available["version"]
    if available["manifest"]["mod_api"] != record["mod_api"] and sessions(root, args.session):
        pend(root, available, automatic=automatic)
        print(f"Oh My Diff {ready} changes the mod API, so it installs when OMD starts while no other session is open.", file=sys.stderr)
        (update_dir(root) / "announced").touch()
        return
    say(f"Updating Oh My Diff {record['version']} to {ready}…")
    try:
        result = apply(args, root, current, available)
    except SessionsOpen:
        pend(root, available, automatic=automatic)
        print("Another OMD session opened; the update waits for the next start.", file=sys.stderr)
        return
    except (OSError, ValueError, RuntimeError, tarfile.TarError) as error:
        print(f"Oh My Diff update failed; {record['version']} stays installed: {error}", file=sys.stderr)
        return
    print(f"Oh My Diff {ready} is installed." + (f" {STORE_SYNC_PENDING}" if result["store_sync_pending"] else "")
          + (f" {STALE_HELPER}" if result.get("system_helper_stale") else ""), file=sys.stderr)


def latest_summary(status):
    found = status["available"]
    return (f"{found['version']} is available: run omd update" if found else
            f"first-party mod updates are available ({', '.join(status['mods']['changed'])}): run omd update" if status["mods"] else
            f"{blocked['version']} can't be installed: {'; '.join(blocked['reasons'])}" if (
                blocked := newer(status.get("blocked"), status["installed"])) else
            f"the last check failed: {status['error']}" if status["error"] else
            f"rolled back from {status['held']['version']}" if status.get("held") else
            "up to date" if status["checked_at"] else "not checked yet")


def update_summary(status):
    rules = status["policy"]
    checks = f"{rules['cadence']} checks" if rules["checks"] == "on" else "update checks off"
    latest = latest_summary(status)
    pinned = f", pinned to {rules['pin']}" if rules["pin"] else ""
    pulled = (f". {status['withdrawn']['version']} was withdrawn" + (f"; run {status['withdrawn']['run']}" if status["withdrawn"]["run"] else "")
              if status["withdrawn"] else "")
    return (f"Oh My Diff {status['installed']} ({PROFILE_LABELS[status['profile']]}), {rules['channel']} channel, "
            f"{checks}{pinned}: {latest}{pulled}")


def report(args, value, summary):
    print(json.dumps(value, indent=2) if args.json else summary)


def change_lines(changes):
    changes = changes or {}
    granted = ["{} ({})".format(name, ", ".join(added)) for name, added in sorted((changes.get("capabilities") or {}).items())]
    return [*([f"Retired and turned off: {', '.join(changes['retired'])}."] if changes.get("retired") else []),
            *([f"New default mods, left off (turn them on in /mods): {', '.join(changes['left_off'])}."] if changes.get("left_off") else []),
            *([f"New permissions: {'; '.join(granted)}."] if granted else []),
            *([f"Updated mods you installed from the catalog: {', '.join(changes['catalog_updated'])}."] if changes.get("catalog_updated") else []),
            *([f"New mods, off until you install them (omd install ID or /mods): {', '.join(changes['added'])}."] if changes.get("added") else []),
            *([f"These installed mods need your review before they update; run omd mods update ID for each: {', '.join(changes['needs_review'])}."]
              if changes.get("needs_review") else []),
            *([f"Kept the new mods you installed from this update: {', '.join(changes['kept'])}."] if changes.get("kept") else []),
            *([f"These mods need a newer Oh My Diff and wait for the next release: {', '.join(changes['refused'])}."] if changes.get("refused") else [])]


def update_text(action, result):
    if action == "status":
        return update_summary(result)
    if action == "check":
        return f"Oh My Diff {result['installed']}: {latest_summary(result)}"
    if "profiles" in result:
        name = next(key for key in result if key != "profiles")
        label = {"auto": "Automatic updates", "checks": "Update checks", "channel": "Release channel", "cadence": "Check cadence",
                 "pin": "Pinned version"}[name]
        return f"{label}: {result[name] or 'none'} ({', '.join(PROFILE_LABELS.get(item, item) for item in result['profiles'])})."
    if "staged" in result:
        return f"Oh My Diff {result['staged']} is downloaded and installs {result['applies']}."
    if "staged_mods" in result:
        return f"First-party mod updates ({', '.join(result['staged_mods'])}) are downloaded and install {result['applies']}."
    if "mods_updated" in result:
        lines = [*([f"Updated first-party mods: {', '.join(result['mods_updated'])}."] if result["mods_updated"] else []), *change_lines(result)]
        return "\n".join(lines or ["Updated the mod directory."])
    if "active" in result:
        return "\n".join([f"Oh My Diff {result['version']} ({result['profile_label']}) is installed. Restart codex to use it.",
                          *([STORE_SYNC_PENDING] if result.get("store_sync_pending") else []),
                          *([STALE_HELPER] if result.get("system_helper_stale") else []), *change_lines(result["changes"])])
    return f"Oh My Diff {result['installed']}: " + (
        "up to date" if result["up_to_date"] else
        f"the check failed: {result['error']}")


def uninstall_text(result):
    lines = ["Oh My Diff is uninstalled. Codex data stays."]
    if result.get("purged_stores"):
        lines.append("Mod data and saved sign-ins were removed.")
    else:
        lines.append(f"Mod data stays in {tilde(result['preserved_stores'])}; {result['purge_option']}.")
    if result.get("path_removed_from"):
        lines.append(f"Removed OMD from PATH in {', '.join(map(tilde, result['path_removed_from']))}.")
    if result.get("restored_upstream"):
        lines.append(f"codex now runs {tilde(result['restored_upstream'])}.")
    if result.get("sandbox_profile_left"):
        lines.append(f"The AppArmor profile {APPARMOR_PROFILE} is still installed, shared by every user on this machine, and needs root to remove; "
                     f"run: {result['sandbox_profile_left']}")
    return "\n".join(lines)


def status_text(result):
    profile = result["profile"]
    lines = [f"Oh My Diff {profile['version']} ({profile['profile_label']}) · mode {profile['activation']} · mod API {profile['mod_api']}",
             f"store {tilde(profile['store'])}"]
    for package in profile["packages"]:
        state = ("failed: " + package["error"] if package["error"] else "active" if package["active"] else
                 "enabled" if package["enabled_in_store"] else "installed" if package["installed"] else "missing")
        lines.append(f"  {package['id']}: {state}")
    if profile.get("store_sync_pending"):
        lines.append(STORE_SYNC_PENDING)
    lines.append("--json prints every detail")
    return "\n".join(lines)


class Parser(argparse.ArgumentParser):
    def error(self, message):
        if sys.argv[1:2] == ["update"]:
            fail(f"omd update: {message}")
        super().error(message)


def active_installation(root):
    try:
        current = pointer(root, "current")
        if current:
            receipt(current)
    except (OSError, ValueError) as error:
        return None, str(error)
    return current, None


def main():
    if sys.version_info < (3, 12):
        fail("Python 3.12 or newer is required for verified archive extraction")
    parser = Parser(
        prog="install.sh",
        description=f"Install, update and roll back Oh My Diff on {platform_label()}",
        epilog="omd update [now|status|check|enable|disable|rollback], omd update checks on|off, "
               "omd update channel stable|prerelease|nightly, omd update cadence daily|weekly, omd update pin VERSION|none")
    parser.add_argument("command", nargs="?", choices=("install", "status", "rollback", "uninstall", "update", "tick", "launch"),
                        default="install")
    parser.add_argument("action", nargs="?", choices=("now", "status", "check", "enable", "disable", "rollback", "pin", *POLICY),
                        help="update action")
    parser.add_argument("value", nargs="?", help="value for checks, channel, cadence or pin")
    parser.add_argument("--profile", choices=PROFILE_LABELS, help="platform: OMD Core; full: OMD+")
    parser.add_argument("--asset-url")
    parser.add_argument("--asset-sha256")
    parser.add_argument("--releases-url", help="release list to check for updates (GitHub releases API format)")
    parser.add_argument("--channel", choices=POLICY["channel"], help="release channel for installation (saved policy or stable)")
    parser.add_argument("--yes", action="store_true", help="answer yes to prompts: update despite incompatible mods, replace or remove a damaged installation")
    parser.add_argument("--json", action="store_true", help="print the result as JSON instead of text")
    parser.add_argument("--upstream", type=Path)
    parser.add_argument("--root", type=Path, default=default_root())
    parser.add_argument("--bin-dir", type=Path)
    parser.add_argument("--purge", action="store_true", help="with uninstall, also remove OMD mod data and saved sign-ins; Codex data stays")
    parser.add_argument("--session", type=int, help=argparse.SUPPRESS)
    parser.add_argument("--unattended", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_intermixed_args()
    if args.action and args.command != "update":
        parser.error("only update takes an action")
    if args.purge and args.command != "uninstall":
        parser.error("--purge is only valid with uninstall")
    args.root = args.root.expanduser().resolve()
    root = args.root
    journal = read_json(root / "update/journal.json", {}) if root.is_dir() else {}
    active, damage = (None, None) if "uninstall" in journal or not root.is_dir() else active_installation(root)
    recorded = (journal.get("bin_dir") if "uninstall" in journal else receipt(active).get("bin_dir") if active else
                read_json(root / "previous/receipt.json", {}).get("bin_dir") or state(root).get("bin_dir") if damage else None)
    if damage and not (args.bin_dir or recorded) and args.command in ("install", "uninstall"):
        fail(f"The installation is damaged ({damage}) and no receipt names its command folder; pass --bin-dir with the folder "
             "that holds OMD's codex link, such as ~/.local/bin.")
    args.bin_dir = Path(args.bin_dir or recorded or default_bin_dir()).expanduser().resolve()
    if root == Path(root.anchor) or args.bin_dir == Path(args.bin_dir.anchor):
        fail("installation paths must not be filesystem roots")
    home = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")).expanduser().resolve()
    sqlite = Path(os.environ.get("CODEX_SQLITE_HOME", home)).expanduser().resolve()
    for shared in (home, sqlite):
        if (root == shared or root in shared.parents or shared in root.parents
                or args.bin_dir == shared or args.bin_dir in shared.parents or shared in args.bin_dir.parents):
            fail("installation paths must remain outside shared Codex state")
    if args.command == "tick":
        return tick(args, root, active)
    root.mkdir(parents=True, exist_ok=True)
    while not (gate := flocked(root / ".install.lock", "Waiting for another Oh My Diff install or update to finish…")):
        if args.command == "uninstall":
            say("Oh My Diff was uninstalled while this command waited.")
            return
        if args.command != "install":
            fail("Oh My Diff was uninstalled while this command waited; nothing changed.")
        root.mkdir(parents=True, exist_ok=True)
    with gate:
        finished = resume_uninstall(args, root)
        current, damage = active_installation(root)
        if not damage:
            recover(args, root, current)
        if args.command == "uninstall" and finished:
            report(args, finished, uninstall_text(finished))
        elif args.command == "launch":
            if current:
                sync_store(args, root, current)
            if current and not args.unattended:
                launch(args, root, current)
        elif damage and args.command in ("update", "rollback"):
            fail(f"The installation is damaged ({damage}); run the installer again to replace it, or with uninstall to remove it.")
        elif args.command == "update" and args.action != "rollback":
            result = manual(args, root, current)
            report(args, result, update_text(args.action or "now", result))
            refresh_system_helper(args, result)
        elif args.command == "install":
            install(args, root, current, damage)
        elif args.command == "status":
            if not (current or damage):
                fail("No managed OMD installation is active.")
            if current:
                try:
                    result = {"active": str(current), "previous": str(pointer(root, "previous")),
                              "profile": status(current, recorded_upstream(current), args.bin_dir)}
                except Damaged as error:
                    damage = str(error)
            if damage:
                report(args, {"damaged": damage}, f"Oh My Diff's installation is damaged: {damage}\n"
                       "Run the installer again to replace it, or with uninstall to remove it (--yes skips the prompt).")
                raise SystemExit(1)
            report(args, result, status_text(result))
        elif args.command in ("rollback", "update"):
            rollback(args, root, args.bin_dir, current)
        else:
            uninstall(args, root, args.bin_dir, current, damage)
        if args.command == "uninstall" and [path.name for path in root.iterdir()] == [".install.lock"]:
            (root / ".install.lock").unlink()
            with contextlib.suppress(OSError):
                root.rmdir()


if __name__ == "__main__":
    try:
        main()
    except NETWORK_ERRORS as error:
        say(f"  {paint('✗', '31')} {unreachable(error)}")
        raise SystemExit(1) from error
    except (OSError, ValueError, RuntimeError, tarfile.TarError) as error:
        say(f"  {paint('✗', '31')} {error}")
        raise SystemExit(1) from error
    except KeyboardInterrupt:
        say("Cancelled.")
        raise SystemExit(130) from None
PY
}
install_main "$@"
