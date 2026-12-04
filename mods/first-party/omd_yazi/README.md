# omd_yazi

Runs the [yazi](https://yazi-rs.github.io) file manager inside the session. It's experimental, and no install profile includes it.

## Turn it on

Install yazi first, following the [installation guide](https://yazi-rs.github.io/docs/installation) (Homebrew:
`brew install yazi`). Without it `/yazi` says so. Then turn on `omd_yazi` in `/mods`, or run:

```sh
omd install omd_yazi
omd mods enable omd_yazi
```

[Manage mods](../../../docs/manage-mods.md) covers the other ways to turn a mod on or off.

It runs `yazi` outside the sandbox with your real `HOME`, without network, and with your `EDITOR`, `VISUAL`,
`XDG_CONFIG_HOME` and `YAZI_CONFIG_HOME`. Trusting the mod allows that for the `yazi` program only. The first start
asks once per `yazi` binary, and again when the binary changes.

## Use it

`/yazi [path]` starts yazi, with keys, mouse and colors passed through (image previews don't show). The files you pick
become `@path` mentions in the prompt when you leave it.

| Command | What it does |
| --- | --- |
| `/yazi [path]` | Start yazi in `path` (relative to the session's current directory); while it runs, focus it again |
| `/yazi --stop` (or `stop`) | Close it without inserting mentions. Open a directory named `stop` with `/yazi ./stop` |

Pick files with yazi's open action (`Enter`) or its chooser keys. When yazi quits (`q`), the picked paths are inserted
at the prompt's cursor as `@relative/path`, or `@"quoted path"` when the path has spaces. `Ctrl+]` leaves yazi for the
prompt without closing it. If you entered yazi's workspace panel from the dock, the first `Ctrl+]` returns to the panel
and the second to the prompt. To focus yazi again, press `Ctrl+]` or click its area. A failed exit shows yazi's last
output line in a notice.

Without a `path`, yazi starts where it last ended in this thread, if that's inside the session's root folder. Otherwise
it starts in the session's current directory.

## Settings

Change settings in `/mods`.

| Setting | Default | What it does |
| --- | --- | --- |
| `placement` | `panel` | `panel`: a Yazi tab in the `omd_workspace` dock. `full`: yazi takes the screen above a compact chat. |

`panel` needs `omd_workspace` on and falls back to `full` without it. `full` uses the workspace's full screen mode when
`omd_workspace` is on. In a thread where yazi isn't running, the Yazi tab says how to start it.

## Needs and limits

- It asks to add commands, draw in a terminal pane, keep its state, run `yazi` outside the sandbox without network
  access, insert text at the prompt, use the workspace's panel and follow when the workspace shows or hides it. The
  capabilities are `commands`, `terminal`, `store`, `exec`, `os`, `pty`, `composer`, `inventory`, `services`, `lifecycle`
  and `events` (see
  [Trust and permissions](../../../docs/trust-and-permissions.md#what-a-mod-can-do)).
- At most 16 mentions are inserted. Paths outside the session's root folder are skipped, and a notice says how many were
  skipped and why.
- It needs an OMD host with the experimental terminal pane API (host feature `terminal_pty_v2`).
- One yazi runs per thread. It stops when you switch threads or OMD reloads, and its layout goes with it. If the
  workspace is turned off or the panel is removed while it runs, yazi moves to the full screen layout.

## More

- [Included mods](../../../docs/collection.md)
- [`omd_workspace`](../omd_workspace/README.md), whose dock can show the yazi panel
- [`omd_files`](../omd_files/README.md), a file manager drawn by OMD itself
