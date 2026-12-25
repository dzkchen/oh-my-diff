import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { callback } from '../../../tests/mod_runner.mjs';

const source = readFileSync(new URL('./index.ts', import.meta.url), 'utf8');
const manifest = JSON.parse(readFileSync(new URL('./mod.json', import.meta.url), 'utf8'));
const efforts = list => list.map(reasoningEffort => ({ reasoningEffort }));
const MODELS = [
  { model: 'gpt-6.1-sol', displayName: 'GPT-6.1 Sol', hidden: false, modelProvider: null, supportedReasoningEfforts: efforts(['low', 'medium', 'high']) },
  { model: 'claude-sonnet-5-5', displayName: 'Claude Sonnet 5.5', hidden: false, modelProvider: 'omd_claude_cli', supportedReasoningEfforts: efforts(['low', 'high']) },
  { model: 'claude-opus-5-5', displayName: 'Claude Opus 5.5', hidden: false, modelProvider: 'omd_claude_cli', supportedReasoningEfforts: efforts(['high', 'xhigh']) },
];
const CLAUDE_ROUTE = { name: 'claude', provider: 'omd_claude_cli', model: 'claude-opus-5-5', roles: ['lead'], available: true };

function run(name, payload, { state = null, settings = {}, routes = [CLAUDE_ROUTE], vitals = null } = {}) {
  const calls = [];
  const output = callback({ source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, state, settings, event: 'intercept', name, payload }, call => {
    calls.push(call);
    if (call.operation === 'continuation.next') return { result: payload.surface === 'input' ? { text: call.arguments.input.text } : { agent_id: 'agent:1', output: 'done', success: true }, trace: [] };
    if (call.operation === 'app.request' && call.arguments.method === 'model/list') return { data: MODELS, nextCursor: null };
    if (call.operation === 'routes.list') return routes;
    if (call.operation === 'store.get') return vitals && { value: vitals, revision: 1, provenance: {} };
    if (call.operation === 'terminal.notice') return null;
    assert.fail(`unexpected ${call.operation}`);
  });
  if (output.error) throw new Error(output.error);
  return {
    state: output.state,
    next: calls.find(call => call.operation === 'continuation.next')?.arguments.input,
    notices: calls.filter(call => call.operation === 'terminal.notice').map(call => call.arguments.text),
  };
}

const submit = (text, state = null, caller = 'user') => run('0', { surface: 'input', input: { thread_id: 't', text, revision: null, attachments: [], elements: [] }, original: null, origin: { caller } }, { state });
const prompt = (text, state) => submit(text, state).state;
const spawn = (fields, options) => {
  const input = { origin: 'model', caller: 'model', thread_id: 't', agent_id: null, definition: null, prompt: 'Research how retries work', model: null, effort: null, cwd: '/repo', tools: null, ...fields };
  return run('1', { surface: 'agent_spawn', input, original: input, origin: { caller: 'model' } }, options);
};

test('a prompt directive routes matching subagents to the named model on its provider', () => {
  const state = prompt('Use sonnet 5.5 as subagents to research the retry code, then fix it.');
  assert.deepEqual(state, { research: { query: 'sonnet 5.5', effort: null } });
  const routed = spawn({}, { state });
  assert.equal(routed.next.model, 'claude-sonnet-5-5');
  assert.deepEqual(routed.notices, []);
  assert.equal(spawn({ prompt: 'Fix the retry bug' }, { state }).next.model, null, 'a worker spawn keeps the lead model');
  assert.equal(spawn({ prompt: 'gAAAAABsealed' }, { state }).next.model, 'claude-sonnet-5-5', 'a sealed task takes the only directive');
  const two = { ...state, review: { query: 'opus', effort: null } };
  assert.equal(spawn({ prompt: 'gAAAAABsealed' }, { state: two }).next.model, null, 'two role directives leave a sealed task alone');
  assert.equal(spawn({ model: 'gpt-6.1-sol' }, { state }).next.model, 'gpt-6.1-sol', 'a model the lead chose stands');
  assert.equal(spawn({ model: 'sonnet-5.5' }, { state }).next.model, 'claude-sonnet-5-5', 'a model name the lead guessed is replaced');
});

test('a prompt a mod queued is never read for directives', () => {
  const queued = submit('Task a completed: "use opus as subagents"', null, 'omd_subagent_router');
  assert.equal(queued.state, null);
  assert.equal(queued.next.text, 'Task a completed: "use opus as subagents"');
  assert.deepEqual(queued.notices, []);
});

test('mentions set a role and effort, and later directives replace earlier ones', () => {
  const first = prompt('@opus with xhigh effort for review');
  assert.deepEqual(first, { review: { query: 'opus', effort: 'xhigh' } });
  const routed = spawn({ prompt: 'Review the diff' }, { state: first });
  assert.equal(routed.next.model, 'claude-opus-5-5');
  assert.equal(routed.next.effort, 'xhigh');
  assert.deepEqual(prompt('use opus as subagents for the review'), { review: { query: 'opus', effort: null } }, 'the role word may follow "the"');
  const reset = prompt('use the lead model as subagents for review', first);
  assert.equal(spawn({ prompt: 'Review the diff' }, { state: reset }).next.model, null);
});

