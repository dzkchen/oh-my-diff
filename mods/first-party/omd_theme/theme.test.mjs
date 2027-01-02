import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';
import { callback } from '../../../tests/mod_runner.mjs';
import { loadCollection } from './custom.ts';
import { compose as composeScene } from './scenes.ts';

const dir = new URL('./', import.meta.url);
const read = name => readFileSync(new URL(name, dir), 'utf8');
const manifest = JSON.parse(read('mod.json'));
const source = read('index.ts');
const assets = Object.fromEntries(manifest.assets.map(name => [name, { text: read(name), sha256: '0'.repeat(64) }]));
const NOW = 1_800_000_000_000;
const BUNDLED = loadCollection(read);
const SCENE_IDS = BUNDLED.map(file => file.id);
const compose = (id, previous, progress, width, height, density, sample, t, energy = 0) =>
  composeScene(id, previous, progress, width, height, density, sample, t, energy, [], BUNDLED);

function call(input, overrides = {}) {
  const picked = deliver(input, overrides);
  const due = picked.of('events.schedule').find(item => item.key === 'prefs');
  if (input.event !== 'command' || !due) return picked;
  const store = overrides.store ?? { value: picked.of('store.put').findLast(item => item.key === 'prefs').value };
  const applied = deliver({ ...input, event: 'timer', name: undefined, payload: { key: 'prefs', data: due.data }, state: picked.state }, { ...overrides, store });
  const calls = [...picked.calls, ...applied.calls].filter(item => item.arguments.key !== 'prefs' || item.operation !== 'events.schedule');
  return { ...picked, state: applied.state, calls, of: name => calls.filter(item => item.operation === name).map(item => item.arguments) };
}

function deliver(input, overrides = {}) {
  const calls = [];
  const store = overrides.store ?? { value: input.state?.prefs ?? null };
  store.files ??= new Map();
  store.revisions ??= new Map();
  if (store.value?.library?.some(file => typeof file === 'object')) {
    const keys = store.value.library.map(file => {
      const key = `scene:${file.id}:${createHash('sha256').update(JSON.stringify(file)).digest('hex')}`;
      store.files.set(key, file);
      return key;
    });
    store.value = { ...store.value, library: keys };
  }
  const output = callback({ source, filename: fileURLToPath(new URL('index.ts', dir)), entrypoint: 'index.ts', assets, api: manifest.api,
    capabilities: manifest.capabilities, settings: {}, state: null, virtual_time_ms: NOW, hook_budget_ms: 10_000, ...input }, ({ operation, arguments: args }) => {
    calls.push({ operation, arguments: args });
    if (operation in overrides) return overrides[operation](args);
    if (operation === 'store.get') {
      const value = args.key === 'prefs' ? store.value : store.files.get(args.key) ?? null;
      return value === null ? null : { value, revision: store.revisions.get(args.key) ?? 1, provenance: {} };
    }
    if (operation === 'store.put' || operation === 'store.delete') {
      if (operation === 'store.put' && Buffer.byteLength(JSON.stringify(args.value)) > 65536) throw new Error('store_value_limit');
      const exists = args.key === 'prefs' ? store.value !== null : store.files.has(args.key);
      const revision = exists ? store.revisions.get(args.key) ?? 1 : null;
      if (args.expected_revision !== revision) throw new Error('store_revision_conflict');
      if (args.key === 'prefs') store.value = args.value;
      else if (operation === 'store.delete') store.files.delete(args.key);
      else store.files.set(args.key, args.value);
      store.revisions.set(args.key, (revision ?? 0) + 1);
      return { revision: (revision ?? 0) + 1 };
    }
    if (operation === 'events.schedule') return { key: args.key, delay_ms: args.delay_ms };
    if (operation === 'events.publish') return { delivered: 1, dropped: 0 };
    if (operation === 'environment.read') return { values: { TERM_PROGRAM: { set: true, value: 'Orca' } } };
    if (operation === 'terminal.panel') return { shown: true };
    if (operation === 'terminal.blit') return { frame: 2, queued: 1, frame_ms: 16 };
    assert.fail(`unexpected host call ${operation}`);
  });
  assert.equal(output.error, undefined, output.error);
  return { ...output, calls, of: name => calls.filter(item => item.operation === name).map(item => item.arguments) };
}
const client = (extra = {}) => ({ kind: 'terminal', graphics: 'kitty', pointer: 'cell', reduced_motion: false, cell_px: null, columns: 120, rows: 44, ...extra });
const draw = (state, { phase = 'fresh', surface = 'fullscreen', ...extra } = {}) =>
  call({ event: 'terminal', state, payload: { event: 'startup', ledger: null, presentation: { thread_id: 't1', phase, surface }, client: client(extra), clients: [] } });
const started = (stored = null, files = new Map()) => call({ event: 'start', payload: null }, { store: { value: stored, files } });
const ready = (prefs, extra) => {
  const start = started(prefs);
  return draw(start.state, extra).state;
};
const decode = packed => Buffer.from(packed, 'base64');
const frameData = (run, drawn = -1, width = 0, height = 0, look = '0', misses = 0) => ({ run, drawn, width, height, look, misses });
const bare = ({ rows, ...data }) => data;
const schedules = frame => frame.of('events.schedule').map(item => ({ ...item, data: bare(item.data) }));
const tick = (state, data, ms, overrides) => {
  const frame = call({ event: 'timer', payload: { key: 'frame', data }, state, virtual_time_ms: ms }, overrides);
  const scheduled = frame.of('events.schedule');
  return { ...frame, of: name => name === 'events.schedule' ? scheduled.slice(-1) : frame.of(name) };
};

const KEY = `fxe5hx-0-0-0-120-44`;
const BEHIND_KEY = `fxe5hx-1-0-0-120-44`;

test('resizing leaves the running chain in charge, which repaints the whole new size on its next tick', () => {
  const state = ready({ speed: 'off' });
  const first = tick(state, frameData(NOW), NOW + 16);
  const old = first.of('events.schedule')[0].data;
  const resized = call({ event: 'terminal', state: first.state, virtual_time_ms: NOW + 32,
    payload: { event: 'idle', presentation: { phase: 'fresh', surface: 'fullscreen' }, client: client({ columns: 140 }), clients: [] } });
  assert.deepEqual([resized.state.view.raster, resized.state.run, resized.calls], [state.view.raster, NOW, []]);
  const frame = tick(resized.state, old, NOW + 1516);
  assert.equal(frame.of('terminal.blit').reduce((cells, blit) => cells + blit.rect.width * blit.rect.height, 0), 140 * 44);
  assert.deepEqual(bare(frame.of('events.schedule')[0].data), frameData(NOW, 0, 140, 44, 'fxe5hx-0-0-0-140-44'));
});

test('rapid resizing preserves animation time and the frozen frame during a turn', () => {
  const state = ready();
  const first = tick(state, frameData(NOW), NOW + 266);
  const busy = call({ event: 'turn_start', state: first.state, payload: null, virtual_time_ms: NOW + 266 }).state;
  let resized = busy;
  for (const columns of [140, 80, 160]) resized = draw(resized, { columns }).state;
  assert.equal(resized.run, NOW);
  assert.equal(resized.origin, NOW);
  const frame = tick(resized, frameData(resized.run), NOW + 10_000);
  assert.equal(frame.of('events.schedule')[0].data.drawn, 2);
  const chosen = call({ event: 'command', name: 'theme', payload: 'lagoon', state: resized });
  assert.equal(chosen.state.run, NOW + 1);
  assert.deepEqual(tick(chosen.state, frameData(resized.run), NOW + 10_000).calls, []);
  const resumed = call({ event: 'resume', payload: null, state: resized });
  assert.equal(resumed.state.run, NOW + 1);
  assert.deepEqual(tick(resumed.state, frameData(resized.run), NOW + 10_000).calls, []);
});

