# Develop on Windows

OMD doesn't run on Windows yet. This page sets up a Windows 11 checkout for porting it and lists what is left. The
mod host, `codex-omd`, builds, passes its tests and runs mods in a sandbox; the app around it doesn't compile. For
the rest of the workflow, follow [CONTRIBUTING.md](../../CONTRIBUTING.md) and the
[runtime guide](runtime.md).

## Set up

You need Git, Python 3.12 or later, [rustup](https://rustup.rs), [mise](https://mise.jdx.dev) and the Visual Studio
2022 Build Tools with the C++ workload. Allow 20 GB for a build target.

1. Clone the repository. Git for Windows' default settings work: `.gitattributes` keeps line endings exact, and the
   scratch tree has its own Git settings.

   ```powershell
   git clone https://github.com/dzkchen/oh-my-diff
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
   ```

   `CARGO_HOME` must be this short: V8's vendored files pass the 260-character path limit under
   `C:\Users\NAME\.cargo`.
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

Test the mod host with a Cargo command, which also builds the runner:

```powershell
mise exec -- python .github/scripts/build.py cargo win D:/omd-work/omd.log nextest run --locked -p codex-omd
```

Write native edits back with `mise exec -- python .github/scripts/build.py sync win`.

### Where Windows code goes

Everything that differs between systems in `codex-omd` is behind `platform.rs`: `platform/unix.rs` and
`platform/windows.rs` offer the same functions for private files, folder handles, path checks and child processes. Call
those from the rest of the crate and keep `cfg(windows)` out of it where you can.

- Compare and check paths after `canonical`, which returns the name Windows stores, always as `C:\folder`. A folder has
  other names too: 8.3 short names, other letter case, junctions and `\\?\` forms.
- Never open a path a mod or repository gave before `canonical` accepted it. Only opening `\\server\share` already sends
  the user's sign-in there, so `canonical` refuses everything that isn't on a local drive. Where a path is opened without
  it, call `stays_local` first.
- Keep names that are stored, hashed or given to mods with `/`, as on macOS and Linux.
- Link folders with junctions in tests (`tests/support/files.rs`). Symbolic links need a privilege most users don't have.

### How mods are confined

A runner starts in an app container without capabilities, in a job that ends with the host, limits its memory and allows
no children. Its token is also write-restricted, because Windows leaves a few folders and registry keys writable to every
container, and because runners could otherwise share named pipes and memory. The host reads the started process's token
before it sends any mod code and refuses to run mods if any part is missing. The code is in
`platform/windows/process/container.rs`, and `omd-runner`'s debug-only `probe` tries the escapes its tests expect to
fail. Windows creates one app container profile, `ohmydiff.runner`, for each user.

Never add a way to run mods without it: they are untrusted code, and running them unconfined drops the boundary
described in [Trust and permissions](../trust-and-permissions.md).

### What is left

`codex-core` and `codex-tui` depend on `codex-omd`, so port in this order:

| Step | Crate | Replace |
| --- | --- | --- |
| 1 | `codex-omd-extension` | `waitid` in `managed_process.rs`, `/dev/urandom` in `credential_gateway.rs` and the Unix program paths in `execution.rs` |
| 2 | `codex-tui` | Mod terminals in `mod_pty.rs` and the terminal handling in `app/mod_surface.rs` |
| 3 | All | A sandbox for the programs mods start. Until there is one, `exec.run` refuses with `exec_sandbox_unavailable`, except for programs a mod may run unsandboxed with network access |
| 4 | Scripts | The installer and `scripts/profiles.py`, which use `fcntl`, user ids, symlinks and shell launchers |

`mise run dev:run win` starts working after step 2.
