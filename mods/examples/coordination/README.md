# coordination

Adds a `compare` tool that starts two read-only agents on the same workspace snapshot and returns both results. It picks
two available worker routes with `included_subscription` billing that differ in provider or model, and fails with
`two_distinct_included_worker_routes_required` when it can't find them. It also records the role and status of the last
16 agents that ended. It's an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that starts [agents](../../reference/agents.md#agentsspawn), picks
[routes](../../reference/routes.md#routeslist) or handles an expected failure with
[`api.host.tryCall`](../../reference/managed-processes.md#expected-failures-and-apihosttrycall).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./coordination coordination
cd coordination
pnpm test
```

`mod.test.json` mocks two routes, the snapshot and both agents, then checks that `compare` returns the two completed
results in order. `pnpm debug` runs `debug.test.json`, which calls `compare` with no arguments and expects the `prompt
required` error.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/coordination` and `omd mods
enable coordination`, then grant `tools`, `agents`, `lifecycle`, `store`, `model` and `fs.read`. [Trust and
permissions](../../../docs/trust-and-permissions.md) explains what each grant allows. It needs two included worker
routes from different providers or models.

## What to look at

- `routes.list` and the filter on `available`, `roles` and `billing`.
- `workspace.snapshot` and two `agents.spawn` calls with `workspace: 'read_only'`, `tools: []` and the same snapshot.
- `api.host.tryCall` for the second agent, with `agents.cancel` on the first when it fails.
- `agents.wait` with `consume: true`, and the `agent_end` handler.
