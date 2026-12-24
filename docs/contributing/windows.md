# Develop on Windows

OMD doesn't run on Windows yet. This page sets up a Windows 11 checkout for porting it and lists what the port has
to replace. The portable checks pass and `omd-runner` builds and runs mods; `codex-omd`, the mod host, doesn't
compile. For the rest of the workflow, follow [CONTRIBUTING.md](../../CONTRIBUTING.md) and the
[runtime guide](runtime.md).

## Set up

You need Git, Python 3.12 or later, [rustup](https://rustup.rs), [mise](https://mise.jdx.dev) and the Visual Studio
2022 Build Tools with the C++ workload. Allow 20 GB for a build target.

1. Clone without line-ending conversion. The patch and lock checks compare exact bytes, so CRLF files fail them:

   ```powershell
   git clone -c core.autocrlf=false -c core.longpaths=true https://github.com/dzkchen/oh-my-diff
   ```

2. Python for Windows has no `python3` command, and the `python3` in `WindowsApps` only opens the Store. From the
   checkout, add one for the mise tasks:

   ```powershell
   New-Item -ItemType Directory -Force .omd\bin
   Set-Content -Encoding ascii .omd\bin\python3.cmd '@python %*'
   ```

3. Create `mise.local.toml`, which Git ignores. Choose a short work root on a drive with space:

   ```toml
   [tools]
   pnpm = "11.14.0"

   [env]
   _.path = ["{{config_root}}/.omd/bin"]
   OMD_WORK_ROOT = "D:/omd-work"
   CARGO_HOME = "D:/cargo"
   CARGO_BUILD_JOBS = "6"
   AWS_LC_SYS_PREBUILT_NASM = "1"
   GIT_CONFIG_COUNT = "2"
   GIT_CONFIG_KEY_0 = "core.autocrlf"
   GIT_CONFIG_VALUE_0 = "false"
   GIT_CONFIG_KEY_1 = "core.longpaths"
   GIT_CONFIG_VALUE_1 = "true"
   ```

   The `GIT_CONFIG_*` values apply the Git settings to the scratch tree too. `CARGO_HOME` must be this short: Cargo
   ignores those values, and V8's vendored files pass the 260-character path limit under `C:\Users\NAME\.cargo`.
   `AWS_LC_SYS_PREBUILT_NASM` uses the assembly objects `aws-lc-sys` ships, so you don't need NASM. Use the pnpm
   version in `mods/package.json`.

4. Install the tools and prepare a scratch tree:

   ```powershell
   mise trust
   mise install
   mise exec -- pnpm --dir mods install --frozen-lockfile
   mise run dev:setup win
   ```

The first Cargo command downloads V8's Git submodules, more than 1 GB, before it compiles anything.

The scratch tree's `mods` is a junction to your checkout. Before you delete a tree, remove the junction with
`cmd /c rmdir D:\omd-work\omd-bwin\codex\mods`, so a recursive delete can't follow it.

## Work on the port

Edit Rust in `D:\omd-work\omd-bwin\codex\codex-rs`, then check one crate at a time:

```powershell
mise run dev:check win codex-omd
mise run check:changed
```

The runner doesn't depend on the host, so you can build it now:

```powershell
mise exec -- python .github/scripts/build.py cargo win D:/omd-work/runner.log build --locked -p codex-omd-runner --bin omd-runner
```

`mise run dev:mods win` and `mise run dev:run win` start working as the crates below compile. Don't run
`mise run mods:test` yet: `tests/mod_runner.mjs` starts the runner through `mkfifo` and `sh`, so the suite hangs. Write
native edits back with `mise exec -- python .github/scripts/build.py sync win`.

`codex-core` and `codex-tui` depend on `codex-omd`, so the app can't build until that crate does. Port in this order:

| Step | Crate | Replace |
| --- | --- | --- |
| 1 | `codex-omd` | Private files and directories (`mode`, `O_NOFOLLOW`, owner checks), `flock`, `renameat` and directory handles from `rustix`, in `workspace.rs`, `workspace_lease.rs`, `data_store.rs` and `mods/store.rs` |
| 2 | `codex-omd` | Child processes: `posix_spawn`, `setsid`, process-group kills and `waitpid` in `host.rs`; `UnixStream` wakeups, `poll` and the memory watchdog in `mods/process.rs`. A job object covers group kills and memory limits |
| 3 | Tests | `mkfifo`, `sh` and `flock` in `tests/mod_runner.mjs`, so the mod tests can use the Windows runner |
| 4 | `codex-omd-extension` | `waitid` in `managed_process.rs`, `/dev/urandom` in `credential_gateway.rs` and the Unix program paths in `execution.rs` |
| 5 | All | The mod sandbox. `sandboxed` in `mods/process.rs` refuses every platform but macOS and Linux. Upstream's `windows-sandbox-rs` and `sandboxing/src/windows.rs` are the starting point |
| 6 | Scripts | The installer and `scripts/profiles.py`, which use `fcntl`, user ids, symlinks and shell launchers |

Keep step 5's refusal until a Windows sandbox exists: mods are untrusted code, and running them without one drops the
boundary described in [Trust and permissions](../trust-and-permissions.md).
