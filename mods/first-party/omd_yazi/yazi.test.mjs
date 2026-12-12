import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { callback } from '../../../tests/mod_runner.mjs';

const mod = new URL('./', import.meta.url);
const manifest = JSON.parse(readFileSync(new URL('mod.json', mod), 'utf8'));
const source = readFileSync(new URL('index.ts', mod), 'utf8');
const defaults = Object.fromEntries(Object.entries(manifest.settings_schema.properties).map(([name, schema]) => [name, schema.default]));
const SITE = 'omd_yazi/main';
const ID = 'omd_yazi_terminal';

function run(event, payload, { state = null, settings = {}, name, world = {} } = {}) {
  const calls = [];
  const host = ({ operation, arguments: args }) => {
    calls.push({ operation, arguments: args });
    if (event === 'terminal') throw new Error('host_operation_unavailable: requires a native task');
    switch (operation) {
      case 'session.info': return { thread_id: 't1', root: '/repo', cwd: '/repo/app' };
      case 'terminal.pty':
        if (args.action === 'start') {
          if (world.badDir) throw new Error('pty_cwd_invalid');
          if (world.missing) throw new Error('exec_program_unavailable');
          return world.declined ? { status: 'declined' } : { session: 'yazi', running: true };
        }
        if (args.action === 'read') return { text: world.text ?? '', running: !world.ended, exit_code: null };
        return { stopped: true };
      case 'mods.service':
        if (world.noWorkspace) throw new Error('optional_service_unavailable');
        if (args.method === 'panels') return { panels: world.docked ? [{ id: 'yazi' }] : [] };
        if (args.method === 'mode') return world.off ? { error: 'the workspace is off' } : { mode: args.input };
        return args.method === 'register' ? { registered: 'yazi' } : { removed: true };
      case 'composer.read': return { text: '', cursor: 0, selection: null, revision: 7, attachments: [], suggestion: null };
      case 'composer.write': return { applied: true };
      case 'terminal.pane': return { applied: true };
      case 'terminal.notice': return { shown: true };
      default: throw new Error(`unexpected host operation ${operation}`);
    }
  };
  const request = { source, filename: fileURLToPath(new URL('index.ts', mod)), entrypoint: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, state, settings: { ...defaults, placement: 'full', ...settings }, settings_file: { path: '/store/settings/omd_yazi.json', status: 'missing', error: null }, event, name, payload, hook_budget_ms: 10000 };
  const output = callback(request, host);
  if (output.error) throw new Error(output.error);
  return { value: output.value, state: output.state ?? state, calls };
}

const command = (args, options) => run('command', args, { ...options, name: 'yazi' });
const exit = (state, files, exit_code = 0, world = { ended: true }) => run('component_event', { thread_id: 't1', origin: 'user', component: ID, kind: 'exit', session: 'yazi', exit_code, files }, { state, world });
const draw = (state, rows = 40, settings = {}) => run('terminal', { event: 'redraw', ledger: { thread_id: 't1', cwd: '/repo', cost: null }, client: { columns: 120, rows } }, { state, settings }).value;
const ops = (result, operation) => result.calls.filter(call => call.operation === operation).map(call => call.arguments);
const running = { running: true, panel: false, docked: false, dir: null };
const idle = { running: false, panel: false, docked: false, dir: null };

test('the workspace panels channel updates the docked flag at once, from the workspace only', () => {
  const channel = (panels, state, publisher = 'omd_workspace') => run('channel', { publisher, channel: 'omd_workspace/panels', data: { panels }, correlation: null, sequence: 1, dropped: 0 }, { state }).state;
  assert.deepEqual(channel(['yazi'], idle), { ...idle, docked: true });
  assert.deepEqual(channel([], { ...running, docked: true }), running);
  assert.deepEqual(channel(['yazi'], idle, 'omd_other'), idle);
});

test('a missing yazi shows the install hint and starts nothing', () => {
  const result = command('', { world: { missing: true } });
  assert.match(result.value.display, /^Cannot run yazi\. Install it with your package manager, or see https:\/\/yazi-rs\.github\.io\/docs\/installation/);
  assert.equal(result.state, null);
});