test('the scene goes under the whole screen and hides the welcome mark on a fresh session', () => {
  const start = started();
  assert.deepEqual(schedules(start), [{ key: 'frame', data: frameData(NOW), delay_ms: 16 }]);
  const view = draw(start.state).value;
  assert.deepEqual(view.underlay, { raster: 'omd_theme_t1' });
  assert.deepEqual([view.welcome, view.sites], [{ show_while_composing: true, hidden: true }, undefined]);
  const shown = draw(start.state).state;
  const blind = call({ event: 'terminal', state: shown, payload: { event: 'turn', ledger: null, presentation: { thread_id: 't1', phase: 'started', surface: 'fullscreen' }, client: null, clients: [] } });
  assert.deepEqual([blind.value.underlay, blind.state.view.columns], [{ raster: 'omd_theme_t1' }, 120]);
  const later = draw(start.state, { phase: 'started' }).value;
  assert.deepEqual([later.underlay, later.welcome], [{ raster: 'omd_theme_t1' }, undefined]);
  for (const [name, extra] of [['NO_COLOR', { graphics: 'text' }], ['16 colours', { colors: '16' }], ['narrow', { columns: 59 }], ['inline', { surface: 'inline' }]]) {
    assert.deepEqual(draw(start.state, extra).value, {}, name);
  }
  assert.deepEqual(draw(started({ scene: 'off' }).state).value, {});
});

test('each thread draws its own raster, so a hidden thread never paints over the shown one', () => {
  const other = call({ event: 'terminal', state: started().state, payload: { event: 'startup', ledger: null,
    presentation: { thread_id: '0199A-B2', phase: 'fresh', surface: 'fullscreen' }, client: client(), clients: [] } });
  assert.deepEqual(other.value.underlay, { raster: 'omd_theme_0199ab2' });
  const blits = tick(other.state, frameData(NOW), NOW + 16).of('terminal.blit');
  assert.ok(blits.length > 0 && blits.every(blit => blit.key === 'omd_theme_0199ab2'));
  const uuid = call({ event: 'terminal', state: started().state, payload: { event: 'startup', ledger: null,
    presentation: { thread_id: '019a3f2e-7c41-7d22-9b0e-5f6a8c1d2e3f', phase: 'fresh', surface: 'fullscreen' }, client: client({ columns: 300, rows: 120 }), clients: [] } });
  const first = tick(uuid.state, frameData(NOW), NOW + 16);
  const later = tick(first.state, { ...first.of('events.schedule')[0].data, drawn: 999999 }, NOW + 86_400_000);
  for (const { key } of [...first.of('events.schedule'), ...later.of('events.schedule')]) assert.equal(key, 'frame');
});

test('opening an uninitialized thread loads its scene and wakes one chain for that thread', () => {
  const opened = call({ event: 'view', payload: { phase: 'opened', view: 'thread', view_id: 'child' } }, { store: { value: { scene: 'lagoon', speed: 'slow' } } });
  assert.deepEqual([opened.state.prefs.scene, opened.state.prefs.speed, opened.state.run], ['lagoon', 'slow', NOW]);
  assert.deepEqual(opened.of('events.publish'), [{ channel: 'wake', data: NOW }]);
  assert.deepEqual(opened.of('events.schedule'), []);
  const shown = call({ event: 'terminal', state: opened.state, payload: { event: 'idle', ledger: { thread_id: 'child', cwd: '/repo' },
    presentation: { thread_id: 'parent', phase: 'started', surface: 'fullscreen' }, client: client(), clients: [] } });
  assert.deepEqual(shown.value.underlay, { raster: 'omd_theme_child' });
  const wake = call({ event: 'channel', state: shown.state, payload: { channel: 'omd_theme/wake', data: NOW } });
  const [first] = wake.of('events.schedule');
  const blits = tick(wake.state, first.data, NOW + 16).of('terminal.blit');
  assert.ok(blits.length > 0 && blits.every(blit => blit.key === 'omd_theme_child'));
  const state = { ...shown.state, busy: true, switched: { from: 'ember', at: NOW - 100 } };
  const again = call({ event: 'view', state, virtual_time_ms: NOW + 1000, payload: { phase: 'opened', view: 'thread', view_id: 'child' } }, { store: { value: { scene: 'fireflies' } } });
  assert.equal(again.state.prefs.scene, 'lagoon');
  assert.equal(again.state.origin, state.origin);
  assert.equal(again.state.busy, true);
  assert.equal(again.of('events.publish').length, 1);
  const lead = started({ scene: 'moonlit' }).state;
  assert.equal(call({ event: 'view', state: lead, payload: { phase: 'opened', view: 'thread', view_id: 'lead' } }).of('events.publish').length, 1);
  for (const payload of [{ phase: 'closed', view: 'thread' }, { phase: 'opened', view: 'overlay' }]) {
    assert.deepEqual(call({ event: 'view', payload: { ...payload, view_id: null } }).calls, []);
  }
});

test('a fork opens its own raster and starts a timer from copied parent state', () => {
  const parent = draw(started({ scene: 'jelly' }).state).state;
  const copied = { ...parent, inactive: true, idle: true };
  const child = call({ event: 'view', state: copied, payload: { phase: 'opened', view: 'thread', view_id: 'child' } });
  const input = { event: 'idle', ledger: { thread_id: 'child', cwd: '/repo' }, presentation: { thread_id: 't1', phase: 'started', surface: 'fullscreen' }, client: client({ active: true }), clients: [] };
  const terminal = call({ event: 'terminal', state: child.state, payload: input });
  assert.equal(terminal.value.underlay.raster, 'omd_theme_child');
  const [wake] = child.of('events.publish');
  assert.ok(wake);
  const woken = call({ event: 'channel', state: terminal.state, payload: { channel: 'omd_theme/wake', data: wake.data } });
  const [timer] = woken.of('events.schedule');
  const blits = tick(woken.state, timer.data, NOW + 200).of('terminal.blit');
  assert.ok(blits.length > 0 && blits.every(blit => blit.key === 'omd_theme_child'));
  assert.equal(parent.view.raster, 'omd_theme_t1');
});

test('a fork rendered before its open event drops a previously attached provisional raster', () => {
  const parent = ready({ scene: 'jelly' }, { phase: 'started' });
  delete parent.thread;
  parent.view.raster = 'omd_theme_fresh1000';
  const clientView = call({ event: 'terminal', state: parent, payload: { event: 'idle', ledger: { thread_id: 'child' },
    presentation: { thread_id: 'parent', phase: 'started', surface: 'fullscreen' }, client: client(), clients: [] } });
  assert.equal(clientView.value.underlay.raster, 'omd_theme_child');
  const child = call({ event: 'view', state: clientView.state, payload: { phase: 'opened', view: 'thread', view_id: 'child' } });
  assert.equal(child.of('events.publish').length, 1);
});

