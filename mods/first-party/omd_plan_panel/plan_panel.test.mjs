import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { callback } from '../../../tests/mod_runner.mjs';

const manifest = JSON.parse(readFileSync(new URL('./mod.json', import.meta.url), 'utf8'));
const request = { source: readFileSync(new URL('./index.ts', import.meta.url), 'utf8'), filename: fileURLToPath(new URL('./index.ts', import.meta.url)), entrypoint: 'index.ts',
  api: manifest.api, capabilities: manifest.capabilities, settings: { rows: 8 }, hook_budget_ms: 10000 };

test('retained plans stay inside the host state limit by serialized UTF-8 bytes', () => {
  let state = null;
  for (let index = 0; index < 12; index++) {
    const reply = callback({ ...request, state, event: 'app_notification', payload: { method: 'turn/plan/updated', thread_id: `thread-${index}`,
      params: { plan: Array.from({ length: 40 }, () => ({ step: '🧪'.repeat(120), status: 'pending' })) } } }, call => assert.fail(`unexpected ${call.operation}`));
    assert.equal(reply.error, undefined);
    state = reply.state;
    assert.ok(Buffer.byteLength(JSON.stringify({ schema: 1, version: 1, value: state })) <= 196608, `thread ${index}`);
    assert.ok(state.plans[`thread-${index}`]);
  }
  assert.ok(!state.plans['thread-0'] && Object.keys(state.plans).length > 1);
});

test('a full panel evicts finished plans before active ones, and /todos clear drops only this thread', () => {
  let state = null;
  const send = (event, payload, name) => {
    const reply = callback({ ...request, state, event, name, payload }, call => {
      assert.equal(call.operation, 'session.info');
      return { thread_id: 'lead' };
    });
    assert.equal(reply.error, undefined);
    state = reply.state ?? state;
    return reply.value;
  };
  const update = (thread_id, status) => send('app_notification', { method: 'turn/plan/updated', thread_id, params: { plan: [{ step: 'work', status }] } });
  update('lead', 'inProgress');
  for (let index = 0; index < 16; index++) update(`done-${index}`, 'completed');
  assert.equal(Object.keys(state.plans).length, 16);
  assert.ok(state.plans.lead, 'the oldest plan is still active');
  assert.ok(!state.plans['done-0'] && state.plans['done-1']);

  assert.deepEqual(send('command', 'clear', 'todos'), { display: 'Plan cleared.' });
  assert.ok(!state.plans.lead);
  assert.equal(Object.keys(state.plans).length, 15);
  assert.deepEqual(send('command', 'clear', 'todos'), { display: 'No plan to clear for this thread.' });
});
