# Stability and migration

Use it when you need to know which API entries keep their shape, which may change in any release, and what changed
after `1.0.0`. The conformance registry, `mods/conformance/contract.json`, is the source of truth for every status
on this page.

Entries are frozen in Mod API `1.0.0` unless marked experimental (see the
[registry table](#experimental-entries-in-the-registry)).
Runs on Apple Silicon macOS and, as a preview, Linux (x86_64 and aarch64).

## Stability

API `1.0.0` is stable. The `@oh-my-diff/mod-api` package has its own version: `omd.api` in its `package.json` names
the Mod API it describes, and SDK fixes that leave the API unchanged ship as `1.0.1`, `1.0.2` and so on.

Terminal configuration targeting (`target`, `reset`, settings `scope`, package `reset` and `save-defaults` actions) and package
inheritance metadata are experimental additions. Settings and enablement changes are saved for every terminal by default;
`target: "terminal"` opts in to a change for the current terminal only.
`PackageState.scope` includes `managed`. It stays in the type for Mod API `1.0.0`, but nothing is administrator-managed
any more, so `packages.list` returns only `user` and `project`.
[The conformance registry](https://github.com/dzkchen/oh-my-diff/blob/main/mods/conformance/contract.json) marks each
public operation, event, capability, interceptor, component, render site, view field, classic hook and author command as
frozen or experimental:

- Frozen entries keep their shape through `2027-10-19`. A breaking change to one needs a major version and a migration
  note.
- Experimental ones may change in any release.
- A frozen event or render prop can gain a new value in a minor release, such as `compaction_end`'s
  `outcome: "stopped"` in OMD 1.5.4. Give every `switch` on such a value a default branch rather than an exhaustive
  `never` check.
- A frozen entry's `experimental_fields` (fields added after 1.0.0, such as the `workspace.watch` `key`) are
  experimental too.

Version and support rules are in
[COMPATIBILITY.md](https://github.com/dzkchen/oh-my-diff/blob/main/mods/conformance/COMPATIBILITY.md).

### Experimental entries in the registry

The registry marks these entries experimental in Mod API `1.0.0`. `api.d.ts` tags each one `@experimental`, or lists
them in a note above the type for capabilities, classic hooks, components and view sites, so your editor shows the
status:

| Kind | Experimental entries |
| --- | --- |
| Capabilities | `approve.override`, `autonomous`, `fs.external`, `history_write`, `mcp`, `peers`, `power`, `unix_sockets` |
| Events | `config_change`, `contract`, `elicitation_result`, `focus`, `host_operation`, `instructions_loaded`, `migrate`, `mods_changed`, `peer_message`, `peer_receipt`, `prompt`, `prompt_expanded`, `session`, `tool_batch_end`, `tool_exposure`, `turn_queue`, `view`, `worktree` |
| Interceptors | `agent_offers`, `agent_spawn`, `compaction`, `component_change`, `composer_key`, `elicitation`, `mention`, `peer_receive`, `peer_send`, `turn_stop` |
| Operations | `agents.list`, `agents.message`, `app.routes`, `builtins.invoke`, `commands.describe`, `config.describe`, `config.set`, `environment.read`, `exec.output_page`, `http.close`, `http.open`, `http.read`, `ledger.settle`, `mcp.connect`, `mcp.disconnect`, `model.fork`, `models.context_window`, `mods.service`, `peers.list`, `peers.send`, `plugins.components`, `power.hold`, `power.release`, `prompts.consent`, `prompts.revoke`, `prompts.status`, `prompts.submit`, `routes.models`, `routes.status`, `routes.write`, `sidecars.stop`, `store.export`, `store.list`, `store.reset`, `terminal.blit`, `terminal.image_sample`, `terminal.panes`, `time.sleep`, `tools.invoke`, `tools.list`, `tools.original`, `tools.undefine`, `turns.dequeue`, `turns.queue`, `turns.queued`, `workspace.check_access` |
| Components | `raster` |
| Render sites | `composer_hint`, `notice`, `session_mode`, `tool_result`, `turn_duration`, `user_message` |
| View fields | `background`, `footer`, `foreground`, `header`, `key_contexts`, `panels`, `placeholder`, `surface_styles`, `underlay` |
| View sites | `header` |
| Classic hooks | `ConfigChange`, `CwdChanged`, `DirectoryAdded`, `Elicitation`, `ElicitationResult`, `FileChanged`, `InstructionsLoaded`, `MessageDisplay`, `Notification`, `PermissionDenied`, `PermissionRequest`, `PostCompact`, `PostModelSwitch`, `PostToolBatch`, `PostToolUse`, `PostToolUseFailure`, `PreCompact`, `PreModelSwitch`, `PreToolUse`, `SessionEnd`, `SessionStart`, `Setup`, `Stop`, `StopFailure`, `SubagentStart`, `SubagentStop`, `TaskCompleted`, `TaskCreated`, `TeammateIdle`, `UserPromptExpansion`, `UserPromptSubmit`, `WorktreeCreate`, `WorktreeRemove` |
| Author commands | `cost`, `dev` |

### Experimental features without a registry entry

These experimental features have no registry entry of their own:

| Feature | Covers |
| --- | --- |
| `session_activation_v1`, `background_jobs_v1` | Retained session variables and typed background jobs |
| `assistant_message_identity_v1` | Assistant completion events and message IDs on render props |
| `api.uiState` and command views | [Session UI state](state-and-storage.md#session-ui-state-apiuistate) and [command views](commands-and-composer.md#command-views) |
| `process_streams_v1` | `framing: "raw"` on `process.start` |
| `process_raster_v1`, `raster_pixels_v1` | Processes that feed a raster frames or raw pixel buffers |
| `route_new_threads_v1` | `routes.select` with `scope: "new_threads"`, for future terminal threads |
| `completion_tokens_v1` | `api.completion` token triggers |
| `settings_file_v1` | `api.settingsFile` and the settings file |
| `terminal_focus_v1` | Focus regions, the `region` and `help` key actions, `keys: 'all'` and a layout leaf's `style.focus` |
| `terminal_pty_v2` | The terminal pane extension: keys, mouse, cursor, OSC signals, session directories, binary pins and `autofocus` |
| Plugin components | [The `.codex-plugin/omd.json` mod component descriptor and `omd COMMAND` shell dispatch](plugin-components.md) |
| `package_contributes_v1` | The manifest's [`contributes`](packaging.md#contributes) declaration |
| `host_call_batch_v1` | [`api.host.tryCallAll`](managed-processes.md#several-host-calls-in-one-exchange-experimental) |

### Frozen entries with experimental fields

These frozen entries have experimental fields:

| Frozen entry | Experimental fields | Host feature the registry names |
| --- | --- | --- |
| `events:agent` | `provider`, `model`, `billing` | none |
| `events:component_event` | `content`, `target`, `edge`, `columns`, `rows` | `terminal_layout_dock_v1` |
| `events:terminal` | `omd_version`, `welcome`, `chat`, `colors`, `sites` | `terminal_welcome_area_v1`, `terminal_chat_area_v1`, `terminal_colors_v1`, `terminal_site_area_v1` |
| `events:timer` | `data` | `timer_data_v1` |
| `render_sites:assistant_message` | `message_id` | `assistant_message_identity_v1` |
| `render_sites:tool_call` | `error`, `presentation`, `activity`, `agent`, `effort` | `transcript_tool_groups_v1` |
| `replacements:tool_batch` | `success_per_call` | `tool_batch_success_v1` |
| `intercepts:tool` | `value`, `bytes` | `code_mode_values_v1`, `tool_original_v1` |
| `operations:agents.inventory` | `provider`, `model`, `billing` | none |
| `operations:agents.spawn` | `model` | none |
| `operations:events.schedule` | `data` | `timer_data_v1` |
| `operations:packages.apply` | `enable` | `plugin_components_v1` |
| `operations:packages.list` | `needs_approval`, `maintainer`, `contributes` | `package_needs_approval_v1`, `package_contributes_v1` |
| `operations:packages.preview` | `enable` | `plugin_components_v1` |
| `operations:routes.add` | `model`, `effort` | `routes_add_model_v1` |
| `operations:routes.list` | `data`, `status` | `route_write_v1`, `route_status_v1` |
| `operations:session.info` | `process_id`, `omd_version` | none |
| `operations:sidecars.status` | `started_at_ms` | none |
| `operations:terminal.panel` | `group`, `keywords`, `detail`, `query`, `selected`, `close_args` | `terminal_panel_navigation_v1` |
| `operations:workspace.unwatch` | `key` | `workspace_watch_key_v1` |
| `operations:workspace.watch` | `key`, `git` | `workspace_watch_key_v1`, `workspace_watch_git_v1` |
| `components:code` | `start` | `terminal_code_highlight_v1` |
| `view_fields:keybindings` | `region`, `help` | `terminal_focus_v1` |
| `view_fields:layout` | `title`, `focus` | `terminal_layout_title_v1`, `terminal_focus_v1` |
| `view_fields:welcome` | `hidden` | `terminal_welcome_hidden_v1` |

### Features OMD doesn't provide

OMD doesn't provide closure-based client modules, vendor kill switches, raw secret access, hosted mobile or desktop
clients, rich children inside buttons (a button uses its typed `text`), audio, telemetry and floating panes.

## Migration notes

These type changes ship in the release after OMD 1.5.5. Mod behavior doesn't change.

- An `api.tool` handler (frozen in Mod API `1.0.0`) may declare its argument type:
  `api.tool(spec, ({ path }: { path: string }) => …)`. The change is additive: a handler typed `(input: Json)` and a
  wrapper declared as `ModAPI['tool']` still compile.
- A command handler's `input` (frozen in Mod API `1.0.0`) is typed `string | null` instead of `Json`, so a handler
  typed `(input: Json)` still compiles. A command typed in the TUI or bound to a key gets its argument text or null.
  Author tools (`omd-mod command`, `cost` ARGS_JSON and scenario `invoke` payloads) pass their payload as-is, so
  give scenarios string payloads. The new `CommandOutcome` type
  checks a result's keys: annotate a handler's result with it, and TypeScript rejects a misspelled key or `insert`
  together with `submit`. `CommandResult` is unchanged, so a command can still return any JSON value to
  `commands.invoke`.

The author commands change in the same release:

- `test` (frozen) gains `--summary`, which prints one line (`test: N passed, 0 failed (...)`) instead of the JSON
  trace. Without it, `test` prints the trace as before, and the exit code is unchanged.
- `check` (frozen) also loads the mod once. A mod that throws in `activate` or misses a capability gets a warning on
  standard error with the same detail, and `check` still prints `check: ok` and exits 0. The new `--strict` flag
  fails on those warnings; errors `check` raised before stay errors.
- A scenario key OMD doesn't know, such as `expct`, still doesn't fail the run. The trace gains a `warnings` list that
  names the key and the closest known one, and `test`, `run` and `debug` print each warning to standard error.
- Manifest and source-use errors keep their leading code and add the field, the value, a suggestion and `FILE:LINE`.
  Match on the code, not the whole message.

These changes ship in OMD 1.5.4.

- `tool_call` render props (frozen in Mod API `1.0.0`) gain `presentation` (`row`, `opened` or `transcript`)
  beside `expanded`, and the kinds `subagent` (subagent activity, which drew without a render target before) and
  `run`. `api.builtins` gains `group_tools` (`transcript_tool_groups_v1`), which offers the tool calls between two
  messages as one `run` with `calls` and `call_count`. The changes are additive: a hook that switches on `kind` and reads `expanded` keeps
  working, and without `group_tools` no `run` is offered. A hook that answers every `tool_call` now also sees
  `subagent` rows.
- Mods run in any session directory, including the home directory and `/`; before, the host stayed off there.
- Programs and sockets the host runs or passes unsandboxed (`os_access` programs, `exec.run` sockets, managed
  processes and services, frozen in Mod API `1.0.0`) are refused anywhere the agent can write: the whole Git work tree
  around the session directory, or the session directory outside one. Before, only the session directory was
  checked, so a launch from a repository's subfolder allowed programs elsewhere in the work tree. This is a safety
  fix; a mod that runs such a program needs it installed outside the repository (or outside the session directory).
- `workspace.*` without `root` fails with `workspace_unavailable` when the session directory is `/`, the home
  directory or a directory above it and isn't in a Git work tree. Other directories behave as before.
- `compaction_end` (frozen in Mod API `1.0.0`) reports `outcome: "stopped"` when a `PreCompact` hook stops the
  compaction; before, it reported `skipped`. The new value is additive: a mod that counts only `compacted` and
  `replaced` needs no change.

These changes ship in OMD 1.4.0.

- A `builtins` mode disable (`capabilities:builtins`, frozen in Mod API `1.0.0`) no longer removes tools limited to
  the disabled mode from the tool list. The list stays as stock Codex sends it, so a new thread's first request keeps
  hitting the provider's shared prompt cache, and a call to such a tool is refused instead
  (`request_user_input` without plan mode, unless the default mode may ask). The model may now try the call and gets
  an error result. A mod that relied on the tool being absent needs no change; one that inspected the tool list
  sees the tool.
- `routes.add` without `mod` (frozen in Mod API `1.0.0`) gives the caller itself a plan route and needs only
  `agents`; naming a mod still needs `packages`. The change is additive: every call valid before stays valid. A mod
  that calls it without `mod` requires `routes_add_self_v1`, so an OMD 1.3.0 host refuses it before it turns on.

These changes ship in OMD 1.3.0.

- Only mod `owner` can replace or wrap a site named `owner/name`. The host refuses a patch to that site from any other
  mod and reports it under `terminal.conflicts`. Before this change, any mod could wrap or replace another mod's site.
  This is a safety fix to the frozen `ui_composition_v1` (Mod API `1.0.0`). A mod that composes into a site it
  doesn't own must ask its owner for a native slot or its own site. Native sites (names without `/`) compose as
  before.
- A layout may nest 6 levels instead of 4. The raise is additive, so every layout valid before stays valid.
- Host calls per callback rise from 128 to 512 (`budget.hostCalls` starts at 512). The raise is additive, so a mod
  that counted calls or stayed under 128 keeps working. Other limits rose with it and only allow more than before:
  the callback transport budget, `process.exchange` and tool interceptor output, `api.state`, package files, view
  JSON, evidence pages and registrations per mod. Two of these changes are visible to a mod:
  - `evidence.read` without `max_bytes` returns pages of up to 64 KiB instead of 16 KiB.
  - The host drops a `tool` replacement the model can't take with a diagnostic after the chain, instead of refusing
    it inside the chain. The model can't take a replacement over 64 KiB that is longer than the original output. For
    a retried call, the original is the latest attempt's output. Either way the original output stands.
- `exec.run` children start in their own session without a controlling terminal. A program that prompts on
  `/dev/tty` (git credentials, ssh passphrases, `sudo`) fails instead of drawing over the TUI and waiting. Pass input
  through `stdin` or the program's non-interactive flags. Runs with `sandbox: "none"` also receive `SSH_AUTH_SOCK`, so
  programs under an `os` grant can sign in through the user's SSH agent.

### Package trust digest framing

Package digests now prefix each manifest, path and file-content record with its eight-byte big-endian length.
Existing trust digests change: inspect and re-trust folder mods, and reinstall curated packages from the new release.
Do not copy old grants to a new digest. Mods with the same ID share storage and the right to use or manage
credentials owned by that ID. A project copy takes precedence over a user copy. Package previews report
`identity_warning` when the ID is installed in another scope.