test('the frame chain blits the screen in bands, then only the changed rows, merged into bands', () => {
  const state = ready();
  const first = tick(state, frameData(NOW), NOW + 16);
  const full = first.of('terminal.blit');
  assert.equal(full.reduce((cells, blit) => cells + blit.rect.width * blit.rect.height, 0), 120 * 44);
  full.forEach(blit => assert.equal(decode(blit.packed).length, blit.rect.width * blit.rect.height * 12));
  const wideState = draw(state, { columns: 300, rows: 80 }).state;
  const wide = tick(wideState, frameData(wideState.run), NOW + 16).of('terminal.blit');
  assert.ok(wide.length > 1 && wide.every(blit => blit.rect.width * blit.rect.height <= 14_000));
  const dockedState = draw(state, { chat: { x: 0, y: 0, columns: 90, rows: 44 } }).state;
  const docked = tick(dockedState, frameData(dockedState.run), NOW + 16);
  const cells = docked.of('terminal.blit').flatMap(blit => {
    const bytes = decode(blit.packed);
    return Array.from({ length: bytes.length / 12 }, (_, at) => ({ glyph: bytes.readUInt32LE(at * 12), x: blit.rect.x + at % blit.rect.width }));
  });
  assert.ok(cells.some(cell => cell.x < 90 && cell.glyph !== 32) && cells.every(cell => cell.x < 90 || cell.glyph === 32));
  assert.equal(docked.of('events.schedule')[0].data.look, 'fxe5hx-0-0-0-90-44');
  const [next] = first.of('events.schedule');
  assert.deepEqual(bare(next.data), frameData(NOW, 1, 120, 44, KEY));
  assert.ok(next.delay_ms > 0 && next.delay_ms <= 250);
  const second = tick(state, next.data, NOW + 266);
  const diffs = second.of('terminal.blit');
  assert.ok(diffs.length > 0 && diffs.length < 44 && diffs.every(blit => blit.rect.x + blit.rect.width <= 120 && blit.rect.width * blit.rect.height <= 14_000));
  diffs.forEach(blit => assert.equal(decode(blit.packed).length, blit.rect.width * blit.rect.height * 12));
  const [after] = second.of('events.schedule');
  assert.deepEqual(bare(after.data), frameData(NOW, 2, 120, 44, KEY));
  assert.ok(after.delay_ms > 0 && after.delay_ms <= 125);
  assert.deepEqual(tick(state, frameData(NOW - 1, 2, 120, 44, KEY), NOW + 300).calls, []);
  const restarted = tick(state, next.data, NOW + 266, { 'terminal.blit': () => ({ frame: 1, queued: 1, frame_ms: 16 }) });
  assert.deepEqual(bare(restarted.of('events.schedule')[0].data), frameData(NOW, 2, 120, 44, KEY));
  assert.deepEqual(restarted.of('terminal.blit').at(-1).rect, { x: 0, y: 0, width: 120, height: 44 });
  const hidden = tick(state, next.data, NOW + 266, { 'terminal.blit': () => ({ status: 'backpressure', retry_after_ms: 250 }) });
  assert.deepEqual(schedules(hidden), [{ key: 'frame', data: frameData(NOW, -1, 120, 44, KEY, 1), delay_ms: 1000 }]);
});

test('a turn darkens and pauses the scene, a still scene draws once, and both only probe for a restart', () => {
  const state = ready();
  const behind = call({ event: 'turn_start', payload: { turn_id: 'a' }, state: draw(state, { phase: 'started' }).state }).state;
  const shaded = tick(behind, frameData(NOW, 1, 120, 44, KEY), NOW + 5000);
  assert.equal(shaded.of('terminal.blit').reduce((cells, blit) => cells + blit.rect.width * blit.rect.height, 0), 120 * 44);
  assert.deepEqual(schedules(shaded), [{ key: 'frame', data: frameData(NOW, 1, 120, 44, BEHIND_KEY), delay_ms: 400 }]);
  const held = tick(behind, frameData(NOW, 1, 120, 44, BEHIND_KEY), NOW + 6500, { 'terminal.blit': () => ({ frame: 1, queued: 0, frame_ms: 16 }) });
  assert.deepEqual([held.of('terminal.blit').map(blit => blit.rect), held.of('events.schedule')[0].data], [[{ x: 0, y: 0, width: 1, height: 1 }], frameData(NOW, 1, 120, 44, BEHIND_KEY)]);
  const lost = tick(behind, frameData(NOW, 1, 120, 44, BEHIND_KEY), NOW + 6500, { 'terminal.blit': () => ({ frame: 1, queued: 1, frame_ms: 16 }) });
  assert.deepEqual(bare(lost.of('events.schedule')[0].data), frameData(NOW, 1, 120, 44, BEHIND_KEY));
  assert.deepEqual(lost.of('terminal.blit').at(-1).rect, { x: 0, y: 0, width: 120, height: 44 });
  const restless = { ...behind, prefs: { ...behind.prefs, calm: false } };
  assert.deepEqual(bare(tick(restless, frameData(NOW, 1, 120, 44, BEHIND_KEY), NOW + 6500).of('events.schedule')[0].data), frameData(NOW, 52, 120, 44, BEHIND_KEY));

  const quiet = draw(state, { reduced_motion: true }).state;
  const still = tick(quiet, frameData(NOW), NOW + 16);
  assert.ok(still.of('terminal.blit').length > 0);
  const poll = still.of('events.schedule')[0];
  assert.deepEqual(schedules(still)[0], { key: 'frame', data: frameData(NOW, 0, 120, 44, KEY), delay_ms: 1500 });
  const kept = tick(still.state, poll.data, NOW + 1600);
  assert.deepEqual(kept.calls.map(item => item.operation), ['events.schedule', 'terminal.blit', 'events.schedule']);
  const corner = decode(still.of('terminal.blit')[0].packed).subarray(0, 12);
  for (const probe of [kept, tick(kept.state, poll.data, NOW + 3200)]) assert.deepEqual(decode(probe.of('terminal.blit')[0].packed), corner);
});

test('a missing cached scene is repainted in the same tick while still or paused', () => {
  for (const prefs of [{ scene: 'moonlit', speed: 'off' }, { scene: 'moonlit' }]) {
    let state = ready(prefs, { phase: 'started' });
    if (prefs.speed !== 'off') state = call({ event: 'turn_start', state, payload: null }).state;
    const first = tick(state, frameData(NOW), NOW + 16);
    let calls = 0;
    const recovered = tick(first.state, first.of('events.schedule')[0].data, NOW + 1600, {
      'terminal.blit': () => ({ frame: ++calls === 1 ? 1 : 2, queued: 1, frame_ms: 16 }),
    });
    assert.deepEqual(recovered.of('terminal.blit').map(blit => blit.rect), [
      { x: 0, y: 0, width: 1, height: 1 },
      { x: 0, y: 0, width: 120, height: 44 },
    ]);
    assert.equal(recovered.of('terminal.blit').at(-1).packed, first.of('terminal.blit')[0].packed);
    assert.equal(recovered.of('events.schedule')[0].data.drawn, first.of('events.schedule')[0].data.drawn);
  }
});

test('a scene with identical animation frames restores an evicted raster', () => {
  const file = { ...BUNDLED[0], id: 'still-sky', layers: [] };
  const state = ready({ scene: 'custom:still-sky', library: [file] });
  const initial = tick(state, frameData(NOW), NOW + 16);
  let frame = 0;
  const recovered = tick(initial.state, initial.of('events.schedule')[0].data, NOW + 266, {
    'terminal.blit': () => ({ frame: ++frame, queued: 1, frame_ms: 16 }),
  });
  assert.deepEqual(recovered.of('terminal.blit').at(-1)?.packed, initial.of('terminal.blit')[0].packed);
});

test('an animated scene repaints the whole canvas as soon as a partial update finds it missing', () => {
  const state = ready({ scene: 'moonlit' }, { phase: 'started' });
  const first = tick(state, frameData(NOW), NOW + 16);
  let calls = 0;
  const recovered = tick(first.state, first.of('events.schedule')[0].data, NOW + 266, {
    'terminal.blit': () => ({ frame: ++calls === 1 ? 1 : 2, queued: 1, frame_ms: 16 }),
  });
  assert.ok(recovered.of('terminal.blit').length > 1);
  assert.deepEqual(recovered.of('terminal.blit').at(-1).rect, { x: 0, y: 0, width: 120, height: 44 });
  assert.equal(recovered.of('events.schedule')[0].data.drawn, 2);
});

