# omd_edit_guard

Checks changed files for syntax errors after each edit. When a check fails, it adds the error, file and line to the
tool output so the model can fix it on its next step.
It's experimental, and no install profile includes it.

## Turn it on

```sh
omd install omd_edit_guard
omd mods enable omd_edit_guard
```

It needs no authority grant and works in `codex exec`. Checks run in the session sandbox.
Turn it on in the shell or `/mods` before a `codex exec` run: a headless run can't show the trust dialog, so a mod
that isn't trusted yet stays off.

## Use it

It checks the files of each successful `apply_patch` (added, updated and moved files) and of mod edit tools (`*_edit`,
`*_write`, `*_create`, `*_replace`) with `path`, `file_path` or `files[].path`. It also checks the files a shell
command writes by name (a redirect, `tee`, `sed -i`, `perl -i`, `cp`, `mv`). For a write it can't name (`.write(`,
`write_text(`, `writeFile`, a quoted or variable path, `sed -i` with no file), it lists changed and untracked files in
the Git repository before and after the command and checks those whose content changed. It lists them too when the
command changes directory (`cd`, `pushd`) or runs in another `workdir`, since a named path is then relative to that
directory:

| Files | Checker |
| --- | --- |
| `.py`, `.pyw` | `python3` `ast.parse` |
| `.json` | `python3` `json.load` |
| `.js`, `.mjs`, `.cjs` | `node --check` |
| `.sh`, `.bash` | `bash -n` |
| `.rb` | `ruby -c` |
| `.php` | `php -l` |
| `.go` | `gofmt -l -e` |

It reports an error as introduced by the edit when the file's `HEAD` version parses or it saw the file parse earlier in
the thread; a file it reported stays reported until it parses. The note tells the model to ignore it if the new code
uses syntax newer than the checker's version (macOS's `python3` is 3.9). A file with no `HEAD` version that fails gets a
softer note instead, again after each edit while it fails, since the file may use syntax the checker rejects (JSONC, JSX
in a `.js` file, a newer Python than the sandbox's `python3`). Nothing is added when every check passes.

## Read its results from another mod

After each tool call that it checks, it publishes the results on the `omd_edit_guard/syntax` channel. To receive
them, list that channel in your mod's `subscriptions.channels` and handle the `channel` event
([`events.publish`](../../reference/events-and-lifecycle.md#eventspublish)). The data is:

```json
{"call_id": "call_1", "tool": "apply_patch", "files": [{"path": "a.py", "status": "introduced", "error": "a.py:2:5: SyntaxError: invalid syntax"}]}
```

| `status` | Meaning |
| --- | --- |
| `ok` | The file parses |
| `introduced` | The edit broke a file that parsed before; the model was told |
| `new_file` | A file with no `HEAD` version fails its check; the model got the softer note |
| `preexisting` | The file already failed at `HEAD` and wasn't seen parsing; the model wasn't told |

`error` is the checker's message, cut to 800 bytes, or `null` for `ok`. A skipped file (missing checker, over 1 MB)
isn't listed, and a tool call with no checked files publishes nothing. In code mode the results are published when
the edit inside the cell is checked, before the model sees them.

## Needs and limits

- Checkers come from the sandbox's `PATH`, which may not include tools installed only through mise, nvm or pyenv; a
  missing checker is skipped without a message. Files over 1 MB are skipped, and each check has 10 seconds. On macOS,
  the `/usr/bin` stubs for `python3` and `git` take about 0.7 seconds per call in the sandbox, so a check adds about a
  second to an edit, two when the file fails.
- At most 8 checkable files per edit and 800 bytes of error per file are reported.
- A file that already failed at `HEAD` and wasn't seen parsing is never reported, even for a new error.
- Shell commands are matched by pattern, so a write made another way (`python fix.py`, `npm run format`) isn't checked.
  Shell writes it can't name outside a Git repository, or beyond the first 200 changed checkable files, aren't checked
  either. TypeScript, Rust and other compiled languages aren't checked.
- In code mode a cell receives its tool's own result, so an error from an edit inside a cell is added to the output
  of the cell or the next tool call the model sees.

## More

- [Interceptors](../../reference/interceptors.md) in the mod API reference
- [Benchmark](../../../docs/benchmarks/harness-mods.md) of this mod with the other harness mods
- [`omd_verify_stop`](../omd_verify_stop/README.md), which asks for tests before the agent finishes
