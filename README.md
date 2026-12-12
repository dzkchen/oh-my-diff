<p align="center">
  <img src="docs/banner.gif" alt="Oh My Diff. Keep Codex. Mod everything." width="100%">
</p>

<h1 align="center">Oh My Diff</h1>

<p align="center">
  <a href="https://github.com/dzkchen/oh-my-diff/releases"><img src="https://img.shields.io/github/v/release/dzkchen/oh-my-diff?label=release&color=2f9e5a" alt="Latest release"></a>
  <a href="https://github.com/dzkchen/oh-my-diff/actions/workflows/nightly.yml"><img src="https://img.shields.io/github/actions/workflow/status/dzkchen/oh-my-diff/nightly.yml?branch=main&label=nightly" alt="Nightly build"></a>
  <a href="https://github.com/dzkchen/oh-my-diff"><img src="https://img.shields.io/github/stars/dzkchen/oh-my-diff?style=flat&label=%E2%98%85&color=2f9e5a" alt="GitHub stars"></a>
  <a href="NOTICE"><img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-2f9e5a" alt="MIT and Apache-2.0 licenses"></a>
  <img src="https://img.shields.io/badge/macOS-Apple%20Silicon-16181d?logo=apple" alt="macOS on Apple Silicon">
  <img src="https://img.shields.io/badge/Linux-x86__64%20%7C%20aarch64-16181d?logo=linux" alt="Linux on x86_64 and aarch64">
  <img src="https://img.shields.io/badge/Rust-16181d?logo=rust" alt="Rust">
</p>

<p align="center">
  <strong>Keep Codex. Mod everything.</strong><br/>
  <a href="https://github.com/openai/codex">Codex CLI</a> with a host for TypeScript mods: add commands, tools, context and screens without leaving <code>codex</code>.
</p>

<h3 align="center"><a href="#install"><ins>Install Oh My Diff</ins></a></h3>

<p align="center">
  <a href="https://www.ohmydiff.me">Website</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="docs/collection.md">Mods</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

<p align="center">
  <img src="docs/demo.gif" alt="Codex with a theme scene, /mods, a mod blocking a force-push, and the same mod's /standup command" width="100%">
</p>

You still run `codex`, with your settings, sign-in and sessions, and you can go back to plain Codex at any time with
nothing to migrate. OMD is in beta.

<p align="center">
  <img src="docs/media/demo.gif" alt="A 20-second Oh My Diff session: grouped tool lines, the status line and the /mods screen" width="100%">
</p>

## What you get

OMD comes in two install profiles. **OMD+** (recommended) is the mod host plus the [included mods](docs/collection.md).
**OMD Core** is only the mod host, with the `/mods` screen, update notices and the OMD logo.
The [glossary](docs/glossary.md) explains these and other OMD terms.

OMD+ turns these mods on:

- **[Grouped tool lines](mods/first-party/omd_tool_lines/README.md)**: adjacent shell commands collapse into one
  app-style summary line ("Read files, ran commands"); open it for the full output.

  <img src="docs/media/omd_tool_lines.png" alt="Adjacent shell commands grouped into one summary line" width="720">

- **[Status line](mods/first-party/omd_statusline/README.md)**: a configurable status line; `/statusline` edits it.

  <img src="docs/media/omd_statusline.png" alt="The OMD status line below the prompt" width="720">

- **[Mods screen](mods/first-party/omd_mods/README.md)**: `/mods` lists your mods and turns them on or off. OMD Core
  has it too.

  <img src="docs/media/omd_mods.png" alt="The /mods screen listing installed mods" width="720">

- **[Updates](mods/first-party/omd_update/README.md)**: update notices and the `/update` screen. OMD Core has it too.

  <img src="docs/media/omd_update.png" alt="The /update screen" width="720">

- **[Logo](mods/first-party/omd_logo/README.md)**: the OMD logo in the session header. OMD Core has it too.

  <img src="docs/media/omd_logo.png" alt="The OMD logo in the session header" width="720">