test('a wake that beats its state write waits, a narrow fresh session keeps polling, and stale stored choices fall back', () => {
  const state = ready();
  assert.deepEqual(tick(state, frameData(NOW + 5), NOW + 20).of('events.schedule'), [{ key: 'frame', data: frameData(NOW + 5, -1, 0, 0, '0', 1), delay_ms: 50 }]);
  const narrow = draw(state, { columns: 50 }).state;
  assert.deepEqual(tick(narrow, frameData(NOW), NOW + 5000).of('events.schedule'), [{ key: 'frame', data: frameData(NOW), delay_ms: 1000 }]);
  for (const extra of [{ surface: 'inline' }, { colors: '16' }]) {
    assert.deepEqual(tick(draw(state, extra).state, frameData(NOW), NOW + 5000).calls, [{ operation: 'events.schedule', arguments: { key: 'frame', data: frameData(NOW), delay_ms: 2000 } }]);
  }
  const prefs = started({ scene: 'gone', speed: 'warp', density: 7, image: { label: 'x', width: 2, height: 2, rgb: 'ff' } }).state.prefs;
  assert.deepEqual([prefs.scene, prefs.speed, prefs.density, prefs.image], ['ember', 'normal', 'normal', null]);
});

test('no scene starts no frame chain, stops pending ticks, and choosing a scene wakes it', () => {
  const store = { value: { scene: 'off' } };
  const start = started(store.value);
  assert.deepEqual(start.of('events.schedule'), []);
  const state = draw(start.state).state;
  assert.deepEqual(tick(state, frameData(NOW), NOW + 16).calls, []);
  const staleWake = call({ event: 'channel', payload: { channel: 'omd_theme/wake', data: NOW }, state });
  assert.deepEqual(staleWake.of('events.schedule'), []);
  const chosen = call({ event: 'command', name: 'theme', payload: 'lagoon', state, virtual_time_ms: NOW + 100 }, { store });
  const wake = chosen.of('events.publish')[0];
  const woken = call({ event: 'channel', payload: { channel: `omd_theme/${wake.channel}`, data: wake.data }, state: chosen.state });
  const [first] = woken.of('events.schedule');
  assert.deepEqual(bare(first.data), frameData(NOW + 100));
  assert.ok(tick(woken.state, first.data, NOW + 116).of('terminal.blit').length > 0);
});

test('every scene animates in single-width glyphs at narrow and wide sizes', async () => {
  const scenes = await import(new URL('scenes.ts', dir));
  for (const id of SCENE_IDS) {
    for (const [width, height] of [[56, 6], [200, 30]]) {
      const a = compose(id, null, 1, width, height, 1.8, null, 30);
      const b = compose(id, null, 1, width, height, 1.8, null, 30.5);
      assert.notDeepEqual(scenes.rowDigests(a), scenes.rowDigests(b), `${id} ${width}x${height} moves`);
      for (const code of a.glyph) assert.ok(code >= 32 && code !== 127 && String.fromCodePoint(code).length === 1, `${id} glyph ${code}`);
    }
  }
});

test('the panel applies choices at once and keeps Codex\'s picker and the terminal steps one item away', () => {
  const store = { value: null };
  let state = ready();
  const run = (args, overrides = {}) => call({ event: 'command', name: 'theme', payload: args, state }, { store, ...overrides });
  const opened = run('');
  const panel = opened.of('terminal.panel')[0];
  assert.equal(opened.of('events.publish').length, 0);
  state = opened.state;
  assert.deepEqual(panel.tabs.map(tab => tab.id), ['scenes', 'motion', 'terminal']);
  assert.equal(panel.items[0].id, 'syntax');
  assert.ok(panel.items.find(item => item.id === 'steps:Orca:background').group.includes('this terminal'));
  const chosen = run('panel scene:lagoon');
  assert.equal(store.value.scene, 'lagoon');
  assert.deepEqual([chosen.state.prefs.scene, chosen.state.switched.from], ['lagoon', 'ember']);
  assert.deepEqual(chosen.of('events.publish'), [{ channel: 'wake', data: NOW + 1 }]);
  assert.match(chosen.of('terminal.panel')[0].subtitle, /Showing: Lagoon/);
  assert.equal(run('panel calm false').state.prefs.calm, false);
  assert.equal(run('panel speed warp').state.prefs.speed, 'normal');
  let invoked;
  run('panel syntax', { 'commands.invoke': args => { invoked = args; return { command: 'theme', result: { invoked: true } }; } });
  assert.deepEqual(invoked, { command: 'theme' });
  const shader = call({ event: 'command', name: 'theme', payload: 'panel steps:Ghostty:shader', state }, { store }).of('terminal.panel')[0];
  assert.match(shader.subtitle, /custom-shader-animation = true/);
  let copied;
  call({ event: 'command', name: 'theme', payload: 'steps Ghostty shader copy', state }, { store, 'terminal.copy': args => { copied = args.text; return { status: 'confirmed' }; } });
  assert.match(copied, /void mainImage/);
  call({ event: 'command', name: 'theme', payload: 'terminal ghostty', state }, { store });
  assert.equal(store.value.family, '');
  const typed = call({ event: 'command', name: 'theme', payload: 'font Iosevka Term', state }, { store });
  assert.match(typed.value.display, /Font family: Iosevka Term/);
  let imported;
  const image = call({ event: 'command', name: 'theme', payload: 'image /tmp/sky  one.png', state }, { store, 'terminal.import_file': args => { imported = args.path; return { status: 'declined' }; } });
  assert.deepEqual([imported, image.value.display], ['/tmp/sky  one.png','Image import declined; the scene is unchanged']);
});

 test('typing on a fresh thread does not change the scene brightness', () => {
  const state = ready(null, { welcome: null });
  const result = tick(state, frameData(NOW, 1, 120, 44, KEY), NOW + 125);
  assert.equal(result.of('events.schedule')[0].data.look, KEY);
});

 test('the first prompt keeps the populated canvas when the thread receives its id', () => {
  const fresh = call({ event: 'terminal', state: started().state, payload: { event: 'startup', ledger: null,
    presentation: { thread_id: null, phase: 'fresh', surface: 'fullscreen' }, client: client(), clients: [] } });
  const frame = tick(fresh.state, frameData(NOW), NOW + 16);
  const sent = draw(frame.state, { phase: 'started' });
  assert.deepEqual(sent.value.underlay, fresh.value.underlay);
  const next = tick(sent.state, frame.of('events.schedule')[0].data, NOW + 141);
  assert.ok(next.of('terminal.blit').length > 0);
  assert.ok(next.of('terminal.blit').every(blit => blit.key === fresh.value.underlay.raster));
});

test('enabling a scene from no scene never draws the Ember fallback', async () => {
  for (const id of SCENE_IDS) {
    const expected = compose(id, null, 1, 120, 44, 1, null, 1);
    for (const progress of [0, 0.1, 0.5]) {
      assert.deepEqual(compose(id, 'off', progress, 120, 44, 1, null, 1), expected);
    }
  }
});

