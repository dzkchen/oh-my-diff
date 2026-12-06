# example_scoped_data

Moves one fact from the workspace into a read-only agent's context. `/example_scoped_data:retain` saves `fact.txt` in
the mod's store, `/example_scoped_data:freeze` writes it as evidence, and the `context` handler adds that evidence to
each turn. The `worker` tool starts a read-only agent on the `reviewer` route with the snapshot and evidence. The
`inspect` and `sessions` commands also run from the shell as `omd example-inspect` and `omd example-sessions`. It's an
example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that uses [`store.*`](../../reference/state-and-storage.md#store-operations),
[evidence](../../reference/state-and-storage.md#evidencewrite-and-evidenceread),
[`sessions.list`](../../reference/threads-and-sessions-store.md#sessionslist) or [read-only
agents](../../reference/agents.md#agentsspawn).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./scoped_data scoped_data
cd scoped_data
pnpm test
```

`mod.test.json` mocks an empty store and checks that `inspect` returns null.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/scoped_data` and `omd mods
enable example_scoped_data`, then grant `commands`, `context`, `sessions`, `fs.read`, `store`, `model`, `tools` and
`agents`. [Trust and permissions](../../../docs/trust-and-permissions.md) explains what each grant allows. The `worker`
tool needs an available route named `reviewer` with the `worker` role.

## What to look at

- `store.put` with `expected_revision: null` in `retain`, and `store.get` in `freeze` and `inspect`.
- `evidence.write` in `freeze` and `evidence.read` in the `context` handler.
- `agents.spawn` with `snapshot` and `evidence` in `worker`.
- `api.command` with the `cli` option.
