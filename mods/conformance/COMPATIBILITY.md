# Mod compatibility

Which OMD host runs which Codex and mod API versions, which host features a mod can require, and what is tested.
The source is [compatibility.json](compatibility.json); `python3 scripts/mod_compatibility.py` checks it against the
host. The support policy, platforms and terminals are in [Support](../../docs/support.md).

## Supported versions

| Codex | OMD host | Package schema | Mod API | Label | Service imports | Installed-contract types | Supported through |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 0.180.0 | 1.8.5 to 1.8.6 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.179.0 | 1.8.4 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.178.0 | 1.8.3 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.177.3 | 1.8.2 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.175.0 | 1.8.0 to 1.8.1 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.174.0 | 1.7.0 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.172.0 | 1.5.5 to 1.6.0 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.171.0 | 1.5.4 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.167.2 | 1.5.3 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.167.1 | 1.5.2 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.167.0 | 1.5.0 to 1.5.1 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.166.0 | 1.3.0 to 1.4.2 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.164.0 | 1.2.0 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |
| 0.163.0 | 1.0.0 to 1.1.1 | 1 | 1.0.0 | stable | exact `x.y.z` or `^x.y.z` | 1 | 2027-10-19 |

Only the current API loads.

The `host` object in [compatibility.json](compatibility.json) records the Codex pin and OMD host crate version for this checkout.

## What the host checks

Before a mod turns on, the host checks its package schema, API version, required host features, permissions,
dependencies and service imports.

A mod can also list `compatibility.releases`, `required_features` and `optional_features` in `mod.json`:

- A missing required feature stops the mod and says which side must change.
- A missing optional feature is only reported.
- `omd-mod status STORE` shows what each mod negotiated.

### Features to require

Listing one of these features in `required_features` makes an older host refuse the mod before it turns on, even when
the API version matches. Each list holds at most 32 features.

| If you use | Require |
| --- | --- |
| `turns.abort` | `turn_abort_v1` |
| `terminal.selection` | `terminal_selection_v1` |
| `terminal.copy` | `terminal_copy_v1` |
| `environment.set` | `environment_overrides_v1` |
| Timers of 16-999 ms | `timers_16ms_v1` |
| JSON arguments for timers and typed `api.time.after<T>` | `timer_data_v1` |
| Retained session activations (experimental) | `session_activation_v1` |
| Typed background jobs (experimental; requires session activations) | `background_jobs_v1` |
| Assistant message completion and canonical render identity (experimental) | `assistant_message_identity_v1` |
| `packages.index` `cursor`/`limit` | `package_index_paging_v1` |
| `api.host.tryCallAll` (experimental) | `host_call_batch_v1` |
| `routes.write` | `route_write_v1` |
| `packages.list` `needs_approval` | `package_needs_approval_v1` |
| `routes.add` without `mod` | `routes_add_self_v1` |
| `routes.add` with `model` or `effort`, `routes.models` | `routes_add_model_v1` |
| `routes.status`, `routes.list` `status` | `route_status_v1` |
| `packages.list` `maintainer` and `contributes`, manifest `contributes` | `package_contributes_v1` |
| `plugins.components`, the `plugin` package source and `install` with `enable` | `plugin_components_v1` |
| `api.settingsFile` | `settings_file_v1` |
| `key_contexts`, `region` and `help` key actions, `keys: 'all'`, layout leaf `style.focus` | `terminal_focus_v1` |
| Layout leaf `title` | `terminal_layout_title_v1` |
| The `dock` `component_event` | `terminal_layout_dock_v1` |
| `view` events with `view: 'thread'` | `terminal_thread_view_v1` |
| `models.context_window` | `model_context_window_v1` |
| `power.hold`/`power.release` | `power_hold_v1` |
| `tools.original` | `tool_original_v1` |
| `api.builtins` `features.remove` | `builtins_features_v1` |
| `api.builtins` `group_exec` | `transcript_exec_groups_v1` |
| `api.builtins` `group_tools`, `tool_call` `presentation` and the `run` and `subagent` kinds | `transcript_tool_groups_v1` |
| `success_per_call` on a `tool_batch` merge | `tool_batch_success_v1` |
| `value` in code-mode `tool` results and answers | `code_mode_values_v1` |
| `workspace.watch`/`workspace.unwatch` `key` | `workspace_watch_key_v1` |
| `workspace.watch` `git` | `workspace_watch_git_v1` |
| `mods_changed` event | `mods_changed_v1` |
| `terminal` event `client.sites` | `terminal_site_area_v1` |
| `code` component `start` and `language` highlighting | `terminal_code_highlight_v1` |
| Declared assets | `package_text_assets_v1` |
| Relative asset imports | `package_imports_v1` |
| `api.component` | `component_modules_v1` |
| `terminal` event `client.welcome` | `terminal_welcome_area_v1` |
| `terminal` event `client.chat` | `terminal_chat_area_v1` |
| `terminal` event `client.colors` | `terminal_colors_v1` |
| `terminal.panel` `group`, `keywords`, `detail`, `query`, `selected`, `close_args` | `terminal_panel_navigation_v1` |
| View `underlay` | `terminal_underlay_v1` |
| View `welcome: {hidden}` | `terminal_welcome_hidden_v1` |
| `terminal.blit` `packed` | `terminal_raster_packed_v1` |
| `terminal` component `autofocus`, `terminal.pty` `files`, and the `exit`, `title`, `bell`, `notify` events | `terminal_pty_v2` |

`mise run mods:check` checks declared assets, relative asset imports and `api.component`.

## Service version ranges

Service contracts use `x.y.z` versions. A consumer asks for an exact version or a caret range.

- `^1.2.0` accepts later 1.x providers, not 2.x.
- For 0.x contracts, the range stays within the minor version.

