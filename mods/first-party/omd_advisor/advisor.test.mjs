import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { callback } from '../../../tests/mod_runner.mjs';

const root = new URL('./', import.meta.url);
const source = readFileSync(new URL('index.ts', root), 'utf8');
const manifest = JSON.parse(readFileSync(new URL('mod.json', root), 'utf8'));

const digest = text => createHash('sha256').update(text).digest('hex');

function invoke(payload, host, extra = {}) {
  const request = { source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, environment: manifest.environment, state: null, settings: {}, event: 'command', name: '', payload, ...extra };
  const reply = callback(request, host);
  if (reply.error) throw new Error(reply.error);
  return reply;
}

const advisorOptions = { event: 'turn_end', name: '', settings: { every_turn: true, route: 'astra' } };
const evidence = { turn_id: 'turn-1', thread_id: 'thread-1', workspace_sha256: digest('source'), records: [{ item: 1, role: 'assistant', text: 'The exact supporting concern from this turn.' }] };
const reference = { reference: digest('ref'), sha256: digest(JSON.stringify(evidence)) };
const completed = { turn_id: 'turn-1', outcome: 'completed', evidence: reference };

const findings = [{ key: 'unsupported-claim', severity: 'blocking', summary: 'Check this unsupported claim.', paths: [], quote: 'exact supporting concern' }];

function advisorHost(overrides = {}, source = evidence) {
  const calls = [];
  return { calls, host(call) {
    calls.push(call);
    if (Object.hasOwn(overrides, call.operation)) return overrides[call.operation](call);
    if (call.operation === 'routes.list') return [];
    if (call.operation === 'task.status') return { ledger: { thread_id: 'thread-1' } };
    if (call.operation === 'app.request') return { thread: { model: 'lead-model' } };
    if (call.operation === 'evidence.read') return { reference, text: JSON.stringify(source), cursor: null, bytes: 200 };
    if (['workspace.snapshot', 'workspace.fingerprint'].includes(call.operation)) return { snapshot: { reference: 'snapshot:fixture', sha256: source.workspace_sha256 }, candidate_sha256: source.workspace_sha256 };
    if (call.operation === 'contract.status') return { status: 'active', active: { gates: { complete: [{ receipt: 'advisor_review', producer: 'separate_agent', blocking_findings: 'reject' }] } } };
    if (call.operation === 'agents.spawn') { assert.deepEqual(call.arguments.tools, []); assert.equal(call.arguments.snapshot.sha256, source.workspace_sha256); return { handle: 'reviewer-1', route: 'astra', permissions: 'read_only' }; }
    if (call.operation === 'agents.cancel') return { cancelled: true };
    if (call.operation === 'receipts.submit') { assert.ok(call.arguments.findings.every(finding => !('key' in finding))); assert.equal(call.arguments.agent, 'reviewer-1'); return call.arguments; }
    throw new Error(`unexpected host operation ${call.operation}`);
  } };
}

const ended = (output = { findings }, extra = {}) => ({ handle: 'reviewer-1', role: 'independent review', status: 'completed', text: JSON.stringify(output), sha256: digest(JSON.stringify(output)), ...extra });

function review(options = advisorOptions, output = undefined, source = evidence) {
  const request = advisorHost({}, source);
  const requested = invoke(completed, request.host, options);
  assert.equal(requested.state.status, 'reviewing');
  assert.ok(request.calls.some(call => call.operation === 'agents.spawn'));
  const submit = advisorHost();
  const result = invoke(ended(output), submit.host, { ...options, event: 'agent_end', state: requested.state });
  return { ...result, calls: submit.calls, requested };
}

test('advisor rejects invented citations, honors denial, and reports incomplete results', () => {
  const invalid = review(advisorOptions, { findings: [{ key: 'unfounded', severity: 'advice', summary: 'Unfounded claim', paths: [], quote: 'This never appeared in the turn' }] });
  assert.equal(invalid.state.status, 'invalid_result');
  assert.ok(invalid.calls.some(call => call.operation === 'agents.cancel'));
  assert.ok(!invalid.calls.some(call => call.operation === 'receipts.submit'));
  const denied = advisorHost({ 'agents.spawn': () => { throw new Error('allowance_exhausted'); } });
  assert.equal(invoke(completed, denied.host, advisorOptions).state.status, 'denied');
  const requested = invoke(completed, advisorHost().host, advisorOptions).state;
  const failed = invoke(ended(undefined, { status: 'failed', error: 'native_agent_deadline', text: undefined }), call => { assert.equal(call.operation, 'agents.cancel'); return { cancelled: true }; }, { ...advisorOptions, event: 'agent_end', state: requested });
  assert.equal(failed.state.status, 'incomplete');
  const foreign = invoke(ended(undefined, { handle: 'other' }), () => assert.fail('foreign result submitted'), { ...advisorOptions, event: 'agent_end', state: requested });
  assert.equal(foreign.state.status, 'reviewing');
});

