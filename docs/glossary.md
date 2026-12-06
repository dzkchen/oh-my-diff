# Glossary

The words these docs use for Oh My Diff (OMD). The [mod API glossary](../mods/reference/glossary.md) defines the
terms mod authors meet in the API reference.

## Oh My Diff and its install profiles

| Term | Meaning |
| --- | --- |
| Codex | [Codex CLI](https://github.com/openai/codex), OpenAI's coding agent for the terminal. OMD supports one Codex version line at a time; [Support](support.md) names it. |
| OMD | Codex built with one patch that adds a mod host. You still start it with `codex`. See [How OMD works](how-omd-works.md). |
| Install profile | Which mods the installer adds. There are two, OMD+ and OMD Core, and each keeps its own mod choices. Rerun the install command with the other `--profile` to switch. See [Install](install.md#choose-an-install-profile). |
| OMD+ | The recommended install profile (`--profile full`): the mod host plus the [included mods](collection.md). Some start on; you turn on the rest in `/mods`. |
| OMD Core | The minimal install profile (`--profile platform`): the mod host with only the `/mods` screen, update notices and the OMD logo. |
| `direct` | A recovery state, not an install profile: `omd-package activate direct` runs plain Codex with no mods. Naming your install profile, such as `omd-package activate full`, turns its mods back on. See [Troubleshooting](troubleshooting.md#a-mod-breaks-codex). |

## Mods and plugins

| Term | Meaning |
| --- | --- |
| Mod | A small TypeScript program that changes how `codex` behaves or looks: commands, tools, model requests, status lines, panels and dialogs. |
| Mod host | The part of OMD inside the `codex` process that loads mods and checks every request they make. It has no features of its own. |
| Runner | `omd-runner`, the sandboxed process a mod's code runs in. Each mod package gets its own. |
| First-party mod | A mod the OMD project writes and ships, in `mods/first-party`. |
| On by default, off by default | An installed mod either starts on or waits for you to turn it on in `/mods`. [Included mods](collection.md) lists which is which. |
| Experimental mod | A first-party mod that no install profile installs yet and that may change or go away. |
| Port | A mod adapted from a Claude Code mod, in `mods/ports`. |
| Curated directory | The first-party mods and ports OMD offers under Available in `/mods` and through `omd mods catalog`, each pinned to a hash. |
| Plugin | An ordinary Codex plugin of skills, tools or MCP servers, added with `codex plugin add`. See [Plugins](../plugins/README.md). |
| Mod component | A mod inside a Codex plugin. Adding the plugin doesn't run it; you turn it on like any other mod. See [Turn on a component](../plugins/README.md#turn-on-a-component). |

## Stores, scopes and trust

| Term | Meaning |
| --- | --- |
| Mod store | The folder where OMD keeps installed mods, the permissions you granted them, their settings and their saved data. Each install profile has one, under `~/.local/share/oh-my-diff/stores`. `STORE` in a command is its path. |
| Scratch store | An empty mod store you create with `omd-mod init` to try a mod without touching your real mods. |
| Scope | Where a mod is turned on: for you (user scope, the default) or for one project (`--scope project`). A project-scope mod overrides a user-scope copy. |
| Permission | Something a mod asks to do, such as read workspace files or draw a panel. The API reference calls each one a capability. See [What a mod can do](trust-and-permissions.md#what-a-mod-can-do). |
| Authority grant | A permission that lets a mod act outside Codex's sandbox with your authority, such as running programs or using the network. See [Authority grants](trust-and-permissions.md#authority-grants). |
| Trust | Your approval of one mod's content and permissions. OMD asks for it again when a mod asks for more. See [Trust and permissions](trust-and-permissions.md). |
| Workspace | The Git repository around the folder you run `codex` in, or that folder when it isn't in a repository. Mods can't use workspace files when you run `codex` in `/`, your home folder or a folder above it outside a repository. |

## Commands

| Command | What it's for |
| --- | --- |
| `codex` | Starts Codex with OMD. The installer puts this launcher in `~/.local/bin`. |
| `omd` | Installs, turns on and removes mods, and updates or uninstalls OMD. |
| `omd-package` | Manages your install profile and the mods it came with: `direct`, plugins and account profiles. |
| `omd-mod` | The low-level tool that works on a mod store directly, without running any mod. Use it for repairs and tests. |
| `omd-mod-author` | Creates, checks, tests and packages a mod you write. |

[Commands](commands.md) lists every subcommand.
