# Run the author tools from a source checkout

Run `omd-mod-author` from this checkout to test SDK changes or work without installing OMD. You'll still need the
binaries listed below.

## Before you begin

You need:

- A checkout of this repository.
- An `omd-mod` binary and the `omd` and `codex` binaries, all from the same
  [OMD release](https://github.com/dzkchen/oh-my-diff/releases) archive.
- Node 24.18 or a later 24.x and [pnpm](https://pnpm.io) 11.14 or later. [Support](../support.md) lists the
  supported versions.

## Point the author tools at the checkout

From the checkout's root folder, in the shell you work in:

```sh
pnpm --dir mods install
export OMD_MOD_BIN=/absolute/path/to/omd-mod
author_bin=$(mktemp -d)
ln -s "$PWD/mods/author/cli.mjs" "$author_bin/omd-mod-author"
export PATH="$author_bin:$PATH"
```

The temporary launcher selects this checkout for the current shell and its child processes. Other terminal
sessions keep their usual command lookup.

`OMD_MOD_BIN` tells `omd-mod-author` which `omd-mod` to run. Without it, `omd-mod-author` looks for `omd-mod` on your
`PATH`.

Check that it works:

```sh
omd-mod-author --help
```

It prints the usage line, starting with `usage: omd-mod-author create DIR [ID]`.

## Next steps

- [Write your first mod](first-mod.md) with these tools. Where it runs the installed `codex`, run the `codex` from
  the same archive as your `omd-mod`.
- [Run and debug a mod](run-and-debug.md) in a scratch store.
