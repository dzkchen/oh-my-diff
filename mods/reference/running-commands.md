# Running commands

Use it when a mod runs one program with `exec.run`: its arguments, sandbox and environment, limits, result,
complete-output artifacts, guards and access checks, and runs against a frozen snapshot. Long-lived helper
processes use [Managed processes](managed-processes.md) instead.

Mod API `1.0.0`: `exec.run` is frozen; `exec.output_page`, `environment.read` and the `unix_sockets` capability are
experimental. Platform: Apple Silicon macOS and Linux (x86_64 and aarch64), with the sandbox described in
[The sandbox on Linux](#the-sandbox-on-linux), and Windows 11 in a build from source, with
[The sandbox on Windows](#the-sandbox-on-windows). `exclusive_workspace` needs a Unix filesystem that reports creation
identity.

## `exec.run`

`exec.run` (capability `exec`) runs one program in the session's effective sandbox and returns when it exits.

```text
exec.run {program, sha256?, argv?, cwd?, env?, stdin?, timeout_ms?, max_output_bytes?, output_artifact?, write?,
          network?, unix_sockets?, snapshot?, guards?, required_access?, exclusive_workspace?, sandbox?}
```

### `exec.run` arguments

| Argument | Meaning |
| --- | --- |
| `program` | A bare name resolved on `PATH`, or a canonical absolute path; see [program and environment](#execrun-program-working-directory-and-environment) |
| `sha256` | Pins the resolved file |
| `argv` | At most 128 arguments and 8,192 bytes, no NUL |
| `cwd` | Repository-relative working directory (absolute with `sandbox: "none"`) |
| `env` | At most 16 entries and 16 KiB, each name a declared `exec_environment` name |
| `stdin` | At most 64 KiB |
| `timeout_ms` | Default 10 s, at most 120 s |
| `max_output_bytes` | Stdout capture, at most 1 MiB (16 MiB with `output_artifact`) |
| `output_artifact` | Keeps complete stdout as an artifact; see [`output_artifact`](#output_artifact-and-execoutput_page) |
| `write` | Makes the repository writable (`fs.write`) |
| `network` | `"none"` (default) or `"loopback"` (`network`) |
| `unix_sockets` | Up to 4 declared names whose values are sockets; see [`unix_sockets`](#unix_sockets) |
| `snapshot` | Runs against a frozen copy; see [against a snapshot](#execrun-against-a-snapshot) |
| `guards` | Up to 4 read-only preconditions for a write; see [`guards`](#guards-for-live-workspace-writes) |
| `required_access` | `{write: [paths]}`; see [`required_access`](#required_access) |
| `exclusive_workspace` | An absolute checkout to lock; see [`exclusive_workspace`](#exclusive_workspace) |
| `sandbox` | `"none"` with the `os` grant; see [`sandbox: "none"`](#execrun-with-sandbox-none) |

### `exec.run` result

```text
{exit_code, signal, stdout, stdout_sha256, stdout_bytes, output_artifact, stderr,
 stdout_truncated, stdout_preview_truncated, stderr_truncated, stderr_preview_truncated,
 timed_out, duration_ms, program: {path, sha256}, guards_verified, candidate_sha256?, evidence?}
```

`stdout_sha256` covers the raw captured stdout bytes. `candidate_sha256` and `evidence` are present for a run against a
snapshot ([`exec.run` against a snapshot](#execrun-against-a-snapshot)).

### `exec.run` errors

| Error | When |
| --- | --- |
| `exec_arguments_invalid` | `argv`, `stdin`, `env` or `unix_sockets` is over its limit, or names an undeclared variable |
| `exec_network_invalid` | `network` is not `"none"` or `"loopback"` |
| `exec_network_unavailable_in_commands` | `network: "loopback"` from a command, button or keybinding |
| `exec_sandbox_invalid` | `sandbox` is not `"none"` |
| `exec_unrestricted_arguments_invalid` | `sandbox: "none"` with `network`, `unix_sockets`, `guards` or `required_access` |
| `exec_access_requires_write` | `required_access` without `write: true` |
| `exec_guards_invalid` | More than 4 guards, guards without `write`, or a malformed guard digest |
| `exec_guard_timeout`, `exec_guard_failed`, `exec_guard_changed` | A guard timed out, failed or printed other output |
| `exec_program_unavailable` | `program` does not resolve |
| `exec_program_changed` | The resolved file does not match `sha256` |
| `exec_program_declined` | The user declined the first unsandboxed run of the program |
| `exec_cwd_invalid`, `exec_cwd_unavailable` | `cwd` is malformed or cannot be opened |
| `exec_socket_unavailable` | A `unix_sockets` value is not a usable socket |
| `exec_concurrency_limit` | The mod already runs 4 commands |
| `exec_output_artifact_limit` | Stdout exceeds the capture limit with `output_artifact: true` |
| `exec_cancelled` | The call was cancelled; the host killed the process group |
| `sandbox_unavailable: <reason>` | Linux: the kernel lacks Landlock or seccomp user notification ([The sandbox on Linux](#the-sandbox-on-linux)). Windows: this version has no process containers; install the latest updates ([The sandbox on Windows](#the-sandbox-on-windows)) |
| `sandbox_memory_low: <reason>` | Windows: memory ran out while the command started. Nothing ran, so the call can be repeated |
| `exec_program_batch_unsupported: <name>` | Windows: `.cmd` and `.bat` files can't start; name the program they run |
| `capability_denied: <capability>` | `write`, `network`, `unix_sockets` or `sandbox: "none"` without its capability |

### `exec.run` example

```ts
const run = api.host.call('exec.run', { program: 'git', argv: ['status', '--porcelain'], timeout_ms: 5000 });
if (run.exit_code !== 0) throw new Error(run.stderr);
```

### `exec.run` program, working directory and environment

- A bare program name resolves on `PATH` outside the
  [repository](state-and-storage.md#session-directory-and-repository). An absolute path must be outside it. A
  symbolic link, such as `/bin/sh` on a Linux system with a merged `/usr`, resolves to its target when neither the
  link nor the target is in the repository. `sha256` pins the resolved file.
- `cwd` is repository-relative.
- The environment starts empty except `PATH`, a private `HOME`/`TMPDIR`, `TERM=dumb`, locale variables, the
  declared [`exec_environment` names](authority-grants.md#exec_environment-names) and `env` entries limited to
  those names.
- Commands, buttons and keybindings run `exec.run` without network; `network: "loopback"` there fails with
  `exec_network_unavailable_in_commands`.
- Without `write` the repository is read-only. With `network: "loopback"` only local binding is allowed.
- The command starts in its own session without a controlling terminal, so a program that would prompt on
  `/dev/tty` (git credentials, ssh passphrases) fails instead of drawing over the TUI.
- Cancellation kills the process group and returns `exec_cancelled`.

### `exec.run` limits

| Limit | Default | With `output_artifact` |
| --- | --- | --- |
| Timeout | 10 s, at most 120 s | unchanged |
| Captured stdout | 1 MiB | 16 MiB |
| Captured stderr | 1 MiB | unchanged |
| Returned `stdout` preview | 64 KiB | 4 KiB |
| Returned `stderr` preview | 16 KiB | unchanged |
| Concurrent runs per mod | 4 | unchanged |

- The host captures at most `max_output_bytes` of stdout (at most 1 MiB, which is also the default, or at most
  16 MiB with `output_artifact`) and 1 MiB of stderr, and reports `stdout_truncated`/`stderr_truncated`.
  `stdout_sha256` and `stdout_bytes` cover the captured stdout.
- The host returns previews in `stdout` and `stderr` to fit the callback's host-call transport budget.
  `stdout_preview_truncated`/`stderr_preview_truncated` report a shortened preview. Use `output_artifact` to keep
  complete stdout.
- Output draining shares the command's deadline and cancellation, so a descendant that keeps a pipe open cannot
  keep the call running past its timeout.

### `unix_sockets`

`unix_sockets` names up to 4 declared `exec_environment` variables whose host values are Unix sockets the command
may connect to. It needs the `unix_sockets` capability (experimental).

- Each value must be an absolute, canonical path outside the
  [repository](state-and-storage.md#session-directory-and-repository) to an existing socket owned by the current user, or the
  call fails with `exec_socket_unavailable`.
- The mod never supplies the path and no IP network is added.

### Credential paths

A sandboxed command can't read or write the files where common tools keep the user's sign-ins. A mod that needs a
sign-in uses a [credential profile](credentials.md) or runs the program with
[`sandbox: "none"`](#execrun-with-sandbox-none). These paths below the home folder are denied on every system:

- SSH, GnuPG and Git: `.ssh`, `.gnupg`, `.netrc`, `.git-credentials`, `.config/git/credentials`
- Code hosts: `.config/gh`, `.config/hub`, `.config/glab-cli`
- Clouds and containers: `.aws`, `.azure`, `.config/gcloud`, `.config/rclone`, `.docker`, `.kube`,
  `.config/containers/auth.json`, `.terraform.d/credentials.tfrc.json`, `.vault-token`
- Package registries: `.npmrc`, `.pypirc`, `.cargo/credentials.toml`, `.cargo/credentials`, `.gem/credentials`,
  `.local/share/gem/credentials`, `.composer/auth.json`, `.config/composer/auth.json`
- Databases: `.pgpass`, `.my.cnf`, `.mylogin.cnf`
- Coding agents: `$CODEX_HOME`, `.claude/.credentials.json`, `.config/github-copilot`, `.gemini/oauth_creds.json`,
  `.local/share/opencode`

macOS adds `Library/Keychains` and `Library/Application Support/glab-cli`; browser profiles stay readable there. Linux
and Windows add the paths in their sections below. Keep in mind:

- Only these default places are denied, not one moved with a variable such as `CARGO_HOME` or `AZURE_CONFIG_DIR`. On
  Linux, `XDG_CONFIG_HOME` and `XDG_DATA_HOME` are followed.
- Settings files that can also hold passwords stay readable, because builds need them: `.m2/settings.xml`,
  `.gradle/gradle.properties` and `.bundle/config`. Maven, for example, fails when it can't read its settings.
- A command's `HOME` is private, so most tools don't look in these places by themselves. Composer fails when it is
  pointed at a home with an `auth.json`, for example with a declared `COMPOSER_HOME`, because it can't open that file.
- An [`fs_access`](authority-grants.md#fs_access-manifest-field) root can't contain one of these paths, so `~/.cargo`
  and `~/.config/git` are refused with `fs_root_protected`. A folder beside the file, such as `~/.cargo/registry`, works.

### The sandbox on Linux

On Linux the host runs each sandboxed mod command as `omd-sandbox --policy JSON -- PROGRAM ARGS`: `exec.run`,
`process.start`, `terminal.pty`, mod commands, buttons and keybindings, and
[services](routes.md#service-launch-snapshots).
`omd-sandbox` ships beside `codex` and `omd-runner`. It applies Landlock, seccomp and `no_new_privs` to itself and
then runs the program, so the process group, cancellation and terminal job control behave as on macOS. It needs
Landlock (Linux 5.13) and seccomp user notification (Linux 5.0), and uses no setuid helper. Without them the call
fails closed with `sandbox_unavailable: <reason>`. The program sees `OMD_SANDBOX` naming the layers in force, such
as `landlock-6 seccomp mounts`.

- Files: as on macOS, the command can read everything except protected and credential paths, and writes only to its
  write roots and its private `HOME` and `TMPDIR`. On Linux the credential paths add `$XDG_RUNTIME_DIR` (the session
  bus, keyring, `gpg-agent`, `ssh-agent` and display sockets), `~/.local/share/keyrings`, `~/.password-store`,
  `~/.config/containers/auth.json`, `~/.config/rclone`, `~/.claude/.credentials.json` and the Firefox, Chrome,
  Chromium, Brave, Edge and Vivaldi profiles. Landlock can't take a right back below a granted directory, so the
  host grants the directories around a protected path instead of their common parent. The command can list those
  parent directories, which shows entry names but not contents. A symbolic link into a protected path is refused.
- Read-only paths inside a write root (`.git`, `.codex`, `.agents`) and protected paths there use a private user and
  mount namespace: read-only bind mounts, with protected paths covered by an empty, unreadable `tmpfs`. A missing
  path gets an empty placeholder for the run so the command can't create it: a directory for read-only paths and
  credential directories such as `~/.ssh`, a file otherwise. The last sandbox using a placeholder removes it, and the
  next run removes one that a killed run left behind. The directories above a covered path can't be renamed or moved (`EBUSY`).
  The command gets its own `/dev/pts`, so it can open new terminals but not the user's. It also runs in its own
  process namespace with a private `/proc`: it sees and signals only the processes it started, and `ps` inside it
  lists only those. A small init process passes on signals and reports the program's exit status. `OMD_SANDBOX`
  includes `mounts` and `pids` when these layers ran, and `/status` shows the layers this machine supports.
- Where unprivileged user namespaces are blocked, as under Docker's default seccomp profile or on Ubuntu 23.10 and
  later without an AppArmor profile that allows them, the host splits the write root the same way. Existing files
  and subdirectories stay writable, but the command can't create an entry directly in the top level of the workspace
  root or of a write root that contains `.git`. The command can't open `/dev/pts`, so programs that create
  terminals, such as `tmux` or `script`, fail. It can see, but not signal, the user's other processes.
- System calls: seccomp denies `ptrace`, `process_vm_readv` and `process_vm_writev`, `io_uring`, `bpf`,
  `perf_event_open`, `userfaultfd`, the kernel keyring calls (`keyctl`, `add_key`, `request_key`), the `mount`
  family, `kexec`, new user namespaces (`unshare`, `clone` with `CLONE_NEWUSER`, `setns`; `clone3` returns `ENOSYS`
  so C libraries fall back to `clone`) and the `TIOCSTI` and `TIOCLINUX` terminal-injection ioctls. As under
  Seatbelt on macOS, programs that start their own sandbox can't: run Chromium-based browsers with `--no-sandbox`. Below Landlock ABI 3 it also denies
  truncating a path, and below ABI 5 it allows only terminal and file ioctls on devices. From ABI 6, signals reach
  only processes in the same sandbox; below ABI 6 the supervisor described under Grants does this.
- Network: without a network grant the command can create no socket except a Unix stream or seqpacket socket pair,
  and `connect` and `bind` are denied, so the session D-Bus bus, keyring, `gpg-agent` and display sockets are
  unreachable. From Landlock ABI 4, Landlock also denies TCP.
- Grants: `network: "loopback"` and `unix_sockets` start the program under a supervisor, the helper process itself,
  which receives the program's `connect`, `bind` and `listen` calls through seccomp user notification, copies the
  address, checks it and makes the call on the program's socket. Loopback allows TCP to and listening on
  `127.0.0.0/8` and `::1` only; UDP, SCTP, MPTCP and TCP Fast Open sends stay denied. Each granted Unix socket is
  opened once when the command starts, and a connection reaches it only when the path the program names is that same
  socket. A socket in a directory the command can write is refused with `sandbox_unavailable`, unless the command
  can already write everything. Below Landlock ABI 6 every confined command runs under the supervisor, which
  delivers a signal only to a process inside the sandbox. A supervised program keeps its exit status, receives
  signals sent to the helper, and dies with it; background processes it leaves behind end when it exits. Where the
  environment refuses `process_vm_readv` or `pidfd_getfd` (Docker's default seccomp profile, Yama `ptrace_scope` 2
  or 3, or an enclosing sandbox), a command with a socket grant fails with `sandbox_unavailable`.

### The sandbox on Windows

OMD has no Windows release yet; this describes the sandbox of a build from source. The host runs each
sandboxed mod command as `omd-sandbox --policy JSON -- PROGRAM ARGS`, as on Linux. `omd-sandbox` starts the program in a
Windows process container, on a desktop of its own. That needs no administrator and no setup, but Windows 11 24H2 or
later with current updates. Without it the call fails with `sandbox_unavailable: <reason>`. Ending the command ends
everything it started.

- Files: the command can read everything except protected and credential paths, and writes only to its write roots and
  its private `HOME` and temporary folder. The [credential paths](#credential-paths) add Windows' own stores:
  Credential Manager, DPAPI keys, browser profiles, `_netrc`, `.codex` in the home folder even when `CODEX_HOME` points
  elsewhere, and below `AppData` the folders of the GitHub and GitLab tools, Google Cloud, GnuPG, rclone, PostgreSQL,
  MySQL, GitHub Copilot, FileZilla, Slack and Discord, the extension data of VS Code, Cursor, VSCodium and Windsurf, and
  the sign-in files of Composer and Terraform. It can't see the screen, the clipboard or other windows, or use
  Credential Manager, DPAPI or the user's Windows sign-in. It can talk to COM services, but Task Scheduler, WMI,
  background downloads and opening links refuse it, so it can't start programs outside the sandbox. While it runs,
  folders above a path it can't write can't be renamed. In a repository that is a whole drive, such as `D:\`, it writes
  only in the folders that exist when it starts, not in the top folder itself. It can't read a drive without access
  lists, such as a USB stick with FAT32 or exFAT.
- Programs: a program must be an `.exe` or `.com` file; `.cmd` and `.bat` files are refused. `cmd`, `git`, `node`,
  Python and Windows PowerShell work. PowerShell cmdlets that ask WMI, such as `Get-CimInstance`, fail.
  `sh`, `bash` and other programs of Git Bash, MSYS2 and Cygwin don't start inside, so Git hooks and shell aliases don't
  run. Where the repository is read-only, OMD turns hooks, the Git LFS filters and the file system monitor off in the
  command's Git, so `git status` works in repositories that use Git LFS. It can fail in one that requires another
  filter, such as git-crypt.
- Network: without a network grant a program can open sockets and talk to itself, which Python's `asyncio` and local
  test servers need. It reaches no other program, the local network or the internet, and no other program reaches it.
  `network: "loopback"` adds the programs on this computer, in both directions, over TCP and UDP.
- Output: a program that writes an older Windows code page is decoded line by line, so `stdout` and `stderr` are text.
  `stdout_sha256` and `stdout_bytes` describe the bytes it wrote.
- Working folder: its path can have at most 258 characters, a limit Windows sets. A longer one fails with
  `exec_spawn_failed`. Files inside may have longer paths where the program supports them.
- Refused: `unix_sockets` (`exec_socket_unavailable`), `exclusive_workspace` and
  [services](routes.md#service-launch-snapshots) (`service_sandbox_unavailable`).

It's weaker than on macOS and Linux in these ways:

- A command without a network grant can still look up host names, because Windows' own resolver does that for it. A
  hostile command could send out what it read, piece by piece, as names to look up.
- A command without a network grant can connect to a server that another command runs with `network: "loopback"`.
- A command can reach a Unix socket in a folder it can write.
- A command can read part of the registry: the user environment variables saved with `setx` or in System Properties, a
  few of the user's Windows settings, the names of other programs' keys, and the settings for all users in
  `HKLM\SOFTWARE`. Don't keep secrets in user environment variables.
- A protected file stays readable under another name if a hard link to it already existed.
- `NuGet.Config` and PowerShell's command history stay readable.

### Container boundary mode (Linux)

Some disposable containers can't run the sandbox: gVisor-based sandboxes, or kernels without Landlock. When the
container itself is the security boundary, the operator who starts Codex can set
`OMD_SANDBOX_BOUNDARY=container` in its environment. A mod can't set it: names starting with `OMD_` are reserved
for `exec_environment`. In this mode mod commands run without Landlock and the supervisor, so they can write
anywhere the user can, and `network: "loopback"` and `unix_sockets` grant all networking. Commands keep their private
`HOME` and `TMPDIR`, the environment deny list, a seccomp filter that denies the system calls listed above and
sockets without a network grant, and read-only and protected paths in write roots where user namespaces work.
`OMD_SANDBOX` starts with `container-boundary`, and `/status` says mod processes run without OMD confinement. Use it
only in a container you would discard after the session, never on a workstation.

### `exec.run` with `sandbox: "none"`

With the `os` grant, `sandbox: "none"` runs a program listed in `os_access` without the session sandbox.

- `cwd` may be absolute.
- A binary in the repository, a temporary root or another agent-writable path asks on first run and after a hash change; the user can decline
  (`exec_program_declined`). System and Homebrew paths outside those roots do not prompt; see [Authority
  grants](authority-grants.md#os_access-manifest-field).
- A program reached through a symlink outside the [repository](state-and-storage.md#session-directory-and-repository) runs as
  the link, so a version-manager shim such as `node` from mise or Volta runs the version it manages.
- The environment is cleared and then contains `PATH`, the real `HOME`, `USER`, `LOGNAME`, `SHELL`, locale,
  `SSH_AUTH_SOCK` (so `ssh` and `git` over SSH can use the user's SSH agent), a private `TMPDIR`, `TERM=dumb`, the
  declared `exec_environment` names and `env`. No other host credential or Codex variable is passed and no secrets
  API exists.
- Limits, timeouts, cancellation and process-group teardown are unchanged.
- `network`, `unix_sockets`, `guards`, `required_access` and `snapshot` need the sandbox.
- On Linux, with `os_access.network: false`, the program runs under `omd-sandbox` with a seccomp filter that denies
  every socket except Unix sockets, as on macOS. The filter also denies `ptrace`, `io_uring`, `bpf`, `perf_event_open`,
  kernel keyrings and mounting, so debuggers and profilers fail. `no_new_privs` is set, so a setuid program gains no
  privileges.

The child runs as the user: it can read every user-readable file (including secret files such as `~/.ssh` or
`~/.codex/auth.json`), change mod stores and control files and start processes the host does not supervise. The host
cannot undo its effects. See [Protected authority (macOS)](protected-authority.md#what-a-same-user-process-can-do).

### `output_artifact` and `exec.output_page`

With `output_artifact: true`, the host raises the stdout capture to 16 MiB of UTF-8, or to `max_output_bytes` if that
is smaller. The result contains a 4 KiB preview, `{reference, sha256}` in `output_artifact`, `stdout_bytes` and
`stdout_preview_truncated`. Oversize output fails with `exec_output_artifact_limit` without creating an artifact.

`exec.output_page {artifact, cursor?, max_bytes?}` (experimental) reads at most 16 KiB per call with a byte cursor and
returns `{text, cursor, bytes, sha256}`. The host seeks to the cursor and reads only that page, so paging a large
artifact does not reread it. A cursor inside a UTF-8 character or past the end fails with `exec_output_cursor_invalid`,
and a page never splits a character. `cursor` is `null` on the last page.

The artifact is bound to the repository, the current mod source and the thread. Each page is checked against block
hashes recorded when the artifact was written or first verified, so a modified artifact fails with
`exec_output_integrity_failed`. Each repository, source and thread combination has a 64 MiB quota. Large command
output stays outside mod callback receipts, and later callbacks can page it in.

### `exclusive_workspace`

Use `exclusive_workspace` for a command that removes a checkout, so that it fails while another session is using
that checkout. It names an absolute writable checkout. The host locks it before the guards run and keeps the lock
until the command exits.

- It needs sandboxed write mode (`write: true`), and a session of this OMD version must already have enrolled the
  checkout.
- Each local session takes a shared lease on the local roots it selects, including inherited roots and roots it
  selects later.
- Removing a checkout fails closed when its ownership is unavailable or another participating session has a lease on
  it.
- Older OMD versions and other applications don't take part in leasing. Before removing a checkout, get the user's
  explicit confirmation that those applications aren't using it.
- Exclusive ownership is unavailable on non-Unix hosts and on filesystems that can't report creation identity. The
  host uses creation identity so that a new checkout on a reused inode doesn't inherit an older enrollment.

### `guards` for live-workspace writes

For a live-workspace write, `guards` may contain up to four read-only command preconditions: `{program, sha256?,
argv?, cwd?, env?, stdout_sha256}`.

- The host runs them without network, while it holds its per-repository workspace operation lock, and compares their
  full, non-truncated stdout to the expected digest immediately before the write.
- Each guard is limited to 10 s and 1 MiB of output, and its time counts against the write's timeout.
- A failed or changed guard prevents the write.
- Guarded writes cannot target a frozen snapshot.
- Other processes outside the host can still modify the workspace between a guard and the write; commands that
  support their own locking or expected-version options should use them.

### `required_access`

Use `required_access` for commands that change metadata on behalf of selected files, such as staging.

`required_access: {write: [paths]}` checks up to 128 named workspace paths for write permission after the `guards`
commands and before the write, while the host still holds the same workspace operation lock. It requires `write: true`
and cannot target a snapshot. The command itself still runs under the effective filesystem sandbox; the host cannot
infer which files an arbitrary command represents.

### `exec.run` against a snapshot

`exec.run` accepts `snapshot` (from [`workspace.snapshot`](workspace-files.md#snapshots-workspacesnapshot)) to run
against a private copy of frozen input. Normal command, filesystem and
cancellation permissions still apply. It may create build artifacts, but changing captured source rejects the
result.

- The result includes `candidate_sha256` and host-recorded `evidence`.
- Submit that reference with [`receipts.submit`](contracts.md#receiptssubmit) `{execution: true, ...}` for a `host`
  producer; the host verifies ownership, candidate, reference and outcome.
- A successful receipt requires exit zero, no signal or timeout, and untruncated output.
- Each mod generation and thread keeps at most 64 execution records, the host at most 256.
- The record includes the [`environment.set`](authority-grants.md#environmentset) overrides and explicit per-call
  values used by that execution, captured once before
  launch. Secret-like values are represented by hashes rather than plaintext; reproducing those runs requires the
  same secrets.

## See also

- [Use a host integration from a mod](../../docs/mod-authors/use-a-host-integration.md): read the variables an
  integration such as herdr or Neovim sets, then run its binary and socket.
- [Packaging](packaging.md) for package assets that a mod can pass to a sandboxed command.
