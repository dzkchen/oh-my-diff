# omd_claude_cli

Lets a session use Claude models through the official Claude CLI and your Claude plan (Pro, Max, Team or
Enterprise), or through your Anthropic Console login. It's experimental, and no install profile includes it.

## Turn it on

Install it from the Available group in `/mods`, turn it on and approve its trust dialog, or run:

```sh
omd install omd_claude_cli
omd mods enable omd_claude_cli
```

Turning it on asks permission to run `claude` and `node` outside the sandbox (the `os` grant), because
`claude auth login` and the setup script need your real home directory and network. Then run `/claude login` in a
session. [Use Claude or another provider](../../../docs/use-other-providers.md) walks through sign-in, billing and
several accounts. [Manage mods](../../../docs/manage-mods.md) covers the other ways to turn a mod on or off.

## Use it

| Command | What it does |
| --- | --- |
| `/claude login [NAME]` | Sign in with your Claude plan; `NAME` adds another account. If `claude auth status` already reports that account signed in, it skips the browser and says so |
| `/claude login api [NAME]` | Sign in with Console API credits; skips the browser the same way when already signed in with an API key |
| `/claude remove NAME` | Drop an account's models and route; a named account is also signed out |
| `/claude code CODE` | Send the code the sign-in page shows to a running login |
| `/claude` (or `/claude status`) | Show the CLI version, each account's login and billing, and whether models are published. If the CLI is missing or older than `2.1.307`, it says so and what to run; if the CLI version changed since an account's models were read, it says to rerun `/claude login` |
| `/model` | Pick a Claude model; the thread switches provider from its next turn and keeps its history |

An account `NAME` starts with a lowercase letter, then lowercase letters, digits, `_` or `-`, at most 24 characters.
Two accounts can't differ only by `_` and `-` (`my_team` and `my-team`), because Codex gives them one usage limit.
For example, `/claude login work` signs in a second account, whose models appear in `/model` as
`claude-opus-5-5.work`.

Bare `/claude login` uses your normal Claude Code login (`~/.claude`). A named account never touches that login. It
signs in under its own Claude CLI config directory, `<store>/routes/claude/accounts/NAME` (`CLAUDE_CONFIG_DIR`), with
its own saved sign-in (a Keychain item on macOS, `.credentials.json` in that directory on Linux). Each account gets
its own route (a model setup in `host.json`), `claude` or `claude-NAME`, and a request runs under the account the
model belongs to. A model other than an account's default is billed on the shared rate.
That's the plan, or provider billing if any account uses Console API credits.

`/status` shows the plan's 5-hour and weekly limits with reset times, and which billing source is in use. Each account
has its own row (`Claude`, `Claude (work)`). An expired login or a model your account lacks is refused with a message
naming `/claude login`.

Each account's route (`claude`, `claude-NAME`) publishes its status: whether the CLI is installed and supported, whether
the account is signed in, its models, its latest 5-hour and weekly usage, and why it can't be used. `/profile` shows
it and the subagent router skips an account that isn't usable. The mod checks a second after start and then every 10
minutes while the status this OMD process last published is older than that, after `/claude`, and after a login or
removal; on a host without route status it doesn't check. The version check and each sign-in check stop after 10 s. A
usage window without a reset time lasts until the next check.

OMD never switches between plan limits and API credits on its own. The choice is stored and changes only when you run
`/claude login` or `/claude login api` again.

## Settings

Change settings in `/mods`.

| Setting | Default | What it does |
| --- | --- | --- |
| `extra_usage` | `true` | Keep working on paid extra usage when the plan limit is reached, if your account allows it. `false` stops as soon as a response reports extra usage, which may still be billed. A `settings/omd_claude_cli.json` (or `.yaml`) in the mod store wins over `/mods`, as for any mod. If the mod is selected in more than one scope, every one of them must allow it, and a settings file it can't read stops at extra usage. |

## Needs and limits

- You need Claude CLI `2.1.307` or later and Node 22.18 or later on your `PATH`. `/claude login` checks that both
  exist and says what to install. It enforces the CLI version but doesn't check the Node version. Any 2.x CLI from
  `2.1.307` on is accepted, so you can leave Claude Code's auto-update on. Run `/claude login` again after upgrading
  the CLI; `/claude` tells you when an account's models were read with another CLI version.
- Models are the ones your plan offers, read from the installed CLI at login. At most 16 are listed across accounts.
- Plan usage shows no charge. Anthropic bills Console usage, and each request's cost (the CLI's list-price figure)
  counts against your OMD budget and allowance alerts.
- A request for a model other than the selected one is refused.
- Claude models are picked in `/model` inside a session; `codex exec` can't run on Claude (see
  [Switching to a provider's model](../../reference/routes.md#switching-to-a-providers-model)).
- Requests reach Anthropic labelled `oh-my-diff` instead of as headless CLI traffic, and each one is set up to reuse the
  previous request's prompt cache (Anthropic caches only prompts above a minimum length).
- Each request starts a fresh CLI process, adding a fraction of a second. A CLI that has not finished 30 minutes after
  starting (for example one that never sends its request) is stopped with its child processes and the request fails
  with `claude_upstream_incomplete`. Retry it, and if it repeats, check `/claude` or update the CLI.
- Earlier reasoning isn't sent back to Claude. Images are forwarded.
- Setup raises the limit for each subagent (a helper agent the main agent starts for part of a task) in `host.json`
  `worker_limits` to at least 300 requests and a day, within the session's `limits`. Higher values you set are kept.
- After the mod updates, the next session re-applies its setup to `host.json` for the accounts you already signed
  in: the routes, the provider service and these limits, keeping higher limits and other routes you set. It doesn't
  sign in again or reread the model list; run `/claude login` for that. If it fails, the session says why.
- After a switch to Claude, OpenAI first rewrites the earlier OpenAI compaction summary as plain text, which costs one
  OpenAI request. If that fails, Claude continues without the summary and a warning shows. OpenAI's encrypted
  reasoning isn't sent.
- A prompt over the model's context window is refused (`context_length_exceeded`).
- When the CLI offers a 1M-token variant of a model (such as `sonnet[1m]`), it is listed as its own model, for example
  `Claude Sonnet 5 (1M context)`, with the window the CLI reports. `/profile window` (in `omd_profiles`) can lower
  any Claude model's window, so Codex compacts sooner.

## More

- [Use Claude or another provider](../../../docs/use-other-providers.md)
- [Included mods](../../../docs/collection.md)
- [`omd_profiles`](../omd_profiles/README.md) switches between accounts with `/profile` and `Alt+s`
- [`omd_subagent_router`](../omd_subagent_router/README.md) runs subagents on Claude while another model leads
- [Routes](../../reference/routes.md) and [credentials](../../reference/credentials.md) in the mod API
  reference
- Credit: based on [pi-claude-bridge](https://github.com/elidickinson/pi-claude-bridge) by Eli Dickinson (MIT);
  reimplemented over the OMD mod API. See [THIRD_PARTY_NOTICES.md](../../../THIRD_PARTY_NOTICES.md).

OAuth codes entered with `/claude code CODE` go directly to the managed login process; they are not published on mod channels.