test('without a workspace identity the advisor marks review unavailable but still observes', () => {
  const request = advisorHost({}, { ...evidence, workspace_sha256: null });
  const state = invoke(completed, request.host, advisorOptions).state;
  assert.equal(state.status, 'unavailable');
  assert.equal(state.reason, 'workspace_snapshot_unavailable');
  assert.ok(!request.calls.some(call => ['workspace.snapshot', 'agents.spawn'].includes(call.operation)));
  const unidentified = { ...evidence, workspace_sha256: null, records: [{ item: 1, role: 'assistant', text: 'The exact supporting concern from this turn. '.repeat(8) }] };
  const observer = advisorHost({ 'agents.spawn': () => ({ handle: 'observer-1', route: 'astra', permissions: 'read_only' }), 'routes.list': () => [{ name: 'astra', model: 'advisor-model' }] }, unidentified);
  assert.equal(invoke(completed, observer.host, { ...advisorOptions, settings: { observe: true, route: 'astra' } }).state.observer.status, 'observing');
});

test('advisor keeps cross-thread and stale advice out of context, with explicit resume only', () => {
  const state = review().state;
  const context = { thread_id: 'thread-1', turn_id: 'turn-2', checkpoint: { live: { workspace_sha256: evidence.workspace_sha256 } } };
  assert.match(invoke(context, advisorHost().host, { ...advisorOptions, event: 'context', state }).value.text, /advisor findings/);
  assert.equal(invoke({ ...context, thread_id: 'other' }, () => assert.fail('cross-thread call'), { ...advisorOptions, event: 'context', state }).value, null);
  assert.equal(invoke(context, advisorHost({ 'workspace.fingerprint': () => { throw new Error('snapshot_source_changed'); } }).host, { ...advisorOptions, event: 'context', state }).value, null);
  invoke({ phase: 'resume' }, () => assert.fail('resume must not relaunch review'), { ...advisorOptions, event: 'resume', state });
});

function consultHost(overrides = {}, history = `{"media_type":"application/json","label":"Frozen session history","content":{"thread_id":"thread-1","records":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the parser. api_key=sk-live-123456"}]}]}}`) {
  const calls = [];
  const snapshot = { reference: digest('history'), sha256: digest('history-sha') };
  return { calls, host(call) {
    calls.push(call);
    if (Object.hasOwn(overrides, call.operation)) return overrides[call.operation](call);
    if (call.operation === 'routes.list') return [{ name: 'astra', model: 'advisor-model' }];
    if (call.operation === 'task.status') return { ledger: { thread_id: 'thread-1' } };
    if (call.operation === 'app.request') return { thread: { model: 'lead-model' } };
    if (call.operation === 'sessions.snapshot') return { evidence: snapshot };
    if (call.operation === 'evidence.read') return { reference: snapshot, text: history.slice(call.arguments.cursor ?? 0), cursor: null, bytes: history.length };
    if (call.operation === 'exec.run') return { exit_code: 0, stdout: 'diff --git a/x b/x\n+password: hunter2\n', stderr: '' };
    if (call.operation === 'workspace.stat') return { files: { 'src/a.ts': { size: 10 } } };
    if (call.operation === 'workspace.read') return { files: { 'src/a.ts': { text: 'export {}', sha256: digest('export {}') } } };
    if (call.operation === 'model.complete') return { text: 'Verdict: sound' };
    throw new Error(`unexpected host operation ${call.operation}`);
  } };
}
const consultOptions = settings => ({ ...advisorOptions, settings: { route: 'astra', ...settings }, state: null });
const prompt = fixture => fixture.calls.find(call => call.operation === 'model.complete')?.arguments.prompt;

