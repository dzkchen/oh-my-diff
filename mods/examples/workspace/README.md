# workspace_author

Moves and renames workspace files with hash checks. Its `move` tool reads the files, then moves one file and writes the
caller's companion rewrites in a single transaction that fails if any file changed. Its `workspace_pre_rename` handler
proposes edits to the companion files in the `companions` setting, and `request_rename` asks the host for a rename. It
also saves the last `workspace_change` it sees. It's an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that uses [workspace reads and
transactions](../../reference/workspace-files.md#workspace-reads-and-transactions),
[`workspace.request_rename`](../../reference/workspace-files.md#workspacerequest_rename) or
[`workspace_change`](../../reference/workspace-files.md#workspace_change-delivery).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./workspace workspace
cd workspace
pnpm test
```

`mod.test.json` sends a `workspace_change` event, then calls `move` to move `src/old.ts` to `src/new.ts` and rewrite
`src/index.ts`, with `workspace.read` and `workspace.transaction` mocked, and checks the transaction result.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/workspace` and `omd mods enable
workspace_author`, then grant `store`, `tools`, `fs.read` and `fs.write`. [Trust and
permissions](../../../docs/trust-and-permissions.md) explains what each grant allows.

## What to look at

- `workspace.read` and `workspace.transaction` with `expected` hashes, `writes` and `renames` in `move`.
- The `workspace_pre_rename` handler, which returns `{status: 'ready', expected, writes}` or `{status: 'fallback',
  reason}`.
- `workspace.request_rename` in `request_rename`.
