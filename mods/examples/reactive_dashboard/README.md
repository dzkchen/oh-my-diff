# reactive_dashboard

Shows a filter input and a summary line in the sidebar, built from reactive state. Submitting the input sets the query
and counts searches. `/reactive_dashboard:stream` publishes on the mod's channel, which starts a 100 ms timer that
counts ten ticks. The mod adds the tick count under the spinner, and `/reactive_dashboard:focus` focuses the input. It's
an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that uses [reactive
state](../../reference/state-and-storage.md#reactive-state-reactive_state_v1),
[channels](../../reference/events-and-lifecycle.md#eventspublish),
[timers](../../reference/events-and-lifecycle.md#timers-timers_v1) or [render
hooks](../../reference/render-hooks.md#render-interceptor-and-hook-results).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./reactive_dashboard reactive_dashboard
cd reactive_dashboard
pnpm test
```

`mod.test.json` runs `search` with ` logs `, then sends a `draw` terminal event and checks that the input shows `logs`
and the summary reads `logs · 1 searches · 0 ticks`.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/reactive_dashboard` and `omd
mods enable reactive_dashboard`, then grant `terminal`, `commands`, `store` and `events`. [Trust and
permissions](../../../docs/trust-and-permissions.md) explains what each grant allows.

## What to look at

- `api.atom`, `api.member`, `api.derive` and `api.subscribe` at the top of `activate`.
- `events.publish`, the `channel` handler and `events.schedule` with the `timer` handler.
- The `terminal` patch, whose input submits through the `search` command.
- `terminal.pane` with `action: 'focus'` in `focus`.