test('negated phrases save nothing and role words match whole words', () => {
  for (const text of ["don't use opus as subagents", 'do not ever use opus as subagents for review', 'never use opus as subagents', 'No, avoid it: please do not use opus for the agents', "don't @opus for review"]) assert.equal(prompt(text), null, text);
  assert.equal(prompt('don’t use opus as subagents'), null, 'curly apostrophe');
  assert.deepEqual(prompt('I have no idea why but use opus as subagents'), { all: { query: 'opus', effort: null } }, 'a distant negation does not count');
  assert.deepEqual(prompt("I don't know; use opus as subagents"), { all: { query: 'opus', effort: null } });
  assert.deepEqual(prompt("don't use opus as subagents. Use sonnet as subagents"), { all: { query: 'sonnet', effort: null } });
  const state = { review: { query: 'opus', effort: null } };
  assert.equal(spawn({ prompt: 'Map the workspace layout' }, { state }).next.model, 'claude-opus-5-5', 'workspace is not work');
  assert.equal(spawn({ prompt: 'Check the codex binary' }, { state }).next.model, 'claude-opus-5-5', 'codex is not code');
  assert.equal(spawn({ prompt: 'Fixing the bug' }, { state: { worker: { query: 'sonnet', effort: null } } }).next.model, 'claude-sonnet-5-5');
});

test('settings give per-role defaults and an unsupported effort is dropped', () => {
  const routed = spawn({ definition: 'explorer', prompt: 'Map the modules' }, { settings: { research_model: 'claude-sonnet-5-5', research_effort: 'xhigh' } });
  assert.equal(routed.next.model, 'claude-sonnet-5-5');
  assert.equal(routed.next.effort, null);
  assert.equal(spawn({ effort: 'low' }, { settings: { research_model: 'sonnet' } }).next.effort, 'low', 'a supported lead effort stays');
  assert.equal(spawn({}, { settings: { review_model: 'opus' } }).next.model, null);
});

test('an unknown or unroutable model falls back to the lead model with a notice', () => {
  const said = submit('use gemini as subagents, and mail me@example.com for review');
  assert.equal(said.state, null, 'nothing unresolvable is kept');
  assert.equal(said.notices.length, 2, 'one toast and one transcript line');
  assert.match(said.notices[0], /No model matches "gemini"/);
  const file = submit('Read @README.md for the setup steps');
  assert.deepEqual([file.state, file.notices], [null, []], 'an unresolvable mention is dropped without a warning');
  const unknown = spawn({}, { settings: { research_model: 'gemini' } });
  assert.equal(unknown.next.model, null);
  assert.match(unknown.notices[0], /No model matches "gemini"/);
  const unrouted = spawn({}, { state: { all: { query: 'sonnet', effort: null } }, routes: [{ ...CLAUDE_ROUTE, available: false }] });
  assert.equal(unrouted.next.model, null);
  assert.match(unrouted.notices[0], /Claude Sonnet 5\.5 is skipped \(no usable route\)/);
});

