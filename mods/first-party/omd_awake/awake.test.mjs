import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { callback } from '../../../tests/mod_runner.mjs';

const source = readFileSync(new URL('./index.ts', import.meta.url), 'utf8');
const manifest = JSON.parse(readFileSync(new URL('./mod.json', import.meta.url), 'utf8'));
const NOW = 1_800_000_000_000;
const MINUTE = 60_000;
const BATTERY = (percent, power = 'Battery Power') => `Now drawing from '${power}'\n -InternalBattery-0 (id=1)\t${percent}%; discharging; 3:00 remaining present: true\n`;

function machine({ battery = BATTERY(80), thermal = 0, lowPower = 0, agents = [], linux = null } = {}) {
  return { battery, thermal, lowPower, agents, linux, leases: 0, live: {} };
}

function run(event, payload, state, mac, { settings = {}, now = NOW, name = '' } = {}) {
  const calls = [];
  const exec = ({ program }) => {
    const ok = stdout => ({ exit_code: 0, stdout, timed_out: false });
    if (mac.linux !== null) {
      if (program === '/bin/sh') return ok(mac.linux);
      throw new Error('exec_program_unavailable');
    }
    if (program === '/usr/bin/pmset') return ok(mac.battery);
    if (program === '/usr/bin/notifyutil') return ok(`com.apple.system.thermalpressurelevel ${mac.thermal}\ncom.apple.system.lowpowermode ${mac.lowPower}\n`);
    throw new Error(`unexpected ${program}`);
  };
  const output = callback({ source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, settings, state, event, name, payload,
    virtual_time_ms: now, hook_budget_ms: 2000 }, call => {
    calls.push(call);
    const args = call.arguments;
    if (call.operation === 'exec.run') return exec(args);
    if (call.operation === 'agents.inventory') return { agents: mac.agents.map(status => ({ status })) };
    if (call.operation === 'power.hold') {
      if (args.lease in mac.live) return { lease: args.lease, lid_closed: false };
      mac.leases += 1;
      mac.live[`power-${mac.leases}`] = true;
      return { lease: `power-${mac.leases}`, lid_closed: false };
    }
    if (call.operation === 'power.release') return { released: delete mac.live[args.lease] };
    if (call.operation === 'terminal.notice') return { shown: true };
    if (call.operation === 'terminal.notify') return { delivered: true, method: 'osc9' };
    if (call.operation === 'events.schedule') return args;
    if (call.operation === 'events.publish') return { delivered: 1 };
    if (call.operation === 'settings.write') return { written: true };
    throw new Error(`unexpected ${call.operation}`);
  });
  assert.equal(output.error, undefined, output.error);
  const view = callback({ source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, settings, state: output.state,
    event: 'terminal', payload: { ledger: null }, virtual_time_ms: now, hook_budget_ms: 2000 }, () => { throw new Error('render calls the host'); });
  return { state: output.state, value: output.value, status: view.value?.status ?? null,
    calls: calls.filter(call => !['exec.run', 'agents.inventory'].includes(call.operation)).map(({ operation, arguments: args }) => [operation, args]) };
}

const hold = (max = 4 * 60 * MINUTE, lease) => ['power.hold', { reason: 'Oh My Diff agents are working', max_duration_ms: max, ...(lease ? { lease } : {}) }];
const ops = calls => calls.map(([operation]) => operation);
const check = delay_ms => ['events.schedule', { key: 'check', delay_ms }];

test('holds while a turn runs, winds down through the grace period and then lets the computer sleep', () => {
  const mac = machine();
  const started = run('turn_start', { turn_id: 't1' }, null, mac);
  assert.deepEqual(started.calls, [hold(), check(MINUTE)]);
  assert.deepEqual(started.status, ['awake']);
  const again = run('timer', { key: 'check' }, started.state, mac, { now: NOW + MINUTE });
  assert.deepEqual(again.calls, [hold(4 * 60 * MINUTE - MINUTE, 'power-1'), check(MINUTE)]);
  const ended = run('turn_end', { turn_id: 't1', outcome: 'completed' }, again.state, mac, { now: NOW + 2 * MINUTE });
  assert.deepEqual(ended.calls, [check(MINUTE)]);
  assert.deepEqual(ended.status, ['awake: winding down']);
  assert.deepEqual(run('timer', { key: 'check' }, ended.state, mac, { now: NOW + 3 * MINUTE + 50_000 }).calls, [check(10_000)]);
  const slept = run('timer', { key: 'check' }, ended.state, mac, { now: NOW + 4 * MINUTE });
  assert.deepEqual(slept.calls, [['power.release', { lease: 'power-1' }]]);
  assert.equal(slept.status, null);
});

