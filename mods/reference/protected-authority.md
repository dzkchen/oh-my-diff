# Protected authority (macOS)

Use it when you reason about what OMD protects and where that protection ends on macOS. On Linux the runner and mod
commands use Landlock and seccomp instead of Seatbelt; see
[Runner sandbox on Linux](host-model.md#runner-sandbox-on-linux) and
[The sandbox on Linux](running-commands.md#the-sandbox-on-linux). For what a user sees, see
[Trust and permissions](https://github.com/dzkchen/oh-my-diff/blob/main/docs/trust-and-permissions.md).

Host behavior outside the mod API.

## The trust model

An installed user-scope mod is trusted like an npm package: once you trust it, it runs with the capabilities you
granted, as your user. OMD doesn't defend against you, an administrator, or an unsandboxed process running as your
user. It defends against the agent and against accidents.

| Protection | What it stops |
| --- | --- |
| `protected_paths` | Commands the agent runs in its Codex sandbox can't read or write the mod store, workspace leases, `host.json` or secret files |
| User-only operations and package confirmation | Install, update, trust and credential enrollment need the user in a native confirmation; the agent, a mod's text or a package's scripts can't approve a new capability |
| Admission budgets | A mod can't flood the host: host-call, runner-time and queue limits ([Limits](limits.md)) |
| Credential gateway and redaction | Mods and sidecars use credentials only through the host, bound to an origin; tokens and secrets are redacted from output and logs |
| Seatbelt runner | On macOS each `omd-runner` runs under a deny-by-default sandbox profile, with `eval` and WebAssembly code generation off. On Linux it locks itself down with Landlock and seccomp ([Runner sandbox on Linux](host-model.md#runner-sandbox-on-linux)) |
| Source pins | User-scope source edits reload under the existing declared grants. Project-scope mods, and user-scope mods inside a repository an agent session can write, pin the exact source digest: changed source stays unloaded (`source_changed`) until the user trusts it again |
| Program pins | Programs in the repository, temporary roots or other agent-writable paths are pinned by hash. System and Homebrew programs outside those roots use the mod's allow-list without a hash prompt |

Commands Codex runs in its sandbox can't reach the protected files. Commands it runs without the sandbox (approved
escalations, allow rules, full access, an external sandbox) can, because they run as the same user.

## Credentials and secrets

Credential profiles, secrets and sign-in tokens are files with mode 0600 in the mod store, behind the credential
gateway. The host attaches a token only to requests for the enrolled origin and no API reads it back. A mod's own
secrets are placed in the environment of its sidecar (`OMD_SECRETS`), so that sidecar can read them.

## Evidence and contract state

The task ledger, contract state and revision logs are plain files in the mod store. They carry no anchors or
signatures, so they catch accidents (a torn write, a stale writer) but not a same-user process that rewrites them.

## What a same-user process can do

| Asset | A same-user process can |
| --- | --- |
| Grants | Edit `mods.json` and so change what loads |
| Credential tokens | Read the 0600 store, like `~/.codex/auth.json` and other files the user can read |
| Mod secrets (`OMD_SECRETS`) | Read them from the store or a sidecar's environment |
| Ledger and contract state | Edit or delete the files |
| The runner | Replace the `omd-runner` binary |
| Peer mailboxes | Write or read them ([peers](sessions-and-turns.md#peer-sessions-peer_sessions_v1)) |
