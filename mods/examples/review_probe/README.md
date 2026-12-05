# example_review_probe

Reviews each completed turn with a separate agent. On `turn_end`, it reads the turn's evidence, snapshots the workspace
and starts a read-only agent on the `reviewer` route. When the agent returns an empty `findings` array, the mod submits
a passing `turn_review` receipt. `/example_review_probe:status` shows what happened. It's an example for mod authors.
OMD+ and OMD Core don't install it.

Read it if you're building a mod that starts [read-only agents](../../reference/agents.md#agentsspawn) or submits
[receipts](../../reference/contracts.md#receiptssubmit).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./review_probe review_probe
cd review_probe
pnpm test
```

`mod.test.json` sends a completed `turn_end`, makes `agents.spawn` fail with `route_unavailable`, and checks that
`status` returns `{status: 'denied', reason: 'route_unavailable'}`.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/review_probe` and `omd mods
enable example_review_probe`, then grant `lifecycle`, `agents`, `contracts`, `fs.read`, `store` and `commands`. [Trust
and permissions](../../../docs/trust-and-permissions.md) explains what each grant allows. It needs a route named
`reviewer`.

## What to look at

- The `turn_end` handler and `evidence.read` with `max_bytes`.
- `workspace.snapshot`, `agents.spawn` through `api.host.tryCall`, and `agents.wait`.
- `receipts.submit` with `candidate_sha256`, the agent's `evidence` and `agent` handle, and `agents.cancel` after it.
