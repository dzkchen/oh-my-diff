# Agent mod guide

1. Create the project with `omd-mod-author create ./ID ID`. Types are in [`api.d.ts`](../mods/api.d.ts), and the
   [author guides](README.md) and [mod API reference](../mods/reference/README.md) cover the rest.
2. Run `pnpm check --strict` and `pnpm test`.
3. Try it in a scratch store: `omd-mod init /tmp/ID-store`, then `pnpm watch /tmp/ID-store --once`.

Ask the user before you install, trust or enable a mod in their real store, pass `--yes` to `omd install` or
`omd mods`, publish anything, or make paid model calls. Show them the capabilities in `mod.json` first; some, such as
`os`, `http` and `approve`, run with [their own authority](trust-and-permissions.md#authority-grants).
