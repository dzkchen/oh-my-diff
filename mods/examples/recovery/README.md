# recovery

Replaces the compaction decision and the turn context. Compaction starts at 16,000 tokens or at the token limit if that
is lower, with a summary prompt that keeps failed hypotheses, remaining acceptance criteria and exact file paths. The
context tells the agent to revalidate failed hypotheses and remaining acceptance work before retrying. It's an example
for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that answers the [`compaction`](../../reference/events-and-lifecycle.md#compaction) or
[`context`](../../reference/events-and-lifecycle.md#context) event.

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./recovery recovery
cd recovery
pnpm test
```

`mod.test.json` sends a `compaction` event with a 32,000-token limit and checks that the mod returns a threshold of
16,000 and its summary prompt.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/recovery` and `omd mods enable
recovery`, then grant `compaction` and `context`. [Trust and permissions](../../../docs/trust-and-permissions.md)
explains what each grant allows.

## What to look at

- `api.replace('compaction', ...)`, which returns `{threshold, prompt}` from `token_limit` and `context_window`.
- `api.replace('context', ...)`, which returns `{text}`.
