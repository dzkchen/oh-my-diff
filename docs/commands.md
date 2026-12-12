# Commands

The shell commands OMD installs in `~/.local/bin`, what each is for, and which one to use. Inside `codex`, use
`/mods` to manage mods and `/omd` when `/mods` is broken.

| Command | For | Use it when |
| --- | --- | --- |
| `omd` | Everyone | You install, turn on or off, or remove mods, or update or uninstall OMD |
| `omd-package` | Everyone | You switch install profile, turn a mod that came with your profile on or off, or set up accounts |
| `omd-mod` | Repair and administration | You need to change the mod store without running mods |
| `omd-mod-author` | Mod authors | You create, test, run or package your own mod |

Use `omd mods enable` and `omd mods disable` to turn installed mods on or off, including those from your install
profile. `omd-package mod` does the same for profile mods without showing the review prompt.

The installer also adds `omd-contract` to select workflow contracts, which specify the checks `omd_workflow` requires
before a task can finish.
`omd-package contract` covers the same steps for most people.

## `omd`

Run `omd` with no arguments for a short summary, `omd help --all` for every command and flag, or `omd --version`
(`-V`) for the OMD, Codex and mod API versions, for example `oh-my-diff 1.5.5 (Codex 0.177.1, mod API 1.0.0)`.

### Mods

| Command | What it does |
| --- | --- |
| `omd install REFERENCE` | Install a mod and turn it on, after one confirmation; `--off` installs it without turning it on. `REFERENCE` is `ID[@VERSION]` from the curated directory, `npm:NAME[@VERSION]`, `git+URL[#REF[:DIRECTORY]]` or a folder (`./PATH` or `/PATH`) |
| `omd mods list` | Installed mods and whether each is on |
| `omd mods catalog [QUERY]` | Search the curated directory |
| `omd mods inspect REFERENCE` | Preview a mod without installing it |
| `omd mods enable ID`, `omd mods disable ID` | Turn an installed mod on or off; finds it by id, shows its permissions and asks before turning it on |
| `omd mods update ID` | Update a mod, or review a changed or revoked mod again |
| `omd mods rollback ID` | Go back to the previous version |
| `omd mods remove ID` | Uninstall a mod; its cache, state and local sources are kept |
| `omd mods quarantine ID REASON` | Turn a mod off and block its installed version |
| `omd mods unblock ID` | Lift a quarantine |
| `omd mods revoke ID` | Turn a mod off and drop its grants; `omd mods update ID` approves it again |
| `omd mods events` | The store's security events |
| `omd mods reset-lock` | Move the package lock aside; installed mods keep running as trusted selections |

`omd install` and the `omd mods` actions that change a mod take these flags:

| Flag | Effect |
| --- | --- |
| `--scope user\|project` | Install for you (default) or for the current project |
| `--version V` | Install this version |
| `--yes` | Don't ask for confirmation |
| `--details` | Show source and integrity in the confirmation |
| `--store PATH` | Use another mod store |

### Mod data

| Command | What it does |
| --- | --- |
| `omd store export --mod ID` | Print one mod's stored data without running the mod |
| `omd store reset --mod ID` | Delete one mod's stored data without running the mod |

Both take `--repo PATH`, `--store PATH` and `--scope repository|user`. These scopes differ from the `project|user`
scopes of `omd install`. The default scope is `repository`, which needs `--repo PATH`. Without it, the command fails
with `explicit_repository_required`. For data that isn't tied to a repository, pass `--scope user`.

Without `--store`, the command uses `OMD_MOD_STORE`, and fails with `explicit_mod_store_required` if that isn't
set.

### OMD itself

