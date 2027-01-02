# Develop on Windows

OMD has no installer for Windows yet, but it runs there from a build of this repository, with mods and the programs
they start in sandboxes. This page shows how to build, run and test it on Windows 11. For the rest of the workflow,
follow [CONTRIBUTING.md](../../CONTRIBUTING.md) and the [runtime guide](runtime.md).

## Set up

You need 64-bit Windows 11 24H2 or later with current updates, because OMD starts programs in its process containers.
Install Git, Python 3.12 or later, [rustup](https://rustup.rs), [mise](https://mise.jdx.dev) and the Visual Studio 2022
Build Tools with the C++ workload. Allow 20 GB for a build target.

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

## Build and run

Give the build a Codex home of its own, so your installed Codex keeps its settings and sessions. Then build it and
start it on this checkout's mods:

```powershell
$env:CODEX_HOME = "D:\omd-work\try"
New-Item -ItemType Directory -Force $env:CODEX_HOME
mise run dev:run win
```

The first build takes an hour or more, later ones up to 20 minutes. Codex then asks you to sign in, because the new
home is empty. The status line shows how many mods are on, and an edit to a mod reloads at the next turn.
[Run your checkout](runtime.md#run-your-checkout) describes the options.

To work in another folder, build once with `mise run dev:build win` and start
`D:\omd-work\omd-bwin\target\debug\codex.exe` there. Mods run only when `OMD_MODE` is `omd` and `OMD_MOD_STORE` names
a store; without them it behaves like Codex without OMD.

Close every session before you build again: Windows can't replace a program that is running.

## Test

Edit Rust in `D:\omd-work\omd-bwin\codex\codex-rs`, then check one crate at a time:

```powershell
mise run dev:check win codex-omd
mise run check:changed
```

Test the mod host with a Cargo command, which also builds the runner and the sandbox helper:

```powershell
mise exec -- python .github/scripts/build.py cargo win D:/omd-work/omd.log nextest run --locked `
  -p codex-omd -p codex-omd-runner -p codex-omd-sandbox
```

Run the mod tests and the Python tests with the programs you built:

```powershell
mise run dev:mods win
mise run mods:test
mise exec -- python -m unittest discover -s tests
```

Tests of the installer, profiles and Unix terminals are skipped on Windows. The Python tests read your user folder; set
`USERPROFILE` to an empty folder first to keep yours out of them, and `RUSTUP_HOME` to where Rust is installed.

Write native edits back with `mise exec -- python .github/scripts/build.py sync win`.

## Change the port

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

### How commands are confined

`omd-sandbox` starts the programs mods run in a process container, through Microsoft's `mxc-sdk`. It reads the policy
the Linux helper reads, so the host builds one policy for both. [The sandbox on
Windows](../../mods/reference/running-commands.md#the-sandbox-on-windows) lists its limits. The code is in
`runtime/omd/sandbox/src/container.rs`.

The container alone would share the user's desktop and could ask Windows to start a program outside it. So
`desktop.rs` moves `omd-sandbox` to a desktop of its own first, and `stage.rs` runs inside the container and starts the
program there with fewer rights: a low-privilege token that Windows' COM services refuse.

- Only `omd-sandbox` links `mxc-sdk`. `build.py` sets `MXC_TELEMETRY_COMPONENT_PATH` to an empty value, which builds that
  library without Microsoft's telemetry.
- Mods never get a program that would run unconfined: a missing or failed sandbox is an error.
- In OMD mode Codex's own commands always use the same containers, whatever `windows.sandbox` in `config.toml` says, and
  Codex's `elevated` sandbox setup refuses to start. It changes accounts and firewall rules for the whole computer.

### What doesn't work on Windows

- Services, sidecars, credential gateways, stored sessions, `unix_sockets` and `exclusive_workspace` are refused.
- `terminal.open` for files and links, `sessions.ports` and the persistent Python and JavaScript kernels of code mode are
  refused.
- The installer, install profiles, launchers and updates aren't ported.
- A working folder path can have at most 258 characters. Files below it can be longer.
- Batch files (`.cmd`, `.bat`) and Git Bash programs don't start in the sandbox. Mods that need `sh` don't work.
- `omd_monitor` doesn't find the GitHub CLI, and `omd_preview` doesn't recognize paths written with `\`.
