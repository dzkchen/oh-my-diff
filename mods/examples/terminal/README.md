# terminal

Customizes the terminal with one `terminal` patch. It adds an activity pane to the sidebar, a copy button and shortcut
help above the composer, a review settings dialog, a status item, theme colors and two key bindings. Its
`/terminal:copy_selection` command copies the selected transcript text to the clipboard. It's an example for mod
authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that changes the [terminal
UI](../../reference/terminal-ui.md#views-sites-layouts-and-components), sets [theme
keys](../../reference/terminal-ui.md#theme-keys) or uses [selection and
clipboard](../../reference/terminal-operations.md#selection-and-clipboard).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./terminal terminal
cd terminal
pnpm test
```

`mod.test.json` sends a `draw` terminal event and checks the whole patch, including `Latest event: draw` in the sidebar.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/terminal` and `omd mods enable
terminal`, then grant `terminal` and `commands`. [Trust and permissions](../../../docs/trust-and-permissions.md)
explains what each grant allows.

## What to look at

- `api.on('terminal', ...)` and its `sites`: `sidebar` and `above_composer` use `mode: 'wrap'` with a `slot` so other
  mods' components stay visible, and `dialog` uses `mode: 'replace'`.
- Component `action` values: `{command}`, `{command, args}` and `{copy, label}`.
- `theme` and `keybindings`, with `focus` and `submit` actions.
- `terminal.selection` and `terminal.copy` in `copy_selection`.