test('start runs yazi unsandboxed with the chooser and cwd files in the session directory', () => {
  const result = command('');
  assert.deepEqual(ops(result, 'exec.run'), []);
  assert.deepEqual(ops(result, 'terminal.pty'), [{
    action: 'start', session: 'yazi', program: 'yazi', cwd: '/repo/app', sandbox: 'none',
    argv: ['/repo/app', '--chooser-file={dir}/chosen', '--cwd-file={dir}/cwd'], files: { chosen: '', cwd: '' },
  }]);
  assert.deepEqual(ops(result, 'terminal.pane'), [{ action: 'focus', id: ID }]);
  assert.deepEqual(result.state, { running: true, panel: true, docked: false, dir: null });
  assert.equal(command('', { world: { declined: true } }).state, null);
});

test('yazi starts in the remembered directory only while it is inside the session root', () => {
  const start = (args, dir) => ops(command(args, { state: { ...idle, dir } }), 'terminal.pty')[0].argv[0];
  assert.equal(start('', '/repo/src'), '/repo/src');
  assert.equal(start('', '/elsewhere'), '/repo/app');
  assert.equal(start('docs', '/repo/src'), '/repo/app/docs');
  assert.equal(start('/repo/lib', '/repo/src'), '/repo/lib');
  assert.equal(command('', { state: { ...idle, dir: '/repo/src' } }).state.dir, '/repo/src');
});

test('panel is the default placement; it registers a workspace panel shown in the dock and draws only its site, full placement the screen', () => {
  assert.equal(defaults.placement, 'panel');
  const panel = command('', { settings: { placement: 'panel' } });
  assert.equal(panel.value.display, 'yazi started (Ctrl+] leaves it)');
  assert.equal(command('', { settings: { placement: 'panel' }, world: { docked: true } }).value.display, 'yazi started in its workspace tab (Ctrl+] leaves it)');
  assert.deepEqual(ops(panel, 'mods.service'), [{ name: 'omd.workspace', method: 'register', input: { id: 'yazi', title: 'Yazi', site: SITE, show: true } }, { name: 'omd.workspace', method: 'panels', input: null }]);
  assert.deepEqual(panel.state, { running: true, panel: true, docked: false, dir: null });
  const placed = command('', { settings: { placement: 'panel' }, world: { docked: true } }).state;
  assert.deepEqual(placed, { running: true, panel: true, docked: true, dir: null });
  assert.equal(draw(placed).layout, undefined);
  assert.ok(draw(panel.state).layout);
  assert.deepEqual(command('', { settings: { placement: 'panel' }, world: { noWorkspace: true } }).state.panel, false);
  assert.equal(draw(null), null);
  assert.deepEqual(draw({ ...idle, docked: true }, 40, { placement: 'panel' }).sites[SITE].components.map(item => item.type), ['text']);
  assert.equal(draw(null, 40, { placement: 'panel' }), null);
  const view = draw(running);
  assert.deepEqual(view.sites[SITE].components, [{ type: 'terminal', id: ID, label: 'yazi', session: 'yazi', autofocus: true }]);
  assert.equal(view.layout.children[0].content, `site:${SITE}`);
});

test('running again only refocuses, and a session that ended starts anew', () => {
  const again = command('', { state: running });
  assert.equal(again.value.display, 'yazi is running');
  assert.deepEqual(ops(again, 'terminal.pty').map(call => call.action), ['read']);
  assert.deepEqual(ops(command('', { state: running, world: { ended: true } }), 'terminal.pty').map(call => call.action), ['read', 'stop', 'start']);
  const stopped = command('--stop', { state: { ...running, dir: '/repo/src' } });
  assert.deepEqual([stopped.value.display, stopped.state], ['yazi stopped', { running: false, panel: false, docked: false, dir: '/repo/src' }]);
  assert.equal(command('--stop').value.display, 'yazi is not running');
  assert.equal(command('stop', { state: running }).value.display, 'yazi stopped');
  assert.equal(command('', { world: { badDir: true } }).value.display, 'No such directory: /repo/app');
});

