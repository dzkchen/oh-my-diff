# omd_cursor

Lets a session use Cursor models through your Cursor account and the official
[Cursor TypeScript SDK](https://cursor.com/docs/sdk/typescript). It's experimental, and no install profile includes it. It isn't yet
verified on a live Cursor account.

## Turn it on

Install it from the Available group in `/mods`, turn it on and approve its trust dialog, or run:

```sh
omd install omd_cursor
omd mods enable omd_cursor
```

Turning it on asks permission to run `node` outside the sandbox (the `os` grant), because setup installs the SDK,
reaches the network and writes the mod store. Then run `/cursor setup` in a session.
[Use Claude or another provider](../../../docs/use-other-providers.md) walks through sign-in, API keys and adding
accounts. [Manage mods](../../../docs/manage-mods.md) covers the other ways to turn a mod on or off.

## Use it

| Command | What it does |
| --- | --- |
| `/cursor setup [NAME]` | Install the SDK, enroll in the browser, list models and publish them to `/model` (`/cursor login` is the same); `NAME` adds another account |
| `/cursor remove NAME` | Drop an account's models and route, and ask to remove OMD's copy of its key |
| `/cursor` | Show the SDK version, each account and its key expiry, the published models, which Cursor features are turned off, and how billing and the context window work |
| `/cursor usage` | Show each recent run's raw list cost and charged cost, runs still unsettled, and the plan snapshot |
| `/model` | Pick a Cursor model; the thread switches provider from its next turn and keeps its history |

Removing an account doesn't revoke its key. The key stays valid at Cursor until you revoke "Oh My Diff" under API keys
in your Cursor dashboard.

An account `NAME` starts with a lowercase letter, then lowercase letters, digits, `_` or `-`, at most 24 characters.
Two accounts can't differ only by `_` and `-` (`my_team` and `my-team`), because Codex gives them one usage limit.
For example, `/cursor setup work` enrolls a second account, whose models appear in `/model` as `cursor-auto.work`.

Run `/cursor setup` again when the key expires or after changing the SDK dependencies. Each run is a fresh enrollment
that replaces the stored key. A denied, abandoned or timed-out login leaves any existing enrollment untouched.

Setup gives up after 30 minutes overall, 2 minutes for the `pnpm` install and 1 minute for handing the key to
`omd-mod`. Each timeout says to run `/cursor setup` again.

## Settings

It has no settings.

## Needs and limits

- Node 22.18 or later and `pnpm` on your `PATH`, and `omd-mod` (the installer links it into `~/.local/bin`). The SDK
  isn't bundled: setup installs `@cursor/sdk@1.0.35`, and Cursor's license applies.
- `omd-mod` stores the API key for `omd_cursor` in the mod store's credential file (mode 0600, readable by your user,
  like `~/.codex/auth.json`), behind the credential gateway. Neither the mod nor the model receives it.
- The SDK dependency tree is pinned in the service grant and launched from a private snapshot. A custom SDK entrypoint
  (`node setup.mjs SDK_ENTRY`, for tests) must be in its own directory, separate from the mod store. Setup refuses one
  that contains the store.
- Allowed requests count toward `host.json` `limits.requests`. Cursor bills these requests directly, so OMD sets no
  money aside for them before they run.
- The SDK runs locally, with no cloud agent and no repository upload. Cursor's built-in tools, `.cursor` settings,
  rules and MCP servers are off, so the agent reaches your repository only through OMD tools, under OMD's sandbox,
  approvals and mods. Hosted web search isn't offered. On macOS the SDK's own sandbox is on as well. On Linux it is
  off, because it can't create its user namespace inside the provider service's sandbox.
- Cursor keeps its own system prompt and context. Codex's base instructions aren't sent. Pending tool calls expire
  after ten minutes. Interrupting Codex, or starting a new turn in the same thread, cancels the earlier Cursor run,
  including one still starting.
- At most 16 models are listed across accounts, each account's default first. The catalog assumes a 200K-token
  context window. `/profile window` (in `omd_profiles`) can lower it, so Codex compacts sooner; Cursor serves no more.
- Cursor settles billed cost minutes after a run ends. Each run's cost is matched to the request that ended it by the
  token counts of its turns; a run that can't be matched unambiguously within five minutes stays unsettled in
  `/cursor usage`. The charge then appears in `/status`. A zero charge can mean
  plan-included usage, your own API key (BYOK) or credit-grant usage. The SDK doesn't say which.
- Each account's route publishes a status (SDK installed, key stored and unexpired, its models, and why it isn't usable)
  that `/profile` and the router read. The mod refreshes it a second after start, every 10 minutes while a status is
  older than that, on `/cursor`, and after setup or removal. It runs no process to do so, so nothing can time out. Its
  usage row is only the plan usage Cursor reports, never an estimate.
- `/status` shows each account's plan usage as its own row (`Cursor`, `Cursor (work)`), from the same dashboard call as
  below.
- Plan usage, shown beside the account in `omd_profiles`, is read at most once a minute after a run, so it can be a
  run behind. It comes from an undocumented Cursor dashboard call that may break with any SDK update.
- When Cursor refuses a request for plan usage or rate limits, the turn fails as `rate_limit_exceeded`. OMD never
  falls back to another route or a paid API key.
- With the mod off, nothing runs. On, in a session on another provider, it only republishes the models at start. In
  a Cursor session it also reads the usage log after each turn, then once a minute for six minutes.

## More

- [Use Claude or another provider](../../../docs/use-other-providers.md)
- [Included mods](../../../docs/collection.md)
- [`omd_profiles`](../omd_profiles/README.md) switches between accounts
- [Routes](../../reference/routes.md) and [credentials](../../reference/credentials.md) in the mod API
  reference
