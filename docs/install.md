# Install Oh My Diff

Install Oh My Diff (OMD) with the command below, then run `codex`. This guide also covers updates, install profiles
and removal. For errors, see [troubleshooting](troubleshooting.md).

## Before you begin

- An Apple Silicon Mac, or 64-bit Linux (x86_64 or aarch64). [Linux](#linux) lists what Linux needs. The installer
  refuses Intel Macs and other platforms.
- Codex 0.175 (any 0.175.x). Don't update Codex until OMD supports the new version.
- Python 3.12 or later. On a Mac it must be a native arm64 Python: macOS ships 3.9, and the installer skips it and any
  Intel (Rosetta) Python.
- Kitty, Ghostty, WezTerm or Orca's terminal. Other terminals aren't tested ([Support](support.md#terminals)).

If Codex is missing or on another version, the installer stops before installing anything (it leaves only an empty
`~/.local/share/oh-my-diff/.install.lock`) and prints the command that installs the right one. Installing Codex with npm needs Node and npm:

```sh
npm install -g @openai/codex@0.175
```

Homebrew's Codex (`brew install --cask codex`) works too while its version is 0.175.x. A Codex in `~/.local/bin`
works as well when none is on your `PATH`: the installer moves it to `codex.before-omd` and `omd uninstall` puts it back.

If your Python is older than 3.12, install a newer one:

```sh
brew install python@3.12
```

On Linux, Ubuntu 22.04 and Debian 12 ship no Python 3.12 package. Use `mise use -g python@3.12` or
`uv python install 3.12`, which put `python3.12` on your `PATH`, or `sudo dnf install python3.12` on Fedora and RHEL 9.
Set `OMD_PYTHON` to choose a particular interpreter.

Some mods and the mod author tools also need Node. [Support](support.md) lists which versions.

## Choose an install profile

An install profile sets which mods the installer adds. There are two:

- OMD+ (`--profile full`) is OMD plus the [included mods](collection.md). Some start on, and you turn on the rest
  with `/mods`.
- OMD Core (`--profile platform`) is only the mod host, the part of OMD that loads mods. You get the `/mods` screen,
  update notices and the OMD logo. Choose it to add only the mods you pick, or to write your own.

## Install

For OMD+:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/dzkchen/oh-my-diff/releases/latest/download/install.sh | sh -s -- --profile full
```

For OMD Core, use `--profile platform` instead. The [installer options](commands.md#installer-installsh) choose the
release channel, the install folders and the Codex executable.

The installer checks the release signature and checksum and puts commands in `~/.local/bin`. Updates check the same
signature and checksum. Both preserve your Codex sign-in, sessions and settings.

If you run `omd-package plugins`, it adds a `[marketplaces.oh-my-diff]` table to `~/.codex/config.toml`.
`omd uninstall` removes that table.

OMD adds two kinds of extension to Codex. Mods change the `codex` interface and behavior, and you manage them with
`/mods` and `omd`. Plugins are ordinary Codex plugins of skills and tools that you add with `codex plugin add`; OMD+
ships one ([plugins](../plugins/README.md)).

If OMD's `codex` isn't the first one on your `PATH`, the installer asks once whether to put `~/.local/bin` first in
your shell's startup file (`~/.zshrc`, `~/.bash_profile` or `~/.config/fish/config.fish`). It adds a block between
`# >>> oh my diff >>>` and `# <<< oh my diff <<<`, which `omd uninstall` removes. Answer `n`, or install without a
terminal, and it prints the line to add instead.

On Linux, the installer uses the XDG base directories instead of fixed folders. It keeps OMD in
`$XDG_DATA_HOME/oh-my-diff` (default `~/.local/share/oh-my-diff`), puts commands in `$XDG_BIN_HOME` (default
`~/.local/bin`) and unpacks downloads under `$XDG_CACHE_HOME/oh-my-diff` (default `~/.cache/oh-my-diff`). It
adds the `PATH` block to `~/.bashrc`, `~/.zshrc` or `$XDG_CONFIG_HOME/fish/conf.d/oh-my-diff.fish` (default
`~/.config/fish/conf.d/oh-my-diff.fish`), and `omd uninstall` deletes that fish file. A relative XDG value is ignored.
`CODEX_HOME` stays `~/.codex`, and `--root` and `--bin-dir` still override these folders.

On Linux, the installer also checks the machine before it downloads anything. It needs `ssh-keygen` to verify the
release signature and prints your distribution's command for the OpenSSH client (such as `sudo apt install
openssh-client`) when it is missing. It also needs a kernel with Landlock (Linux 5.13 or later, with `landlock` in
the kernel's `lsm=` list) and seccomp user notification (Linux 5.0 or later) for the sandbox that runs mod commands.
When either is missing, the installer stops and says how to turn it on, for example which `lsm=` value to add and
that you must reboot. When unprivileged user namespaces are blocked, as under Docker's default seccomp profile or by
`kernel.apparmor_restrict_unprivileged_userns=1` on Ubuntu 23.10 and later, the installer only warns: the sandbox uses
a weaker layer, and the warning names the setting that turns user namespaces on. A Linux release publishes its own
signed manifest, `omd-release-TARGET.json`, beside the archive for that target.

On Ubuntu 23.10 and later, `kernel.apparmor_restrict_unprivileged_userns=1` denies user namespaces to any program
without an AppArmor profile that grants `userns,`. To let only Oh My Diff's sandbox helper (`omd-sandbox`) create them,
as Ubuntu does for `bwrap`, run:

```sh
omd-package sandbox enable-namespaces
```

It is optional and changes the system, so it prints the profile and the exact commands first and asks before it runs
them with `sudo` (`--yes` skips the question). It copies `omd-sandbox` to the root-owned
`/usr/local/libexec/oh-my-diff/omd-sandbox`, writes `/etc/apparmor.d/oh-my-diff-sandbox`, which attaches only to that
copy, and loads the profile with `apparmor_parser -r`. It stops without changing anything when that setting isn't 1, and removes
what it added if `apparmor_parser` fails. The profile doesn't attach to anything in your OMD folder, so a
program running as you can't gain user namespaces by writing a binary there. Oh My Diff uses the system copy while it is
byte-identical to the helper of the installed release. The copy and the profile are machine-wide: every user's Oh My
Diff uses them while their helper matches. After an update changes the helper, run the command again to refresh the
copy; `omd update` in a terminal offers to run it, the installer and other updates print a note when the copy differs,
and until then the sandbox uses its weaker layer. `omd-package sandbox disable-namespaces` unloads and deletes the
profile and the copy. `omd doctor` reports whether the restriction is set, whether the profile is installed and
whether the copy matches this installation. `omd uninstall` removes the profile and the copy with the last installation when the copy is this
installation's helper and `sudo` works without a prompt; otherwise it prints the commands to run.

To check it worked, run:

```sh
omd update status
```

It prints one summary line like this one (`--json` prints the details as JSON instead):

```text
Oh My Diff VERSION (OMD+), stable channel, daily checks: not checked yet
```

The line names the installed version, the install profile, the release channel and the check cadence. It ends with
`up to date`, `not checked yet`, `the last check failed: ERROR`, `first-party mod updates are available`,
`VERSION can't be installed: REASON`, `rolled back from VERSION`, `update checks off`, or the version you can update
to. A pinned install adds `, pinned to VERSION`. If the installed
release was withdrawn, it adds `VERSION was withdrawn` and, when one helps, the command to run: `omd update` or `omd update rollback`.

Then open a new terminal, run `codex` in any folder and type `/mods`. The `/mods` screen lists your installed mods and
which ones are on. Esc closes it; if you typed a search, the first Esc clears the search.

## Linux

OMD ships static binaries for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, and the install command
above works on Linux as it does on macOS. Until the first stable release with Linux packages is out, install a
nightly instead: take `install.sh` from the newest nightly on the
[releases page](https://github.com/dzkchen/oh-my-diff/releases) and add `--channel nightly`. Once a stable release has
Linux packages, switch back to the stable channel with `/update` (see [the update settings](#update)).

The
[compatibility matrix](../mods/conformance/COMPATIBILITY.md#linux-environments-tested) lists the kernels,
distributions and containers that were tested, and what wasn't.

Linux needs:

- Linux 5.13 or later with `landlock` in the kernel's `lsm=` list, for Landlock.
- seccomp user notification (Linux 5.0 or later).
- `ssh-keygen` from the OpenSSH client, to verify the release signature.
- Python 3.12 or later.
- On Windows, WSL 2: WSL 1 has no Linux kernel. If Landlock is off there, add `kernelCommandLine = lsm=landlock,...` under
  `[wsl2]` in `%UserProfile%\.wslconfig` and run `wsl --shutdown`; the installer prints the exact line.
- Optionally `bubblewrap` (`bwrap`) on `PATH`. Codex sandboxes its own shell commands with it; without it, `codex` starts
  with a warning and uses its bundled copy.

To check a machine, run `omd doctor` (`omd-package doctor`). Its `sandbox` line prints what `omd-sandbox --status`
reports: the sandbox layers this machine supports. On Ubuntu its `namespaces` line says whether AppArmor restricts
user namespaces. In `codex`, `/status` shows the layers too.

The sandbox that runs mod commands gives each environment one of three layers:

- Full: Landlock, seccomp, and private mounts, terminals and processes (its own process namespace and `/proc`). It
  needs unprivileged user namespaces.
- Mounts only: Landlock, seccomp, and private mounts and terminals, but the command can see the user's other
  processes. Containers that mask `/proc` get this layer.
- Fallback: Landlock and seccomp without user namespaces. Docker's default seccomp profile gives this layer, and so
  does Ubuntu 23.10 and later (`kernel.apparmor_restrict_unprivileged_userns=1`) unless
  `omd-package sandbox enable-namespaces` installed the AppArmor profile and the root-owned helper copy above. The
  command can't create entries at the top of the workspace, can't open terminals, and can see the user's other
  processes.

`network: "loopback"` and `unix_sockets` grants need `process_vm_readv` and `pidfd_getfd`. Under Docker's default
seccomp profile, Yama `ptrace_scope` 2 or 3, or inside another sandbox, a command with such a grant fails instead of
running with less confinement.

In a disposable container that can't run the sandbox, such as one under gVisor or on a kernel without Landlock, the
operator can turn the sandbox's confinement off. See
[Container boundary mode](../mods/reference/running-commands.md#container-boundary-mode-linux).

Some mods have limits on Linux; the [included mods](collection.md) page and each mod's README name them.

## Update

```sh
omd update            # install the newest release, or the newest first-party mod updates
omd update rollback   # undo the last update
omd update enable     # install updates automatically
```

The new release installs beside the one you're running: new `codex` starts use it, and sessions that are already
open keep their version until they restart. The release is installed and new sessions use it even while other
sessions are open, but its first-party mod changes apply to your mod store at the first `codex` start with no other
OMD session open; until then the new release runs the mods you already have, and `omd-package status` says the
changes are waiting. A release that changes the mod API, and first-party mod updates, wait for your next `codex`
start with no other OMD session open. The update keeps your mods, settings and sign-in. After the update, `omd update`, the next `codex` start and `/update` report retired mods, new defaults left
off for your install, and permissions that first-party mods gained.

**Upgrading from 1.5.5 or earlier with the optional authority broker or administrator policy.**
The update proceeds and OMD uses local, same-user grants and credentials immediately. The new host ignores the old
administrator policy. Mod credentials held by the broker need to be enrolled again. The update leaves privileged
macOS services and policy files in place for an administrator to retire.

To retire the broker before updating, run `omd-package broker uninstall` from the old installation. This needs administrator approval,
stops both broker services, restores the previous sleep setting if necessary, and removes broker-held credentials.
To also delete the administrator policy and its backup, use `omd-package broker uninstall --purge`. Save any policy
you intend to keep first. If you have already updated, the previous installation is normally still available
at `~/.local/share/oh-my-diff/previous/bin/omd-package`. Run the same cleanup command with that executable.
If your installation root is elsewhere, use its `previous/bin/omd-package`. If a later update has replaced that
generation and the broker is still deployed, its installed management tool can perform the same cleanup:

```sh
/usr/bin/python3 -I "/Library/Application Support/OhMyDiff/tools/authority_broker.py" uninstall
```

Append `--purge` to that command to remove the policy files too. If you installed only a policy and the old
management tool is gone, an administrator can archive or delete `policy.json` and `policy.json.previous` from
`/Library/Application Support/OhMyDiff/`.

If an enabled mod doesn't support the new mod API, `omd update` asks before updating. Pass `--yes` to update anyway.
If the release can't be installed, for example because your Codex version differs or its executable fails,
`omd update` exits with an error that names the reason.

`omd update` (every action), `omd uninstall` and the installer's `status` print text; add `--json` for JSON.

When an OMD+ release moves a mod it came with to experimental, the update turns that mod off once and leaves it
installed. Turn it back on in `/mods` if you want it; later updates leave it as you set it. Mods you installed
yourself are never turned off.

A release or a first-party mod update also updates the first-party mods you installed from the catalog, with
`omd install ID` or from the Available group in `/mods`, and leaves each on or off as it was. A mod that asks for a
new permission or changes how it stores its data isn't updated. The update names it, and `omd mods update ID` shows
what changes before you approve it. `omd update rollback` moves the updated mods back to the versions of the release it
restores.

Between releases, OMD can publish first-party mod fixes separately. These updates keep your OMD version and leave
each mod on or off as it was. They can also bring new mods and refresh the mod directory; a new mod stays off until
you install it with `omd install ID` or from Available in `/mods`. A mod in the update that your OMD version can't
load is left out and waits for the next release. `omd update` installs them when no newer release is out; `/update`
also offers them. Automatic updates download them in the background and apply them when no other OMD session is open.

A version pin disables these mod updates. `omd update rollback` undoes the last update. A first-party mod that needs
a newer OMD waits for the next release.

To change how updates work, such as the release channel, the check cadence or a version pin, use `/update` in
`codex` or the [`omd update` commands](commands.md#omd-itself).

## Switch install profile

Rerun the install command with the other `--profile`. Each install profile keeps its own mod choices. A profile you
install for the first time starts with your update settings (checks, cadence, channel, pin and automatic updates).
`omd-package activate` doesn't switch profiles; it only turns the installed profile's mods back on after `direct`.

If a mod breaks `codex`, switch to [`direct`](glossary.md#oh-my-diff-and-its-install-profiles), which runs plain
Codex with no mods:

```sh
omd-package activate direct
```

[Troubleshooting](troubleshooting.md#a-mod-breaks-codex) lists the other ways to turn off a broken mod.

## Uninstall

```sh
omd uninstall           # remove OMD and keep your mod settings, data and saved sign-ins
omd uninstall --purge   # also remove OMD's mod data and saved sign-ins
```

Both keep your Codex settings, accounts and sessions, and put back a `codex` the installer renamed.

### What uninstall removes and keeps

`omd uninstall` removes OMD, its release and catalog caches, its Codex plugins and the `PATH` block it added, and puts
back any command in `~/.local/bin` that the installer renamed to `NAME.before-omd`. OMD mod settings, data and saved
sign-ins stay in `~/.local/share/oh-my-diff/stores`.

`--purge` also removes both install profiles' stores. Shared Codex data and mods' source folders outside the install
root stay. OMD's named Claude accounts are signed out with `claude auth logout` before their directories and Keychain
items are removed; your shared/default Claude Code login stays. Keep the Claude CLI installed until this finishes.
If sign-out fails, purge stops and keeps the account directories for retry. Cursor's private agent data and cache
under `omd-cursor-UID` in the system temp directory (`/private/tmp` on macOS) are removed too.

An empty `releases` folder and the installer coordination lock can remain; keeping the lock prevents an
already waiting installer from racing another installation.

### If uninstall stops

If the `omd` command is gone, run OMD's management script directly. It also takes `status` and `rollback`:

```sh
sh ~/.local/share/oh-my-diff/current/prefix/management/install.sh uninstall
```

Uninstall ignores a `.DS_Store` file or a `__pycache__` folder in the install. Any other file you added under it stops
the uninstall, and the error names each one; move it and retry.

If this Mac previously used a 1.5.5 or earlier broker or administrator policy, follow the
[manual cleanup instructions under Update](#update) to retire it.

## Repair a damaged install

A damaged install is a `current` link that points nowhere, a missing `receipt.json`, or an installed file that no
longer matches the release. `omd update` and `omd update rollback` stop with an error, and the installer's `status`
(`sh ~/.local/share/oh-my-diff/current/prefix/management/install.sh status`) names the damage instead of failing. Other
errors, such as a mod store that no longer matches the installation, stop the installer without offering to replace
or remove anything. To repair:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/dzkchen/oh-my-diff/releases/latest/download/install.sh | sh -s -- --profile full
```

The installer shows the damage and asks `Replace it anyway? [y/N]`. Without a terminal, add `--yes`. To remove the
install instead, pipe the same script with `uninstall` in place of `--profile full`; it asks `Remove it anyway?`, and
`--yes` answers it. If the receipt is gone and you installed with `--bin-dir`, the installer finds that folder in the
previous release's receipt or the update state; when neither names it, it asks you to pass `--bin-dir` again. Removing
a damaged install skips the package's own cleanup: it puts back renamed commands and your stock `codex`, removes
the `PATH` block and deletes the releases, but run `codex plugin marketplace remove oh-my-diff` yourself if `codex plugin list` still
shows OMD plugins.

To build OMD from source, see [CONTRIBUTING.md](../CONTRIBUTING.md).

## Next steps

- See what's in OMD+: [included mods](collection.md).
- Install and turn on more mods: [Manage mods](manage-mods.md).
- Use Claude, Cursor or an API key: [use other providers](use-other-providers.md).
- Use OMD's mods in T3 Code: [use OMD with T3 Code](use-with-t3-code.md).
