# The common path

Use it when you start a mod. Most mods need only five API members: `api.command`, `api.tool`, `api.state`,
`api.settings` and `api.on`. This page shows them together in one mod and says when to reach for something else.

Entries are frozen in Mod API `1.0.0` unless marked experimental (see the
[registry table](stability-and-migration.md#experimental-entries-in-the-registry)).

## One mod with all five

This mod keeps a tally. The user adds to it with `/tally:add`, the model adds to it with a tool, and the count shows
above the prompt. `mod.json`:

```json
{
  "schema": 1,
  "id": "tally",
  "version": "0.1.0",
  "api": "1.0.0",
  "state_version": 1,
  "description": "A tally the user and the model add to, shown above the prompt",
  "license": "MIT",
  "provenance": {
    "maintainer": "Your name",
    "source": "https://github.com/you/tally"
  },
  "capabilities": [
    "commands",
    "tools",
    "store",
    "terminal"
  ],
  "settings_schema": {
    "type": "object",
    "properties": {
      "step": {
        "type": "number",
        "default": 1
      }
    },
    "additionalProperties": false
  }
}
```

`index.ts`:

```ts
import type { CommandOutcome, ModAPI, TerminalPatch } from '@oh-my-diff/mod-api';

export default function activate(api: ModAPI) {
  const count = (): number => Number(api.state.get() ?? 0);
  const step = (): number => Number(api.settings.step ?? 1);

  api.command('add', (input): CommandOutcome => {
    api.state.set(count() + (Number(input) || step()));
    return { display: `Tally ${count()}` };
  }, { description: 'Add to the tally', args_hint: '[amount]' });

  api.tool({
    name: 'add', label: 'Add to tally', description: 'Add an amount to the tally.',
    parameters: { type: 'object', properties: { amount: { type: 'number' } }, required: ['amount'], additionalProperties: false },
  }, ({ amount }: { amount: number }) => {
    api.state.set(count() + amount);
    return { count: count() };
  });

  api.on('terminal', (): TerminalPatch => ({
    sites: { above_composer: { mode: 'wrap', components: [
      { type: 'slot' },
      { type: 'text', id: 'tally_count', label: 'Tally', text: `Tally ${count()}`, tone: 'muted' },
    ] } },
  }));
}
```

`mod.test.json` checks both ways to add, and `pnpm test --summary` prints `test: 2 passed, 0 failed`:

```json
{
  "schema": 1,
  "steps": [
    {
      "type": "invoke",
      "mod": "tally",
      "event": "command",
      "name": "add",
      "payload": "",
      "expect": {
        "display": "Tally 1"
      }
    },
    {
      "type": "invoke",
      "mod": "tally",
      "event": "tool",
      "name": "add",
      "payload": {
        "amount": 3
      },
      "expect": {
        "count": 4
      }
    }
  ]
}
```

## The five members

| Member | What it does | Capability |
| --- | --- | --- |
| `api.command(name, handler, options?)` | Adds `/<mod>:<name>`. The handler gets the text typed after the command and returns what to show, insert or submit. | `commands` |
| `api.tool(spec, handler)` | Adds a tool the model can call. The host checks the arguments against `spec.parameters` before the handler runs. | `tools` |
| `api.state` | One JSON value per mod: `get()` and `set(value)`. It survives restarts. | `store` |
| `api.settings` | The user's settings, with each `settings_schema` `default` filled in. Read it inside a callback to see changes. | none |
| `api.on(event, handler)` | Runs the handler when the event happens. The `terminal` handler returns what the mod draws. | depends on the event |

- Annotate a command handler's result as `CommandOutcome`. TypeScript then rejects a misspelled key, such as
  `dispaly`, and `insert` together with `submit`.
- Declare the tool handler's argument type, as in `({ amount }: { amount: number })`, to read the arguments without
  casts.
- Return a refusal from a tool as a value, such as `{ error: 'empty note' }`. A thrown error counts toward the
  [fault limit](host-model.md#fault-limit).
- [State and storage](state-and-storage.md#apistate) covers `state_scope`, how concurrent writes resolve and
  `api.atom` for one key of an object state.
- [Events and lifecycle](events-and-lifecycle.md) lists every event `api.on` accepts.

## When the five aren't enough

| You want to | Use |
| --- | --- |
| Change or block what another part of Codex sends or receives (a tool call, a model request, a command) | [`api.intercept`](interceptors.md) |
| Answer an approval request, or handle a prompt, session, agent, tool call or result, or host operation as a middleware event | `api.middleware` ([Events and lifecycle](events-and-lifecycle.md#event-index)) |
| Be the one mod that decides context, routing, compaction, tool batches, completion or history | `api.replace` ([Events and lifecycle](events-and-lifecycle.md#event-index)) |
| Handle a classic hook name such as `PreToolUse` | [`api.hook`](events-and-lifecycle.md#apihook) |
| Store more than one value, or share data across mods | [`store.*` operations](state-and-storage.md) |
| Wait in a callback | `await api.time.wait(check)` ([`api.time` helpers](events-and-lifecycle.md#apitime-helpers)) |

## Naming

API members are camelCase: `api.uiState`, `api.host.tryCall`. Option and field keys are snake_case:
`args_hint`, `timeout_ms`, `state_scope`. New options use snake_case.
