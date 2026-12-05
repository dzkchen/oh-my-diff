# workflow

Registers the `paired_review@1` contract, which requires a checkpoint, host checks, workspace integration and three
separate-agent reviews before completion. Its `workflow` tool shows the active contract, and its `no_delegation` tool
stops `agents.spawn` for the rest of the task. It's an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that [registers a contract](../../reference/contracts.md#registering-a-contract) or
adds [restrictions](../../reference/contracts.md#scoped-restrictions).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./workflow workflow
cd workflow
pnpm test
```

`mod.test.json` mocks `contract.status` and `contract.restrict`, then checks that `workflow` returns the contract status
and `no_delegation` returns `agents.spawn` in `restrictions`.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/workflow` and `omd mods enable
workflow`, then grant `contracts` and `tools`. [Trust and permissions](../../../docs/trust-and-permissions.md) explains
what each grant allows.

## What to look at

- The `ContractDocument` passed to `api.contract`, with its `complete` gate receipts, `producer`, `bind` and
  `blocking_findings`.
- `contract.status` and `contract.restrict`.