test('exit inserts the chosen files as mentions, remembers the directory, and closes', () => {
  const result = exit(running, { chosen: '/repo/src/a.ts\n/repo/my file.md\n/other/b.ts\n/repo/../etc/passwd\n/repo/q"x.ts\n', cwd: '/repo/src\n' });
  assert.deepEqual(ops(result, 'composer.write'), [{ revision: 7, edit: { kind: 'insert', text: '@src/a.ts @"my file.md" @"q\\"x.ts" ' } }]);
  assert.deepEqual(ops(result, 'terminal.pty'), [{ action: 'read', session: 'yazi' }, { action: 'stop', session: 'yazi' }]);
  assert.deepEqual(result.state, { running: false, panel: false, docked: false, dir: '/repo/src' });
  assert.equal(draw(result.state), null);
  assert.deepEqual(ops(result, 'terminal.notice'), [{ text: 'Skipped 2 picked paths (2 outside this session)', kind: 'warning' }]);
});

test('exit keeps the old directory when the new one is outside the root, caps mentions and skips empty choices', () => {
  const kept = exit({ ...running, dir: '/repo/old' }, { chosen: '', cwd: '/tmp/x' });
  assert.deepEqual(kept.state, { running: false, panel: false, docked: false, dir: '/repo/old' });
  assert.deepEqual(ops(kept, 'composer.write'), []);
  assert.deepEqual(ops(kept, 'composer.read'), []);
  const many = exit(running, { chosen: Array.from({ length: 20 }, (_, index) => `/repo/f${index}.ts`).join('\n') });
  assert.equal(ops(many, 'composer.write')[0].edit.text.trim().split(' ').length, 16);
  assert.match(ops(many, 'terminal.notice')[0].text, /^Skipped 4 picked paths \(4 over the 16 mention limit\)$/);
});

test('a failed exit says why, and a stale exit from an earlier session leaves the running one alone', () => {
  const failed = run('component_event', { thread_id: 't1', origin: 'user', component: ID, kind: 'exit', session: 'yazi', exit_code: 2, files: {} }, { state: running, world: { ended: true, text: 'boot\nerror: bad config\n\n' } });
  assert.deepEqual(ops(failed, 'terminal.notice'), [{ text: 'yazi exited with 2: error: bad config', kind: 'warning' }]);
  const stale = exit(running, { chosen: '/repo/a.ts' }, 1, {});
  assert.deepEqual([stale.state, ops(stale, 'terminal.pty'), ops(stale, 'composer.write'), ops(stale, 'terminal.notice')], [running, [{ action: 'read', session: 'yazi' }], [], []]);
});

test('exit unregisters a workspace panel', () => {
  const panel = exit({ running: true, panel: true, docked: false, dir: null }, {});
  assert.deepEqual(ops(panel, 'mods.service'), [{ name: 'omd.workspace', method: 'unregister', input: { id: 'yazi' } }]);
  assert.deepEqual(panel.state, { running: false, panel: false, docked: false, dir: null });
});

test('full placement asks the workspace for its full screen mode, and falls back to its own layout when the workspace is off', () => {
  const docked = command('');
  assert.deepEqual(ops(docked, 'mods.service'), [
    { name: 'omd.workspace', method: 'register', input: { id: 'yazi', title: 'Yazi', site: SITE, show: true } },
    { name: 'omd.workspace', method: 'mode', input: { level: 'full', target: 'yazi' } },
    { name: 'omd.workspace', method: 'panels', input: null },
  ]);
  assert.deepEqual(docked.state, { running: true, panel: true, docked: false, dir: null });
  assert.equal(docked.value.display, 'yazi started (Ctrl+] leaves it)');
  assert.equal(draw({ ...docked.state, docked: true }).layout, undefined);
  const off = command('', { world: { off: true } });
  assert.deepEqual(ops(off, 'mods.service').map(call => call.method), ['register', 'mode', 'unregister', 'panels']);
  assert.deepEqual(off.state, { running: true, panel: false, docked: false, dir: null });
});

test('start, resume, idle and mods_changed record whether the workspace lists the panel, since drawing cannot ask', () => {
  for (const event of ['start', 'resume', 'mods_changed', 'idle']) {
    assert.deepEqual(run(event, null, { world: { docked: true } }).state, { ...idle, docked: true });
    assert.deepEqual(run(event, null, { state: { ...idle, docked: true } }).state, idle);
  }
});