OMD+ also installs these, off until you turn them on:

- **[Privacy](mods/first-party/omd_privacy/README.md)** (turn on in `/mods`): redacts text that matches its secret and
  personal-data rules in requests sent to the model. Web search, transcripts and logs aren't covered.
- **[Usage](mods/first-party/omd_usage/README.md)** (turn on in `/mods`): context, cache, cost and quota by request,
  in `/usage` or with Alt+a.
- **[Auto-continue](mods/first-party/omd_auto_continue/README.md)** (turn on in `/mods`): an unanswered approval or
  question no longer stalls the turn.

Experimental mods add other providers, a workspace dock, `/undo` and language-server feedback. The
[included mods](docs/collection.md) page lists every one and says which are on by default and which are experimental.

## Install

> [!IMPORTANT]
> **You need:**
>
> - An Apple Silicon Mac, or 64-bit Linux (x86_64 or aarch64); see [Linux](docs/install.md#linux) for its
>   requirements.
> - Stock Codex 0.177 (any 0.177.x): `npm install -g @openai/codex@0.177`, which needs Node, or Homebrew's Codex
>   while it's on 0.177.x.
> - Python 3.12 or later.
> - Kitty, Ghostty, WezTerm or Orca's terminal. Other terminals aren't tested.

Install OMD+:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/dzkchen/oh-my-diff/releases/latest/download/install.sh | sh -s -- --profile full
```

For OMD Core, end the command with `--profile platform` instead. To switch later, run the command with the other
profile. The [install guide](docs/install.md) covers updates and uninstalling.

## Run it

Open a new terminal and run:

```sh
codex
```

Run it in any folder, including your home folder. Codex asks you to sign in if you haven't before, then shows the OMD
logo. Type `/mods` to see which mods are on and to turn others on or off; Esc closes it. Outside `codex`, run `omd`
for a short summary of the commands that install, update and manage mods. If `codex` still starts plain Codex, see
[troubleshooting](docs/troubleshooting.md).

## What a mod can do

A mod is a small TypeScript program. It can add a slash command, give the model a new tool, add context to a request,
draw a status line, panel or dialog, or react when the agent runs a tool. Before a mod runs, OMD shows its source,
license and the permissions it asks for. You control which mods run.

This mod, from the demo, blocks force-pushes and adds a `/standup` command:

```ts
import type { ModAPI } from '@oh-my-diff/mod-api';

export default function activate(api: ModAPI) {
  api.intercept('tool', { match: { tool: 'exec_command', arguments: { cmd: /\bgit\s+push\b.*\s(--force|-f)\b/ } } },
    () => ({ deny: 'Force-pushing is off in this repo. Push to a new branch instead.' }));

  api.command('standup', () => ({ submit: 'From git log since yesterday, write my standup as three short bullets.' }),
    { description: 'Ask the agent for a standup from recent commits' });
}
```

The full mod, with its `mod.json`, is in [`mods/examples/repo_rules`](mods/examples/repo_rules).

[How OMD works](docs/how-omd-works.md) · [Trust and permissions](docs/trust-and-permissions.md) ·
[Write your first mod](docs/mod-authors/first-mod.md)

## Included mods

OMD+ comes with these, among others:

- **[Grouped tool lines](mods/first-party/omd_tool_lines/README.md)**: adjacent shell commands collapse into one app-style summary line ("Read files, ran commands"); open it for the full output.
- **[Status line](mods/first-party/omd_statusline/README.md)**: configurable, edited with `/statusline`.
- **[Privacy](mods/first-party/omd_privacy/README.md)**: redacts text that matches its secret and personal-data rules in requests sent to the model. Web search, transcripts and logs aren't covered (off; turn on in `/mods`).
- **[Usage](mods/first-party/omd_usage/README.md)**: context, cache, cost and quota by request (off; turn on in `/mods`).
- **[Themes](mods/first-party/omd_theme/README.md)**: animated scenes behind the conversation, picked with `/theme` (off; turn on in `/mods`).
- **[Auto-continue](mods/first-party/omd_auto_continue/README.md)**: off until you turn it on; an unanswered approval or question no longer stalls the turn.

Experimental mods add other providers, a workspace dock, `/undo` and language-server feedback. The
[included mods](docs/collection.md) page lists every one and says which are on by default and which are experimental.

## Works with

<p>
  <a href="https://github.com/openai/codex"><kbd>Codex CLI</kbd></a> &nbsp;
  <a href="docs/use-other-providers.md#use-claude"><kbd>Claude (experimental)</kbd></a> &nbsp;
  <a href="docs/use-other-providers.md#use-cursor"><kbd>Cursor (experimental)</kbd></a> &nbsp;
  <a href="docs/use-other-providers.md#use-an-api-key-or-another-provider"><kbd>OpenAI and Anthropic API keys (experimental)</kbd></a> &nbsp;
  <a href="docs/use-with-t3-code.md"><kbd>T3 Code (experimental)</kbd></a> &nbsp;
  <kbd>+ any app that runs <code>codex app-server</code></kbd>
</p>

## Status

OMD is in beta; expect bugs. Mod API `1.0.0` is stable, while entries marked experimental can change
([support policy](docs/support.md)). Experimental mods need more testing and fixes. To help, read
[CONTRIBUTING.md](CONTRIBUTING.md): send bug and docs fixes as pull requests, and open an issue first for anything else.

## Community and support

- **Missing a capability?** The API is young: [request it](https://github.com/dzkchen/oh-my-diff/issues/new?template=mod-api.yml). New features are best written as mods.
- **Bugs and docs problems:** [open an issue](https://github.com/dzkchen/oh-my-diff/issues/new/choose), or see [troubleshooting](docs/troubleshooting.md) first.
- **Security:** [report it privately](SECURITY.md), not in a public issue.
- **Core contributor:** open an issue and say so.
- **Show support:** [star](https://github.com/dzkchen/oh-my-diff) the repo to follow along.

## Developing

See [CONTRIBUTING.md](CONTRIBUTING.md) to run OMD locally or send a change, the [mod API reference](mods/reference/README.md)
for the full API, and the [agent mod guide](docs/AGENT_MOD_GUIDE.md) for coding agents writing mods.

OMD is upstream Codex plus [one patch](runtime/patches) pinned to a single Codex release. The patch adds a mod host
that has no features of its own; every feature is a TypeScript mod running in its own sandboxed runner process.

```mermaid
flowchart LR
  subgraph codex["codex process (Codex + OMD patch)"]
    direction TB
    upstream["Codex CLI<br/>threads, turns, tools, TUI"]
    ext["codex-omd-extension<br/>runtime/native"]
    host["codex-omd mod host<br/>runtime/omd"]
    upstream <--> ext <--> host
  end
  subgraph runners["omd-runner processes (embedded V8, macOS sandbox)"]
    direction TB
    a["mod package A"]
    b["mod package B"]
  end
  host <-->|"callbacks / host calls<br/>checked against granted permissions"| a
  host <--> b
  mods["TypeScript mods<br/>mods/first-party, your own"] -. loaded into .-> runners
```

[How OMD works](docs/how-omd-works.md) explains the design and
[contributing to the patched runtime](docs/contributing/runtime.md) covers changing the Rust.

<a href="https://github.com/dzkchen/oh-my-diff/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=dzkchen/oh-my-diff" alt="Oh My Diff contributors" />
</a>

## License

Oh My Diff is free and open source under the [MIT License](LICENSE). The Codex patch and the crates it adds
(`runtime/patches`, `runtime/omd`, `runtime/native`) modify Codex and are under the
[Apache License 2.0](LICENSE-APACHE), as are two ports; [NOTICE](NOTICE) lists each part
([third-party notices](THIRD_PARTY_NOTICES.md)). It is not affiliated with or endorsed by OpenAI.