test('Aurora flares when a turn ends and stirs while one runs with calm off, in place; other scenes ignore turns', async () => {
  const scenes = await import(new URL('scenes.ts', dir));
  const glow = canvas => canvas.bg.reduce((sum, color) => sum + (color >> 8 & 255), 0);
  const at = energy => compose('aurora', null, 1, 120, 34, 1, null, 30, energy);
  assert.ok(glow(at(1)) > glow(at(0.5)) && glow(at(0.5)) > glow(at(0)));
  const lit = canvas => [...canvas.bg].map(color => (color >> 8 & 255) > 60);
  const overlap = lit(at(0)).filter((on, index) => on && lit(at(0.1))[index]).length;
  assert.ok(overlap > 0.95 * lit(at(0)).filter(Boolean).length, 'a fading flare moves the curtains only a little per step');
  for (const id of SCENE_IDS.filter(id => id !== 'aurora')) {
    assert.deepEqual(compose(id, null, 1, 80, 20, 1, null, 30, 1).bg, compose(id, null, 1, 80, 20, 1, null, 30).bg, id);
  }

  const state = ready({ scene: 'aurora' });
  const ended = call({ event: 'turn_end', payload: { turn_id: 'a', outcome: 'completed' }, state, virtual_time_ms: NOW + 1000 }).state;
  assert.deepEqual([ended.busy, ended.ended], [false, NOW + 1000]);
  const frame = s => tick(s, frameData(NOW), NOW + 1125).of('terminal.blit').map(blit => blit.packed).join();
  assert.notEqual(frame(ended), frame({ ...ended, ended: undefined }));
  const working = { ...state, busy: true, prefs: { ...state.prefs, calm: false } };
  assert.notEqual(frame(working), frame(state));
  const ember = ready();
  assert.equal(frame({ ...ember, ended: NOW + 1000 }), frame(ember));
});

test('background and idle scenes stop drawing and resume without resetting active work', () => {
  for (const payload of [{ focused: false }, { focused: true, idle: true }]) {
    const state = call({ event: 'turn_start', state: ready(), payload: null }).state;
    const hidden = call({ event: 'focus', state, payload });
    assert.equal(hidden.state.busy, true);
    assert.deepEqual(tick(hidden.state, frameData(NOW), NOW + 1000).calls.map(item => [item.operation, item.arguments.delay_ms]), [['events.schedule', 2000]]);
    const resumed = call({ event: 'focus', state: hidden.state, payload: { focused: true, idle: false }, virtual_time_ms: NOW + 2000 });
    assert.equal(resumed.state.busy, true);
    assert.equal(resumed.state.origin, state.origin);
    assert.equal(resumed.of('events.publish').length, 1);
    const wake = call({ event: 'channel', state: resumed.state, payload: { channel: 'omd_theme/wake', data: resumed.state.run } });
    assert.equal(wake.of('events.schedule').length, 1);
  }
});

test('a newly displayed thread recovers a previous inactive state from its terminal snapshot', () => {
  const state = ready();
  const hidden = call({ event: 'focus', state, payload: { focused: false } }).state;
  const shown = draw(hidden, { active: true });
  assert.equal(shown.state.inactive, false);
  assert.equal(shown.of('events.publish').length, 1);
  const background = draw(shown.state, { active: false });
  assert.equal(background.state.inactive, true);
  assert.deepEqual(tick(background.state, frameData(background.state.run), NOW + 1000).of('terminal.blit'), []);
});

test('a frame larger than the host call budget is drawn across ticks instead of failing the callback', () => {
  let state = ready({ scene: 'aurora' }, { columns: 512, rows: 256 });
  let key = frameData(NOW);
  const rows = new Set();
  for (let at = NOW + 16; key.rest !== undefined || at === NOW + 16; at += 50) {
    const step = tick(state, key, at);
    const blits = step.of('terminal.blit');
    assert.ok(blits.length > 0 && blits.reduce((bytes, blit) => bytes + blit.packed.length, 0) <= 768 * 1024);
    blits.forEach(blit => { for (let y = blit.rect.y; y < blit.rect.y + blit.rect.height; y++) rows.add(y); });
    [state, key] = [step.state, step.of('events.schedule')[0].data];
  }
  assert.equal(rows.size, 256);
  assert.equal(key.drawn, 1);
});

test('losing the canvas during a large repaint restores every row within the host call budget', () => {
  let state = ready({ scene: 'moonlit', speed: 'off' }, { columns: 512, rows: 256, phase: 'started' });
  const first = tick(state, frameData(NOW), NOW + 16);
  let key = first.of('events.schedule')[0].data;
  const rows = new Set();
  let calls = 0;
  for (let at = NOW + 66; at < NOW + 1000; at += 50) {
    const step = tick(state, key, at, {
      'terminal.blit': () => ({ frame: ++calls === 1 ? 1 : 2, queued: 1, frame_ms: 16 }),
    });
    const blits = step.of('terminal.blit');
    assert.ok(blits.reduce((bytes, blit) => bytes + blit.packed.length, 0) <= 768 * 1024);
    for (const { rect } of blits) for (let y = rect.y; y < rect.y + rect.height; y++) rows.add(y);
    [state, key] = [step.state, step.of('events.schedule')[0].data];
    if (key.rest === undefined) break;
  }
  assert.equal(rows.size, 256);
  assert.equal(key.drawn, 0);
});

test('the chain survives a wake that beats its state write and a failed reschedule', () => {
  const state = ready();
  const idle = call({ event: 'focus', state, payload: { focused: true, idle: true } }).state;
  const back = call({ event: 'focus', state: idle, payload: { focused: true, idle: false }, virtual_time_ms: NOW + 2000 });
  const early = call({ event: 'channel', state: idle, payload: { channel: 'omd_theme/wake', data: back.state.run } });
  const [retry] = early.of('events.schedule');
  assert.deepEqual(bare(retry.data), frameData(back.state.run));
  assert.deepEqual(tick(idle, retry.data, NOW + 2016).of('events.schedule')[0].data, frameData(back.state.run, -1, 0, 0, '0', 1));
  assert.ok(tick(back.state, retry.data, NOW + 2016).of('terminal.blit').length > 0);
  assert.deepEqual(tick(state, frameData(NOW), NOW + 16, { 'events.schedule': () => { throw new Error('timer_limit'); } }).error, undefined);
});

test('refocusing can replace the pending frame when all timer slots are occupied', () => {
  const state = ready({ scene: 'jelly' });
  const [pending] = tick(state, frameData(NOW), NOW + 16).of('events.schedule');
  const hidden = call({ event: 'focus', state, payload: { focused: false } }).state;
  const focused = call({ event: 'focus', state: hidden, payload: { focused: true }, virtual_time_ms: NOW + 100 });
  const wake = focused.of('events.publish')[0];
  let replacement;
  call({ event: 'channel', state: focused.state, payload: { channel: 'omd_theme/wake', data: wake.data } }, {
    'events.schedule': args => {
      if (args.key !== pending.key) throw new Error('timer_limit');
      replacement = args;
      return { key: args.key, delay_ms: args.delay_ms };
    },
  });
  assert.ok(replacement, 'the existing slot must accept the replacement');
  assert.ok(tick(focused.state, replacement.data, NOW + 116).of('terminal.blit').length);
});

test('a terminal update without focus information preserves a background thread', () => {
  const hidden = call({ event: 'focus', state: ready(), payload: { focused: false } }).state;
  const update = draw(hidden, { columns: 107 });
  assert.equal(update.state.inactive, true);
  assert.deepEqual(update.of('events.publish'), []);
});

test('a turn recovers a newly enabled scene after its first timer was refused', () => {
  const store = { value: { scene: 'off' } };
  const state = ready(store.value);
  const chosen = call({ event: 'command', name: 'theme', payload: 'jelly', state }, {
    store,
    'events.publish': () => ({ delivered: 0, dropped: 1 }),
    'events.schedule': () => { throw new Error('timer_limit'); },
  });
  const active = call({ event: 'turn_start', state: chosen.state, payload: null });
  const [timer] = active.of('events.schedule');
  assert.ok(timer);
  assert.ok(tick(active.state, timer.data, NOW + 100).of('terminal.blit').length > 0);
});

