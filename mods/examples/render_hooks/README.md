# render_hooks

Redraws four built-in terminal components with render interceptors. It replaces the spinner with a rotating frame, the
header and elapsed seconds. It boxes collapsed `exec`, `mcp` and `dynamic` tool calls under a title with the tool name.
It puts a word count above the first final assistant message and a waiting note above a live question. It's an example
for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that uses [render
interceptors](../../reference/render-hooks.md#render-interceptor-and-hook-results) on [render
components](../../reference/render-hooks.md#render-components) such as
[`tool_call`](../../reference/render-hooks.md#tool_call-props).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./render_hooks render_hooks
cd render_hooks
pnpm test
```

`mod.test.json` renders a spinner at 5 seconds and checks that the mod answers with a `line` that starts with `◓` and
ends with `· 5s`.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/render_hooks` and `omd mods
enable render_hooks`, then grant `terminal`. [Trust and permissions](../../../docs/trust-and-permissions.md) explains
what each grant allows.

## What to look at

- `api.intercept('render', {match: {component, lifecycle, props}}, ...)` for each component.
- The spinner handler, which returns its own `{tree}` without calling `next`.
- The other handlers, which call `next(event)` and wrap or extend `inner.tree`.
