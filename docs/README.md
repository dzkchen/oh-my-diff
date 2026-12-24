# Oh My Diff docs

New to Oh My Diff (OMD)? Start with the [README](../README.md) or [install OMD](install.md). The
[glossary](glossary.md) explains OMD+, OMD Core, `direct` and the other terms these pages use.
These docs describe the `main` branch, which can be ahead of the current release.

## Use it

| I want to | Read |
| --- | --- |
| Install, update, switch install profile or uninstall OMD | [Install Oh My Diff](install.md) |
| See which mods come with OMD+ and OMD Core | [Included mods](collection.md) |
| Find, install, turn on or remove a mod | [Manage mods](manage-mods.md) |
| Use Claude, Cursor or an API key | [Use other providers](use-other-providers.md) |
| Use OMD's mods in T3 Code | [Use OMD with T3 Code](use-with-t3-code.md) |
| Add the Codex plugin that comes with OMD+, or an experimental one | [Plugins](../plugins/README.md) |
| Fix an install error or a mod that breaks `codex` | [Troubleshooting](troubleshooting.md) |
| Check platforms, terminals, versions and the support policy | [Support](support.md) |
| Understand how OMD changes Codex | [How OMD works](how-omd-works.md) |
| Know what a mod can do before I turn it on | [Trust and permissions](trust-and-permissions.md) |
| Look up a term | [Glossary](glossary.md) |

## Extend it

| I want to | Read |
| --- | --- |
| Write my first mod | [Write your first mod](mod-authors/first-mod.md) |
| Build a mod with tools, state and a terminal view | [Build a notes mod](mod-authors/notes-mod.md) |
| Run a mod in `codex` and debug it | [Run and debug a mod](mod-authors/run-and-debug.md) |
| Test a mod | [Test a mod](mod-authors/test-a-mod.md) |
| Package, install, publish or roll back a mod | [Install, share and update a mod](mod-authors/publish-a-mod.md) |
| Ship a mod inside a Codex plugin | [Bundle a mod in a plugin](mod-authors/bundle-in-a-plugin.md) |
| Write components in JSX or TSX | [Write terminal components in JSX](mod-authors/jsx.md) |
| Handle keys in a mod's terminal view, including macOS Alt keys | [Handle keys in a terminal view](mod-authors/handle-keys.md) |
| Have a coding agent build a mod | [Agent mod guide](AGENT_MOD_GUIDE.md) |
| Find the mod SDK, its types and its test helpers | [`@oh-my-diff/mod-api`](../mods/README.md) |
| Look up an API, capability or limit | [Mod API reference](../mods/reference/README.md) |

## Contribute

| I want to | Read |
| --- | --- |
| Change OMD, its mods or its docs | [Contributing](../CONTRIBUTING.md) |
| Choose checks for my diff | [Check your change](../CONTRIBUTING.md#check-your-change) |
| Follow code conventions and update generated files | [Code conventions](contributing/code-style.md) |
| Design a terminal view or review a visible change | [Terminal UI style guide](STYLEGUIDE.md) |
| Run or add tests | [Tests](../tests/README.md) |
| Give a coding agent the repository rules | [Agent instructions](../AGENTS.md) |
| Report a security problem | [Security](../SECURITY.md) |

## Advanced

| I want to | Read |
| --- | --- |
| Look up every shell command and where OMD keeps files | [Commands](commands.md) |
| Repair a mod store without running any mod | [Repair the mod store directly](troubleshooting.md#repair-the-mod-store-directly) |
| Trust a mod for a limited time or take a grant back | [Limit or take back a grant](trust-and-permissions.md#limit-or-take-back-a-grant) |
| Run the author tools without an OMD install | [Run the author tools from a source checkout](mod-authors/run-from-source.md) |
| Change a mod's stored state between versions | [Change a mod's saved state](mod-authors/migrate-state.md) |
| Reach a tool that runs `codex` inside it, such as herdr or Neovim | [Use a host integration from a mod](mod-authors/use-a-host-integration.md) |
| Attach a desktop window or editor webview to a running OMD session | [Build an external client](mod-authors/build-a-client.md) |
| Check which OMD release supports my mod | [Mod compatibility](../mods/conformance/COMPATIBILITY.md) |
| Change the patched Codex code | [Change the patched Codex code](contributing/runtime.md) |
| Develop on Windows | [Develop on Windows](contributing/windows.md) |
| See what's in the patch and the Rust crates it adds | [Runtime](../runtime/README.md) |
| Understand what CI runs | [How CI checks a change](contributing/ci.md) |
| Change how CI caches downloads and builds | [CI caching](contributing/ci-caching.md) |
| Cut a release | [Cut a release](contributing/release.md) |
