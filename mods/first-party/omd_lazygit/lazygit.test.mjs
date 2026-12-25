import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { callback } from '../../../tests/mod_runner.mjs';

const mod = new URL('./', import.meta.url);
const manifest = JSON.parse(readFileSync(new URL('mod.json', mod), 'utf8'));
const source = readFileSync(new URL('index.ts', mod), 'utf8');
const defaults = Object.fromEntries(Object.entries(manifest.settings_schema.properties).map(([name, schema]) => [name, schema.default]));
const SITE = 'omd_lazygit/main';
const ID = 'omd_lazygit_terminal';

function run(event, payload, { state = null, settings = {}, name, world = {} } = {}) {
  const calls = [];
  const host = ({ operation, arguments: args }) => {
    calls.push({ operation, arguments: args });
    if (event === 'terminal') throw new Error('host_operation_unavailable: requires a native task');
    switch (operation) {
      case 'session.info': return { thread_id: 't1', root: '/repo', cwd: '/repo/app' };
      case 'exec.run':
        if (world.missing) throw new Error('exec_program_unavailable');
        if (world.failed) throw new Error(world.failed);
        if (world.untrusted) throw new Error('exec_program_declined');
        if (args.program === '/bin/test') return { exit_code: world.noConfig ? 1 : 0, stdout: '', stderr: '' };
        return { exit_code: world.noDir ? 1 : 0, stdout: '/home/me/.config/lazygit\n', stderr: '' };
      case 'terminal.pty':
        if (args.action === 'start') {
          if (world.badDir) throw new Error('pty_cwd_invalid');
          if (world.gone) throw new Error('exec_program_unavailable');
          return world.declined ? { status: 'declined' } : { session: 'lazygit', running: true };
        }
        if (args.action === 'read') return { text: world.text ?? '', running: !world.ended, exit_code: null };
        return { stopped: true };
      case 'mods.service':
        if (world.noWorkspace) throw new Error('optional_service_unavailable');
        if (args.method === 'panels') return { panels: world.docked ? [{ id: 'lazygit' }] : [] };
        if (args.method === 'mode') return world.off ? { error: 'the workspace is off' } : { mode: args.input };
        return args.method === 'register' ? { registered: 'lazygit' } : { removed: true };
      case 'composer.read': return { text: '', cursor: 0, selection: null, revision: 7, attachments: [], suggestion: null };
      case 'composer.write': return { applied: true };
      case 'terminal.open':
        if (world.openError) throw new Error(world.openError);
        return world.openDeclined ? { status: 'declined' } : { opened: true };
      case 'terminal.pane': return { applied: true };
      case 'terminal.notice': return { shown: true };
      default: throw new Error(`unexpected host operation ${operation}`);
    }
  };
  const request = { source, filename: fileURLToPath(new URL('index.ts', mod)), entrypoint: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, state, settings: { ...defaults, placement: 'full', ...settings }, settings_file: { path: '/store/settings/omd_lazygit.json', status: 'missing', error: null }, event, name, payload, hook_budget_ms: 10000 };
  const output = callback(request, host);
  if (output.error) throw new Error(output.error);
  return { value: output.value, state: output.state ?? state, calls };
}

const command = (args, options) => run('command', args, { ...options, name: 'lazygit' });
const emit = (state, payload, options) => run('component_event', { thread_id: 't1', origin: 'user', component: ID, ...payload }, { ...options, state });
const draw = (state, rows = 40, settings = {}) => run('terminal', { event: 'redraw', ledger: { thread_id: 't1', cwd: '/repo', cost: null }, client: { columns: 120, rows } }, { state, settings }).value;
const ops = (result, operation) => result.calls.filter(call => call.operation === operation).map(call => call.arguments);
const notify = (state, text, options) => emit(state, { kind: 'notify', text }, options);
const running = { running: true, panel: false, docked: false };
const idle = { running: false, panel: false, docked: false };