| Command | What it does |
| --- | --- |
| `omd update` | Install the newest release, or first-party mod updates when no newer release is out |
| `omd update status` | Show the install and update settings: JSON on standard output, a summary line on standard error |
| `omd update check` | Check for a release or first-party mod updates without installing them |
| `omd update rollback` | Undo the last update |
| `omd update enable\|disable` | Install updates automatically, or only when you run `omd update` |
| `omd update checks on\|off` | Turn update checks on or off |
| `omd update cadence daily\|weekly` | How often to check |
| `omd update channel stable\|prerelease\|nightly` | Which releases to follow |
| `omd update pin VERSION\|none` | Stay on one version, or stop pinning |
| `omd uninstall [--purge]` | Remove OMD; `--purge` also removes OMD mod data and saved sign-ins; Codex data stays |
| `omd doctor [--json]` | Run `codex doctor`, then check OMD: which `codex` runs first on `PATH`, the launcher and profile, the mod store, the folder, the mod runner and updates. Each problem names its fix |
| `omd mini` | Start Codex in the [scrollback-first interface](../mods/first-party/omd_mini/README.md) (experimental: `omd install omd_mini`) |

### Shell commands from mods

`omd COMMAND --repo PATH [ARGS]` runs a shell command that a mod or mod component exports, if it's on. These commands
can't make model requests or run processes. A command that no enabled mod exports, or any command
without `--repo`, fails with `unknown command: COMMAND` and points to `omd help`. See
[plugin components](../mods/reference/plugin-components.md).

## `omd-package`

Manages the install profile. Most commands print JSON. `status`, `activate`, `mod` and `doctor` print text unless
you pass `--json`; `plugin-mod` uses the same output format as `omd`.