test('advisor prompts and review briefs are redacted, ask is bounded and limited to shared sources and skips the lead model', () => {
  const full = consultHost();
  const answer = invoke({ question: 'Is the parser fix safe?', draft: 'x'.repeat(4000), files: ['src/a.ts', '../etc/passwd'] }, full.host, { ...consultOptions({}), event: 'tool', name: 'ask' });
  assert.equal(answer.value, 'Verdict: sound');
  assert.ok(Buffer.byteLength(prompt(full)) <= 8192);
  assert.match(prompt(full), /Is the parser fix safe\?[\s\S]*Fix the parser[\s\S]*diff --git/);
  assert.doesNotMatch(prompt(full), /sk-live|hunter2|etc\/passwd/);
  assert.equal(answer.state.consulted.trigger, 'ask');
  const narrow = consultHost();
  invoke({ files: ['src/a.ts'] }, narrow.host, { ...consultOptions({ share: ['diff'] }), event: 'tool', name: 'ask' });
  assert.match(prompt(narrow), /Withheld.*conversation.*files/);
  assert.ok(!narrow.calls.some(call => ['sessions.snapshot', 'workspace.read'].includes(call.operation)));
  const same = consultHost({ 'app.request': () => ({ thread: { model: 'advisor-model' } }) });
  assert.match(invoke({}, same.host, { ...consultOptions({}), event: 'tool', name: 'ask' }).value, /skipped.*advisor-model/);
  assert.equal(prompt(same), undefined);
  const secret = { ...evidence, records: [{ item: 1, role: 'assistant', text: 'Set api_key=sk-live-123456 and the exact supporting concern from this turn.' }] };
  const reviewing = advisorHost({}, secret);
  const requested = invoke(completed, reviewing.host, advisorOptions).state;
  assert.doesNotMatch(reviewing.calls.find(call => call.operation === 'agents.spawn').arguments.prompt + requested.brief, /sk-live/);
});

test('advisor sends the newest complete history records within the section budget', () => {
  const records = Array.from({ length: 30 }, (_, index) => ({ type: 'message', role: index % 2 ? 'assistant' : 'user', content: [{ type: 'input_text', text: `record-${String(index).padStart(2, '0')} ${'x'.repeat(150)}` }] }));
  const run = items => {
    const fixture = consultHost({}, JSON.stringify({ media_type: 'application/json', label: 'Frozen session history', content: { thread_id: 'thread-1', records: items } }));
    invoke({}, fixture.host, { ...consultOptions({ share: ['conversation'] }), event: 'tool', name: 'ask' });
    return prompt(fixture).split('## Recent conversation (newest history records)\n')[1];
  };
  const section = run(records);
  assert.match(section, /record-29 /);
  assert.doesNotMatch(section, /record-00 /);
  const lines = section.split('\n');
  assert.ok(lines.length > 5 && Buffer.byteLength(section) <= 2500);
  for (const line of lines) assert.equal(JSON.parse(line).type, 'message');
  assert.match(lines.at(-1), /record-29 /);
  assert.match(run([...records.slice(0, 2), { ...records[2], content: [{ type: 'input_text', text: 'y'.repeat(4000) }] }]), /omitted: the newest history record exceeds/);
});

test('automatic consults cool down per failing call and across calls, so a retry loop does not consult every second failure', () => {
  let state = null;
  let consults = 0;
  const fail = (command, now) => {
    const fixture = consultHost({ 'model.complete': () => (consults++, { text: 'Check the path.' }) });
    const reply = invoke({ call_id: `c${now}`, tool: 'exec_command', arguments: { cmd: command }, success: false, text: 'Process exited with code 1', tail: 'no such file', bytes: 30 },
      fixture.host, { ...consultOptions({ triggers: ['failure'], share: [] }), event: 'tool_output', state, virtual_time_ms: now });
    state = reply.state;
    return reply.value;
  };
  const t = 1_000_000_000;
  assert.equal(fail('make', t), null);
  assert.match(fail('make', t + 1_000).append, /^Independent advisor \(failure, advisory\): Check the path\./);
  for (const at of [2_000, 3_000, 4_000, 5_000]) assert.equal(fail('make', t + at), null);
  assert.equal(consults, 1, 'the same failing call waits 10 minutes');
  assert.equal(fail('npm test', t + 30_000), null);
  assert.equal(fail('npm test', t + 31_000), null);
  assert.equal(consults, 1, 'another call waits out the 2-minute gap');
  fail('npm test', t + 200_000);
  assert.match(fail('npm test', t + 201_000).append, /Check the path/);
  fail('make', t + 700_000);
  assert.match(fail('make', t + 701_000).append, /Check the path/);
  assert.equal(consults, 3);
  assert.ok(Object.keys(state.watch.consulted).length <= 2);
});

test('incomplete one-shot advice keeps its partial text and reports why it stopped', () => {
  for (const stop_reason of ['max_output_tokens', null]) {
    const fixture = consultHost({ 'model.complete': () => ({ status: 'incomplete', text: 'Partial advice', stop_reason }) });
    const answer = invoke({}, fixture.host, { ...consultOptions({}), event: 'tool', name: 'ask' });
    assert.match(answer.value, /^Advisor incomplete/);
    assert.match(answer.value, /Partial advice/);
    if (stop_reason) assert.ok(answer.value.includes(stop_reason));
    assert.match(answer.state.consulted.advice, /^Advisor incomplete.*Partial advice/);
  }
});

