# omd_awake

Keeps the computer awake while a turn, a subagent (a helper agent the main agent starts) or an automation run is
working, and lets it sleep a short while after they finish. It's experimental, and no install profile includes it.

## Turn it on

Install it from the Available group in `/mods`, or run:

```sh
omd install omd_awake
omd mods enable omd_awake
```

[Manage mods](../../../docs/manage-mods.md) covers the other ways to install and turn on a mod.

It asks for the `power` grant (keep the computer awake).

## Use it

`/awake` replaces Codex's experimental "Prevent sleep while running". While the mod is on, that feature is gone from
the session: no `/experimental` row, no `codex features list` entry, and `prevent_idle_sleep` in `config.toml` has no
effect. Turning the mod off brings it back as you left it.

It prevents idle sleep (like `caffeinate -i` on macOS; on Linux through `systemd-inhibit` or `gnome-session-inhibit`)
and the display can still turn off. Closing the lid sleeps the computer as usual: OMD no longer keeps a closed laptop
running, and `lid_closed` holds are answered with `lid_closed: false`.

While it keeps the computer awake, the mod has a hold on sleep. The commands and status line call that holding.

| Command | What it does |
| --- | --- |
| `/awake` | Show whether it's holding now, and the settings |
| `/awake on`, `/awake off` | Turn keeping awake on or off without turning off the mod. It starts on. |
| `/awake grace SECONDS` | Grace period, 0 to 3600 |
| `/awake battery PERCENT` | Battery floor, 0 to 100 |
| `/awake hours HOURS` | Maximum hours, 1 to 24 |

For example, `/awake battery 40` stops holding at 40% battery. A change applies within a second.

- The status line shows `awake` while it holds, `awake: winding down`
  during the grace period, and `awake off: <reason>` after a safeguard stopped it.
- Every hold ends when the agents finish and the grace period passes, when you turn off the mod, when the session
  ends and when OMD exits or crashes.
- It checks once a minute and renews the hold each time. A safeguard releases the hold, shows a
  toast and sends a desktop notification. The computer then sleeps normally until the agents go idle, and the next turn
  after that holds again.

### Safeguards

- Battery at or below `battery_floor` while on battery (`pmset -g batt` on macOS, `/sys/class/power_supply` on
  Linux).
- On macOS, Low Power Mode on, or heavy thermal pressure (the `thermalpressurelevel` and `lowpowermode`
  notifications).
- `max_hours` of continuous holding. A hold also expires at the host after that time, even if the mod stops running.

## Settings

| Setting | Default | What it does |
| --- | --- | --- |
| `enabled` | `true` | Stay awake while agents work (`/awake on`/`off`) |
| `grace_seconds` | `120` | Stay awake this long after the last turn or subagent finishes (0 to 3600) |
| `battery_floor` | `20` | Stop at or below this battery percent while on battery (0 to 100) |
| `max_hours` | `4` | Stop after this many hours of continuous work (1 to 24) |

Change settings in `/mods` or with the `/awake` commands above.

## Needs and limits

- On Linux a hold needs `systemd-inhibit` or `gnome-session-inhibit`. Without either, the hold has no effect and the
  mod doesn't say so.
- A subagent that is still running when a turn ends keeps the hold. One that a mod starts while no turn runs is held
  from the next turn.
- If you turn the mod off, its hold ends at the next event in that session, or at its maximum duration.
- Automation runs count when they run as turns in a session.

## More

- [Included mods](../../../docs/collection.md)
- [Power holds](../../reference/sessions-and-turns.md#power-holds-power_hold_v1) in the mod API reference