## State changes

When a mod changes `state_version`, its saved state must be migrated before it runs. The steps are in
[Change a mod's saved state](../../docs/mod-authors/migrate-state.md).

## Tested and not tested

OMD is tested on Apple Silicon macOS with Codex 0.180.0, the OMD+ and OMD Core install profiles, and the bundled
plugins.

OMD also runs on Linux (x86_64 and aarch64); [Linux environments tested](#linux-environments-tested) lists the
distributions, kernels and containers that were tested. Intel macOS is unsupported, and the installer refuses it.

A build from source also runs on Windows 11 (x86_64), 24H2 or later. It has no release, installer or install profile yet;
[Develop on Windows](../../docs/contributing/windows.md) covers building it and
[what doesn't work](../../docs/contributing/windows.md#what-doesnt-work-on-windows) there.

Not tested:

- Terminals not listed in [Support](../../docs/support.md).
- Third-party mods combined with the mods OMD+ includes.
- Upgrading from an earlier OMD release.
- Artifact reading and code execution together in one live task.
- Every combination of mods, plugins and options.

## Linux environments tested

These results are from 2026-12-06. [Linux](../../docs/install.md#linux) lists the requirements and explains the
sandbox layers.

OMD builds static musl binaries for `aarch64-unknown-linux-musl` and `x86_64-unknown-linux-musl`, packed as
`oh-my-diff-VERSION-TARGET.tar.xz` with `omd-release-TARGET.json`. The aarch64 release binaries were built and run
on Alpine 3.25 and Debian. The x86_64 binaries were built only in CI, on `ubuntu-24.04`.

On Ubuntu 24.04 (aarch64), these pass: the `codex-omd`, `codex-omd-extension` and `codex-omd-sandbox`
crate tests, `mise run mods:test` (772 of 773, one skipped), the Python suite (244 tests),
`mod_host_check --scenarios` and the client acceptance. The TUI's mod and `/status` tests compile. Landlock ABIs 1 to
6 were tested by forcing the ABI with `OMD_SANDBOX_ABI`.

On 2026-12-09, with Codex `0.175.0`, the `codex-omd-sandbox` crate tests, the `codex-omd` process and sandbox
tests (Landlock ABIs 1, 4, 6 and the kernel's own) and `tests/test_linux_sandbox.py` passed again on Ubuntu 24.04
(aarch64), and the CLI, TUI, core, app server and OMD crates compiled with their tests.

The Docker rows ran the sandbox suite inside Docker containers of seven distributions: Ubuntu 22.04 and 24.04,
Debian 12 and 13, Fedora 45, Rocky Linux 9.9 and Alpine 3.25.

| Environment | Kernel / Landlock ABI | Layer | Socket grants | Result |
| --- | --- | --- | --- | --- |
| Ubuntu 24.04, aarch64 | 7.2.12 / 10 | Full | Work | The suites above pass |
| Ubuntu 24.04, x86_64 | 6.18.58.1 / 7, Yama `ptrace_scope` 1 | Full | Work | Sandbox suite passes |
| Docker, default profile | 7.2 / 10 | Fallback | Refused (fail closed) | 10 of 10 pass in each distribution |
| Docker, `--security-opt seccomp=unconfined` | 7.2 / 10 | Mounts only: private mounts and terminals, processes visible | Work | 10 of 10 pass in each distribution |
| Docker, `--privileged` | 7.2 / 10 | Full | Work | 10 of 10 pass in each distribution |
| Docker, as a non-root user | 7.2 / 10 | Fallback | Refused (fail closed) | 10 of 10 pass in each distribution |

Terminals walked on 2026-12-06 with the OMD+ and OMD Core profiles installed on Ubuntu 24.04 (aarch64, software
rendering, synthetic input): xterm, kitty, Alacritty, GNOME Terminal, Konsole, WezTerm and Ghostty under X11, and
foot and kitty under Wayland (sway). Each reached typeable input, rendered `/status`, `/mods` and the status line,
survived a resize and exited cleanly. With synthetic input, kitty, Alacritty, Ghostty and foot delivered Enter, Tab
and Backspace twice; the pinned upstream Codex does the same, and it wasn't checked with a
physical keyboard.

The installer was run with `install.sh` for both profiles in fresh Ubuntu 24.04, Debian 13 and Alpine 3.25 containers
(aarch64). `codex` reached typeable input in each, and a manifest signed with another key or an archive with the wrong
SHA-256 was refused.

Not tested on Linux:

- Physical keyboards, IME, mouse, graphics protocols, tmux and screen in those terminals.
- `omd update` on Linux.
- Building the x86_64 release binaries outside CI.
- The full `codex-tui` test suite.
- Arch Linux, which has no arm64 image.
- Distribution kernels such as 5.15 (Ubuntu 22.04), 6.1 (Debian 12) and 5.14 (RHEL 9). Older Landlock ABIs were
  tested only by forcing `OMD_SANDBOX_ABI` on a 7.2 kernel.

Known limitations on Linux:

- Socket grants (`network: "loopback"`, `unix_sockets`) need `process_vm_readv` and `pidfd_getfd`. Under Docker's
  default seccomp profile, Yama `ptrace_scope` 2 or 3, or inside another sandbox, they fail closed.
- Docker's default seccomp profile, and Ubuntu 23.10 and later without the profile and
  root-owned helper copy from `omd-package sandbox enable-namespaces` (or with a copy that differs from the installed
  release's helper), give only the fallback layer.
- `omd_git`: push and pull can't reach the Secret Service keyring.
- `omd_awake`: a hold needs `systemd-inhibit` or `gnome-session-inhibit`.
- `omd_cursor`: the Cursor SDK's own sandbox is off.