test('maximum observer implications fit the combined terminal row limit', () => {
  for (const kind of ['behavior_change', 'uncertainty', 'unresolved_failure', 'decision_needed']) for (const unit of ['x', '😀']) {
    const note = { fingerprint: 'x', kind, implication: unit.repeat(240), detail: '', quote: 'The unresolved failure', item: 1, turn: 't' };
    const answer = invoke({ event: 'turn_end' }, () => assert.fail('terminal must not call host'), {
      event: 'terminal', settings: { route: 'astra', observe: true }, state: { observer: { notes: [note] } },
    });
    const row = answer.value.sites.above_composer.components[1].children[0].rows[0];
    const length = row.spans.reduce((count, span) => count + [...span.text].length, 0);
    assert.ok(length <= 256, `${kind}: row has ${length} characters`);
    assert.equal([...row.spans[1].text].length, Math.min(240, 256 - row.spans[0].text.length));
  }
});

test('advisor without a route names the worker routes instead of calling a model', () => {
  const routes = [{ name: 'lead', roles: ['lead'], available: true }, { name: 'reviewer', roles: ['worker'], available: true }, { name: 'offline', roles: ['worker'], available: false }];
  const unset = { ...advisorOptions, settings: { every_turn: true }, state: null };
  const fixture = advisorHost({ 'routes.list': () => routes });
  const asked = invoke({ question: 'Safe?' }, fixture.host, { ...unset, event: 'tool', name: 'ask' }).value;
  assert.match(asked, /unavailable.*reviewer/);
  assert.doesNotMatch(asked, /offline/);
  const reviewed = invoke(completed, fixture.host, unset).state;
  assert.equal(reviewed.status, 'unavailable');
  assert.match(reviewed.reason, /reviewer/);
  assert.ok(!fixture.calls.some(call => ['model.complete', 'agents.spawn', 'evidence.read'].includes(call.operation)));
});

test('the observer skips turns that did not complete and, by default, an advisor on the lead model', () => {
  const long = { ...evidence, records: [{ item: 1, role: 'assistant', text: 'The exact supporting concern from this turn. '.repeat(8) }] };
  const options = { ...advisorOptions, settings: { observe: true, route: 'astra' }, state: null };
  const spawned = fixture => fixture.calls.some(call => call.operation === 'agents.spawn');
  const spawn = { 'agents.spawn': () => ({ handle: 'observer-1', route: 'astra', permissions: 'read_only' }) };
  const routes = { ...spawn, 'routes.list': () => [{ name: 'astra', model: 'advisor-model' }] };
  const fresh = advisorHost(routes, long);
  const first = invoke({ ...completed, evidence: { ...reference, sha256: digest(JSON.stringify(long)) } }, fresh.host, options).state.observer;
  assert.equal(first.status, 'observing', first.reason);
  const same = advisorHost({ ...spawn, 'routes.list': () => [{ name: 'astra', model: 'lead-model' }] }, long);
  const told = invoke(completed, same.host, { ...options, settings: { ...options.settings, every_turn: true } });
  assert.equal(spawned(same), false);
  const notices = fixture => fixture.calls.filter(call => call.operation === 'terminal.notice');
  assert.equal(notices(same).length, 1);
  assert.match(notices(same)[0].arguments.text, /same model as the lead \(lead-model\).*\/mods/);
  assert.equal(told.state.sameModel, 'lead-model');
  const again = advisorHost({ ...spawn, 'routes.list': () => [{ name: 'astra', model: 'lead-model' }] }, long);
  invoke(completed, again.host, { ...options, state: told.state });
  assert.equal(notices(again).length, 0);
  assert.equal(same.calls.filter(call => call.operation === 'app.request').length, 1);
  const running = { observer: { status: 'observing', handle: 'observer-0', sha256: digest('older'), turn: 'turn-0' } };
  const stale = advisorHost(routes, long);
  const skipped = invoke({ ...completed, outcome: 'interrupted' }, stale.host, { ...options, state: running });
  assert.ok(stale.calls.some(call => call.operation === 'agents.cancel' && call.arguments.handle === 'observer-0'));
  assert.deepEqual([skipped.state.observer.status, skipped.state.observer.handle], ['superseded', '']);
  assert.equal(spawned(stale), false);
  const allowed = advisorHost({ ...spawn, 'routes.list': () => [{ name: 'astra', model: 'lead-model' }] }, long);
  invoke(completed, allowed.host, { ...options, settings: { ...options.settings, skip_same_model: false } });
  assert.equal(spawned(allowed), true);
});

test('ask ignores malformed arguments, which the host passes through unchecked', () => {
  for (const payload of [null, { question: 5, files: null }, { files: 'src/a.ts' }]) {
    const fixture = advisorHost();
    assert.match(invoke(payload, fixture.host, { event: 'tool', name: 'ask' }).value, /./);
  }
});