test('a running subagent keeps the hold after the turn ends', () => {
  const mac = machine();
  const ended = run('turn_end', { turn_id: 't1', outcome: 'completed' }, run('turn_start', { turn_id: 't1' }, null, mac).state, mac);
  mac.agents = ['running', 'completed'];
  const later = run('timer', { key: 'check' }, ended.state, mac, { now: NOW + 5 * MINUTE });
  assert.deepEqual(ops(later.calls), ['power.hold', 'events.schedule']);
  assert.equal(later.state.idle_since, 0);
  mac.agents = ['completed'];
  const idle = run('timer', { key: 'check' }, later.state, mac, { now: NOW + 6 * MINUTE });
  assert.deepEqual(idle.calls, [check(MINUTE)]);
});

test('safeguards release, notify and stay off until the agents go idle', () => {
  for (const [mac, reason] of [[machine({ battery: BATTERY(20) }), 'battery at 20%'], [machine({ lowPower: 1 }), 'Low Power Mode is on'],
    [machine({ thermal: 2 }), 'the computer is under heavy thermal pressure'], [machine({ linux: 'Discharging 15%\n' }), 'battery at 15%']]) {
    const started = run('turn_start', { turn_id: 't1' }, null, mac);
    assert.deepEqual(ops(started.calls), ['terminal.notice', 'terminal.notify', 'events.schedule'], reason);
    assert.match(started.calls[0][1].text, new RegExp(`Stopped keeping the computer awake: ${reason}`));
    assert.deepEqual(started.status, [`awake off: ${reason}`.slice(0, 40)]);
  }
  assert.deepEqual(ops(run('turn_start', { turn_id: 't1' }, null, machine({ battery: BATTERY(5, 'AC Power') })).calls), ['power.hold', 'events.schedule']);
  assert.deepEqual(ops(run('turn_start', { turn_id: 't1' }, null, machine({ linux: 'Charging 5%\n' })).calls), ['power.hold', 'events.schedule']);

  const settings = { max_hours: 1 };
  const mac = machine();
  const held = run('turn_start', { turn_id: 't1' }, null, mac, { settings });
  const limit = run('timer', { key: 'check' }, held.state, mac, { settings, now: NOW + 60 * MINUTE });
  assert.deepEqual(ops(limit.calls), ['power.release', 'terminal.notice', 'terminal.notify', 'events.schedule']);
  const turnEnded = run('turn_end', { turn_id: 't1', outcome: 'completed' }, limit.state, mac, { settings, now: NOW + 61 * MINUTE });
  const nextTurn = run('turn_start', { turn_id: 't2' }, turnEnded.state, mac, { settings, now: NOW + 62 * MINUTE });
  assert.deepEqual(ops(nextTurn.calls), ['events.schedule']);
  const finished = run('turn_end', { turn_id: 't2', outcome: 'completed' }, nextTurn.state, mac, { settings, now: NOW + 63 * MINUTE });
  assert.equal(finished.state.paused, 'reached the 1 h limit');
  const idle = run('timer', { key: 'check' }, finished.state, mac, { settings, now: NOW + 65 * MINUTE });
  assert.equal(idle.state.paused, null);
  assert.deepEqual(ops(run('turn_start', { turn_id: 't3' }, idle.state, mac, { settings, now: NOW + 66 * MINUTE }).calls), ['power.hold', 'events.schedule']);
});

test('/awake turns the hold on and off, changes settings and shows what it is doing', () => {
  const mac = machine();
  const held = run('turn_start', { turn_id: 't1' }, null, mac);
  const shown = run('command', '', held.state, mac, { name: 'awake' });
  assert.deepEqual(shown.calls, []);
  assert.match(shown.value.display, /^Stay awake while agents work: holding\nGrace 120 s · battery floor 20% · max 4 h\n/);
  const off = run('command', 'off', held.state, mac, { name: 'awake' });
  assert.deepEqual(off.calls, [['events.publish', { channel: 'apply', data: null }], ['settings.write', { values: { enabled: false } }]]);
  assert.match(off.value.display, /^Stay awake while agents work: off/);
  assert.deepEqual(run('command', 'grace 30', held.state, mac, { name: 'awake' }).calls[1], ['settings.write', { values: { grace_seconds: 30 } }]);
  assert.deepEqual(run('command', 'hours 30', held.state, mac, { name: 'awake' }).calls, []);
  assert.match(run('command', 'hours 30', held.state, mac, { name: 'awake' }).value.display, /^Usage: /);
  const applied = run('channel', { channel: 'omd_awake/apply', data: null }, held.state, mac, { settings: { enabled: false } });
  assert.deepEqual(applied.calls, [check(1000)]);
  const released = run('timer', { key: 'check' }, applied.state, mac, { settings: { enabled: false } });
  assert.deepEqual(released.calls, [['power.release', { lease: 'power-1' }]]);
  assert.equal(released.status, null);
  assert.deepEqual(run('turn_start', { turn_id: 't2' }, released.state, mac, { settings: { enabled: false } }).calls, []);
});
