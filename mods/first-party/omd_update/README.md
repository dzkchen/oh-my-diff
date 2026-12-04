# omd_update

Tells you when a newer Oh My Diff release or first-party mod update is out and lets you control how OMD updates. It's on by default in OMD+
and OMD Core.

## Turn it off

`/mods` can't turn it off, because OMD requires it. Turn it off from a shell:

```sh
omd mods disable omd_update
```

[Manage mods](../../../docs/manage-mods.md) covers the other ways to turn a mod on or off.

## Use it

| Command | What it does |
| --- | --- |
| `/update` | Show the installed and newest versions and the release notes. Change the update settings. |
| **Update now** (in `/update`) | Queue the update for the next start. |
| **Update mods** (in `/update`) | Queue first-party mod updates published between releases for the next start. |
| `omd update` | Install the newest release from a shell. |
| `omd update rollback` | Undo the last update from a shell. |

A fresh session mentions a newer release once a day until you pick **Remind me in a week** or **Skip this version**.

## Settings

Change settings in `/update`, or with `omd update` in a shell (see the [install guide](../../../docs/install.md)).

| Setting | Default | What it does |
| --- | --- | --- |
| `checks` | `on` | Check for new releases (`on` or `off`). |
| `auto` | `off` | Install updates automatically (`on` or `off`), including first-party mod updates. |
| `channel` | `stable` | `stable`, `prerelease` or `nightly`. |
| `cadence` | `daily` | Check `daily` or `weekly`. |
| `pin` | empty | Stay on an exact version. Empty follows the channel. |

## Needs and limits

- It asks to add `/update`, check for update news when a session starts, read the update status OMD passes in its
  environment, keep its state and draw its notice and panel. The capabilities are `commands`, `lifecycle`, `exec`,
  `store` and `terminal` (see [Trust and permissions](../../../docs/trust-and-permissions.md#what-a-mod-can-do)).
- A running session is never replaced. A release installs beside it when OMD next starts, and open sessions keep
  their version until they restart. Its first-party mod changes apply at the first start with no other session open.
  A release that changes the mod API waits until no other session is open.
- First-party mod updates keep your OMD version and each mod's on or off state. Automatic ones download in the
  background and install when OMD next starts with no other session open; a version pin turns them off.
- Automatic updates skip mods you installed yourself.
- An update that fails once isn't retried automatically.
- Nightly is opt-in. Stable and prerelease never offer it.
- Inline sessions (started with `--no-alt-screen`) don't show the update notice. `/update` still works.

## More

- [Included mods](../../../docs/collection.md)
- The [install guide](../../../docs/install.md), which covers `omd update`