test('a missing lazygit shows the install hint and starts nothing', () => {
  const result = command('', { world: { missing: true } });
  assert.match(result.value.display, /^Cannot run lazygit\. Install it with your package manager, or see https:\/\/github\.com\/jesseduffield\/lazygit#installation/);
  assert.deepEqual(ops(result, 'terminal.pty'), []);
  assert.equal(result.state, null);
  assert.match(command('', { world: { gone: true } }).value.display, /^Cannot run lazygit\. Install it/);
  assert.equal(command('', { world: { failed: 'client_context_changed' } }).value.display, 'lazygit did not start: client_context_changed');
});

test('start runs lazygit unsandboxed in the session directory with the user config and the injected one', () => {
  const result = command('');
  assert.deepEqual(ops(result, 'exec.run'), [
    { program: 'lazygit', argv: ['-cd'], sandbox: 'none', timeout_ms: 5000 },
    { program: '/bin/test', argv: ['-f', '/home/me/.config/lazygit/config.yml'], timeout_ms: 5000 },
  ]);
  const fresh = command('', { world: { noConfig: true } });
  assert.deepEqual(ops(fresh, 'terminal.pty')[0].argv, ['-p', '/repo/app', '--use-config-file', '{dir}/omd.yml']);
  const [start] = ops(result, 'terminal.pty');
  assert.deepEqual({ ...start, files: Object.keys(start.files) }, {
    action: 'start', session: 'lazygit', program: 'lazygit', cwd: '/repo/app', sandbox: 'none',
    argv: ['-p', '/repo/app', '--use-config-file', '/home/me/.config/lazygit/config.yml,{dir}/omd.yml'], files: ['omd.yml'],
  });
  const { os } = JSON.parse(start.files['omd.yml']);
  assert.equal(os.editInTerminal, false);
  for (const [key, template] of [['edit', /^f=\{\{filename\}\};.*omd-edit:%s:\\007' "\$f" >/], ['editAtLine', /^f=\{\{filename\}\};.*omd-edit:%s:%s\\007' "\$f" \{\{line\}\} >/], ['openDirInEditor', /^f=\{\{dir\}\};.*omd-edit:%s:\\007' "\$f" >/]]) assert.match(os[key], template);
  assert.deepEqual(ops(result, 'terminal.pane'), [{ action: 'focus', id: ID }]);
  assert.deepEqual(result.state, { running: true, panel: true, docked: false });
  assert.match(result.value.display, /^lazygit started/);
});

test('a path argument is the repository, and an unknown config directory leaves the injected file alone', () => {
  const [relative] = ops(command('../other'), 'terminal.pty');
  assert.deepEqual([relative.cwd, relative.argv.slice(0, 2)], ['/repo/app/../other', ['-p', '/repo/app/../other']]);
  const [absolute] = ops(command('/work/repo', { world: { noDir: true } }), 'terminal.pty');
  assert.deepEqual([absolute.cwd, absolute.argv], ['/work/repo', ['-p', '/work/repo', '--use-config-file', '{dir}/omd.yml']]);
});

test('a declined start keeps nothing running', () => {
  const result = command('', { world: { declined: true } });
  assert.equal(result.value.display, 'lazygit start declined');
  assert.equal(result.state, null);
  const untrusted = command('', { world: { untrusted: true } });
  assert.deepEqual([untrusted.value.display, ops(untrusted, 'terminal.pty')], ['lazygit start declined', []]);
});

test('full placement gives lazygit the screen above a compact chat, and the terminal autofocuses', () => {
  assert.equal(draw(null), null);
  const view = draw(running);
  assert.deepEqual(view.sites[SITE].components, [{ type: 'terminal', id: ID, label: 'lazygit', session: 'lazygit', autofocus: true }]);
  assert.match(JSON.stringify(view.layout), new RegExp(`"site:${SITE}".*"composer"`));
  assert.ok(view.layout.ratio[0] > view.layout.ratio[1]);
});

test('panel is the default placement; it registers a workspace panel shown in the dock and draws only its site', () => {
  assert.equal(defaults.placement, 'panel');
  const result = command('', { settings: { placement: 'panel' } });
  assert.equal(result.value.display, 'lazygit started (Ctrl+] leaves it)');
  assert.equal(command('', { settings: { placement: 'panel' }, world: { docked: true } }).value.display, 'lazygit started in its workspace tab (Ctrl+] leaves it)');
  assert.deepEqual(ops(result, 'mods.service'), [{ name: 'omd.workspace', method: 'register', input: { id: 'lazygit', title: 'Lazygit', site: SITE, show: true } }, { name: 'omd.workspace', method: 'panels', input: null }]);
  assert.deepEqual(result.state, { running: true, panel: true, docked: false });
  const placed = command('', { settings: { placement: 'panel' }, world: { docked: true } }).state;
  assert.deepEqual(placed, { running: true, panel: true, docked: true });
  const view = draw(placed);
  assert.equal(view.layout, undefined);
  assert.equal(view.sites[SITE].components[0].autofocus, true);
  assert.ok(draw(result.state).layout);
  const fallback = command('', { settings: { placement: 'panel' }, world: { noWorkspace: true } });
  assert.deepEqual(fallback.state, { running: true, panel: false, docked: false });
  assert.deepEqual(draw({ ...idle, docked: true }, 40, { placement: 'panel' }).sites[SITE].components.map(item => item.type), ['text']);
  assert.equal(draw(null, 40, { placement: 'panel' }), null);
});

test('--stop closes a running lazygit and says so when none runs', () => {
  const stopped = command('--stop', { state: { running: true, panel: true, docked: true } });
  assert.equal(stopped.value.display, 'lazygit stopped');
  assert.deepEqual(ops(stopped, 'terminal.pty'), [{ action: 'stop', session: 'lazygit' }]);
  assert.deepEqual(ops(stopped, 'mods.service').map(call => call.method), ['unregister']);
  assert.deepEqual(stopped.state, { running: false, panel: false, docked: false });
  assert.equal(command('--stop').value.display, 'lazygit is not running');
  assert.equal(command('stop', { state: running }).value.display, 'lazygit stopped');
});

test('running again only refocuses, and a session that ended starts anew', () => {
  const again = command('', { state: running });
  assert.equal(again.value.display, 'lazygit is running');
  assert.deepEqual(ops(again, 'terminal.pane'), [{ action: 'focus', id: ID }]);
  assert.deepEqual(ops(again, 'terminal.pty').map(call => call.action), ['read']);
  const restarted = command('', { state: running, world: { ended: true } });
  assert.deepEqual(ops(restarted, 'terminal.pty').map(call => call.action), ['read', 'stop', 'start']);
  assert.match(restarted.value.display, /^lazygit started/);
  assert.equal(command('nowhere', { world: { badDir: true } }).value.display, 'No such directory: /repo/app/nowhere');
});

test('an edit notification opens the file in the editor at its line', () => {
  const at = notify(running, 'omd-edit:/repo/src/a.ts:12');
  assert.deepEqual(ops(at, 'terminal.open'), [{ path: 'src/a.ts', editor: true, line: 12 }]);
  assert.deepEqual(ops(notify(running, 'omd-edit:/repo/src/a.ts:'), 'terminal.open'), [{ path: 'src/a.ts', editor: true }]);
  assert.deepEqual(ops(notify(running, 'omd-edit:/repo/dir: name:3'), 'terminal.open'), [{ path: 'dir: name', editor: true, line: 3 }]);
  assert.deepEqual(ops(emit(running, { kind: 'notify', text: 'hello' }), 'terminal.open'), []);
  const outside = notify(running, 'omd-edit:/etc/passwd:1');
  assert.deepEqual(ops(outside, 'terminal.open'), []);
  assert.match(ops(outside, 'terminal.notice')[0].text, /^\/etc\/passwd is outside/);
  const escaped = notify(running, 'omd-edit:/repo/../etc/passwd:1');
  assert.deepEqual(ops(escaped, 'terminal.open'), []);
});

test('with edit set to composer an edit inserts an @path mention at the cursor', () => {
  const settings = { edit: 'composer' };
  const plain = notify(running, 'omd-edit:/repo/src/a.ts:12', { settings });
  assert.deepEqual(ops(plain, 'composer.write'), [{ revision: 7, edit: { kind: 'insert', text: '@src/a.ts ' } }]);
  assert.deepEqual(ops(plain, 'terminal.open'), []);
  const spaced = notify(running, 'omd-edit:/repo/my file.ts:', { settings });
  assert.equal(ops(spaced, 'composer.write')[0].edit.text, '@"my file.ts" ');
  const noEditor = notify(running, 'omd-edit:/repo/src/a.ts:12', { world: { openError: 'terminal_open_editor_unconfigured: set "editor" in host.json' } });
  assert.match(ops(noEditor, 'terminal.notice')[0].text, /\(set editor in host\.json/);
  assert.equal(ops(noEditor, 'composer.write')[0].edit.text, '@src/a.ts ');
  const failed = notify(running, 'omd-edit:/repo/src/a.ts:12', { world: { openError: 'terminal_open_failed: No such file or directory' } });
  assert.match(ops(failed, 'terminal.notice')[0].text, /\(terminal_open_failed: No such file or directory\)/);
  const declined = notify(running, 'omd-edit:/repo/src/a.ts:12', { world: { openDeclined: true } });
  assert.deepEqual([ops(declined, 'terminal.notice'), ops(declined, 'composer.write')], [[], []]);
});

test('exit stops the session, unregisters the panel and clears the state', () => {
  const ended = { world: { ended: true } };
  const full = emit(running, { kind: 'exit', session: 'lazygit', exit_code: 0, files: {} }, ended);
  assert.deepEqual(ops(full, 'terminal.pty'), [{ action: 'read', session: 'lazygit' }, { action: 'stop', session: 'lazygit' }]);
  assert.deepEqual(ops(full, 'mods.service'), []);
  assert.deepEqual(full.state, idle);
  assert.equal(draw(full.state), null);
  const panel = emit({ running: true, panel: true }, { kind: 'exit', session: 'lazygit', exit_code: 1, files: {} }, { world: { ended: true, text: 'boot\n\nfatal: not a git repository\n  \n' } });
  assert.deepEqual(ops(panel, 'mods.service'), [{ name: 'omd.workspace', method: 'unregister', input: { id: 'lazygit' } }]);
  assert.deepEqual(panel.state, idle);
  assert.deepEqual(ops(panel, 'terminal.notice'), [{ text: 'lazygit exited with 1: fatal: not a git repository', kind: 'warning' }]);
  assert.deepEqual(ops(full, 'terminal.notice'), []);
  const gone = emit(running, { kind: 'exit', session: 'lazygit', exit_code: null }, ended);
  assert.deepEqual([gone.state, ops(gone, 'terminal.notice')], [idle, []]);
});

test('start, resume, idle and mods_changed record whether the workspace lists the panel, since drawing cannot ask', () => {
  for (const event of ['start', 'resume', 'mods_changed', 'idle']) {
    assert.deepEqual(run(event, null, { world: { docked: true } }).state, { ...idle, docked: true });
    assert.deepEqual(run(event, null, { state: { ...idle, docked: true } }).state, idle);
  }
});

test('the workspace panels channel updates the docked flag at once, from the workspace only', () => {
  const channel = (panels, state, publisher = 'omd_workspace') => run('channel', { publisher, channel: 'omd_workspace/panels', data: { panels }, correlation: null, sequence: 1, dropped: 0 }, { state }).state;
  assert.deepEqual(channel(['changes', 'lazygit'], idle), { ...idle, docked: true });
  assert.deepEqual(channel([], { ...running, docked: true }), running);
  assert.deepEqual(channel(['lazygit'], idle, 'omd_other'), idle);
});

test('a stale exit from an earlier session leaves the running one alone', () => {
  const stale = emit({ running: true, panel: true }, { kind: 'exit', session: 'lazygit', exit_code: 1, files: {} });
  assert.deepEqual(ops(stale, 'terminal.pty'), [{ action: 'read', session: 'lazygit' }]);
  assert.deepEqual([stale.state, ops(stale, 'mods.service'), ops(stale, 'terminal.notice')], [{ running: true, panel: true }, [], []]);
});

test('full placement asks the workspace for its full screen mode, and falls back to its own layout when the workspace is off', () => {
  const docked = command('');
  assert.deepEqual(ops(docked, 'mods.service'), [
    { name: 'omd.workspace', method: 'register', input: { id: 'lazygit', title: 'Lazygit', site: SITE, show: true } },
    { name: 'omd.workspace', method: 'mode', input: { level: 'full', target: 'lazygit' } },
    { name: 'omd.workspace', method: 'panels', input: null },
  ]);
  assert.deepEqual(docked.state, { running: true, panel: true, docked: false });
  assert.equal(docked.value.display, 'lazygit started (Ctrl+] leaves it)');
  assert.equal(draw({ ...docked.state, docked: true }).layout, undefined);
  const off = command('', { world: { off: true } });
  assert.deepEqual(ops(off, 'mods.service').map(call => call.method), ['register', 'mode', 'unregister', 'panels']);
  assert.deepEqual(off.state, { running: true, panel: false, docked: false });
});