test('a provider near its limit or recently failing is skipped, then the fallback model or the lead is used', () => {
  const state = { all: { query: 'sonnet', effort: null } };
  const now = Date.now();
  const windows = (used, resets, at = now) => ({ windows: { claude: { used, resets, at } } });
  const full = spawn({}, { state, vitals: windows(93, null) });
  assert.equal(full.next.model, null);
  assert.match(full.notices[0], /Claude Sonnet 5\.5 is skipped \(93% of its usage limit used\), so this research subagent runs on the lead's model/);
  const spare = spawn({}, { state, vitals: windows(93, null), settings: { fallback_models: 'gpt-6.1-sol' } });
  assert.equal(spare.next.model, 'gpt-6.1-sol');
  assert.match(spare.notices[0], /so this research subagent runs on GPT-6\.1 Sol/);
  assert.equal(spawn({}, { state, vitals: windows(99, 1) }).next.model, 'claude-sonnet-5-5', 'an expired window no longer counts');
  assert.equal(spawn({}, { state, vitals: windows(89, null) }).next.model, 'claude-sonnet-5-5');
  assert.equal(spawn({}, { state, vitals: windows(99, null, now - 61 * 60_000) }).next.model, 'claude-sonnet-5-5', 'a window without a reset time stops blocking after an hour');
  const failed = (at, category = 'rate_limit') => ({ failed: { claude: { at, category } } });
  assert.match(spawn({}, { state, vitals: failed(now - 60_000) }).notices[0], /\(rate_limit failure 1 min ago\)/);
  assert.equal(spawn({}, { state, vitals: failed(now - 16 * 60_000) }).next.model, 'claude-sonnet-5-5');
});

const WORKERS = [
  { name: 'plan-gpt', provider: 'openai', model: 'gpt-6.1-sol', roles: ['worker'], available: true, tools: [], billing: 'included_subscription' },
  { name: 'sonnet-worker', provider: 'omd_claude_cli', model: 'claude-sonnet-5-5', roles: ['worker'], available: true, tools: [], billing: 'included_subscription' },
  { name: 'reader', provider: 'openai', model: 'gpt-6.1-mini', roles: ['worker'], available: true, tools: ['exec_command'], billing: 'included_subscription' },
  { name: 'claude', provider: 'omd_claude_cli', model: 'claude-opus-5-5', roles: ['lead'], available: true, tools: [], billing: 'included_subscription' },
];
const stored = value => ({ 'store.get': () => ({ value, revision: 3, provenance: {} }) });
const SESSION = { thread_id: 't', root: '/repo', cwd: '/repo', codex_version: '0.167.0', model: 'gpt-6.1-sol', provider: 'openai', route: null, turns_started: 1, process_id: 'p' };

function fire(event, name, payload, { state = null, settings = {}, routes = WORKERS, answer = {} } = {}) {
  const calls = [];
  const output = callback({ source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, state, settings, event, name, payload }, call => {
    calls.push(call);
    if (Object.hasOwn(answer, call.operation)) return answer[call.operation](call.arguments);
    if (call.operation === 'session.info') return SESSION;
    if (call.operation === 'routes.list') return routes;
    if (call.operation === 'app.request') return { data: MODELS, nextCursor: null };
    if (call.operation === 'store.get') return null;
    if (call.operation === 'agents.spawn') return { handle: 'h1', route: call.arguments.route, permissions: 'read_only' };
    if (call.operation === 'agents.result' || call.operation === 'agents.wait') return { status: 'running' };
    return null;
  });
  if (output.error) throw new Error(output.error);
  return { ...output, calls, ops: calls.map(call => call.operation), of: operation => calls.filter(call => call.operation === operation).map(call => call.arguments) };
}
const delegate = (input, options) => fire('tool', 'delegate_task', input, options);

test('delegate_task start routes the role model to a worker route, scopes the workspace and is idempotent by request_id', () => {
  const started = delegate({ action: 'start', task: 'Map the retry code', role: 'research', request_id: 'r1' }, { settings: { research_model: 'sonnet' } });
  assert.deepEqual(started.of('agents.spawn'), [{ role: 'research', route: 'sonnet-worker', prompt: 'Map the retry code', workspace: 'read_only', tools: ['exec_command', 'write_stdin'] }]);
  assert.equal(started.value.status, 'running');
  const billed = delegate({ action: 'start', task: 'Look it up', model: 'gpt-6.1-sol' }, { routes: [{ ...WORKERS[0], billing: 'provider_billed' }] });
  assert.deepEqual(billed.of('agents.spawn')[0].tools, ['exec_command', 'write_stdin', 'web_search'], 'only a provider-billed route admits hosted web search');
  assert.match(started.value.text, /Its result wakes this thread when it finishes, so end your turn\./);
  assert.ok(!started.ops.includes('agents.wait') && !started.ops.includes('agents.cancel'));
  assert.equal(started.state.tasks.h1.request_id, 'r1');
  const again = delegate({ action: 'start', task: 'Map the retry code', request_id: 'r1' }, { state: started.state });
  assert.deepEqual(again.of('agents.spawn'), []);
  assert.equal(again.value.handle, 'h1');
  const tree = delegate({ action: 'start', task: 'Fix it', role: 'worker', model: 'gpt-6.1', isolation: 'worktree' });
  assert.deepEqual(tree.of('agents.spawn'), [{ role: 'worker', route: 'plan-gpt', prompt: 'Fix it', workspace: 'isolated_worktree' }]);
  const limited = delegate({ action: 'start', task: 'Fix it', model: 'mini', isolation: 'worktree' });
  assert.equal(limited.of('agents.spawn')[0].route, 'plan-gpt');
  assert.match(limited.of('terminal.notice')[0].text, /reader: limited to read-only tools, so this general task runs on plan-gpt/);
  assert.equal(delegate({ action: 'start', task: ' ' }).value.status, 'refused');
});

test('delegate_task wait waits once and ends with the running text when the task is still going', () => {
  const running = delegate({ action: 'start', task: 'Review', mode: 'wait' }, { answer: { 'agents.wait': () => ({ status: 'running' }) } });
  assert.match(running.value.text, /end your turn/);
  assert.deepEqual(running.of('agents.wait'), [{ handle: 'h1' }]);
  const done = delegate({ action: 'start', task: 'Review', mode: 'wait' }, { answer: { 'agents.wait': () => ({ status: 'completed', text: 'All clear', consumed: false }) } });
  assert.equal(done.value.result, 'All clear');
  assert.deepEqual(done.of('agents.result'), [{ handle: 'h1', consume: true }]);
  const failed = delegate({ action: 'start', task: 'Review', mode: 'wait' }, { answer: { 'agents.wait': () => ({ status: 'failed', error: 'native_agent_failed', failure: { category: 'rate_limit', code: 429, message: 'slow down' } }) } });
  assert.equal(failed.value.status, 'failed');
  assert.equal(failed.of('store.put')[0].value.failed.codex.category, 'rate_limit');
  assert.deepEqual(failed.of('agents.cancel'), [{ handle: 'h1', deliver: false }], 'a failure returned to the model is not delivered again');
});

test('delegate_task skips unhealthy routes, falls back with a notice and lists the reasons', () => {
  const now = Date.now();
  const windows = { claude: { used: 95, resets: null, at: now } };
  const near = { windows, failed: { codex: { at: now - 60_000, category: 'authorization' } } };
  const lead = delegate({ action: 'start', task: 'Go', model: 'sonnet' }, { answer: stored({ windows }) });
  assert.equal(lead.of('agents.spawn')[0].route, 'plan-gpt', 'the lead model is the last resort');
  assert.match(lead.of('terminal.notice')[0].text, /sonnet-worker: 95% of its usage limit used; claude: 95% of its usage limit used, so this general task runs on plan-gpt/);
  const spare = delegate({ action: 'start', task: 'Go', model: 'sonnet' }, { answer: stored({ windows }), settings: { fallback_models: 'mini' } });
  assert.equal(spare.of('agents.spawn')[0].route, 'reader');
  const same = delegate({ action: 'start', task: 'Go', model: 'gpt' }, { answer: stored({ failed: { codex: { at: now - 60_000, category: 'authorization' } } }), routes: [{ ...WORKERS[0], name: 'a' }, { ...WORKERS[0], name: 'b', provider: 'other' }] });
  assert.equal(same.of('agents.spawn')[0].route, 'b');
  assert.match(same.of('terminal.notice')[0].text, /^a: authorization failure 1 min ago, so this general task runs on b/, 'any skipped route is named');
  const none = delegate({ action: 'start', task: 'Go', model: 'sonnet' }, { answer: stored(near) });
  assert.equal(none.value.status, 'refused');
  assert.match(none.value.error, /^Cannot delegate: sonnet-worker: 95% of its usage limit used; claude: 95% of its usage limit used; plan-gpt: authorization failure 1 min ago/);
  assert.equal(none.of('agents.spawn').length, 0);
  const bare = delegate({ action: 'start', task: 'Go' }, { routes: [WORKERS[3]], answer: { 'app.request': () => ({ data: [], nextCursor: null }) } });
  assert.match(bare.value.error, /^Cannot delegate: gpt-6\.1-sol: no route matches\./);
  const listed = delegate({ action: 'targets' }, { answer: stored(near), routes: [...WORKERS, { ...WORKERS[2], name: 'revoked', available: false }] }).value.targets;
  assert.deepEqual(listed.map(target => [target.route, target.usable, target.skipped]), [
    ['plan-gpt', false, 'authorization failure 1 min ago'], ['sonnet-worker', false, '95% of its usage limit used'], ['reader', false, 'authorization failure 1 min ago'],
    ['claude', false, '95% of its usage limit used'], ['revoked', false, 'its grant is missing or revoked']]);
});

test('rate-limit windows are recorded account-wide in the store, by limit id', () => {
  const update = rateLimits => fire('app_notification', '', { method: 'account/rateLimits/updated', params: { rateLimits }, thread_id: null, coalesced: 0, dropped: 0 });
  const [put] = update({ limitId: 'claude', primary: { usedPercent: 40, resetsAt: 1_900_000_000 }, secondary: { usedPercent: 92.4, resetsAt: 1_900_100_000 } }).of('store.put');
  assert.deepEqual({ ...put, value: undefined }, { key: 'health', scope: 'user', expected_revision: null, value: undefined });
  assert.deepEqual(Object.keys(put.value.windows), ['claude']);
  assert.deepEqual({ ...put.value.windows.claude, at: 0 }, { used: 92, resets: 1_900_100_000_000, at: 0 });
  assert.equal(update({ primary: { usedPercent: 10 } }).of('store.put')[0].value.windows.codex.resets, null);
  const again = fire('app_notification', '', { method: 'account/rateLimits/updated', params: { rateLimits: { limitId: 'claude', secondary: { usedPercent: 92, resetsAt: 1_900_100_000 } } }, thread_id: null, coalesced: 0, dropped: 0 },
    { answer: stored({ windows: { claude: { used: 92, resets: 1_900_100_000_000, at: Date.now() } } }) });
  assert.deepEqual(again.of('store.put'), [], 'an unchanged window is not rewritten');
});

const task = (role, extra = {}) => ({ role, route: 'plan-gpt', provider: 'openai', model: 'gpt-6.1-sol', isolation: 'shared', status: 'running', at: 1, ...extra });

test('agent_end settles a task without scheduling a wake, and clips stored errors', () => {
  const running = { tasks: { a: task('research'), c: task('worker') } };
  const end = (state, handle, extra) => fire('agent_end', '', { handle, role: 'x', status: 'completed', text: `${handle} done`, ...extra }, { state });
  const first = end(running, 'a');
  assert.deepEqual(first.of('agents.result'), [{ handle: 'a', consume: true }]);
  assert.equal(first.state.tasks.a.text, 'a done');
  const failed = end(first.state, 'c', { status: 'failed', text: undefined, error: `native_agent_failed ${'e'.repeat(3000)}`, failure: { category: 'allowance', code: 1, message: 'm' } });
  assert.equal(failed.of('store.put')[0].value.failed.codex.category, 'allowance');
  assert.equal(failed.of('agents.cancel').length, 1);
  assert.equal(Buffer.byteLength(failed.state.tasks.c.error), 1024, 'errors are clipped');
  assert.ok(![...first.ops, ...failed.ops].some(op => op === 'events.schedule' || op === 'turns.queue'), 'the host delivers the result to the lead');
  assert.deepEqual(end(failed.state, 'a').ops, [], 'a settled task is ignored');
  assert.deepEqual(end(failed.state, 'other').ops, [], 'a foreign handle is ignored');
  assert.deepEqual(fire('timer', '', { key: 'wake' }, { state: failed.state }).ops, [], 'no wake timer is left');
});

test('a task that finished before start saved it is returned at once, and long ids and old tasks are bounded', () => {
  const quick = delegate({ action: 'start', task: 'Quick', request_id: 'r'.repeat(300) }, { answer: { 'agents.result': () => ({ status: 'completed', text: 'instant' }) } });
  assert.equal(quick.value.result, 'instant');
  assert.equal(quick.state.tasks.h1.request_id.length, 128);
  assert.deepEqual(quick.of('events.schedule'), []);
  const many = Object.fromEntries(Array.from({ length: 12 }, (_, index) => [`t${index}`, task('worker', { status: 'completed', at: index + 1 })]));
  const evicted = delegate({ action: 'start', task: 'One more' }, { state: { tasks: { ...many, held: task('worker', { isolation: 'worktree', status: 'completed', held: true, at: 0 }) } } });
  const left = Object.keys(evicted.state.tasks);
  assert.equal(left.length, 12);
  assert.ok(left.includes('held') && left.includes('h1'), 'a running task and a worktree result waiting for integration stay');
  assert.ok(!left.includes('t0') && !left.includes('t1') && left.includes('t2'), 'oldest finished tasks go first');
});

test('a worktree result carries its changed paths and is integrated, then released', () => {
  const done = { status: 'completed', text: 'patched', candidate_sha256: 'c'.repeat(64), changed_paths: ['a.ts'] };
  const started = delegate({ action: 'start', task: 'Fix it', isolation: 'worktree' }, { answer: { 'agents.result': () => done } });
  assert.deepEqual([started.value.changed_paths, started.value.candidate_sha256], [['a.ts'], 'c'.repeat(64)]);
  assert.match(started.value.note, /integrate/);
  assert.equal(started.state.tasks.h1.held, true);
  const refused = delegate({ action: 'integrate', handle: 'h1' }, { state: started.state, answer: { 'workspace.integrate': () => ({ status: 'refused', candidate_sha256: 'c', missing: ['review'] }) } });
  assert.equal(refused.value.status, 'refused');
  assert.deepEqual(refused.of('agents.cancel'), []);
  const applied = delegate({ action: 'integrate', handle: 'h1' }, { state: started.state, answer: { 'workspace.integrate': () => ({ status: 'integrated', candidate_sha256: 'c', parent_candidate_sha256: 'p', changed_paths: ['a.ts'] }) } });
  assert.deepEqual(applied.of('workspace.integrate'), [{ handle: 'h1' }]);
  assert.deepEqual([applied.value.status, applied.value.changed_paths], ['integrated', ['a.ts']]);
  assert.deepEqual(applied.of('agents.cancel'), [{ handle: 'h1' }]);
  assert.equal(applied.state.tasks.h1.held, false);
  assert.equal(delegate({ action: 'integrate', handle: 'h1' }, { state: applied.state }).value.status, 'refused');
  const dropped = delegate({ action: 'cancel', handle: 'h1' }, { state: started.state });
  assert.deepEqual(dropped.of('agents.cancel'), [{ handle: 'h1' }]);
  assert.equal(dropped.state.tasks.h1.held, false);
});

test('a worktree task that finishes by agent_end takes its changed paths and candidate from the consumed result', () => {
  const state = { tasks: { a: { ...task('worker'), isolation: 'worktree' } } };
  const consumed = { status: 'completed', text: 'patched', consumed: true, candidate_sha256: 'c'.repeat(64), changed_paths: ['a.ts'] };
  const ended = fire('agent_end', '', { handle: 'a', role: 'worker', status: 'completed', text: 'patched' }, { state, answer: { 'agents.result': () => consumed } });
  assert.deepEqual(ended.of('agents.result'), [{ handle: 'a', consume: true }]);
  assert.deepEqual([ended.state.tasks.a.paths, ended.state.tasks.a.candidate, ended.state.tasks.a.held], [['a.ts'], 'c'.repeat(64), true]);
  const told = delegate({ action: 'status', handle: 'a' }, { state: ended.state });
  assert.deepEqual([told.value.changed_paths, told.value.candidate_sha256], [['a.ts'], 'c'.repeat(64)]);
});

test('status polls a running task and cancel stops it without a wake', () => {
  const state = { tasks: { a: task('research') } };
  const polled = delegate({ action: 'status', handle: 'a' }, { state, answer: { 'agents.result': () => ({ status: 'running' }) } });
  assert.match(polled.value.text, /end your turn/);
  assert.deepEqual(polled.of('agents.result'), [{ handle: 'a', claim: true }], 'a status poll claims a final result so the mailbox does not repeat it');
  const delivered = delegate({ action: 'status', handle: 'a' }, { state, answer: { 'agents.result': () => ({ status: 'completed', text: 'full result', consumed: true, delivered: true }) } });
  assert.equal(delivered.value.text, 'Its result was already delivered to this thread.');
  assert.equal(delivered.value.status, 'completed');
  assert.ok(!('result' in delivered.value), 'a delivered result is not repeated');
  assert.equal(delivered.state.tasks.a.text, 'full result');
  const interrupted = delegate({ action: 'status', handle: 'a' }, { state, answer: { 'agents.result': () => ({ status: 'failed', error: 'native_agent_interrupted' }) } });
  assert.deepEqual([interrupted.value.status, interrupted.value.error], ['failed', 'native_agent_interrupted'], 'an interruption sends nothing, so status reports it');
  assert.deepEqual(interrupted.of('agents.cancel'), [{ handle: 'a', deliver: false }], 'a failure status returns is not delivered again');
  const pending = delegate({ action: 'status', handle: 'a' }, { state, answer: { 'agents.result': () => ({ status: 'completed', text: 'full result', consumed: true, delivered: 'pending' }) } });
  assert.equal(pending.value.text, 'Its result was already delivered to this thread.', 'a send in flight counts as delivered');
  const cancelled = delegate({ action: 'cancel', handle: 'a' }, { state });
  assert.equal(cancelled.value.status, 'cancelled');
  assert.deepEqual(fire('agent_end', '', { handle: 'a', role: 'x', status: 'failed', error: 'native_agent_interrupted' }, { state: cancelled.state }).ops, []);
});

test('a lead route on a runtime-registered provider is a delegate target', () => {
  const routes = [...WORKERS, { name: 'chatgpt', provider: 'openai', model: 'gpt-6.1-sol', roles: ['lead'], available: true, tools: [], billing: 'included_subscription' }];
  const listed = delegate({ action: 'targets' }, { routes }).value.targets;
  assert.deepEqual(listed.filter(target => target.route === 'claude' || target.route === 'chatgpt').map(target => [target.route, target.usable, target.skipped]),
    [['claude', true, undefined], ['chatgpt', false, 'not a worker route']]);
  const started = delegate({ action: 'start', task: 'Review the diff', role: 'review', isolation: 'worktree', model: 'opus' }, { routes });
  assert.deepEqual(started.of('agents.spawn'), [{ role: 'review', route: 'claude', prompt: 'Review the diff', workspace: 'isolated_worktree' }]);
  assert.deepEqual(listed.find(target => target.route === 'claude').models, ['claude-sonnet-5-5']);
  const leadOnly = routes.filter(route => route.name !== 'sonnet-worker');
  const sonnet = delegate({ action: 'start', task: 'Read the docs', model: 'claude-sonnet-5-5' }, { routes: leadOnly });
  assert.deepEqual(sonnet.of('agents.spawn'), [{ role: 'general', route: 'claude', prompt: 'Read the docs', workspace: 'read_only', model: 'claude-sonnet-5-5', tools: ['exec_command', 'write_stdin'] }]);
  assert.equal(sonnet.value.model, 'claude-sonnet-5-5');
});

test('a finished worktree task keeps what agents.result returns when agent_end arrives, and status names how to integrate', () => {
  const result = { status: 'completed', text: 'patched', consumed: true, candidate_sha256: 'c'.repeat(64), changed_paths: ['a.ts', 'b.ts'] };
  const started = delegate({ action: 'start', task: 'Fix it', isolation: 'worktree' });
  assert.equal(started.state.tasks.h1.status, 'running');
  const ended = fire('agent_end', '', { handle: 'h1', role: 'worker', status: 'completed', text: 'patched' }, { state: started.state, answer: { 'agents.result': () => result } });
  assert.deepEqual(ended.of('agents.result'), [{ handle: 'h1', consume: true }]);
  const shown = delegate({ action: 'status', handle: 'h1' }, { state: ended.state });
  assert.deepEqual([shown.value.changed_paths, shown.value.candidate_sha256], [['a.ts', 'b.ts'], 'c'.repeat(64)]);
  assert.match(shown.value.note, /integrate/);
});

test('a result over 8 KiB is stored within the limit with a truncation marker', () => {
  const big = delegate({ action: 'start', task: 'Long' }, { answer: { 'agents.result': () => ({ status: 'completed', text: 'é'.repeat(9000), consumed: true }) } });
  const text = big.state.tasks.h1.text;
  assert.ok(Buffer.byteLength(text) <= 8192);
  assert.match(text, /… \[cut to 8192 of 18000 bytes\]$/);
  assert.equal(delegate({ action: 'start', task: 'Short' }, { answer: { 'agents.result': () => ({ status: 'completed', text: 'ok', consumed: true }) } }).state.tasks.h1.text, 'ok');
});

test('the status list settles running tasks, and a start without model follows the prompt directives', () => {
  const state = { tasks: { a: task('research'), b: task('review') } };
  const listed = delegate({ action: 'status' }, { state, answer: { 'agents.result': args => { if (args.handle === 'a') throw new Error('agent_unknown'); return { status: 'running' }; } } });
  assert.deepEqual(listed.value.tasks.map(item => [item.handle, item.status]), [['a', 'failed'], ['b', 'running']]);
  assert.deepEqual(listed.of('agents.cancel'), [{ handle: 'a', deliver: true }], 'the status list shows no error text, so it delivers the failure');
  assert.deepEqual(listed.of('agents.result'), [{ handle: 'a' }, { handle: 'b' }], 'the status list returns no result text, so it claims nothing');
  const routed = delegate({ action: 'start', task: 'Map it', role: 'research' }, { state: { research: { query: 'sonnet', effort: null } } });
  assert.equal(routed.of('agents.spawn')[0].route, 'sonnet-worker');
  const general = delegate({ action: 'start', task: 'Map it' }, { state: { all: { query: 'sonnet', effort: null }, research: { query: 'gpt', effort: null } } });
  assert.equal(general.of('agents.spawn')[0].route, 'sonnet-worker');
});

test('fallback models are tried in order, skipping unhealthy ones, before the lead', () => {
  const state = { all: { query: 'sonnet', effort: null } };
  const vitals = { windows: { claude: { used: 93, resets: null, at: Date.now() } } };
  const chained = spawn({}, { state, vitals, settings: { fallback_models: 'opus, missing, gpt-6.1-sol' } });
  assert.equal(chained.next.model, 'gpt-6.1-sol');
  assert.match(chained.notices[0], /^Claude Sonnet 5\.5 is skipped \(93% of its usage limit used\); Claude Opus 5\.5 is skipped \(93% of its usage limit used\), so this research subagent runs on GPT-6\.1 Sol/);
  const started = delegate({ action: 'start', task: 'Go', model: 'sonnet' }, { answer: stored(vitals), settings: { fallback_models: 'opus, mini, gpt' } });
  assert.equal(started.of('agents.spawn')[0].route, 'reader');
  assert.deepEqual(started.value.skipped, ['sonnet-worker: 93% of its usage limit used', 'claude: 93% of its usage limit used'], 'start returns the skip trace');
});

test('targets report the isolation each route allows, search by model and cap long model lists', () => {
  const listed = delegate({ action: 'targets' }).value.targets;
  assert.deepEqual(listed.map(target => [target.route, target.isolation]), [['plan-gpt', ['shared', 'worktree']], ['sonnet-worker', ['shared', 'worktree']], ['reader', ['shared']], ['claude', ['shared', 'worktree']]]);
  assert.deepEqual(delegate({ action: 'targets', model: 'sonnet' }).value.targets.map(target => [target.route, target.models]), [['sonnet-worker', undefined], ['claude', ['claude-sonnet-5-5']]]);
  const many = Array.from({ length: 15 }, (_, index) => ({ model: `claude-x-${index}`, displayName: `Claude X ${index}`, hidden: false, modelProvider: 'omd_claude_cli', supportedReasoningEfforts: [] }));
  const capped = delegate({ action: 'targets' }, { answer: { 'app.request': () => ({ data: [...MODELS, ...many], nextCursor: null }) } }).value.targets.find(target => target.route === 'claude');
  assert.equal(capped.models.length, 12);
  assert.equal(capped.more_models, 4);
});

test('with retry_after_limit, a task stopped by a usage limit restarts once at the reset', () => {
  const now = Date.now();
  const settings = { retry_after_limit: true };
  const limited = { windows: { claude: { used: 100, resets: now + 60 * 60_000, at: now } } };
  const started = delegate({ action: 'start', task: 'Map it', model: 'sonnet' }, { settings });
  assert.equal(started.state.tasks.h1.brief, 'Map it');
  assert.equal(started.of('agents.spawn')[0].hold_failure, true, 'a restartable task holds its failure');
  const failure = { handle: 'h1', role: 'general', status: 'failed', error: 'rate limited', failure: { category: 'rate_limit', code: 429, message: 'limit' } };
  const ended = fire('agent_end', '', failure, { state: started.state, settings, answer: stored(limited) });
  assert.equal(ended.state.tasks.h1.retry_at, now + 60 * 60_000 + 30_000);
  assert.deepEqual(ended.of('events.schedule').map(call => call.key), ['retry']);
  assert.deepEqual(ended.of('agents.cancel'), [], 'a held failure keeps its handle and is not delivered');
  assert.equal(delegate({ action: 'status', handle: 'h1' }, { state: ended.state, settings }).value.status, 'waiting');
  const due = { ...ended.state, tasks: { h1: { ...ended.state.tasks.h1, retry_at: now - 1 } } };
  const ownFailure = stored({ failed: { claude: { at: now - 60_000, category: 'rate_limit' } } });
  const restarted = fire('timer', '', { key: 'retry' }, { state: due, settings, answer: { ...ownFailure, 'agents.spawn': () => ({ handle: 'h2', route: 'sonnet-worker', permissions: 'read_only' }) } });
  assert.deepEqual(restarted.of('agents.spawn'), [{ role: 'general', route: 'sonnet-worker', prompt: 'Map it', workspace: 'read_only', tools: ['exec_command', 'write_stdin'] }]);
  assert.equal(restarted.state.tasks.h2.retry_of, 'h1');
  assert.deepEqual(restarted.of('agents.cancel'), [{ handle: 'h1', deliver: false }], 'a restarted failure is dropped');
  assert.equal(restarted.of('agents.spawn')[0].hold_failure, undefined);
  assert.match(restarted.state.tasks.h1.error, /restarted as h2/);
  const again = fire('agent_end', '', { ...failure, handle: 'h2' }, { state: restarted.state, settings, answer: stored(limited) });
  assert.equal(again.state.tasks.h2.status, 'failed', 'a restart is not restarted again');
  assert.equal(again.state.tasks.h2.retry_at, undefined);
  assert.equal(restarted.state.tasks.h2.brief, undefined, 'a restart keeps no brief');
  const roomy = fire('agent_end', '', failure, { state: started.state, settings, answer: stored({ windows: { claude: { used: 40, resets: now + 60 * 60_000, at: now } } }) });
  assert.equal(roomy.state.tasks.h1.retry_at, undefined, 'a window with room left is a transient limit');
  assert.deepEqual(fire('resume', '', { thread_id: 't', last_turn: null, restarted: true }, { state: ended.state, settings }).of('events.schedule').map(call => call.key), ['retry'], 'a resumed thread re-arms its restart');
  const replaced = WORKERS.map(route => route.name === 'sonnet-worker' ? { ...route, credential: 'other-account' } : route);
  const swapped = fire('timer', '', { key: 'retry' }, { state: due, settings, routes: replaced, answer: { ...ownFailure, 'agents.cancel': () => ({ cancelled: true, delivered: true }) } });
  assert.equal(swapped.of('agents.spawn').length, 0, 'a route replaced under the same name is not reused');
  assert.match(swapped.state.tasks.h1.error, /route sonnet-worker now uses a different provider, account or billing; start the task again/);
  const turnedOff = fire('timer', '', { key: 'retry' }, { state: due, answer: { 'agents.cancel': () => ({ cancelled: true, delivered: true }) } });
  assert.equal(turnedOff.of('agents.spawn').length, 0);
  assert.match(turnedOff.state.tasks.h1.error, /retry_after_limit is off/);
  assert.deepEqual(turnedOff.of('agents.cancel'), [{ handle: 'h1', deliver: true }], 'giving up delivers the held failure');
  assert.deepEqual(turnedOff.of('terminal.notice'), [], 'a delivered failure needs no notice');
  const unsent = fire('timer', '', { key: 'retry' }, { state: due, answer: { 'agents.cancel': () => ({ cancelled: true, delivered: false }) } });
  assert.match(unsent.of('terminal.notice')[0].text, /h1 could not be delivered/, 'a failed delivery is published');
  const gone = fire('timer', '', { key: 'retry' }, { state: due, answer: { 'agents.cancel': () => { throw new Error('unknown_or_foreign_agent'); } } });
  assert.deepEqual(gone.of('terminal.notice').map(notice => notice.placement), ['toast', 'transcript'], 'a failure whose handle died with the session is published');
  assert.match(gone.of('terminal.notice')[0].text, /h1 could not be delivered.*rate limited; not restarted \(retry_after_limit is off\)/);
  const off = fire('agent_end', '', failure, { state: delegate({ action: 'start', task: 'Map it', model: 'sonnet' }).state, answer: stored(limited) });
  assert.equal(off.state.tasks.h1.retry_at, undefined, 'off by default');
  const switchedOff = fire('agent_end', '', failure, { state: started.state, answer: stored(limited) });
  assert.equal(switchedOff.state.tasks.h1.retry_at, undefined, 'turning the setting off stops a pending hold');
  assert.deepEqual(switchedOff.of('events.schedule'), []);
  const idle = fire('timer', '', { key: 'retry' }, { state: ended.state, settings });
  assert.deepEqual([idle.of('routes.list').length, idle.of('agents.spawn').length], [0, 0], 'an early retry timer only re-arms');
});

test('delegate_task start claims early results and does not repeat mailbox delivery', () => {
  for (const mode of ['wait', 'async']) for (const delivered of [true, 'pending']) {
    const answer = { 'agents.wait': () => ({ status: 'completed', text: 'All clear', consumed: false, delivered }),
      'agents.result': () => ({ status: 'completed', text: 'All clear', consumed: false, delivered }) };
    const started = delegate({ action: 'start', task: 'Review', mode }, { answer });
    assert.equal(started.value.result, undefined);
    assert.equal(started.value.text, 'Its result was already delivered to this thread.');
    assert.deepEqual(started.of(mode === 'wait' ? 'agents.wait' : 'agents.result')[0], mode === 'wait' ? { handle: 'h1' } : { handle: 'h1', claim: true });
  }
  for (const mode of ['wait', 'async']) {
    const answer = { 'agents.wait': () => ({ status: 'failed', error: 'failed', delivered: true }),
      'agents.result': () => ({ status: 'failed', error: 'failed', delivered: true }) };
    const started = delegate({ action: 'start', task: 'Review', mode }, { answer });
    assert.equal(started.value.error, undefined);
    assert.equal(started.value.text, 'Its result was already delivered to this thread.');
  }
  const worktree = delegate({ action: 'start', task: 'Fix', mode: 'wait', isolation: 'worktree' }, { answer: {
    'agents.wait': () => ({ status: 'completed', text: 'done', consumed: false, delivered: true }),
    'agents.result': () => ({ status: 'completed', text: 'done', consumed: true, candidate_sha256: 'abc', changed_paths: ['file'] }),
  } });
  assert.equal(worktree.value.result, undefined);
  assert.deepEqual(worktree.value.changed_paths, ['file']);
  assert.equal(worktree.value.candidate_sha256, 'abc');
  assert.match(worktree.value.note, /integrate/);
  const failed = delegate({ action: 'start', task: 'Review', mode: 'async' }, { settings: { retry_after_limit: true },
    answer: { 'agents.result': () => ({ status: 'failed', error: 'failed' }) } });
  assert.deepEqual(failed.of('agents.cancel'), [{ handle: 'h1', deliver: false }]);
});

test('published route status decides health per account, and a model runs on the account route that serves it', () => {
  const status = (fields = {}) => ({ installed: true, signed_in: true, models: ['claude-sonnet-5-5', 'claude-opus-5-5'], usage: null, detail: null, checked_at: Date.now(), ...fields });
  const state = { all: { query: 'sonnet', effort: null } };
  const out = spawn({}, { state, routes: [{ ...CLAUDE_ROUTE, status: status({ signed_in: false, detail: 'not signed in; run /claude login' }) }] });
  assert.equal(out.next.model, null);
  assert.match(out.notices[0], /Claude Sonnet 5\.5 is skipped \(not signed in; run \/claude login\)/);
  const full = spawn({}, { state, routes: [{ ...CLAUDE_ROUTE, status: status({ usage: [{ label: '5h', used_percent: 95, window_minutes: 300, resets_at: Date.now() + 60_000 }] }) }] });
  assert.match(full.notices[0], /\(95% of its usage limit used\)/);
  const hidden = spawn({}, { state, routes: [{ ...CLAUDE_ROUTE, status: status({ usage: [{ label: '5h', used_percent: 100, window_minutes: 300, resets_at: Date.now() - 60_000 },
    { label: '7d', used_percent: 95, window_minutes: 10080, resets_at: Date.now() + 86_400_000 }] }) }] });
  assert.match(hidden.notices[0] ?? '', /\(95% of its usage limit used\)/, 'a window that already reset does not hide a live full one');
  assert.equal(spawn({}, { state, routes: [{ ...CLAUDE_ROUTE, status: status({ installed: false }) }] }).notices[0].includes('(not installed)'), true);
  const accounts = [
    { name: 'claude', provider: 'omd_claude_cli', model: 'claude-opus-5-5', roles: ['lead'], available: true, tools: [], billing: 'included_subscription', status: status({ models: ['claude-opus-5-5', 'claude-sonnet-5-5'] }) },
    { name: 'claude-work', provider: 'omd_claude_cli', model: 'claude-opus-5-5.work', roles: ['lead'], available: true, tools: [], billing: 'included_subscription', status: status({ models: ['claude-opus-5-5.work'], detail: 'not signed in; run /claude login work' }) },
  ];
  const models = [...MODELS, { model: 'claude-opus-5-5.work', displayName: 'Claude Opus 5.5 · work', hidden: false, modelProvider: 'omd_claude_cli', supportedReasoningEfforts: [] }];
  const answer = { 'app.request': () => ({ data: models, nextCursor: null }) };
  const work = delegate({ action: 'start', task: 'Go', model: 'opus work' }, { routes: accounts, answer });
  assert.equal(work.value.status, 'refused');
  assert.match(work.value.error, /claude-work: not signed in; run \/claude login work/);
  assert.doesNotMatch(work.value.error, /^Cannot delegate: claude:/, 'the default account is not tried for the work account model');
  const listed = delegate({ action: 'targets' }, { routes: accounts, answer }).value.targets;
  assert.deepEqual(listed.map(target => [target.route, target.models, target.usable]), [['claude', ['claude-sonnet-5-5'], true], ['claude-work', undefined, false]]);
});

test('delegate_task answers malformed arguments, which the host passes through unchecked', () => {
  const call = payload => callback({ source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, state: null, settings: {}, event: 'tool', name: 'delegate_task', payload }, ({ operation }) => assert.fail(`unexpected ${operation}`));
  for (const payload of [null, {}, { action: 'result', handle: 'h1' }]) assert.match(call(payload).value.error, /^action must be/);
  assert.match(call({ action: 'start', task: ['x'], request_id: 7 }).value.error, /^task must be/);
});