test('a pick saves the scene without touching the state that running frames write, and is applied by a timer', () => {
  const store = { value: null };
  const state = ready();
  const command = payload => deliver({ event: 'command', name: 'theme', payload, state }, { store });
  for (const payload of ['lagoon', 'panel scene:koi', 'panel remove:koi', 'panel speed slow', 'font Iosevka', '']) {
    const picked = command(payload);
    assert.deepEqual(picked.state, state, `${payload}: a state write could conflict and fail the pick`);
    assert.equal(picked.of('events.schedule').filter(item => item.key === 'prefs').length, 1, payload);
  }
  const apply = (state, data, overrides) => deliver({ event: 'timer', payload: { key: 'prefs', data }, state }, { store, ...overrides });
  const applied = apply(state, { lost: 0 });
  assert.deepEqual([applied.state.prefs.scene, applied.state.prefs.speed], ['off', 'slow']);
  const again = applied.of('events.schedule').find(item => item.key === 'prefs');
  assert.ok(again, 'a pick whose callback is lost must be applied later');
  assert.deepEqual(apply(applied.state, again.data).of('events.schedule'), [], 'an applied pick needs no more timers');
  let data = { lost: 0 }, tries = 0;
  for (; data && tries < 9; tries++) data = apply(state, data).of('events.schedule').find(item => item.key === 'prefs')?.data;
  assert.equal(tries, 4);
});

test('a pick shows the scene although the terminal was last reported as unfocused', () => {
  const store = { value: null };
  const away = call({ event: 'focus', state: ready(), payload: { focused: false } }).state;
  assert.equal(away.inactive, true);
  const chosen = call({ event: 'command', name: 'theme', payload: 'lagoon', state: away }, { store });
  const [due] = chosen.of('events.schedule');
  assert.ok(tick(chosen.state, due.data, NOW + 1000).of('terminal.blit').length > 0);
});

test('a chosen scene still starts when the callback for its wake is lost', () => {
  const store = { value: { scene: 'off' } };
  const chosen = call({ event: 'command', name: 'theme', payload: 'lagoon', state: ready(store.value), virtual_time_ms: NOW + 100 }, { store });
  assert.equal(chosen.of('events.publish').length, 1);
  const [fallback] = chosen.of('events.schedule');
  assert.ok(fallback, 'the scene must not depend on the wake alone');
  assert.ok(tick(chosen.state, fallback.data, NOW + 100 + fallback.delay_ms).of('terminal.blit').length > 0);
});

test('a frame lost while it draws is followed by a full repaint', () => {
  const state = ready();
  const [next] = tick(state, frameData(NOW), NOW + 16).of('events.schedule');
  const cut = call({ event: 'timer', payload: { key: 'frame', data: next.data }, state, virtual_time_ms: NOW + 200 });
  const pending = cut.calls.slice(0, cut.calls.findIndex(item => item.operation === 'terminal.blit')).filter(item => item.operation === 'events.schedule');
  assert.equal(pending.length, 1, 'a frame must be due before the first cell is drawn');
  const repaint = tick(state, pending[0].arguments.data, NOW + 1200).of('terminal.blit');
  assert.equal(repaint.reduce((cells, blit) => cells + blit.rect.width * blit.rect.height, 0), 120 * 44);
});

test('frames that keep running out of time pause ever longer and stop before the host turns the mod off', () => {
  const state = ready();
  let data = frameData(NOW), ms = NOW;
  const delays = [];
  for (let lost = 0; lost < 5 && data; lost++) {
    const cut = call({ event: 'timer', payload: { key: 'frame', data }, state, virtual_time_ms: ms += 5000 });
    const due = cut.calls.slice(0, cut.calls.findIndex(item => item.operation === 'terminal.blit')).filter(item => item.operation === 'events.schedule').at(-1);
    if (due) delays.push(due.arguments.delay_ms);
    data = due?.arguments.data;
  }
  assert.deepEqual(delays, [1000, 2000, 4000]);
  assert.equal(schedules(call({ event: 'turn_start', payload: { turn_id: 'a' }, state, virtual_time_ms: ms })).length, 1);
});

test('returning to the terminal starts the scene even when the callback for its wake is lost', () => {
  const hidden = call({ event: 'focus', state: ready(), payload: { focused: false } }).state;
  const back = call({ event: 'focus', state: hidden, payload: { focused: true }, virtual_time_ms: NOW + 2000 });
  assert.equal(back.of('events.publish').length, 1);
  assert.ok(tick(back.state, back.of('events.schedule')[0].data, NOW + 3000).of('terminal.blit').length);
});

test('a turn restarts a frame chain whose last callback was lost, unless nothing should draw', () => {
  const state = ready();
  for (const [event, payload] of [['turn_start', null], ['turn_end', { turn_id: 'a', outcome: 'completed' }]]) {
    const turned = call({ event, state, payload, virtual_time_ms: NOW + 60_000 });
    const [frame] = turned.of('events.schedule');
    assert.ok(frame, event);
    assert.ok(tick(turned.state, frame.data, NOW + 60_016).of('terminal.blit').length > 0, event);
    const hidden = call({ event: 'focus', state, payload: { focused: false } }).state;
    for (const quiet of [hidden, ready({ scene: 'off' })]) assert.deepEqual(call({ event, state: quiet, payload }).of('events.schedule'), []);
  }
});

test('an undelivered wake schedules the replacement frame directly', () => {
  const idle = call({ event: 'focus', state: ready(), payload: { focused: false } }).state;
  const back = call({ event: 'focus', state: idle, payload: { focused: true }, virtual_time_ms: NOW + 100 },
    { 'events.publish': () => ({ delivered: 0, dropped: 1 }) });
  const [next] = back.of('events.schedule');
  assert.ok(tick(back.state, next.data, NOW + 116).of('terminal.blit').length > 0);
});

test('the chain keeps drawing when terminal-thread callbacks can make no host calls', () => {
  const refuse = () => { throw new Error('host_operation_unavailable: requires a native task'); };
  const off = { 'events.publish': refuse, 'events.schedule': refuse, 'store.get': refuse };
  const tui = (state, extra, ms) => call({ event: 'terminal', state, virtual_time_ms: ms, payload: { event: 'resize', ledger: null,
    presentation: { thread_id: 't1', phase: 'started', surface: 'fullscreen' }, client: client(extra), clients: [] } }, off).state;
  const first = tick(ready(), frameData(NOW), NOW + 16);
  let [state, key] = [first.state, first.of('events.schedule')[0].data];
  for (const [columns, rows, surface] of [[200, 60], [120, 36, 'inline'], [180, 50]]) {
    state = tui(state, { columns, rows, ...surface ? { surface } : {} }, NOW + 4000 * columns);
    state = call({ event: 'focus', state, payload: { focused: false }, virtual_time_ms: NOW + 4000 * columns + 1 }, off).state;
    const waiting = tick(state, key, NOW + 4000 * columns + 2);
    assert.deepEqual(waiting.of('terminal.blit'), []);
    state = call({ event: 'focus', state: waiting.state, payload: { focused: true, idle: false }, virtual_time_ms: NOW + 4000 * columns + 3 }, off).state;
    key = waiting.of('events.schedule')[0].data;
  }
  assert.equal(state.run, NOW);
  const frame = tick(state, key, NOW + 800_000);
  assert.equal(frame.of('terminal.blit').reduce((cells, blit) => cells + blit.rect.width * blit.rect.height, 0), 180 * 50);
  assert.deepEqual(bare(frame.of('events.schedule')[0].data), frameData(NOW, 6400, 180, 50, 'fxe5hx-1-0-0-180-50'));
});

