# Troubleshooting

Find your error in the tables below. If a mod prevents `codex` from starting, [turn it off from a shell](#a-mod-breaks-codex).

## Installer messages

| Message | Cause | Fix |
| --- | --- | --- |
| `Python 3.12 or newer is required` | macOS ships Python 3.9, and the installer skips Intel (Rosetta) Pythons | Install an arm64 Python 3.12 or later (`brew install python@3.12`) and rerun. |
| `Python 3.12 or newer is required; install it with 'mise use -g python@3.12' or 'uv python install 3.12'` | Linux: Ubuntu 22.04 ships 3.10 and Debian 12 ships 3.11, and neither carries a 3.12 package | Run `mise use -g python@3.12` or `uv python install 3.12` (Fedora and RHEL 9: `sudo dnf install python3.12`), or set `OMD_PYTHON` to a Python 3.12 or newer, and rerun. |
| `ssh-keygen is missing, and Oh My Diff needs it to verify the release signature` | Linux: no OpenSSH client is installed, or the only `ssh-keygen` on your `PATH` isn't owned by root | Run the install command it prints (such as `sudo apt install openssh-client`), then rerun. |
| `Landlock is missing` | Linux: the kernel is older than 5.13 or built without Landlock, or this is WSL 1 | Install a newer kernel and reboot. On WSL, run `wsl --update` (or `wsl --set-version DISTRO 2` on WSL 1) from Windows. |
| `Landlock is built into Linux ... but turned off` | Linux: `landlock` isn't in the kernel's `lsm=` list | Add the `lsm=` value it prints to your boot loader's kernel command line and reboot. On WSL, add it as `kernelCommandLine` under `[wsl2]` in `%UserProfile%\.wslconfig` and run `wsl --shutdown`. |
| `Landlock is blocked here` | Linux: a container's seccomp profile hides Landlock | Run the installer on the host, or allow `landlock_create_ruleset`, `landlock_add_rule` and `landlock_restrict_self` in the container's seccomp profile. |
| `seccomp user notification is unavailable` | Linux: the kernel is older than 5.0, or a container's seccomp profile blocks it | Run the installer on the host, or allow the `seccomp` system call in the container's seccomp profile. |
| `Unprivileged user namespaces don't work here, so the sandbox falls back to a weaker layer` | Linux, a warning: AppArmor (Ubuntu 23.10 and later), a sysctl or a container's seccomp profile blocks user namespaces | Run the command it names, such as `omd-package sandbox enable-namespaces`. See [Linux](install.md#linux). |
| `The system copy of the sandbox helper is out of date` | Linux: an update changed the sandbox helper, and the root-owned copy still holds the old one | Run `omd-package sandbox enable-namespaces` to refresh it. |
| `Oh My Diff supports Apple Silicon macOS and 64-bit Linux (x86_64 or aarch64)` | Another platform, such as an Intel Mac | OMD doesn't run there. See [support](support.md#platforms). |
| `upstream Codex 0.180.x is required` | Your Codex is another version, such as a newer Homebrew Codex | Run `npm install -g @openai/codex@0.180` (it needs Node and npm), or pass `--upstream /path/to/codex` for a 0.180.x Codex. |
| `An upstream Codex 0.180.x executable is required` | The installer found no `codex` on your `PATH` | Run `npm install -g @openai/codex@0.180`, or pass `--upstream /path/to/codex`. |
| `--version failed: env: node: No such file or directory` | Your Codex is the npm one, and `node` isn't on your `PATH` | Put `node` on your `PATH` and rerun the command. `omd update` reports this as `VERSION can't be installed` and exits with an error. |
| `is the OMD launcher` | The Codex you named is OMD itself | Pass the path of your upstream Codex with `--upstream`. |
| `Damaged install`, `installation is damaged` | The `current` link points nowhere, `receipt.json` is missing, or an installed file changed | See [repair a damaged install](install.md#repair-a-damaged-install). |
| `installation prefix contains unmanaged files` | A file you added sits in the install; `.DS_Store` and `__pycache__` don't count | The error lists each path. Move it and rerun `omd uninstall`. |
| `Python could not verify GitHub's certificate` | Python from python.org has no CA certificates until you install them | Run `Install Certificates.command` in its `/Applications/Python 3.x` folder, or use Homebrew's Python, then rerun. |
| `No terminal is available` | The installer can't ask which profile you want | Add `--profile full` or `--profile platform`. |

## Check the install

`omd doctor` runs `codex doctor`, then checks OMD itself and names one fix for each problem it finds. Add `--json`
for scripts.

## `codex` still starts plain Codex

If the installer printed `codex on your PATH is ..., not OMD's` or `OMD isn't on your PATH`, you answered `n` to its
`PATH` question or installed without a terminal. Add the line it printed to the end of `~/.zshrc` (bash:
`~/.bash_profile`, fish: `~/.config/fish/config.fish`), or rerun the installer and answer `y`, then open a new
terminal. The line doesn't work in `~/.zshenv`, because macOS and Homebrew reorder `PATH` after that file runs.

If the line is already there, your shell cached the old `codex`. Run `hash -r` or open a new terminal.

## A mod breaks `codex`

Try these in order. All three work from any shell, even when `codex` won't start. If `codex` starts but `/mods` is
broken, use the controls in `/omd`.

1. Turn the mod off. Its data is kept.

   ```sh
   omd mods disable ID
   ```

2. Turn it off and block this version. Turning it on or reinstalling it is refused until you run
   `omd mods unblock ID`.

   ```sh
   omd mods quarantine ID "reason"
   ```

3. Switch to [`direct`](glossary.md#oh-my-diff-and-its-install-profiles), which runs no mods at all:

   ```sh
   omd-package activate direct
   ```

   `omd-package activate full` (OMD+) or `omd-package activate platform` (OMD Core) brings the mods back.

OMD also turns a mod off by itself when five calls into its code (callbacks) fail in a row
([fault limit](../mods/reference/host-model.md#fault-limit)).

### Repair the mod store directly

[`omd-mod`](glossary.md#commands) works on the mod store without running any mod. Replace `STORE` with
your install profile's store path, listed under [`omd-mod` in Commands](commands.md#omd-mod). Use `package-disable`
with the id of a mod you installed with `omd install`. Use `disable` with the folder of a mod that came with your
install profile, `STORE/sources/ID`.

```sh
omd-mod selection-status STORE         # list what's selected, without running mods
omd-mod package-disable STORE ID       # turn off a mod you installed with omd install
omd-mod disable STORE PACKAGE          # turn off a mod by its folder; PACKAGE is the folder
omd-mod package-enable STORE ID        # turn a mod you installed back on; its data is kept
```

## Mod, update and terminal problems

| Message or symptom | Cause | Fix |
| --- | --- | --- |
| A project-scope mod installed from a folder stopped, and `omd-mod status STORE` lists it under `rejected` as `source_changed` | The folder changed after you trusted it, and project-scope trust covers the exact files (see [how trust is bound](trust-and-permissions.md#installing-doesnt-turn-a-mod-on)) | Review it again with `omd mods update ID`. |
| `package_integrity_failure` | A curated mod's download doesn't match its pinned hash | Don't install it. Report it in an [issue](https://github.com/dzkchen/oh-my-diff/issues/new/choose). |
| `package_lock_limit` | The list of installed mods and their earlier versions is full | Remove mods you don't use with `omd mods remove ID`. |
| `store_busy` | Another session was writing the same mod data | Try again. If it keeps happening, close other `codex` and `omd` processes. |
| `incompatible_api` | The mod was built for another mod API version | Ask its author for an update. Only API `1.0.0` loads. |
| `capability_denied: NAME` | The mod called something it wasn't granted | Ask its author; `omd-mod-author explain 'capability_denied: NAME'` shows what the message means. |
| `omd update` says enabled mods don't support the new mod API | Those mods will stop loading after the update | Update or remove them first, or pass `--yes` to update anyway. |
| An update didn't apply | It's a first-party mod update or a release that changes the mod API, and other OMD sessions are open | It applies at your next `codex` start with no other session open. |
| A new release still runs the old first-party mods | It was installed while other OMD sessions were open, so its mod changes wait; `omd-package status` says so | They apply at your next `codex` start with no other session open. |
| Alt shortcuts (Alt+a, Alt+s) do nothing in Kitty or Ghostty | The terminal sends Option as a character | Turn on Option-as-Alt: `macos_option_as_alt` in Kitty, `macos-option-as-alt` in Ghostty. |

## Report a problem

Include the output of these commands in a [bug report](https://github.com/dzkchen/oh-my-diff/issues/new/choose):

```sh
omd doctor
omd update status
```

Report security problems [privately](../SECURITY.md), not in a public issue.

## See also

- [Manage mods](manage-mods.md)
- [Commands](commands.md)
- [Trust and permissions](trust-and-permissions.md)
