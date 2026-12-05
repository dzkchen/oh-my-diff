# Write your first mod

A mod is a TypeScript package that adds commands, tools or UI to OMD. Here you'll build one with a `/hello` command,
test it offline, try it in `codex` and install it. You'll need OMD and a little TypeScript knowledge.

## Before you begin

You need:

- OMD [installed](../install.md), either OMD+ or OMD Core.
- Node 24.18 or a later 24.x. Only `omd-mod-author`, the author tool OMD installs, uses Node. Mods run in OMD's own
  runtime.
- [pnpm](https://pnpm.io) 11.14 or later.

[Support](../support.md) lists the supported versions of each tool.

Check them:

```sh
command -v omd-mod-author omd-mod omd
node --version
pnpm --version
```

The first command should print three paths. If any are missing, check that OMD is installed and `~/.local/bin` is
on your `PATH`. The [glossary](../glossary.md#commands) says what each command is for.

## 1. Create the mod

```sh
omd-mod-author create ./my_mod my_mod
cd my_mod
```

You can omit the id when the folder name already gives the id you want. The tool converts hyphens to underscores.
An id accepts up to 24 lowercase letters, digits and underscores.

`create` runs `pnpm install` and prints `Created ./my_mod. Run pnpm test in that directory.` If installation fails,
it prints `Run pnpm install in ./my_mod to finish linking the SDK.` instead; the project files are ready, so run
`pnpm install` inside the new folder. The scaffold creates these files:

- `index.ts`: the code.
- `mod.json`: the mod's id, version, API version and the permissions it asks for, which OMD calls
  [capabilities](../../mods/reference/glossary.md#trust-and-authority). The scaffold asks only for `commands`.
- `mod.test.json`: an offline test that runs `/hello` with the argument `author`.
- `debug.test.json`: a test that expects an error, so you can see how errors look.
- `package.json` and `tsconfig.json`: the `pnpm` scripts, TypeScript and its settings.
- `AGENTS.md`: points a coding agent working in the folder at the mod-building guide.

`index.ts` registers a `/hello` command:

```ts
import type { ModAPI } from '@oh-my-diff/mod-api';

export default function activate(api: ModAPI) {
  api.command('hello', input => {
    if (input === 'fail') throw new Error('INTENTIONAL_AUTHOR_FAILURE');
    return { display: `Hello ${String(input || 'world')}` };
  }, { description: 'Confirm the scaffold is running' });
}
```

`/hello` prints `Hello` and its argument, or `Hello world` without one. With the argument `fail`, it throws an error
for `debug.test.json` to catch.

## 2. Turn on type checking

The scaffold includes TypeScript 5.9.3, the version the SDK pins:

```sh
pnpm check
```

`pnpm check` prints `check: ok`.

## 3. Test it

```sh
pnpm test
```

The test runs offline and never calls a model. It exits with status 0 and prints the full report as JSON, which shows
each step's value and contains `"paid_requests": 0`. For one line instead, run `pnpm test --summary`:

```text
test: 1 passed, 0 failed (1 scenario step)
```

The scenario in `mod.test.json` passes `author` as the argument and expects `Hello author` back. `pnpm test` also
runs the type check, so a type error fails it.

To see how a failure looks, run `pnpm debug`. It runs `debug.test.json`, which passes `fail` to `/hello` and expects
the error. It exits with status 0, and the step's `error` field contains `INTENTIONAL_AUTHOR_FAILURE` and where it was
thrown: `index.ts`, line 5, and a column.

## 4. Try it in `codex`

Your install keeps its mods in a [mod store](../glossary.md#stores-scopes-and-trust). Try the mod in a scratch store,
an empty one you create for testing and delete afterwards, so your real mods aren't touched.

1. Create a scratch store and load the mod into it:

   ```sh
   omd-mod init /tmp/my-store
   pnpm watch /tmp/my-store
   ```

   `pnpm watch` trusts and turns on your mod in that store, then reloads it each time you save. Each load prints a
   line that starts with `{"reloaded":`. Leave it running.

2. In a second terminal, start `codex` on the scratch store:

   ```sh
   OMD_MODE=omd OMD_MOD_STORE=/tmp/my-store ~/.local/share/oh-my-diff/current/prefix/artifacts/codex
   ```

   [`OMD_MODE=omd`](../../mods/reference/host-model.md#omd_mode) turns on the mod host and `OMD_MOD_STORE` names
   the store it reads. The `codex` command that OMD installs always turns on the mod host with your real store, so
   this step starts the OMD `codex` binary directly.

   If you have never signed in to Codex, `codex` asks you to sign in. Sign in, or skip it: a mod's commands need no
   model, so you can use the offline flags in [Run it in a scratch store](run-and-debug.md#run-it-in-a-scratch-store).

3. Type `/hello`. You see `Hello world`.

   `/my_mod:hello` always works too. The command popup shows that form instead when another mod or a built-in
   command uses the name `hello`.

4. In `index.ts`, change `Hello` to `Hi` and save. `pnpm watch` reloads the mod, and `codex` applies the reload at
   once while no turn is running. Type `/hello` again. You see `Hi world`. In `mod.test.json`, change `Hello author` to `Hi author` so `pnpm test` passes again.

When you're done, stop `pnpm watch` and `codex`.

## 5. Install it

Install the mod in your real store. From the `my_mod` folder, go up one level and install it:

```sh
cd ..
omd install ./my_mod
```

The command lists in plain words what the mod can do, riskiest first, and asks `Proceed? [y/N]`. Answer `d` to
see its source and integrity first. It then installs the mod and turns it on, and the mod runs from your next
message in `codex`.

A folder install runs the folder itself. By default it is trusted for your user: source edits and changes within
approved capability scopes keep their grants. Adding a capability or secret environment name needs renewed approval:

```sh
omd mods update my_mod
```

With `--scope project`, any source edit stops the mod until you review it again. `omd-mod status STORE` then lists
it under `rejected` as `source_changed`. `STORE` is your mod store, listed under
[`omd-mod`](../commands.md#omd-mod) in Commands. To install a fixed version, share the mod through Git or npm.

## If something goes wrong

| Problem | Fix |
| --- | --- |
| A test or command fails | The error names the line in `index.ts`. `omd mods list` shows why a mod failed in the last session. |
| `capability_denied` | The mod used a permission it didn't ask for. Add it to `capabilities` in `mod.json`, or run `omd-mod-author explain 'capability_denied: exec'` for the cause. |
| The mod breaks `codex` | Run `omd mods disable my_mod` from any shell. |

More fixes are in [Troubleshooting](../troubleshooting.md).

## Next steps

- [Build a notes mod](notes-mod.md): a second tutorial with tools, saved state and a line on screen.
- [The common path](../../mods/reference/common-path.md): the five API members most mods need, together in one mod.
- [Run and debug a mod](run-and-debug.md) and [test a mod](test-a-mod.md).
- [Install, share and update a mod](publish-a-mod.md) so others can install it.
- Read working examples. `omd-mod-author examples ./examples` copies the 16 examples that ship with the author
  tools and installs their dependencies. Each has a README and a test. The rest are in
  [`mods/examples`](https://github.com/dzkchen/oh-my-diff/tree/main/mods/examples) on GitHub.
- The [mod API reference](../../mods/reference/README.md) lists every operation, event, view field and layout
  component.