test('a turn ending after display idle resumes the scene, but not in a background terminal', () => {
  const state = ready();
  const idle = call({ event: 'focus', state, payload: { focused: true, idle: true } }).state;
  const ended = call({ event: 'turn_end', state: idle, payload: { turn_id: 'a', outcome: 'completed' }, virtual_time_ms: NOW + 600_000 });
  assert.equal(ended.state.inactive, false);
  assert.deepEqual(schedules(ended), [{ key: 'frame', data: frameData(NOW + 600_000), delay_ms: 16 }]);
  const hidden = call({ event: 'focus', state, payload: { focused: false } }).state;
  assert.deepEqual(call({ event: 'turn_end', state: hidden, payload: { turn_id: 'a', outcome: 'completed' } }).of('events.schedule'), []);
});

test('shared scenes import, survive restart, appear in the picker and render animated frames', () => {
  const file = JSON.parse(read('examples/lanterns.omd-scene.json'));
  const store = { value: null };
  const imported = call({ event: 'command', name: 'theme', payload: 'import art/lanterns.json', state: ready() }, {
    store, 'workspace.read': args => { assert.deepEqual(args.paths, ['art/lanterns.json']); return { files: { 'art/lanterns.json': { text: JSON.stringify(file), sha256: '0'.repeat(64) } } }; },
  });
  assert.equal(imported.state.prefs.scene, 'custom:lanterns');
  assert.equal(store.value.library.length, 1);
  const key = store.value.library[0];
  assert.deepEqual(store.files.get(key), file);
  const restored = started(store.value, store.files).state;
  assert.equal(restored.prefs.scene, 'custom:lanterns');
  const panel = call({ event: 'command', name: 'theme', payload: '', state: restored }, { store }).of('terminal.panel')[0];
  assert(panel.items.some(item => item.id === 'scene:custom:lanterns'));
  const state = draw(restored).state;
  const first = tick(state, frameData(state.run), NOW + 200);
  const later = tick(first.state, first.of('events.schedule')[0].data, NOW + 1600);
  assert(first.of('terminal.blit').length > 0);
  assert(later.of('terminal.blit').length > 0);
  const removed = call({ event: 'command', name: 'theme', payload: 'remove lanterns', state: later.state }, { store });
  assert.equal(removed.state.prefs.scene, 'off');
  assert.deepEqual(store.value.library, []);
  assert.equal(store.files.has(key), false);
});

test('invalid and duplicate imports preserve the existing scene and library', () => {
  const file = JSON.parse(read('examples/lanterns.omd-scene.json'));
  const prefs = { scene: 'custom:lanterns', library: [file] };
  const state = ready(prefs);
  for (const text of ['{', JSON.stringify({ ...file, version: 2 }), JSON.stringify({ ...file, layers: [{ kind: 'execute', code: 'anything' }] }), JSON.stringify(file), ' '.repeat(16385)]) {
    const store = { value: prefs };
    const result = call({ event: 'command', name: 'theme', payload: 'import bad.json', state }, {
      store, 'workspace.read': () => ({ files: { 'bad.json': { text, sha256: '0'.repeat(64) } } }),
    });
    assert.equal(result.of('store.put').length, 0);
    assert.deepEqual(result.state.prefs, state.prefs);
  }
});

test('sharing preserves the imported file and unknown ids do not touch the clipboard', () => {
  const file = JSON.parse(read('examples/lanterns.omd-scene.json'));
  const state = ready({ scene: 'custom:lanterns', library: [file] });
  let copied;
  call({ event: 'command', name: 'theme', payload: 'share lanterns', state }, {
    'terminal.copy': args => { copied = JSON.parse(args.text); return { status: 'confirmed' }; },
  });
  assert.deepEqual(copied, file);
  const unknown = call({ event: 'command', name: 'theme', payload: 'share missing', state });
  assert.equal(unknown.of('terminal.copy').length, 0);
});

test('commands preserve the latest library across stale thread snapshots and concurrent writes', () => {
  const store = { value: null };
  const stale = ready();
  const file = JSON.parse(read('examples/lanterns.omd-scene.json'));
  const invoke = (payload, state = stale, extra = {}) => call({ event: 'command', name: 'theme', payload, state }, {
    store, 'workspace.read': () => ({ files: { 'scene.json': { text: JSON.stringify(file), sha256: '0'.repeat(64) } } }), ...extra,
  });
  invoke('import scene.json');
  const duplicate = invoke('import scene.json');
  assert.match(duplicate.value.display, /already imported/);
  file.id = 'another';
  const imported = invoke('import scene.json');
  assert.deepEqual(imported.state.prefs.library.map(file => file.id), ['lanterns', 'another']);
  invoke('aurora');
  const latest = started(store.value, store.files).state;
  assert.deepEqual(latest.prefs.library.map(file => file.id), ['lanterns', 'another']);
  invoke('remove lanterns');
  invoke('lagoon', latest);
  assert.deepEqual(started(store.value, store.files).state.prefs.library.map(file => file.id), ['another']);
  const before = structuredClone(store.value);
  const conflict = invoke('off', stale, { 'store.put': () => { throw new Error('store_revision_conflict'); } });
  assert.match(conflict.value.display, /store_revision_conflict/);
  assert.deepEqual(store.value, before);
  assert.deepEqual(conflict.state.prefs, stale.prefs);
});

test('eight near-limit scenes and an image persist within real store record limits', () => {
  const store = { value: null };
  const base = JSON.parse(read('examples/lanterns.omd-scene.json'));
  base.layers = Array.from({ length: 3 }, () => ({ kind: 'sprite', rows: Array(48).fill('a'.repeat(96)), ink: { a: '#ffffff' } }));
  let state = ready();
  for (let i = 0; i < 8; i++) {
    const file = { ...base, id: `scene-${i}` };
    const text = JSON.stringify(file);
    assert(Buffer.byteLength(text) > 14000 && Buffer.byteLength(text) <= 16384);
    const result = call({ event: 'command', name: 'theme', payload: 'import scene.json', state }, {
      store, 'workspace.read': () => ({ files: { 'scene.json': { text, sha256: '0'.repeat(64) } } }),
    });
    assert.match(result.value.display, /Imported/);
    state = result.state;
  }
  const image = call({ event: 'command', name: 'theme', payload: 'image sky.png', state }, {
    store, 'terminal.import_file': () => ({ reference: 'image', sha256: '0'.repeat(64) }),
    'terminal.image_sample': () => ({ width: 60, height: 24, rgba: Array(60 * 24 * 4).fill(255) }),
  });
  assert.match(image.value.display, /Scene set/);
  const restored = started(store.value, store.files).state.prefs;
  assert.equal(restored.library.length, 8);
  assert.equal(restored.scene, 'image');
  assert.equal(restored.image.rgb.length, 60 * 24 * 6);
});

test('multibyte scene descriptions stay within the panel detail byte limit', () => {
  const file = JSON.parse(read('examples/lanterns.omd-scene.json'));
  file.detail = '灯'.repeat(240);
  const store = { value: null };
  const imported = call({ event: 'command', name: 'theme', payload: 'import scene.json', state: ready() }, {
    store, 'workspace.read': () => ({ files: { 'scene.json': { text: JSON.stringify(file), sha256: '0'.repeat(64) } } }),
  });
  let panel;
  const result = call({ event: 'command', name: 'theme', payload: '', state: imported.state }, {
    store, 'terminal.panel': args => {
      for (const item of args.items) if (item.detail && Buffer.byteLength(item.detail) > 512) throw new Error('terminal_panel_invalid: detail');
      panel = args;
      return { shown: true };
    },
  });
  assert.equal(result.value, null);
  const detail = panel.items.find(item => item.id === 'scene:custom:lanterns').detail;
  assert(Buffer.byteLength(detail) <= 512);
  assert(!detail.includes('\ufffd'));
});

