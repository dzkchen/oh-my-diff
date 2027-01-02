import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { callback } from '../../../tests/mod_runner.mjs';

const source = readFileSync(new URL('./index.ts', import.meta.url), 'utf8');
const manifest = JSON.parse(readFileSync(new URL('./mod.json', import.meta.url), 'utf8'));
const ROOT = '/repo';

const listing = entries => entries === null ? null : entries.length ? `${entries.map(([kind, path]) => `${kind} ${path}`).join('\n')}\n--\n${entries.map(([, , hash]) => hash).join('\n')}\n` : '';

function run(tool, state = null, exits = {}, caller = 'model', listings = [], cwd = ROOT) {
  const runs = [];
  const listed = [];
  const published = [];
  const input = { tool: tool.tool, arguments: tool.arguments, call_id: tool.call_id, thread_id: 't', agent_id: null, schema: null, raw_arguments: '', batch: null };
  const payload = { surface: 'tool', input, original: input, origin: { caller } };
  const output = callback({ source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, state, settings: {}, event: 'intercept', name: '0', payload }, call => {
    if (call.operation === 'session.info') return { thread_id: 't', root: ROOT, cwd };
    if (call.operation === 'continuation.next') return { result: { output: 'Success.', success: tool.success }, trace: [] };
    if (call.operation === 'events.publish') return void published.push(call.arguments);
    assert.equal(call.operation, 'exec.run');
    if (call.arguments.argv.length === 2) {
      listed.push(call.arguments.argv[1]);
      const stdout = listing(listings.length ? listings.shift() : []);
      return stdout === null ? { exit_code: 4, stdout: '', stderr: '', timed_out: false } : { exit_code: 0, stdout, stderr: '', timed_out: false };
    }
    const [, , , path, extension, ...checker] = call.arguments.argv;
    runs.push({ path, extension, checker, timeout: call.arguments.timeout_ms });
    const [exit_code, stdout] = exits[path] ?? [0, ''];
    return { exit_code, stdout, stderr: '', timed_out: false };
  });
  assert.equal(output.error, undefined, output.error);
  const text = output.value?.result?.output ?? 'Success.';
  return { append: text === 'Success.' ? null : text.replace('Success.\n\n', ''), state: output.state === undefined ? state : output.state, runs, listed, published };
}

const patch = (body, success = true) => ({ call_id: 'p', tool: 'apply_patch', arguments: `*** Begin Patch\n${body}\n*** End Patch`, success });
const write = cmd => ({ call_id: 's', tool: 'exec_command', arguments: { cmd }, success: true });
const INTRODUCED = "[omd_edit_guard] This edit introduced a syntax error (the file parsed before). Fix it now, unless it is newer syntax than this checker's version accepts:\n";
const NEW_FILE = "[omd_edit_guard] A new file fails its syntax check. Fix it if the error is real; leave it if the file uses syntax this checker doesn't accept (JSONC, JSX, a newer language version):\n";

test('each checkable file of a patch runs its checker once', () => {
  const { runs, append } = run(patch(`*** Add File: new.py\n+x\n*** Update File: ${ROOT}/src/app.mjs\n*** Move to: src/moved.js\n*** Update File: notes.md\n*** Update File: ../out.py`));
  assert.equal(append, null);
  assert.deepEqual(runs.map(({ path, extension, checker }) => [path, extension, checker[0]]), [['new.py', '.py', 'python3'], ['src/app.mjs', '.mjs', 'node'], ['src/moved.js', '.js', 'node']]);
  assert.ok(runs.every(entry => entry.timeout === 10000));
  assert.equal(run(patch('*** Update File: a.py', false)).runs.length, 0);
});

test('the 8-file cap counts only files it can check', () => {
  const body = [...Array.from({ length: 9 }, (_, index) => `*** Update File: doc${index}.md`), '*** Update File: late.py'].join('\n');
  assert.deepEqual(run(patch(body)).runs.map(({ path }) => path), ['late.py']);
});

