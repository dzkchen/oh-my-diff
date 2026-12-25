# Agent instructions

Oh My Diff patches Codex with a host for TypeScript mods.

- Run `mise run check:changed` after your last edit. It runs the related tests and names what it could not run.
- New features are mods, plugins, skills or hooks. `runtime/` only gets general building blocks that several unrelated
  mods can use.
- Extend an existing mod or API before adding another. Mod API `1.0.0` only grows; elsewhere change every caller
  instead of adding a compatibility shim.
- Add a test only for behavior nothing else covers, and see it fail without your change.
- A new mod lives in its own folder, created with `omd-mod-author create`. Try it in a scratch store
  (`omd-mod init DIR`). Ask before you install, trust or publish one for the user.
- Check a visible change in a real terminal; tests don't show wrapping, colors or focus.
