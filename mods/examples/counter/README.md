# counter

Keeps a counter in the mod's persistent state. The agent's `count` tool adds one and reports progress, and the
`/counter:show`, `/counter:reset` and `/counter:ask` commands show it, reset it to 0 or submit a prompt that asks the
agent to use the tool. It's an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that registers a tool or slash commands ([other `api`
members](../../reference/sdk-helpers.md#other-api-members)) or keeps a value in
[`api.state`](../../reference/state-and-storage.md#apistate).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./counter counter
cd counter
pnpm test
```

`mod.test.json` calls the `count` tool twice and checks that it returns `{count: 1}` and then `{count: 2}`.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/counter` and `omd mods enable
counter`, then grant `tools`, `commands` and `store`. [Trust and permissions](../../../docs/trust-and-permissions.md)
explains what each grant allows.

## What to look at

- `api.tool` registers `count`, which reads `api.state.get()`, calls `api.progress` and saves with `api.state.set`.
- `api.command` registers `reset` and `show`, which return `{display}`, and `ask`, which returns `{submit}` to send a
  prompt.