test('an error whose HEAD version parses is reported without host noise and stays reported until the file parses', () => {
  const node = `${ROOT}/a.js:2\nlet = ;\n^^^\n\nSyntaxError: Unexpected token '='\n    at checkSyntax (node:internal/main/check_syntax:84:5)\n\nNode.js v24.22.1`;
  const broken = run(patch('*** Update File: a.js'), null, { 'a.js': [3, node] });
  assert.equal(broken.append, `${INTRODUCED}a.js:2\nlet = ;\n^^^\nSyntaxError: Unexpected token '='`);
  const shim = "python3: error: couldn't create cache file '/tmp/xcrun_db-x' (errno=Operation not permitted)\n" + '2026-12-01 00:44:02.198 xcodebuild[86521:20017919]  DVTFilePathFSEvents: Failed to start fs event stream.\na.py:2:18: SyntaxError: x';
  assert.equal(run(patch('*** Update File: a.py'), null, { 'a.py': [3, shim] }).append, `${INTRODUCED}a.py:2:18: SyntaxError: x`, 'macOS tool stubs log to stderr');
  const again = run(patch('*** Update File: a.js'), broken.state, { 'a.js': [5, 'a.js:3: SyntaxError'] });
  assert.equal(again.append, `${INTRODUCED}a.js:3: SyntaxError`);
  const fixed = run(patch('*** Update File: a.js'), again.state);
  assert.equal(run(patch('*** Update File: a.js'), fixed.state, { 'a.js': [5, 'a.js:4: SyntaxError'] }).append, `${INTRODUCED}a.js:4: SyntaxError`, 'it parsed before');
  assert.equal(run(patch('*** Update File: b.js'), null, { 'b.js': [5, 'b.js:1: SyntaxError'] }).append, null, 'broken at HEAD and never seen parsing');
});

test('a file with no HEAD version that the checker rejects gets the softer note, not an introduced error', () => {
  const added = run(patch('*** Add File: tsconfig.json\n+{ // c\n+}'), null, { 'tsconfig.json': [6, 'tsconfig.json: Expecting property name'] });
  assert.equal(added.append, `${NEW_FILE}tsconfig.json: Expecting property name`);
  assert.equal(run(write('echo "x = (" >> broken.py'), null, { 'broken.py': [5, 'broken.py: bad'] }).append, null, 'appending to a file broken at HEAD');
});

test('each checked file is published on the syntax channel with its status', () => {
  const { published } = run(patch('*** Update File: a.py\n*** Add File: b.json\n*** Update File: c.js\n*** Update File: d.sh\n*** Update File: e.rb'), null,
    { 'a.py': [3, 'a.py:1: SyntaxError'], 'b.json': [6, 'b.json: bad'], 'c.js': [5, 'c.js:1: SyntaxError'], 'e.rb': [4, ''] });
  assert.deepEqual(published, [{ channel: 'syntax', data: { call_id: 'p', tool: 'apply_patch', files: [
    { path: 'a.py', status: 'introduced', error: 'a.py:1: SyntaxError' },
    { path: 'b.json', status: 'new_file', error: 'b.json: bad' },
    { path: 'c.js', status: 'preexisting', error: 'c.js:1: SyntaxError' },
    { path: 'd.sh', status: 'ok', error: null },
  ] } }]);
  assert.deepEqual(run(write('cat a.py')).published, [], 'nothing checked, nothing published');
  assert.equal(run(patch('*** Update File: a.py'), null, { 'a.py': [3, 'x'] }, 'code_mode').published.length, 1, 'published when checked, not when shown');
});

test('mod edit tools are checked by their path arguments', () => {
  const edit = { call_id: 'e', tool: 'mod_omd_anchored_edit_edit', arguments: { files: [{ path: 'a.rb', edits: [] }, { path: 'b.go', edits: [] }] }, success: true };
  assert.deepEqual(run(edit).runs.map(entry => [entry.path, entry.checker[0]]), [['a.rb', 'ruby'], ['b.go', 'gofmt']]);
  const read = run(write('cat a.py'));
  assert.deepEqual([read.runs.length, read.listed.length], [0, 0]);
});