test('a conflicting import cannot replace another thread scene and removal cannot delete a reimport', () => {
  const store = { value: null };
  const stale = ready();
  const winner = { ...JSON.parse(read('examples/lanterns.omd-scene.json')), name: 'Winner' };
  const importFile = (file, beforeRead = () => {}) => call({ event: 'command', name: 'theme', payload: 'import scene.json', state: stale }, {
    store, 'workspace.read': () => {
      beforeRead();
      const text = JSON.stringify(file);
      return { files: { 'scene.json': { text, sha256: createHash('sha256').update(text).digest('hex') } } };
    },
  });
  const lost = importFile({ ...winner, name: 'Loser' }, () => importFile(winner));
  assert.match(lost.value.display, /store_revision_conflict/);
  assert.equal(started(store.value, store.files).state.prefs.library[0].name, 'Winner');
  assert.equal(store.files.size, 1);
  call({ event: 'command', name: 'theme', payload: 'remove lanterns', state: stale }, {
    store, 'store.delete': args => {
      importFile(winner);
      assert.notEqual(store.revisions.get(args.key), args.expected_revision);
      throw new Error('store_revision_conflict');
    },
  });
  assert.equal(started(store.value, store.files).state.prefs.library[0].name, 'Winner');
});

test('a stale thread can select the saved scene and the picker previews its current settings', () => {
  const stale = ready();
  const store = { value: null };
  const command = payload => call({ event: 'command', name: 'theme', payload, state: stale }, { store });
  command('lagoon');
  for (const payload of ['lagoon', 'panel scene:lagoon', '', 'font Iosevka', 'panel calm false', 'panel speed slow', 'panel density dense']) {
    const selected = command(payload);
    assert.equal(selected.state.prefs.scene, 'lagoon', payload);
    assert.equal(selected.state.switched.from, 'ember', payload);
    assert(selected.of('events.publish').length > 0, payload);
    assert.equal(draw(selected.state).value.underlay.raster, stale.view.raster);
    const current = call({ event: 'command', name: 'theme', payload: '', state: selected.state }, { store });
    assert.equal(current.of('events.publish').length, 0);
    assert.match(current.of('terminal.panel')[0].subtitle, /Showing: Lagoon/);
  }
  const shown = ready({ scene: 'lagoon' });
  const unavailable = call({ event: 'command', name: 'theme', payload: '', state: shown }, {
    'store.get': () => { throw new Error('store unavailable'); },
  });
  assert.match(unavailable.value.display, /store unavailable/);
  assert.deepEqual(unavailable.state, shown);
});

test('bundled scenes can be copied, removed, restored and reimported as independent files', () => {
  const store = { value: null };
  const state = ready();
  let copied;
  call({ event: 'command', name: 'theme', payload: 'share ember', state }, {
    store, 'terminal.copy': args => { copied = JSON.parse(args.text); return { status: 'confirmed' }; },
  });
  assert.deepEqual(copied, BUNDLED[0]);
  const removed = call({ event: 'command', name: 'theme', payload: 'panel remove:ember', state }, { store });
  assert.equal(removed.state.prefs.scene, 'off');
  assert.deepEqual(store.value.removed, ['ember']);
  const panel = removed.of('terminal.panel')[0];
  assert(!panel.items.some(item => item.id === 'scene:ember'));
  assert(panel.items.some(item => item.id === 'restore:ember'));
  assert.deepEqual(started(store.value, store.files).state.prefs.removed, ['ember']);
  const imported = call({ event: 'command', name: 'theme', payload: 'import ember.json', state }, {
    store, 'workspace.read': () => ({ files: { 'ember.json': { text: JSON.stringify(copied), sha256: '0'.repeat(64) } } }),
  });
  assert.equal(imported.state.prefs.scene, 'custom:ember');
  assert.deepEqual(imported.state.prefs.removed, ['ember']);
  const restored = call({ event: 'command', name: 'theme', payload: 'panel restore:ember', state: imported.state }, { store });
  assert.equal(restored.state.prefs.scene, 'custom:ember');
  assert.deepEqual(restored.state.prefs.removed, []);
  assert(restored.of('terminal.panel')[0].items.some(item => item.id === 'scene:ember'));
  assert(restored.of('terminal.panel')[0].items.some(item => item.id === 'scene:custom:ember'));
  const deleted = call({ event: 'command', name: 'theme', payload: 'remove custom:ember', state: restored.state }, { store });
  assert.equal(deleted.state.prefs.scene, 'off');
  assert.equal(deleted.state.prefs.library.length, 0);
  assert.deepEqual(deleted.state.prefs.removed, []);
});

test('removing every bundled scene leaves an empty picker without a fallback or frame timer', () => {
  const store = { value: null };
  const stale = ready();
  for (const id of SCENE_IDS) call({ event: 'command', name: 'theme', payload: `remove ${id}`, state: stale }, { store });
  const start = started(store.value, store.files);
  assert.equal(start.state.prefs.scene, 'off');
  assert.deepEqual(start.of('events.schedule'), []);
  const panel = call({ event: 'command', name: 'theme', payload: '', state: start.state }, { store }).of('terminal.panel')[0];
  assert.deepEqual(panel.items.filter(item => item.id.startsWith('scene:')).map(item => item.id), ['scene:off']);
  const unavailable = call({ event: 'command', name: 'theme', payload: 'ember', state: stale }, { store });
  assert.equal(unavailable.of('store.put').length, 0);
  assert.match(call({ event: 'command', name: 'theme', payload: 'terminal', state: start.state }, { store }).value.display, /Orca/);
  const restored = call({ event: 'command', name: 'theme', payload: 'restore aurora', state: start.state }, { store });
  assert.equal(restored.state.prefs.scene, 'off');
  const chosen = call({ event: 'command', name: 'theme', payload: 'aurora', state: restored.state }, { store });
  assert.equal(chosen.state.prefs.scene, 'aurora');
});

test('the JSON collection determines names, defaults and commands, including an empty collection', () => {
  const file = JSON.parse(read('examples/lanterns.omd-scene.json'));
  const replacement = {
    ...assets,
    'collection.json': { text: JSON.stringify(['collection/different.json']), sha256: '0'.repeat(64) },
    'collection/different.json': { text: JSON.stringify(file), sha256: '0'.repeat(64) },
  };
  const start = call({ event: 'start', payload: null, assets: replacement });
  assert.equal(start.state.prefs.scene, 'lanterns');
  const panel = call({ event: 'command', name: 'theme', payload: '', state: start.state, assets: replacement }).of('terminal.panel')[0];
  assert.deepEqual(panel.items.filter(item => item.id.startsWith('scene:')).map(item => item.id), ['scene:lanterns', 'scene:off']);
  const empty = call({ event: 'start', payload: null, assets: { ...assets, 'collection.json': { text: '[]', sha256: '0'.repeat(64) } } });
  assert.equal(empty.state.prefs.scene, 'off');
  assert.deepEqual(empty.of('events.schedule'), []);
});

test('conflicting removals preserve saved scenes and imported IDs cannot remove a bundled namesake', () => {
  const store = { value: null };
  const stale = ready();
  call({ event: 'command', name: 'theme', payload: 'remove lagoon', state: stale }, { store });
  const before = structuredClone(store.value);
  const conflict = call({ event: 'command', name: 'theme', payload: 'remove ember', state: stale }, {
    store, 'store.put': () => { throw new Error('store_revision_conflict'); },
  });
  assert.match(conflict.value.display, /store_revision_conflict/);
  assert.deepEqual(store.value, before);
  const unavailable = call({ event: 'command', name: 'theme', payload: 'remove custom:ember', state: stale }, { store });
  assert.match(unavailable.value.display, /No scene/);
  assert.deepEqual(store.value, before);
});
