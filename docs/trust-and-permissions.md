# Trust and permissions

Turning on a mod lets it run with the permissions you approve. Most permissions stay within Codex's sandbox;
[authority grants](#authority-grants) can let a mod run programs outside it, use the network or answer approvals.

## Installing doesn't turn a mod on

Installing a mod puts it on disk. Turning it on lets it run, starting with your next message. Both steps show the
mod's source, license and the permissions it asks for, and ask you before going on. In `/mods` this summary is the
trust dialog. `omd install` and `omd mods enable` show the same summary in the shell; `omd install` asks once and does both
steps unless you pass `--off`. Trusting a mod means you accept this exact content with those permissions.

The curated directory includes supported first-party mods, experimental mods and ports adapted from Claude Code.
Experimental entries are not fully tested; listing does not guarantee a security review. Check each entry's support
status and source before trusting it. OMD shows permissions and asks before you turn any mod on.

Enabling a user-scope mod trusts its editable source. Source-only edits reload without asking again; newly declared
capabilities or secret environment names need renewed trust. Project-scope mods, and user-scope mods kept inside the
repository you run OMD in, also pin a digest (a hash) of their files, because the agent can edit the repository:

- A project-scope mod stops after any edit to its folder, even whitespace. Review it again with
  `omd mods update ID`.
- Mods from the curated directory are pinned to a commit and a hash, and OMD refuses a download that differs
  (`package_integrity_failure`).

OMD's own updates re-trust the first-party mods they ship. `omd update`, the next `codex` start and `/update` name
each permission a mod gained.

## What a mod can do

Each permission a mod asks for is a capability: a name in the mod's manifest (`mod.json`), such as `fs.read`. A
capability allows one group of host calls, the requests a mod makes to OMD to read a file, run a program or draw on
screen (see the [glossary](../mods/reference/glossary.md#trust-and-authority)). A mod can make only the host calls
that its capabilities allow and that you trusted. Anything else fails with `capability_denied`. Most capabilities
stay inside Codex's own limits, for example:

- `fs.read` and `fs.write` read and change files in the [workspace](glossary.md#stores-scopes-and-trust): the Git
  repository around the folder you run `codex` in, or that folder outside a repository.
- `exec` runs programs in the session's sandbox, the same one Codex uses for the agent's commands.
- `terminal` draws status lines, panels and dialogs.
- `tools` adds tools the model can call.

The [capabilities reference](../mods/reference/capabilities.md) lists every capability and what it allows.

A mod never calls another mod directly or shares its state. Mods exchange data only through the host, by calling a
service another mod provides with `api.services.call`, or by publishing and subscribing to channel events. A
service provider keeps its own grants and storage. The reference describes
[service dispatch](../mods/reference/host-model.md#service-dispatch-service_dispatch_v1) and
[channels](../mods/reference/events-and-lifecycle.md#channels-and-timers-events_v1).

Codex and the host control the sandbox, approvals and credentials. A mod gets more access only through the authority
grants below.

## The sandbox

Mod code runs outside the `codex` process, in `omd-runner`, OMD's mod runner, which embeds the V8 JavaScript
engine:

- Each mod package gets its own runner processes, never shared with another package.
- Each runner runs under a sandbox that denies by default: a macOS sandbox profile, on Linux Landlock and seccomp, or on
  Windows an app container with a restricted token. The runner may start only itself (on Windows nothing), can't write
  files and has no network. Without the sandbox OMD refuses to run mods, except on Linux
  in a [container you declared as the boundary](../mods/reference/running-commands.md).
- V8 limits its old-generation heap to 64 MiB, with string evaluation (`eval`) and WebAssembly code generation off.
  The host separately kills a runner whose physical memory footprint exceeds 512 MiB.
- A callback is one call from the host into a mod's code. By default, callbacks other than render hooks get fresh
  contexts, so module variables don't survive between calls. A mod that opts into experimental
  `session_activation_v1` can retain them across session callbacks
  ([callback lifetime](../mods/reference/host-model.md#callback-lifetime)).

Everything a mod does outside its runner, such as reading a workspace file, running a program or drawing a panel, goes
through host calls. The host checks every call against the mod's capabilities and records it. A callback may make up
to 512 host calls, with 1 MiB of arguments and results in total. A mod whose callbacks fail five times in a row is
turned off ([fault limit](../mods/reference/host-model.md#fault-limit)). If a runner crashes, Codex keeps running.
The [limits reference](../mods/reference/limits.md) has every limit.

Programs a mod runs with `exec` use the session's sandbox, so they're limited the way the agent's commands are. On
Windows that sandbox is weaker in a few ways:
[The sandbox on Windows](../mods/reference/running-commands.md#the-sandbox-on-windows) lists them.

## Authority grants

Some capabilities let a mod act with your own authority, outside the sandbox. These are authority grants, and the
trust dialog says what each one exposes:

| Grant | Lets the mod |
| --- | --- |
| `os` | Run the programs its manifest lists without the sandbox, as your user |
| `approve` | Approve the agent's commands, patches or network requests for you, within a declared scope |
| `http` | Make network requests to the origins its manifest lists |
| `fs.external` (experimental) | Read and write folders outside the workspace that its manifest lists |
| `mcp` (experimental) | Connect to the MCP servers (tool servers) its manifest lists |
| `power` (experimental) | Keep the Mac awake |
| `autonomous` (experimental) | Start turns you didn't type, such as a monitor's result while the thread is idle, up to the queued-turn and turn limits its manifest lists |

The manifest declares each capability's scope, such as which programs or origins. User-scope source edits may
change these scopes within capabilities you already approved. A new capability or secret environment name needs
renewed trust. Project-scope source edits always need renewed trust. The
[capabilities reference](../mods/reference/capabilities.md) lists every grant.

A program a mod runs outside the sandbox from the repository, a temporary folder or another folder the agent can
write is pinned to its hash, so OMD asks again when it changes. System and Homebrew programs outside those folders
aren't pinned, so upgrading them doesn't ask again.

A mod you allow to run programs outside the sandbox can do anything your user account can. A mod allowed to use the
network or approve actions can do so without asking you each time. OMD works this way by design, so turn on only
mods you trust.

## Limit or take back a grant

You can narrow what a mod is trusted with, or take it back later:

- Trust a mod for one project instead of for you: install it with `--scope project`.
- Make grants expire: trust the mod with `omd-mod trust` and `--expires`, as below.
- Take everything back at once: `omd mods revoke ID` turns the mod off and drops its grants. `omd mods update ID` reviews
  and approves it again, then `omd mods enable ID` turns it on.

To trust a mod for one day, use [`omd-mod`](glossary.md#commands) ([commands](commands.md#omd-mod)). Print the mod's
digest, trust it with an expiry in seconds, then turn it on.
`PACKAGE` is the mod's folder, `SHA256` is the `sha256` value that `inspect` prints, and `CAPABILITIES_CSV` is the
capabilities to grant, comma-separated, such as `fs.read,terminal`. `STORE` is your install profile's mod store
([store paths](commands.md#omd-mod)).

```sh
omd-mod inspect PACKAGE
omd-mod trust STORE PACKAGE SHA256 CAPABILITIES_CSV --expires 86400
omd-mod enable STORE PACKAGE
```

An expired or revoked grant stops the mod's unsandboxed programs and turns its approvals back into questions for you.

## What OMD protects

An installed mod is trusted like an npm package: after you trust it, it runs as your user with the permissions you
gave it. OMD protects you from the agent and from accidents, not from yourself or from other programs running as your
user:

- Commands the agent runs in Codex's sandbox can't read or change the mod store, a mod's grants or secret files.
- Installing, updating, trusting and signing in always ask you; the agent, a mod's text or a package's scripts can't
  answer for you.
- Mods reach credentials only through the host, which attaches a token to requests for its own origin and redacts it
  from output. Credentials are stored in a file readable only by you, like `~/.codex/auth.json`.
- A mod in a repository, and any program it runs from the repository, is pinned to the exact files you trusted.

Commands Codex runs without its sandbox, and any other program running as your user, can read and change the mod
store. The [protected authority reference](../mods/reference/protected-authority.md) lists each protection and its
limits.

Mods identify themselves by their declared ID. Copies with the same ID share storage and the right to use or manage
credentials owned by that ID. A project-scoped copy takes precedence over a user-scoped copy. Check source paths
when a trust preview warns of an existing ID.

## See also

- [Manage mods](manage-mods.md)
- [Plugins](../plugins/README.md#turn-on-a-component), to trust the mod component a Codex plugin contains
- [Troubleshooting](troubleshooting.md), to turn off a misbehaving mod
- [Security policy](../SECURITY.md)