test('files a shell command names are checked directly; a write it cannot name is found by listing Git before and after it', () => {
  const first = run(write("python3 - <<'PY'\nopen('a.py','w').write(s)\nPY"), null, { 'a.py': [3, 'a.py:1:4: SyntaxError: x'], 'new dir/b.json': [6, 'b.json: bad'] }, 'model',
    [[['M', 'old.py', '1']], [['M', 'old.py', '1'], ['M', 'a.py', '2'], ['A', 'new dir/b.json', '3']]]);
  assert.equal(first.listed.length, 2);
  assert.deepEqual(first.runs.map(({ path }) => path), ['a.py', 'new dir/b.json']);
  assert.equal(first.append, `${INTRODUCED}a.py:1:4: SyntaxError: x\n\n${NEW_FILE}b.json: bad`);
  for (const cmd of ['grep -rl foo src | xargs sed -i "s/foo/bar/"', 'find . -name "*.py" -exec sed -i s/a/b/ {} +', `cat > "src/app.py" <<'EOF'\nx\nEOF`, "echo x > 'lib/a.py'", 'cargo test | tee "$OUT"', 'cp a.py "b c.py"']) assert.equal(run(write(cmd)).listed.length, 2, cmd);
  for (const cmd of ['pytest 2>&1 >/dev/null', 'ls 2>/dev/null', 'pytest > out.log', 'node -e "const f = x => x.toString()"', 'python -c "print(a > b.c)"', `python3 - <<'PY'\nprint(1)\nPY`, `python3 - <<PY\nif x > y.py:\n  pass\nPY`]) {
    const quiet = run(write(cmd));
    assert.deepEqual([quiet.listed, quiet.runs], [[], []], cmd);
  }
  const direct = run(write('echo > a.py && sed -i s/a/b/ lib.py; cp x.py b.py; env FOO=1 sed -i s/a/b/ c.py'), null, { 'a.py': [6, 'a.py: bad'] });
  assert.deepEqual([direct.listed, direct.runs.map(({ path }) => path), direct.append], [[], ['a.py', 'lib.py', 'b.py', 'c.py'], `${NEW_FILE}a.py: bad`]);
  assert.deepEqual(run(write('echo > a.py'), null, {}, 'model', [], `${ROOT}/sub`).runs.map(({ path }) => path), ['sub/a.py']);
  for (const tool of [write('cd pkg && sed -i s/a/b/ mod.py'), { ...write('sed -i s/a/b/ mod.py'), arguments: { cmd: 'sed -i s/a/b/ mod.py', workdir: 'pkg' } }]) {
    const moved = run(tool, null, {}, 'model', [[], [['M', 'pkg/mod.py', '5']]]);
    assert.deepEqual([moved.listed.length, moved.runs.map(({ path }) => path)], [2, ['pkg/mod.py']], tool.arguments.cmd);
  }
  assert.deepEqual(run({ ...write('ls'), arguments: { cmd: 'ls', justification: 'echo > a.py' } }).runs, [], 'only the command is parsed');
  assert.deepEqual(run(write("cat > \"$f\" <<'PY'\nPY"), null, {}, 'model', [null]).listed.length, 1, 'outside a repository it lists once and checks nothing');
});

test('a patch the shell runs through apply_patch is checked like the apply_patch tool', () => {
  const body = "apply_patch <<'EOF'\n*** Begin Patch\n*** Update File: a.py\n*** Add File: b.json\n+{}\n*** End Patch\nEOF";
  const shell = run(write(body), null, { 'a.py': [3, 'a.py:1:1: SyntaxError: x'] });
  assert.deepEqual([shell.listed, shell.runs.map(({ path }) => path), shell.append], [[], ['a.py', 'b.json'], `${INTRODUCED}a.py:1:1: SyntaxError: x`]);
  const moved = run(write(`cd pkg && ${body}`), null, {}, 'model', [[], [['M', 'pkg/a.py', '5']]]);
  assert.deepEqual([moved.listed.length, moved.runs.map(({ path }) => path)], [2, ['pkg/a.py']]);
});

test('errors from a code-mode cell\'s edits are held and appended to the next model-visible output', () => {
  const nested = run(patch('*** Update File: a.py'), null, { 'a.py': [3, 'a.py:1:7: SyntaxError: invalid syntax'] }, 'code_mode');
  assert.equal(nested.append, null);
  const cell = { call_id: 'x', tool: 'exec', arguments: 'await tools.apply_patch(...)', success: true };
  assert.equal(run(cell, nested.state).append, `${INTRODUCED}a.py:1:7: SyntaxError: invalid syntax`);
  assert.equal(run(cell, run(cell, nested.state).state).append, null);
  const fixed = run(patch('*** Update File: a.py'), nested.state, {}, 'code_mode');
  assert.equal(run(cell, fixed.state).append, null);
});

test('the shell-write parser is the same in every harness mod that carries a copy', () => {
  const parser = text => text.slice(text.indexOf('const EDIT_TOOL'), text.indexOf('\n}\n', text.indexOf('function writes(')));
  for (const mod of ['omd_loop_guard', 'omd_observation_mask', 'omd_verify_stop']) assert.equal(parser(readFileSync(new URL(`../${mod}/index.ts`, import.meta.url), 'utf8')), parser(source), mod);
});
