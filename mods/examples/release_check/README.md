# release_check

Runs a repository check and completes the task only when it passes. It registers the `release_check@1` contract, whose
`complete` gate needs a `checks` receipt. Its `check` tool runs `test -d src`, writes evidence, counts runs in the
store, submits the receipt and asks the host to complete the task. It also hides the built-in `/plan` command, stops and
retries any message that contains `TODO`, and draws the built-in list component as its own list. It's an example for mod
authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that uses [contracts](../../reference/contracts.md#completion-and-integration-gates),
[`exec.run`](../../reference/running-commands.md#execrun), [built-in
controls](../../reference/commands-and-composer.md#built-in-controls), [stopping and retrying a
response](../../reference/model-requests.md#stopping-a-response-and-retrying) or [list
rows](../../reference/render-hooks.md#list-rows-terminal_lists_v1).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./release_check release_check
cd release_check
pnpm test
```

`mod.test.json` mocks each host call and checks that `check` returns the `task.complete` result. It then runs a
`response_stream` message containing `done TODO` through the interceptor, without an expected value.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/release_check` and `omd mods
enable release_check`, then grant `tools`, `commands`, `exec`, `fs.read`, `store`, `contracts`, `builtins`, `middleware`
and `terminal`. [Trust and permissions](../../../docs/trust-and-permissions.md) explains what each grant allows.

## What to look at

- `api.contract` and `api.builtins({commands: {hide: ['plan']}})`.
- In `check`: `workspace.snapshot` before and after with `expected`, `exec.run`, `evidence.write`, `store.put` with
  `expected_revision`, `receipts.submit` and `task.complete`.
- The `response_stream` interceptor, which returns `{stop, retry: {inject}}`.
- The `render` interceptor for `list`, which returns a `list` component with `rows` and a `release_check:picked` action.