| Command | What it does |
| --- | --- |
| `omd-package status [--json]` | The install profile and its mods |
| `omd-package activate full\|platform\|direct` | `direct` is the recovery state that runs plain Codex behavior with no mods; naming the installed profile turns its mods back on. To switch between OMD+ and OMD Core, rerun the install command with `--profile` |
| `omd-package mod enable\|disable ID` | Turn a mod your profile installed on or off for every terminal, without asking. It changes the trusted selection, reloads the mods and restores the previous state if the mod fails to load |
| `omd-package profiles [--setup] [--model NAME]` | OMD+ only. Install and set up the experimental `omd_profiles` mod (`--setup`) or start a session on an account profile; `--help` lists the other flags |
| `omd-package mini` | The same as `omd mini` |
| `omd-package contract list\|status\|plan\|select\|clear [ID@VERSION]` | List, show or select the workflow contract for this repository |
| `omd-package plugins` | Register the OMD+ plugin marketplace with Codex ([plugins](../plugins/README.md)) |
| `omd-package plugin-mod enable\|disable PLUGIN[@MARKETPLACE]` | Review and turn on, or turn off, the mod component of a plugin you added; enabling shows its digest and capabilities and asks first ([plugins](../plugins/README.md#turn-on-a-component)) |
| `omd-package uninstall [--purge]` | Remove this installation; `--purge` also removes its mod store (use `omd uninstall --purge` for managed installs) |

The installer uses `omd-package install`, `omd-package store-sync` and `omd-package reconcile`; you don't run them
yourself. `store-sync` applies the first-party mod changes of a release that was installed while other sessions were open. After
`/omd` resets `mods.json`, the next `codex` start runs `reconcile`, which restores your mod choices from
`mods.json.corrupt` or, if that can't be read, turns on the profile's default mods.

## `omd-mod`

The low-level tool for a mod store. Most commands take the store path (`~/.local/share/oh-my-diff/stores/full` for
OMD+, `.../stores/platform` for OMD Core) as `STORE` and work without running any mod. Run `omd-mod` with no arguments
to print its full usage.

| Group | Commands |
| --- | --- |
| Look | `status`, `selection-status`, `report`, `events`, `declarations`, `security-events` (each `STORE`) |
| Turn on and off | `package-enable`, `package-disable`, `package-unblock STORE ID`; `package-quarantine STORE ID REASON`; `enable`, `disable STORE PACKAGE` for a mod trusted by its folder |
| Trust | `inspect PACKAGE`, `trust STORE PACKAGE SHA256 CAPABILITIES_CSV [user\|project] [--allow-secret-env NAME]... [--expires SECONDS]`, `revoke STORE MOD_ID_OR_PACKAGE` |
| Plugins | `plugin-component PLUGIN_ROOT`, `plugin-preview CODEX_BIN CODEX_HOME NAME@MARKETPLACE CANDIDATE` |
| State | `migrate STORE MOD_ID_OR_PACKAGE`, `rollback STORE MOD_ID_OR_PACKAGE BACKUP`, `reset STORE host.json\|mods.json\|packages.lock.json` |
| Credentials | `credentials STORE`, `credentials STORE add-secret MOD_ID LABEL ORIGIN` |
| Debug | `reload STORE`, `diagnostics STORE OUTPUT_JSON`, `explain DENIAL`, `test STORE SCENARIO_JSON` |

The [packaging reference](../mods/reference/packaging.md) describes these commands in full.

## `omd-mod-author`

Creates, tests and packages your own mods. It needs Node on your `PATH`; [support](support.md) lists the version.

| Command | What it does |
| --- | --- |
| `omd-mod-author create DIR [ID]` | Start a new mod |
| `omd-mod-author example DIR NAME`, `examples DIR` | Copy one or every public example |
| `omd-mod-author check DIR [--fix] [--strict]` | Type-check and load the mod; warn about every missing capability, add them with `--fix`, or fail on the warnings with `--strict` |
| `omd-mod-author test DIR [--summary]` | Run the mod's tests and print the full trace, or one line with `--summary` |
| `omd-mod-author run DIR`, `debug DIR` | Run `mod.test.json` or `debug.test.json` |
| `omd-mod-author package DIR` | Build a release copy |
| `omd-mod-author cost DIR [COMMAND [ARGS_JSON]] [--runs N]` | Activation, first render and callback time, runner count and footprint of one package |
| `omd-mod-author dev DIR [STORE]` | Create a scratch store, print the `codex` command for it and reload the mod on every change |
| `omd-mod-author watch DIR STORE [--once]` | Reload the mod into a store on every change |
| `omd-mod-author report STORE` | Declared versus used capabilities, services, operations and environment |
| `omd-mod-author events STORE` | Composition order, scope precedence, events, replacements and conflicts |
| `omd-mod-author diagnostics STORE [OUTPUT]` | Write a diagnostics file |
| `omd-mod-author explain DENIAL` | Explain a denial code and its safe remedy |

A new mod's `package.json` wraps these as `pnpm test`, `pnpm check`, `pnpm dev`, `pnpm watch STORE` and others. The
[authoring reference](../mods/reference/authoring.md) has every author command, and
[write your first mod](mod-authors/first-mod.md) walks through them.

## Installer (`install.sh`)

The install command in [Install Oh My Diff](install.md#install) runs `install.sh`, which takes these options:

| Option | Default | Effect |
| --- | --- | --- |
| `--profile full\|platform` | asked in a terminal | The OMD+ or OMD Core install profile |
| `--channel stable\|prerelease\|nightly` | `stable` | Which release to install |
| `--root DIR` | `~/.local/share/oh-my-diff` | Where OMD keeps releases and mod stores |
| `--bin-dir DIR` | `~/.local/bin` | Where the `codex`, `omd` and other commands go |
| `--upstream PATH` | `codex` on your `PATH`, else the one in the bin folder | The upstream Codex executable OMD builds on: Codex 0.177.x, from `npm install -g @openai/codex@0.177` or Homebrew |
| `--yes` | asks in a terminal | Answer yes to the installer's prompts: update despite incompatible mods, replace a damaged installation (install) or remove one (uninstall) |
| `--json` | text | Print the result as JSON instead of a sentence |
| `uninstall --purge` | mod data stays without `--purge` | Remove OMD's mod stores and saved sign-ins too; Codex data stays |

An existing command in the bin folder is renamed to `NAME.before-omd` and comes back on uninstall. That includes a
Codex there when none is on your `PATH`: the installer uses it as the upstream Codex and keeps a link to it in
`upstream/` under the root folder.

### Where OMD keeps files

Under the root folder:

- `releases/` contains the current and the previous release, plus any older one an open session still runs.
- `stores/` contains your mod choices and mod data, one store per install profile (`stores/full`, `stores/platform`).
- `objects/` contains one copy of each package source and management file, hard-linked into `catalog/` and every
  release.
- `upstream/` holds the link to a stock Codex that was in the bin folder.
- `sessions/` contains one marker per open `codex`, naming the release it runs, cleared at the next launch after that
  session exits.
