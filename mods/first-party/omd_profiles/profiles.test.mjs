import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { callback, holdStoreLock } from '../../../tests/mod_runner.mjs';
import { updateHost } from './setup.mjs';
import { toolTable, chatRequest, anthropicRequest, breakpoint, Emitter, chatEvents, anthropicEvents } from './router.mjs';
import { origin, profileEntry, routeFor, serviceFor } from './profiles.ts';

const source = readFileSync(new URL('./index.ts', import.meta.url), 'utf8');
const manifest = JSON.parse(readFileSync(new URL('./mod.json', import.meta.url), 'utf8'));
const request = { source, filename: fileURLToPath(new URL('./index.ts', import.meta.url)), entrypoint: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, settings: {}, hook_budget_ms: 10000,
  assets: Object.fromEntries(manifest.assets.map(name => [name, { text: readFileSync(new URL(name, import.meta.url), 'utf8'), sha256: '0'.repeat(64) }])) };
const profileData = (name, paid) => ({ name, protocol: 'responses', url: paid ? 'https://api.openai.com/v1/responses' : 'https://chatgpt.com/backend-api/codex/responses', model: 'up',
  credential: `cred-${name}`, kind: paid ? 'api_key' : 'chatgpt', window: 1000, reasoning: false, cache_control: false, text_only: false, max_output: 100, paid: paid ? [1, 2] : null,
  effort: 'high', efforts: ['low', 'high'], router: 'http://127.0.0.1:9/v1' });
const route = (name, billing) => ({ name, model: name, provider: 'omd_profiles', reasoning: 'high', roles: ['lead'], billing, tools: [], available: true, credential: null,
  data: profileData(name, billing !== 'included_subscription') });
const router = fileURLToPath(new URL('./router.mjs', import.meta.url));
const installed = { packages: [{ id: 'omd_profiles', path: '/store/sources/omd_profiles' }] };
const sse = events => events.map(event => `data: ${typeof event === 'string' ? event : JSON.stringify(event)}\n\n`).join('');
const listen = server => new Promise(resolve => server.listen(0, '127.0.0.1', () => resolve(server.address().port)));
const hostFile = (directory, profiles) => {
  writeFileSync(join(directory, 'host.json'), JSON.stringify({ routes: profiles.map(data => ({ name: data.name, model: data.name, provider: 'omd_profiles', data })) }));
  return join(directory, 'host.json');
};

test('provider tool aliases preserve colliding names and round-trip their original identities', () => {
  const namespace = 'mcp_namespace_'.repeat(6);
  const specs = [
    { type: 'function', namespace, name: 'first' }, { type: 'custom', namespace, name: 'second' },
    { type: 'function', name: 'a.b' }, { type: 'function', name: 'a_b' },
    { type: 'function', name: 'constructor' }, { type: 'function', name: '__proto__' },
  ];
  const body = { tools: specs, input: specs.map((spec, index) => ({ type: spec.type === 'custom' ? 'custom_tool_call' : 'function_call',
    namespace: spec.namespace, name: spec.name, call_id: `c${index}`, arguments: '{}', input: 'patch' })) };
  const table = toolTable(body);
  assert.equal(table.tools.length, specs.length);
  assert.equal(new Set(table.tools.map(tool => tool.name)).size, specs.length);
  assert.ok(table.tools.every(tool => /^[A-Za-z0-9_-]{1,64}$/.test(tool.name)));
  for (const request of [chatRequest(body, {}), anthropicRequest(body, {})]) {
    const names = request.tools.map(tool => tool.function?.name ?? tool.name);
    assert.deepEqual(names, table.tools.map(tool => tool.name));
    const calls = request.messages.flatMap(message => message.tool_calls?.map(call => call.function.name)
      ?? (Array.isArray(message.content) ? message.content.filter(part => part.type === 'tool_use').map(part => part.name) : []));
    assert.deepEqual(calls, names);
  }
  const events = [];
  const emitter = new Emitter(event => events.push(event), table.reverse, 'response');
  table.tools.forEach((tool, index) => emitter.call(index, { id: `c${index}`, name: tool.name, args: specs[index].type === 'custom' ? '{"input":"patch"}' : '{}' }));
  emitter.finish({});
  const calls = events.filter(event => event.type === 'response.output_item.done').map(event => event.item);
  assert.deepEqual(calls.map(call => [call.namespace ?? '', call.name, call.type]),
    specs.map(spec => [spec.namespace ?? '', spec.name, spec.type === 'custom' ? 'custom_tool_call' : 'function_call']));
});

test('router adapts Responses requests to each protocol through the credential gateway and keeps reasoning bounded', async () => {
  const seen = {};
  const gateway = createServer(async (request, response) => {
    let text = '';
    for await (const chunk of request) text += chunk;
    const [, key, credential, ...rest] = request.url.split('/');
    const path = `/${rest.join('/')}`;
    seen[path] = { body: JSON.parse(text), headers: request.headers, key, credential };
    response.writeHead(200, { 'content-type': 'text/event-stream' });
    if (path === '/chat') response.end(sse([
      { choices: [{ delta: { reasoning: 'think' } }] }, { choices: [{ delta: { content: 'Hel' } }] }, { choices: [{ delta: { content: 'lo' } }] },
      { choices: [{ delta: { tool_calls: [{ index: 0, id: 'c1', function: { name: 'exec_command', arguments: '{"cmd":' } }] } }] },
      { choices: [{ delta: { tool_calls: [{ index: 0, function: { arguments: '"ls"}' } }] } }] },
      { model: 'vendor/model-a', choices: [], usage: { prompt_tokens: 12, completion_tokens: 4, total_tokens: 16, cost: 0.0012, prompt_tokens_details: { cached_tokens: 2, cache_write_tokens: 3 } } }, '[DONE]']));
    else if (path === '/anthropic') response.end(sse([
      { type: 'message_start', message: { model: 'claude-served-1', usage: { input_tokens: 10, cache_read_input_tokens: 3, cache_creation_input_tokens: 2, cache_creation: { ephemeral_5m_input_tokens: 2, ephemeral_1h_input_tokens: 0 }, output_tokens: 1 } } },
      { type: 'content_block_start', index: 0, content_block: { type: 'thinking', thinking: '' } },
      { type: 'content_block_delta', index: 0, delta: { type: 'thinking_delta', thinking: 'plan' } },
      { type: 'content_block_delta', index: 0, delta: { type: 'signature_delta', signature: 'sig' } },
      { type: 'content_block_stop', index: 0 },
      { type: 'content_block_start', index: 1, content_block: { type: 'text', text: '' } },
      { type: 'content_block_delta', index: 1, delta: { type: 'text_delta', text: 'Done' } },
      { type: 'content_block_start', index: 2, content_block: { type: 'tool_use', id: 't1', name: 'apply_patch', input: {} } },
      { type: 'content_block_delta', index: 2, delta: { type: 'input_json_delta', partial_json: '{"input":"*** Begin Patch"}' } },
      { type: 'message_delta', usage: { output_tokens: 5 } }, { type: 'message_stop' }]));
    else response.end(sse(['{',{ type: 'response.output_item.done', item: { type: 'reasoning', id: `rs-${credential}`, summary: [], encrypted_content: `enc-${credential}` } },
      { type: 'response.completed', response: { id: 'r', usage: {} } }]));
  });
  const port = await listen(gateway);
  const directory = mkdtempSync(join(tmpdir(), 'omd-profiles-'));
  const probe = createServer();
  const free = await listen(probe);
  await new Promise(resolve => probe.close(resolve));
  const profile = (name, protocol, path) => ({ name, protocol, url: `https://up.example${path}`, model: 'up-model', credential: name, max_output: 4096, reasoning: true });
  const hostPath = hostFile(directory, [{ ...profile('a', 'responses', '/responses'), kind: 'chatgpt' }, profile('b', 'responses', '/responses'), profile('c', 'chat', '/chat'), profile('d', 'anthropic', '/anthropic'),
    { ...profile('e', 'chat', ''), url: 'http://192.0.2.1/key/direct/chat', credential: '' }]);
  const token = 'local-token-'.repeat(4);
  const child = spawn(process.execPath, [router, 'serve', hostPath, String(free)], { env: { OMD_PROFILES_LOCAL_TOKEN: token, OMD_READY_TOKEN: 'ready', OMD_CREDENTIAL_GATEWAY: `http://127.0.0.1:${port}/key` }, stdio: 'ignore' });
  try {
    for (let attempt = 0; attempt < 50; attempt++) {
      if (await fetch(`http://127.0.0.1:${free}/_omd/ready`).then(reply => reply.ok, () => false)) break;
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    const input = [
      { type: 'message', role: 'developer', content: [{ type: 'input_text', text: 'rules' }] },
      { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'hi' }] },
      { type: 'reasoning', id: 'rs', summary: [], encrypted_content: 'sealed' },
      { type: 'function_call', call_id: 'old', name: 'exec_command', arguments: '{"cmd":"pwd"}' },
      { type: 'function_call_output', call_id: 'old', output: '/repo' },
    ];
    const tools = [{ type: 'function', name: 'exec_command', description: 'run', parameters: { type: 'object', properties: { cmd: { type: 'string' } } } }, { type: 'custom', name: 'apply_patch', description: 'patch' }];
    const ask = async (model, authorization = `Bearer ${token}`, history = input, headers = {}) => {
      const reply = await fetch(`http://127.0.0.1:${free}/v1/responses`, { method: 'POST', headers: { authorization, 'content-type': 'application/json', ...headers },
        body: JSON.stringify({ model, instructions: 'sys', input: history, tools, reasoning: { effort: 'high' }, stream: true, prompt_cache_key: 'conversation' }) });
      const text = await reply.text();
      return { status: reply.status, events: text.split('\n\n').filter(frame => frame && frame !== 'data: {').map(frame => JSON.parse(frame.replace(/^data: /, ''))) };
    };
    assert.equal((await ask('a', 'Bearer sk-test')).status, 401);
    assert.equal((await ask('missing')).status, 400);
    await ask('a');
    assert.equal(seen['/responses'].body.model, 'up-model');
    assert.equal(seen['/responses'].body.store, false);
    assert.deepEqual([seen['/responses'].key, seen['/responses'].credential, seen['/responses'].headers.authorization], ['key', 'a', undefined]);
    assert.ok(seen['/responses'].body.input.some(item => item.type === 'reasoning'));
    await ask('b');
    assert.ok(!seen['/responses'].body.input.some(item => item.type === 'reasoning'));
    await ask('a', `Bearer ${token}`, input, { 'x-omd-cache-breakpoint': '1:0' });
    assert.deepEqual(seen['/responses'].body.input, input);
    const message = text => ({ type: 'message', role: 'assistant', content: [{ type: 'output_text', text }] });
    const reasoning = id => ({ type: 'reasoning', id, summary: [], encrypted_content: `enc-${id.slice(3)}` });
    await ask('b', `Bearer ${token}`, [input[0], reasoning('rs-a'), message('earlier'), reasoning('rs-b'), input[1]], { 'x-omd-cache-breakpoint': '4:0' });
    assert.deepEqual(seen['/responses'].body.input.map(item => item.id ?? item.role), ['developer', 'assistant', 'rs-b', 'user']);
    assert.equal(seen['/responses'].headers['x-omd-cache-breakpoint'], '3:0');

    const chat = await ask('c');
    assert.deepEqual(seen['/chat'].body.messages, [
      { role: 'system', content: 'sys\n\nrules' }, { role: 'user', content: 'hi' },
      { role: 'assistant', content: null, tool_calls: [{ id: 'old', type: 'function', function: { name: 'exec_command', arguments: '{"cmd":"pwd"}' } }] },
      { role: 'tool', tool_call_id: 'old', content: '/repo' }]);
    assert.deepEqual(seen['/chat'].body.tools.map(tool => tool.function.name), ['exec_command', 'apply_patch']);
    const done = chat.events.filter(event => event.type === 'response.output_item.done').map(event => event.item);
    assert.deepEqual(done.map(item => item.type), ['reasoning', 'message', 'function_call']);
    assert.equal(done[1].content[0].text, 'Hello');
    assert.deepEqual(done[2], { type: 'function_call', id: 'c1', call_id: 'c1', name: 'exec_command', arguments: '{"cmd":"ls"}' });
    const { omd_native_usage: _, ...normalized } = chat.events.at(-1).response.usage;
    assert.deepEqual(normalized, { input_tokens: 12, input_tokens_details: { cached_tokens: 2, cache_write_tokens: 3 }, output_tokens: 4, output_tokens_details: { reasoning_tokens: 0 }, total_tokens: 16, omd_reported_cost: { usd: 0.0012, basis: 'provider_billed' } });

    delete seen['/chat'];
    const keyless = await fetch(`http://127.0.0.1:${free}/v1/responses`, { method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
      body: JSON.stringify({ model: 'e', instructions: 'sys', input, tools, stream: true }) });
    assert.deepEqual([keyless.status, /credential_required/.test(await keyless.text())], [503, true]);
    assert.equal(seen['/chat'], undefined, 'a keyless profile reaches only a local address');

    const anthropic = await ask('d');
    assert.equal(seen['/anthropic'].headers['x-omd-credential-header'], 'x-api-key');
    assert.equal(seen['/anthropic'].headers.authorization, undefined);
    assert.equal(seen['/anthropic'].body.system, 'sys\n\nrules');
    assert.deepEqual(seen['/anthropic'].body.messages.map(message => message.content.map(block => block.type)), [['text'], ['tool_use'], ['tool_result']]);
    const calls = anthropic.events.filter(event => event.type === 'response.output_item.done').map(event => event.item);
    assert.deepEqual(calls.at(-1), { type: 'custom_tool_call', id: 't1', call_id: 't1', name: 'apply_patch', input: '*** Begin Patch' });
    assert.equal(anthropic.events.at(-1).response.usage.input_tokens, 15);
    assert.deepEqual(anthropic.events.at(-1).response.usage.input_tokens_details, { cached_tokens: 3, cache_write_tokens: 2 });
    const thought = calls.find(item => item.type === 'reasoning');
    assert.match(thought.encrypted_content, /^omd-thinking:[0-9a-f]{16}:/);
    await ask('d', `Bearer ${token}`, [input[1], thought, { type: 'custom_tool_call', call_id: 't1', name: 'apply_patch', input: '*** Begin Patch' }, { type: 'custom_tool_call_output', call_id: 't1', output: 'ok' }]);
    assert.deepEqual(seen['/anthropic'].body.messages[1].content.slice(0, 2), [{ type: 'thinking', thinking: 'plan', signature: 'sig' }, { type: 'tool_use', id: 't1', name: 'apply_patch', input: { input: '*** Begin Patch' } }]);
    assert.deepEqual(seen['/anthropic'].body.thinking, { type: 'enabled', budget_tokens: 3072 });
  } finally {
    child.kill();
    gateway.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

const replay = (make, events, tools = [{ type: 'function', name: 'exec_command' }, { type: 'custom', name: 'apply_patch' }]) => {
  const sent = [];
  const emitter = new Emitter(event => sent.push(event), toolTable({ tools }).reverse, 'response');
  const feed = make(emitter);
  events.forEach(feed);
  return { emitter, sent, types: () => sent.map(event => event.type) };
};
const chatCall = (index, id, name, args) => ({ choices: [{ delta: { tool_calls: [{ index, id, function: { name, arguments: args } }] } }] });
const anthropicCall = (index, id, name, json) => [{ type: 'content_block_start', index, content_block: { type: 'tool_use', id, name } },
  { type: 'content_block_delta', index, delta: { type: 'input_json_delta', partial_json: json } }];

test('output cut off at the limit ends incomplete and never emits a tool call', () => {
  const chat = replay(chatEvents, [{ choices: [{ delta: { content: 'part' } }] }, chatCall(0, 'c1', 'apply_patch', '{"input":"rm .'), { choices: [{ finish_reason: 'length' }] }]);
  const anthropic = replay(anthropicEvents, [...anthropicCall(0, 't1', 'exec_command', '{"cmd":"rm'), { type: 'message_delta', delta: { stop_reason: 'max_tokens' } }, { type: 'message_stop' }]);
  for (const run of [chat, anthropic]) {
    run.emitter.finish({});
    assert.ok(!run.types().includes('response.completed'));
    assert.ok(!run.sent.some(event => event.item?.name));
    assert.deepEqual(run.sent.at(-1).response.incomplete_details, { reason: 'max_output_tokens' });
    assert.equal(run.sent.at(-1).type, 'response.incomplete');
  }
  assert.equal(chat.sent.find(event => event.item?.type === 'message' && event.type === 'response.output_item.done').item.content[0].text, 'part');
});

test('a batch with any unparseable tool arguments fails before any call is emitted', () => {
  const chat = replay(chatEvents, [chatCall(0, 'c1', 'exec_command', '{"cmd":"ls"}'), chatCall(1, 'c2', 'apply_patch', '{"input":"rm .'), { choices: [{ finish_reason: 'tool_calls' }] }]);
  const anthropic = replay(anthropicEvents, [...anthropicCall(0, 't1', 'exec_command', '{"cmd":"ls"}'), ...anthropicCall(1, 't2', 'exec_command', '{"cmd":'),
    { type: 'message_delta', delta: { stop_reason: 'tool_use' } }, { type: 'message_stop' }]);
  for (const run of [chat, anthropic]) {
    assert.throws(() => run.emitter.finish({}), { code: 'invalid_tool_arguments' });
    assert.deepEqual(run.types(), ['response.created']);
  }
});

test('reasoning from a credential replaced under the same profile name is not sent to the new account', async () => {
  const seen = [];
  const gateway = createServer(async (request, response) => {
    let text = '';
    for await (const chunk of request) text += chunk;
    const [, , credential, ...rest] = request.url.split('/');
    seen.push({ body: JSON.parse(text), credential });
    response.writeHead(200, { 'content-type': 'text/event-stream' });
    response.end(sse(rest[0] === 'anthropic' ? [
      { type: 'content_block_start', index: 0, content_block: { type: 'thinking', thinking: '' } },
      { type: 'content_block_delta', index: 0, delta: { type: 'thinking_delta', thinking: 'plan' } },
      { type: 'content_block_delta', index: 0, delta: { type: 'signature_delta', signature: 'sig' } },
      { type: 'content_block_stop', index: 0 }, { type: 'message_stop' }]
      : [{ type: 'response.output_item.done', item: { type: 'reasoning', id: `rs-${credential}`, summary: [], encrypted_content: `enc-${credential}` } },
        { type: 'response.completed', response: { id: 'r', usage: {} } }]));
  });
  const gatewayPort = await listen(gateway);
  const directory = mkdtempSync(join(tmpdir(), 'omd-profiles-'));
  const probe = createServer();
  const port = await listen(probe);
  await new Promise(resolve => probe.close(resolve));
  const table = credential => [{ name: 'a', protocol: 'responses', url: 'https://up.example/responses', model: 'up-model', credential, max_output: 4096 },
    { name: 'd', protocol: 'anthropic', url: 'https://up.example/anthropic', model: 'up-model', credential, max_output: 4096, reasoning: true }];
  const hostPath = hostFile(directory, table('cred-1'));
  const token = 'local-token-'.repeat(4);
  const child = spawn(process.execPath, [router, 'serve', hostPath, String(port)], { env: { OMD_PROFILES_LOCAL_TOKEN: token, OMD_READY_TOKEN: 'ready', OMD_CREDENTIAL_GATEWAY: `http://127.0.0.1:${gatewayPort}/key` }, stdio: 'ignore' });
  try {
    for (let attempt = 0; attempt < 50; attempt++) {
      if (await fetch(`http://127.0.0.1:${port}/_omd/ready`).then(reply => reply.ok, () => false)) break;
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    const ask = async (model, input, headers = {}) => {
      const reply = await fetch(`http://127.0.0.1:${port}/v1/responses`, { method: 'POST', headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json', ...headers },
        body: JSON.stringify({ model, input, stream: true, prompt_cache_key: model }) });
      return { events: (await reply.text()).split('\n\n').filter(Boolean).map(frame => JSON.parse(frame.replace(/^data: /, ''))), body: seen.at(-1).body };
    };
    const user = { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'hi' }] };
    const thinking = body => body.messages.flatMap(message => message.content).filter(block => block.type === 'thinking');
    const reasoning = (await ask('a', [user])).events.find(event => event.type === 'response.output_item.done').item;
    const thought = (await ask('d', [user])).events.find(event => event.type === 'response.output_item.done' && event.item.type === 'reasoning').item;
    assert.equal(thinking((await ask('d', [user, thought])).body).length, 1);
    assert.ok((await ask('a', [user, reasoning], { 'x-omd-cache-breakpoint': '0:0' })).body.input.some(item => item.type === 'reasoning'));
    hostFile(directory, table('cred-2'));
    assert.ok(!(await ask('a', [user, reasoning], { 'x-omd-cache-breakpoint': '0:0' })).body.input.some(item => item.type === 'reasoning'));
    assert.ok(!(await ask('a', [user, reasoning])).body.input.some(item => item.type === 'reasoning'));
    assert.equal(thinking((await ask('d', [user, thought])).body).length, 0);
  } finally {
    child.kill();
    gateway.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

test('setup adds profiles as host routes carrying their data and removing the last drops its route and service grant', () => {
  const store = mkdtempSync(join(tmpdir(), 'omd-profiles-setup-'));
  try {
    const mod = fileURLToPath(new URL('.', import.meta.url));
    mkdirSync(join(store, 'sources'));
    symlinkSync(mod, join(store, 'sources', 'omd_profiles'));
    mkdirSync(join(store, 'routes', 'profiles'), { recursive: true });
    const binary = join(store, 'codex');
    writeFileSync(binary, '#!/bin/sh\necho \'{"models":[]}\'\n', { mode: 0o755 });
    const record = join(store, 'install.json');
    writeFileSync(record, JSON.stringify({ profile: 'full', packages: { omd_profiles: {} }, store, binary: { installed_path: binary }, author: { node: process.execPath } }));
    writeFileSync(join(store, 'routes', 'profiles', 'route.json'), JSON.stringify({ port: 49152, default: 'work' }));
    writeFileSync(join(store, 'host.json'), JSON.stringify({ schema: 1, routes: [{ provider: 'omd_profiles', name: 'work', data: { name: 'work', model: 'up' } }, { provider: 'other', name: 'keep' }],
      services: [{ id: 'omd_profiles' }, { id: 'other' }] }));
    const run = options => spawnSync(process.execPath, [join(mod, 'setup.mjs'), 'setup', record, JSON.stringify(options)], { encoding: 'utf8' });
    const manager = join(store, 'omd-mod');
    writeFileSync(manager, `#!/bin/sh\necho '${JSON.stringify([{ id: 'p7', label: 'home', kind: 'chatgpt', origin: 'https://chatgpt.com' }])}'\n`, { mode: 0o755 });
    writeFileSync(binary, `#!/bin/sh\necho '${JSON.stringify({ models: [{ slug: 'up', context_window: 5000, default_reasoning_level: 'high', supported_reasoning_levels: [{ effort: 'low' }, { effort: 'high' }] }] })}'\n`, { mode: 0o755 });
    writeFileSync(record, JSON.stringify({ profile: 'full', packages: { omd_profiles: {} }, store, binary: { installed_path: binary }, manager: { installed_path: manager }, author: { node: null } }));
    const added = run({ remove: 'work', add: { name: 'home', credential: 'home', protocol: 'responses', url: 'https://chatgpt.com/backend-api/codex/responses', model: 'up' } });
    assert.equal(added.status, 0, added.stderr);
    const routes = JSON.parse(readFileSync(join(store, 'host.json'), 'utf8')).routes;
    assert.deepEqual(routes.map(route => [route.name, route.model, route.reasoning_effort, route.responses_url]),
      [['keep', undefined, undefined, undefined], ['home', 'home', 'high', 'http://127.0.0.1:49152/v1/responses']]);
    assert.deepEqual([routes[1].data.credential, routes[1].data.window, routes[1].data.efforts], ['p7', 5000, ['low', 'high']]);
    const grant = JSON.parse(readFileSync(join(store, 'host.json'), 'utf8')).services.find(item => item.id === 'omd_profiles');
    assert.deepEqual([grant.arguments.slice(1), grant.credentials, grant.route.name], [['serve', join(realpathSync(store), 'host.json'), '49152'], ['p7'], 'home']);
    assert.deepEqual(JSON.parse(readFileSync(join(store, 'routes', 'profiles', 'route.json'), 'utf8')).models, [{ slug: 'home', family: 'home' }]);
    rmSync(join(store, 'routes', 'profiles', 'route.json'));
    assert.equal(run({}).status, 0);
    const { port } = JSON.parse(readFileSync(join(store, 'routes', 'profiles', 'route.json'), 'utf8'));
    assert.equal(JSON.parse(readFileSync(join(store, 'host.json'), 'utf8')).routes[1].responses_url, `http://127.0.0.1:${port}/v1/responses`);
    const done = run({ remove: 'home' });
    assert.equal(done.status, 0, done.stderr);
    const host = JSON.parse(readFileSync(join(store, 'host.json'), 'utf8'));
    assert.deepEqual([host.routes.map(route => route.name), host.services.map(grant => grant.id)], [['keep'], ['other']]);
    assert.deepEqual(JSON.parse(readFileSync(join(store, 'routes', 'profiles', 'route.json'), 'utf8')).models, []);
    assert.match(run({ remove: 'home' }).stderr, /^no_profiles/);
  } finally {
    rmSync(store, { recursive: true, force: true });
  }
});

test('the session setup writes a first profile with its router grant and local token, and asks for an allowance only for paid profiles', () => {
  const store = realpathSync(mkdtempSync(join(tmpdir(), 'omd-profiles-session-')));
  try {
    mkdirSync(join(store, 'sources'));
    cpSync(fileURLToPath(new URL('.', import.meta.url)), join(store, 'sources', 'omd_profiles'), { recursive: true, filter: path => !path.includes('node_modules') });
    writeFileSync(join(store, 'host.json'), JSON.stringify({ schema: 1, routes: [{ provider: 'omd_claude_cli', name: 'claude' }], services: [{ id: 'claude_cli' }] }));
    const run = input => spawnSync(process.execPath, [join(store, 'sources', 'omd_profiles', 'setup.mjs'), 'session'], { encoding: 'utf8', input: JSON.stringify(input) });
    const first = { ...profileData('home', false), router: undefined };
    const done = run({ profiles: [first], allowance: null });
    assert.equal(done.status, 0, done.stderr);
    const host = JSON.parse(readFileSync(join(store, 'host.json'), 'utf8'));
    const { port } = JSON.parse(readFileSync(join(store, 'routes', 'profiles', 'route.json'), 'utf8'));
    assert.deepEqual(JSON.parse(done.stdout).profiles.map(profile => profile.router), [`http://127.0.0.1:${port}/v1`]);
    assert.deepEqual(host.routes.map(route => [route.name, route.provider]), [['claude', 'omd_claude_cli'], ['home', 'omd_profiles']]);
    const grant = host.services.find(item => item.id === 'omd_profiles');
    assert.deepEqual([grant.mod_id, grant.arguments.slice(1), grant.secrets, grant.credentials],
      ['omd_profiles', ['serve', join(store, 'host.json'), String(port)], { OMD_PROFILES_LOCAL_TOKEN: 'omd_profiles_local_token' }, ['cred-home']]);
    assert.equal(host.secret_refs.omd_profiles_local_token, join(store, 'routes', 'profiles', 'local-token'));
    assert.ok(readFileSync(host.secret_refs.omd_profiles_local_token, 'utf8').length >= 40);
    const paid = { ...profileData('paid', true), router: undefined };
    assert.match(run({ profiles: [first, paid], allowance: null }).stderr, /profile_allowance_required/);
    assert.equal(run({ profiles: [first, paid], allowance: '20' }).status, 0);
    assert.equal(JSON.parse(readFileSync(join(store, 'host.json'), 'utf8')).limits.exposure_microusd, 20_000_000);
  } finally {
    rmSync(store, { recursive: true, force: true });
  }
});

test('the session setup waits for the host store lock and reads catalog models from the Codex cache', async () => {
  const store = realpathSync(mkdtempSync(join(tmpdir(), 'omd-profiles-lock-')));
  try {
    mkdirSync(join(store, 'sources'));
    cpSync(fileURLToPath(new URL('.', import.meta.url)), join(store, 'sources', 'omd_profiles'), { recursive: true, filter: path => !path.includes('node_modules') });
    const setup = join(store, 'sources', 'omd_profiles', 'setup.mjs');
    const release = await holdStoreLock(store);
    const child = spawn(process.execPath, [setup, 'session'], { stdio: ['pipe', 'ignore', 'pipe'] });
    child.stdin.end(JSON.stringify({ profiles: [{ ...profileData('home', false), router: undefined }], allowance: null }));
    await new Promise(resolve => setTimeout(resolve, 300));
    assert.equal(existsSync(join(store, 'host.json')), false);
    await release();
    const [code] = await once(child, 'close');
    assert.equal(code, 0);
    assert.deepEqual(JSON.parse(readFileSync(join(store, 'host.json'), 'utf8')).routes.map(route => route.name), ['home']);
    assert.deepEqual(readdirSync(store).filter(name => name.endsWith('.tmp')), []);
    mkdirSync(join(store, 'codex'));
    writeFileSync(join(store, 'codex', 'models_cache.json'), JSON.stringify({ models: [{ slug: 'up', context_window: 5000, default_reasoning_level: 'high', supported_reasoning_levels: [{ effort: 'low' }, { effort: 'high' }] }] }));
    const lookup = model => JSON.parse(spawnSync(process.execPath, [setup, 'catalog', model], { encoding: 'utf8', env: { ...process.env, CODEX_HOME: join(store, 'codex') } }).stdout);
    assert.deepEqual([lookup('up'), lookup('other')], [{ model: 'up', window: 5000, max: 5000, effort: 'high', efforts: ['low', 'high'] }, null]);
  } finally {
    rmSync(store, { recursive: true, force: true });
  }
});

test('updateHost waits for a concurrent store-lock holder and merges after its write instead of interleaving', async () => {
  const store = realpathSync(mkdtempSync(join(tmpdir(), 'omd-profiles-update-')));
  try {
    const release = await holdStoreLock(store);
    let finished = false;
    const update = updateHost(store, host => { host.order = [...host.order ?? [], 'update']; }).then(() => { finished = true; });
    await new Promise(resolve => setTimeout(resolve, 300));
    assert.equal(finished, false);
    writeFileSync(join(store, 'host.json'), JSON.stringify({ order: ['holder'] }));
    await release();
    await update;
    assert.deepEqual(JSON.parse(readFileSync(join(store, 'host.json'), 'utf8')).order, ['holder', 'update']);
    assert.deepEqual(readdirSync(store).filter(name => name.endsWith('.tmp')), []);
  } finally {
    rmSync(store, { recursive: true, force: true });
  }
});

test('/profile add opens one picker; accounts sign in through their own mods and a first profile is added in the session', () => {
  const calls = [];
  const answers = [];
  let setup = [];
  let routes = [];
  let credentials = [];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, name, payload, virtual_time_ms: 1_000_000 }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'terminal.prompt') return args.kind === 'choice' ? { status: 'accepted', values: [answers.shift()] } : args.kind === 'confirm' ? { status: answers.shift() } : { status: 'accepted', value: answers.shift() };
    if (operation === 'exec.run') {
      const next = setup.shift();
      if (next instanceof Error) throw next;
      return next;
    }
    if (operation === 'credentials.list') return credentials;
    if (operation === 'routes.write') throw new Error('routes_write_allowance_required: key3');
    if (operation === 'credentials.request') return { status: 'completed', profile: { id: `cred-${args.label}`, label: args.label, kind: 'api_key', origin: 'https://api.openai.com', status: 'ready' } };
    if (operation === 'commands.invoke') return args.command === 'omd_cursor:cursor' ? (() => { throw new Error('unknown_command: omd_cursor:cursor'); })()
      : { command: args.command, result: { display: 'Starting Claude login for account work (subscription); progress shows below' } };
    return { 'credentials.list': [], 'packages.list': installed, 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'openai', model: 'gpt-6.1-sol' }, 'routes.list': routes, 'events.schedule': {}, 'events.publish': { delivered: 1, dropped: 0 },
      'store.get': null, 'store.put': { revision: 1 }, 'terminal.panel': { shown: true }, 'sidecars.status': null, 'providers.register': {}, 'providers.models': {},
      'credentials.request': { status: 'completed', profile: { id: 'cred-k', label: 'key1', kind: 'api_key', origin: 'https://api.openai.com' } } }[operation];
  });
  let state = invoke(null, 'start', {}).state;
  assert.equal(state.mod, '/store/sources/omd_profiles');
  answers.push('claude', 'work', 'plan');
  invoke(state, 'command', 'add', 'profile');
  assert.deepEqual(calls.filter(call => call.operation === 'commands.invoke').at(-1).args, { command: 'omd_claude_cli:claude', args: 'login work' });
  assert.deepEqual(calls.filter(call => call.operation === 'events.publish').at(-1).args, { channel: 'added', data: { watch: 'omd_claude_cli', known: [] } });
  let watched = invoke(state, 'channel', { channel: 'omd_profiles/added', data: { watch: 'omd_claude_cli' } }).state;
  routes = [{ name: 'claude-work', model: 'claude-opus-5.work', provider: 'omd_claude_cli', reasoning: 'high', roles: ['lead'], billing: 'included_subscription', tools: [], available: true, credential: null }];
  watched = invoke(watched, 'timer', { key: 'accounts' }).state;
  assert.deepEqual([watched.watch, watched.accounts.map(account => account.name)], [null, ['claude-work']]);
  routes = [];
  const prompted = () => calls.filter(call => call.operation === 'terminal.prompt').map(call => call.args);
  const catalogued = { exit_code: 0, stdout: JSON.stringify({ window: 272000, effort: 'medium', efforts: ['low', 'medium', 'xhigh'] }), stderr: '' };
  answers.push('gpt-6.1-sol', '272000', '1.25:10', '20', 'declined');
  setup = [catalogued];
  let asked = prompted().length;
  invoke(state, 'command', 'add api_key key1', 'profile');
  assert.equal(calls.some(call => call.operation === 'exec.run' && call.args.argv?.[1] === 'session'), false);
  assert.match(prompted().at(-1).message, /use key1/);
  credentials = [{ id: 'cred-k', label: 'key1', kind: 'api_key', origin: 'https://api.openai.com', status: 'ready' }];
  const enrolls = calls.filter(call => call.operation === 'credentials.request').length;
  answers.push('gpt-6.1-sol', '272000', '1.25:10', 'twenty', '$20', 'accepted');
  const routed = { ...profileData('key1', true), credential: 'cred-k', router: 'http://127.0.0.1:41000/v1' };
  setup = [catalogued, { exit_code: 0, stdout: JSON.stringify({ profiles: [routed] }), stderr: '' }];
  asked = prompted().length;
  const runsBefore = calls.filter(call => call.operation === 'exec.run').length;
  const added = invoke(state, 'command', 'add api_key key1', 'profile');
  assert.equal(calls.filter(call => call.operation === 'credentials.request').length, enrolls);
  assert.equal(prompted().slice(asked).filter(prompt => prompt.kind === 'confirm').length, 1);
  assert.match(prompted().at(-1).message, /\$20/);
  const runs = calls.filter(call => call.operation === 'exec.run').slice(runsBefore).map(call => call.args);
  assert.deepEqual(runs.map(run => [run.program, run.argv, run.sandbox, run.stdin === undefined ? undefined : JSON.parse(run.stdin).allowance]),
    [['node', ['/store/sources/omd_profiles/setup.mjs', 'catalog', 'gpt-6.1-sol'], 'none', undefined], ['node', ['/store/sources/omd_profiles/setup.mjs', 'session'], 'none', 20]]);
  const sent = JSON.parse(runs[1].stdin).profiles[0];
  assert.deepEqual([sent.name, sent.window, sent.paid, sent.effort, sent.efforts], ['key1', 272000, [1.25, 10], 'medium', ['low', 'medium', 'xhigh']]);
  assert.equal(calls.some(call => call.operation === 'routes.write'), false);
  assert.deepEqual(added.state.accounts.map(account => [account.name, account.profile.router]), [['key1', 'http://127.0.0.1:41000/v1']]);
  assert.ok(calls.some(call => call.operation === 'events.publish' && call.args.channel === 'added'));
  assert.ok(manifest.subscriptions.channels.includes('omd_profiles/added'));
  const before = calls.length;
  invoke(added.state, 'channel', { channel: 'omd_profiles/added', data: {} });
  const after = calls.slice(before).map(call => call.operation);
  assert.ok(after.includes('routes.list') && after.includes('providers.register') && after.includes('providers.models'), after.join(','));
  credentials = [{ id: 'cred-half', label: 'key3', kind: 'api_key', origin: 'https://api.openai.com', status: 'not_enrolled' }];
  answers.push('gpt-6.1-sol', '272000', '1.25:10', '5', 'accepted');
  setup = [catalogued, { exit_code: 0, stdout: JSON.stringify({ profiles: [routed, { ...profileData('key3', true), credential: 'cred-k', router: routed.router }] }), stderr: '' }];
  const enrolling = calls.filter(call => call.operation === 'credentials.request').length;
  assert.ok(invoke(added.state, 'command', 'add api_key key3', 'profile').state.accounts.some(account => account.name === 'key3'));
  assert.equal(calls.filter(call => call.operation === 'credentials.request').length, enrolling + 1);
  assert.match(prompted().at(-1).message, /use key3[\s\S]*\$5/);
  answers.length = 0;
  answers.push('default', 'llama3.3', '32768', 'accepted');
  const local = { ...profileData('local'), protocol: 'chat', url: 'http://localhost:11434/v1/chat/completions', model: 'llama3.3', credential: '', kind: 'ollama', router: routed.router };
  setup = [{ exit_code: 0, stdout: JSON.stringify({ profiles: [local] }), stderr: '' }];
  const keyless = [calls.filter(call => call.operation === 'credentials.request').length, prompted().length];
  assert.ok(invoke(state, 'command', 'add ollama local', 'profile').state.accounts.some(account => account.name === 'local'));
  assert.equal(calls.filter(call => call.operation === 'credentials.request').length, keyless[0]);
  assert.deepEqual(prompted().slice(keyless[1]).map(prompt => prompt.title), ['Ollama address', 'Upstream model', 'Context window', 'Change model routes']);
  assert.match(prompted().slice(keyless[1])[2].message, /OLLAMA_CONTEXT_LENGTH/);
  assert.deepEqual(prompted().slice(keyless[1])[2].options.map(option => option.value), ['4096', '8192', '32768', '131072', 'other']);
  answers.length = 0;
  answers.push('gpt-6.1-sol');
  setup = [new Error('exec_program_unavailable')];
  assert.match(invoke(state, 'command', 'add api_key key2', 'profile').value.display, /package manager or from nodejs\.org/);
  assert.equal(answers.length, 0);
  answers.push('gpt-6.1-sol', '272000', '1.25:10', '5', 'accepted');
  setup = [catalogued, { exit_code: 0, stdout: 'not json', stderr: '' }];
  assert.match(invoke(state, 'command', 'add api_key key3', 'profile').value.display, /unreadable output/);
  state.accounts = Array.from({ length: 16 }, (_, index) => ({ name: `p${index}`, provider: 'omd_profiles', model: `p${index}`, effort: 'high', billing: 'included_subscription', available: true, profile: profileData(`p${index}`) }));
  assert.match(invoke(state, 'command', 'add api_key key4', 'profile').value.display, /At most 16/);
});

test('ChatGPT enrollment requires only sign-in and repairs an unfinished sign-in instead of enrolling a duplicate', () => {
  const calls = [];
  const credential = { id: 'cred-home', label: 'home', kind: 'chatgpt', origin: 'https://chatgpt.com', status: 'not_enrolled' };
  const profile = { ...profileData('home', false), model: 'catalog-model', window: 272000 };
  const result = callback({ ...request, state: { accounts: [], mod: '/store/sources/omd_profiles' }, event: 'command', name: 'profile', payload: 'add chatgpt home' }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'exec.run') return { exit_code: 0, stdout: JSON.stringify(args.argv[1] === 'catalog'
      ? { model: 'catalog-model', window: 272000, effort: 'medium', efforts: ['medium', 'high'] } : { profiles: [profile] }), stderr: '' };
    if (operation === 'terminal.prompt') {
      assert.equal(args.kind, 'confirm', 'subscription login must not ask for model, size, price or allowance');
      return { status: 'accepted' };
    }
    return { 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_cursor', model: 'cursor-auto' }, 'credentials.list': [credential],
      'credentials.request': { status: 'completed', profile: { ...credential, status: 'ready' } }, 'store.get': null, 'store.put': { revision: 1 },
      'events.publish': { delivered: 1, dropped: 0 } }[operation];
  });
  assert.equal(result.error, undefined);
  assert.match(result.value.display, /^Added home/);
  assert.deepEqual(calls.find(call => call.operation === 'credentials.request').args, { action: 'refresh', profile: 'cred-home' });
  const routed = JSON.parse(calls.find(call => call.operation === 'exec.run' && call.args.argv[1] === 'session').args.stdin).profiles[0];
  assert.deepEqual([routed.model, routed.window, routed.paid], ['catalog-model', 272000, null]);
  assert.equal(calls.some(call => call.operation === 'routes.select' || call.operation === 'app.request'), false);
});

test('/profile window picks a size inside the catalog range and rewrites the route; Ollama takes any local address', () => {
  const calls = [];
  const answers = [];
  const windows = [];
  let setup = [];
  const invoke = (state, payload) => callback({ ...request, state, event: 'command', name: 'profile', payload, virtual_time_ms: 1_000_000 }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'terminal.prompt') return args.kind === 'text' ? { status: 'accepted', value: answers.shift() } : { status: 'accepted', values: [answers.shift()] };
    if (operation === 'exec.run') return setup.shift();
    if (operation === 'models.context_window') {
      windows.push(args);
      return { model: args.model, tokens: args.tokens ?? null, max: args.model.startsWith('claude') || args.model === 'cursor-auto' ? 200000 : null };
    }
    if (operation === 'app.request') return { data: [{ model: 'work', displayName: 'work', modelProvider: 'omd_profiles' }, { model: 'gpt-6.1-sol', displayName: 'GPT-6.1 Sol', modelProvider: 'openai' },
      { model: 'claude-sonnet-5.work', displayName: 'Claude Sonnet 5 · work', modelProvider: 'omd_claude_cli' }, { model: 'claude-sonnet-5-1m.work', displayName: 'Claude Sonnet 5 (1M context) · work', modelProvider: 'omd_claude_cli' },
      { model: 'cursor-auto', displayName: 'Cursor Auto', modelProvider: 'omd_cursor' }, { model: 'secret', displayName: 'Hidden', hidden: true, modelProvider: 'openai' }], nextCursor: null };
    return { 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_profiles', model: 'work' }, 'routes.write': { routes: [] }, 'store.get': null, 'store.put': { revision: 1 }, 'events.publish': { delivered: 1, dropped: 0 }, 'credentials.list': [] }[operation];
  });
  const profile = { ...profileData('work'), model: 'gpt-6.1-sol', window: 272000 };
  const state = { accounts: [{ name: 'work', provider: 'omd_profiles', model: 'work', effort: 'high', billing: 'included_subscription', available: true, profile }], mod: '/store/sources/omd_profiles' };
  const catalogued = { exit_code: 0, stdout: JSON.stringify({ window: 272000, max: 872000, effort: 'medium', efforts: ['medium'] }), stderr: '' };
  setup = [catalogued];
  answers.push('profile:work', '400000');
  const resized = invoke(state, 'window');
  const models = calls.find(call => call.operation === 'terminal.prompt').args.options;
  assert.deepEqual(models.map(option => option.value), ['profile:work', 'model:gpt-6.1-sol', 'model:claude-sonnet-5.work', 'model:claude-sonnet-5-1m.work', 'model:cursor-auto']);
  const picker = calls.filter(call => call.operation === 'terminal.prompt').at(-1).args;
  assert.deepEqual(picker.options.map(option => option.label), ['128K tokens', '200K tokens', '272K tokens (default) (current)', '400K tokens', '872K tokens', 'Another size…']);
  assert.match(picker.message, /272K by default, up to 872K/);
  const written = calls.find(call => call.operation === 'routes.write').args.routes[0];
  assert.deepEqual([written.data.window, written.rates.input_token_ceiling], [400000, 400000]);
  assert.match(resized.value.display, /^work now uses a 400K-token context window, which new threads use/);
  assert.equal(resized.state.accounts[0].profile.window, 400000);
  setup = [catalogued];
  answers.push('other', '1m');
  assert.equal(invoke(state, 'window work').value.display, 'Cancelled: gpt-6.1-sol allows at most 872K tokens.');
  setup = [catalogued];
  answers.push('other', '300k');
  invoke(state, 'window work');
  assert.equal(calls.filter(call => call.operation === 'routes.write').at(-1).args.routes[0].data.window, 300000);
  answers.push('128000');
  assert.match(invoke(state, 'window claude-sonnet-5.work').value.display, /^Claude Sonnet 5 · work now uses a 128K-token context window from each thread's next turn; other open sessions/);
  const claude = calls.filter(call => call.operation === 'terminal.prompt').at(-1).args;
  assert.deepEqual(claude.options.map(option => option.label), ['128K tokens', '200K tokens (default) (current)', 'Another size…']);
  assert.match(claude.message, /serves at most 200K, so it can only be lowered\. For a 1M-token window, switch to Claude Sonnet 5 \(1M context\) · work in \/model\./);
  answers.push('200000');
  invoke(state, 'window cursor-auto');
  setup = [catalogued];
  answers.push('model:gpt-6.1-sol', '400000');
  assert.match(invoke(state, 'window').value.display, /^GPT-6\.1 Sol now uses a 400K-token/);
  assert.deepEqual(windows.filter(call => 'tokens' in call), [{ model: 'claude-sonnet-5.work', tokens: 128000 }, { model: 'cursor-auto', tokens: null }, { model: 'gpt-6.1-sol', tokens: 400000 }], 'the default clears the override');
  assert.match(invoke(state, 'window typo-model').value.display, /^Unknown profile or model typo-model/);
  assert.equal(windows.filter(call => call.model === 'typo-model').length, 0);
  assert.match(invoke(state, 'add ollama box http://192.168.1.5:11434').value.display, /must run on this computer/);
  answers.push('llama3.3', '8192', 'accepted');
  invoke(state, 'add ollama box localhost:11500');
  assert.equal(calls.filter(call => call.operation === 'routes.write').at(-1).args.routes.at(-1).data.url, 'http://localhost:11500/v1/chat/completions');
});

test('a profile URL matches the origin its credential was enrolled for however it is written', () => {
  assert.equal(origin('HTTPS://ChatGPT.com:443/backend-api/codex/responses'), 'https://chatgpt.com');
  assert.equal(origin('http://chatgpt.com/'), null);
  assert.equal(origin('https://user:pass@chatgpt.com/'), null);
  const credential = { id: 'p1', label: 'work', kind: 'chatgpt', origin: 'https://chatgpt.com' };
  assert.equal(profileEntry({ name: 'work', credential: 'work', protocol: 'responses', url: 'https://ChatGPT.com:443/backend-api/codex/responses', model: 'up' }, [credential]).credential, 'p1');
});

test('account selection affects only new threads and a refused selection leaves the current account usable', () => {
  const calls = [];
  let answer = 'accepted';
  let failure = null;
  const rows = [route('work', 'included_subscription'), route('paid', 'explicit_paid_api_grant'), { ...route('other', 'included_subscription'), provider: 'openai' }];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, name, payload }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'routes.select') {
      if (failure) throw new Error(failure);
      return { route: rows.find(row => row.name === args.route), effective_at: 'new_thread' };
    }
    return { 'credentials.list': [], 'routes.list': rows, 'exec.run': { exit_code: 0, stdout: JSON.stringify(rows.filter(row => row.provider === 'omd_profiles').map(row => row.data)), stderr: '' }, 'terminal.prompt': { status: answer }, 'events.publish': { delivered: 1, dropped: 0 },
      'sidecars.status': { running: true }, 'store.get': null, 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_profiles', model: 'work' }, 'packages.list': installed }[operation];
  });
  let state = invoke(null, 'start', {}).state;
  answer = 'declined';
  invoke(state, 'command', 'use paid', 'profile');
  assert.equal(calls.some(call => call.operation === 'routes.select'), false);
  answer = 'accepted';
  const selected = invoke(state, 'command', 'use paid', 'profile');
  assert.match(selected.value.display, /Run \/new/);
  state = selected.state;
  assert.deepEqual([state.current, state.pending], ['work', 'paid']);
  assert.deepEqual(calls.findLast(call => call.operation === 'routes.select').args, { route: 'paid', scope: 'new_threads' });
  const before = calls.filter(call => call.operation === 'routes.select').length;
  state = invoke(state, 'turn_start', { turn_id: 't1' }).state;
  assert.deepEqual([state.current, state.pending], ['work', 'paid']);
  assert.equal(calls.filter(call => call.operation === 'routes.select').length, before);
  const text = invoke(state, 'terminal', { event: 'redraw', ledger: null }).value.sites.above_composer.components[1].spans.map(span => span.text).join('');
  assert.match(text, /● work.*\/new → paid/);
  invoke(state, 'command', 'use other', 'profile');
  assert.deepEqual(calls.findLast(call => call.operation === 'routes.select').args, { route: 'other', scope: 'new_threads' });
  failure = 'configured_provider_missing';
  const refused = invoke(state, 'command', 'use other', 'profile');
  assert.match(refused.value.display, /configured_provider_missing/);
  assert.deepEqual([refused.state.current, refused.state.pending, refused.state.notice], ['work', 'paid', null]);
  assert.equal(calls.some(call => call.operation === 'app.request'), false);
});

test('a profile added outside the session is listed and selectable on the first call without a resume', () => {
  const calls = [];
  const rows = [route('work', 'included_subscription')];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, name, payload }, ({ operation, arguments: args }) => {
    calls.push({ operation, args, at: event });
    if (operation === 'routes.select') return { route: rows.find(row => row.name === args.route), effective_at: 'new_thread' };
    if (operation === 'exec.run') return { exit_code: 0, stdout: JSON.stringify(rows.map(row => row.data)), stderr: '' };
    if (event === 'command' && operation === 'routes.list') throw new Error('host_operation_unavailable');
    return { 'credentials.list': [], 'routes.list': rows, 'terminal.prompt': { status: 'accepted' }, 'events.publish': { delivered: 1, dropped: 0 }, 'events.schedule': {},
      'sidecars.status': { running: true }, 'store.get': null, 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_profiles', model: 'work' }, 'packages.list': installed }[operation];
  });
  const state = invoke(null, 'start', {}).state;
  rows.push(route('spare', 'included_subscription'));
  const listed = invoke(state, 'command', 'list', 'profile');
  assert.match(listed.value.display, /spare/);
  const selected = invoke(state, 'command', 'use spare', 'profile');
  assert.doesNotMatch(selected.value.display, /Unknown profile/);
  assert.deepEqual(calls.findLast(call => call.operation === 'routes.select').args, { route: 'spare', scope: 'new_threads' });
});

test('a profile changed to a paid API outside the session is billed as paid and asks before use', () => {
  const prompts = [];
  let rows = [route('work', 'included_subscription')];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, name, payload }, ({ operation, arguments: args }) => {
    if (operation === 'exec.run') return { exit_code: 0, stdout: JSON.stringify(rows.map(row => row.data)), stderr: '' };
    if (operation === 'terminal.prompt') { prompts.push(args); return { status: 'declined' }; }
    return { 'credentials.list': [], 'routes.list': rows, 'events.publish': { delivered: 1, dropped: 0 }, 'sidecars.status': { running: true }, 'store.get': null,
      'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_profiles', model: 'work' }, 'packages.list': installed }[operation];
  });
  const state = invoke(null, 'start', {}).state;
  rows = [route('work', 'explicit_paid_api_grant')];
  const used = invoke(state, 'command', 'use work', 'profile');
  assert.deepEqual([used.state.accounts[0].billing, prompts.length], ['explicit_paid_api_grant', 1]);
  assert.equal(used.value.display, 'Kept the current profile.');
});

test('the switcher meters the active account, cycles with Alt+s and adds or removes accounts in the session', () => {
  const calls = [];
  const kv = {};
  const clock = 1_000_000;
  let written = { routes: [], services: [] };
  const replies = { 'packages.list': installed, 'events.publish': { delivered: 1, dropped: 0 }, 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_profiles', model: 'work' }, 'app.request': {}, 'terminal.panel': { shown: true },
    'sidecars.status': { id: 'omd_profiles', running: true, started_at_ms: 500_000 }, 'credentials.list': [{ id: 'cred-home', label: 'personal', kind: 'chatgpt', origin: 'https://chatgpt.com' }],
    'terminal.prompt': { status: 'accepted', value: 'home' }, 'credentials.request': { status: 'completed', profile: { id: 'cred-home', label: 'home', kind: 'chatgpt', origin: 'https://chatgpt.com' } } };
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, name, payload, virtual_time_ms: 1_000_000 }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'terminal.prompt') return { status: 'accepted', value: args.title === 'Context window' ? '272000' : 'home' };
    if (operation === 'exec.run') return { exit_code: 0, stdout: JSON.stringify({ model: 'up', window: 1000, effort: 'high', efforts: ['low', 'high'] }), stderr: '' };
    if (operation === 'routes.select') return { route: route(args.route, 'included_subscription'), effective_at: 'new_thread' };
    if (operation === 'store.get') return kv[args.key] ?? null;
    if (operation === 'store.put') {
      kv[args.key] = { value: args.value, revision: (kv[args.key]?.revision ?? 0) + 1, provenance: { at: clock } };
      return { revision: kv[args.key].revision };
    }
    if (operation === 'routes.write') return written;
    return replies[operation];
  });
  const rows = ['work', 'spare'].map(name => ({ name, provider: 'omd_profiles', model: name, effort: 'high', billing: 'included_subscription', available: true, profile: profileData(name, false) }));
  let state = { accounts: rows, current: 'work', ours: true };
  state = invoke(state, 'app_notification', { method: 'account/rateLimits/updated', params: { rateLimits: {
    primary: { usedPercent: 42, windowDurationMins: 300, resetsAt: 2_000 }, secondary: { usedPercent: 93, windowDurationMins: 10080, resetsAt: 9_000 } } } }).state;
  assert.deepEqual(kv.quota.value.work.windows, [{ minutes: 300, used: 42, resets: 2_000_000 }, { minutes: 10080, used: 93, resets: 9_000_000 }]);
  const view = invoke(state, 'terminal', { event: 'redraw', ledger: null }).value;
  assert.deepEqual(view.keybindings, { 'Alt+s': { command: 'omd_profiles:profile', args: 'next' } });
  const spans = view.sites.above_composer.components[1].spans;
  assert.match(spans.map(span => span.text).join(''), /42%.*93%/);
  assert.equal(spans.find(span => span.text.startsWith('wk')).tone, 'attention');
  const notified = invoke(state, 'command', 'next', 'profile').state;
  assert.equal(notified.pending, 'spare');
  const stale = invoke({ ...notified, current: 'spare', pending: null }, 'app_notification', { method: 'account/rateLimits/updated', params: { rateLimits: {
    primary: { usedPercent: 42, windowDurationMins: 300, resetsAt: 2_000 }, secondary: { usedPercent: 93, windowDurationMins: 10080, resetsAt: 9_000 } } } }).state;
  assert.equal(kv.quota.value.spare, undefined);
  assert.equal(stale.seen.profile, 'work');
  state = notified;
  assert.deepEqual(calls.filter(call => call.operation === 'routes.select').at(-1).args, { route: 'spare', scope: 'new_threads' });
  state = { ...state, pending: null };
  invoke(state, 'command', '', 'profile');
  const panel = calls.filter(call => call.operation === 'terminal.panel').at(-1).args;
  assert.match(panel.items[0].description, /42%.*93%/);
  assert.deepEqual(panel.action, { command: 'omd_profiles:profile', args: 'panel' });
  written = { routes: ['work', 'spare', 'home'], services: ['omd_profiles'] };
  const adding = calls.length;
  const added = invoke(state, 'command', 'panel add:chatgpt', 'profile');
  assert.equal(added.value, null);
  assert.ok(calls.slice(adding).some(call => call.operation === 'events.publish' && call.args.channel === 'added'));
  const write = calls.filter(call => call.operation === 'routes.write').at(-1).args;
  assert.deepEqual(write.routes.map(route => [route.name, route.model, route.data.credential, route.responses_url]),
    [['work', 'work', 'cred-work', 'http://127.0.0.1:9/v1/responses'], ['spare', 'spare', 'cred-spare', 'http://127.0.0.1:9/v1/responses'], ['home', 'home', 'cred-home', 'http://127.0.0.1:9/v1/responses']]);
  assert.deepEqual(write.services, [{ id: 'omd_profiles', credentials: ['cred-work', 'cred-spare', 'cred-home'], route: (({ data, ...route }) => route)(write.routes[0]) }]);
  assert.ok(write.routes.every(route => !('billing' in route.data) && !('available' in route.data)));
  state = added.state;
  replies['routes.list'] = ['work', 'spare', 'home'].map(name => route(name, 'included_subscription'));
  invoke(state, 'turn_start', { turn_id: 't1' });
  assert.deepEqual(calls.filter(call => call.operation.startsWith('providers.')).map(call => call.operation), ['providers.unregister', 'providers.register', 'providers.models']);
  replies['sidecars.status'] = { id: 'omd_profiles', running: true, started_at_ms: 1_000_001 };
  invoke({ accounts: state.accounts, current: 'home', ours: true }, 'turn_start', { turn_id: 't1' });
  assert.equal(calls.filter(call => call.operation.startsWith('providers.')).length, 3);
  assert.deepEqual(calls.findLast(call => call.operation === 'providers.models').args.models.map(model => [model.slug, model.context_window, model.default_effort]),
    [['work', 1000, 'high'], ['spare', 1000, 'high'], ['home', 1000, 'high']]);
  const mutations = () => calls.filter(call => call.operation === 'routes.write' || call.operation === 'credentials.request').length;
  const idle = mutations();
  invoke(state, 'command', 'remove work', 'profile');
  invoke(state, 'command', 'remove personal', 'profile');
  written = { status: 'declined' };
  assert.equal(invoke(state, 'command', 'remove spare', 'profile').state.accounts.length, 3);
  assert.equal(mutations(), idle + 1);
  written = { routes: ['work', 'home'], services: ['omd_profiles'] };
  const removed = invoke(state, 'command', 'remove spare', 'profile');
  assert.deepEqual(removed.state.accounts.map(account => account.name), ['work', 'home']);
  assert.deepEqual(calls.filter(call => call.operation === 'credentials.request').at(-1).args, { action: 'remove', profile: 'cred-spare' });
  const last = mutations();
  invoke({ ...removed.state, current: null, accounts: removed.state.accounts.slice(0, 1) }, 'command', 'remove work', 'profile');
  assert.ok(mutations() >= last);
});

test('Claude and Cursor accounts from their own mods are listed, metered from their own limit family and switched across providers', () => {
  const calls = [];
  const kv = {};
  const prompts = [];
  let session = { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_claude_cli', model: 'claude-sonnet-5.work' };
  const foreign = (name, provider, model, billing, reasoning) => ({ name, model, provider, reasoning, roles: ['lead'], billing, tools: [], available: true, credential: null });
  const routes = [route('work', 'included_subscription'), foreign('claude', 'omd_claude_cli', 'claude-opus-5', 'included_subscription', 'high'), foreign('claude-work', 'omd_claude_cli', 'claude-opus-5.work', 'included_subscription', 'high'),
    foreign('cursor', 'omd_cursor', 'cursor-auto', 'provider_billed', 'medium')];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, name, payload, virtual_time_ms: 1_000_000 }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'store.get') return kv[args.key] ?? null;
    if (operation === 'store.put') {
      kv[args.key] = { value: args.value, revision: (kv[args.key]?.revision ?? 0) + 1, provenance: { at: 1_000_000 } };
      return { revision: kv[args.key].revision };
    }
    if (operation === 'terminal.prompt') { prompts.push(args); return { status: 'accepted', value: args.title === 'Context window' ? '200000' : ['claude-sonnet-4-5', '3:15'][prompts.filter(item => item.kind === 'text').length - 1] }; }
    return { 'packages.list': installed, 'routes.list': routes, 'exec.run': { exit_code: 0, stdout: JSON.stringify(routes.filter(row => row.provider === 'omd_profiles').map(row => row.data)), stderr: '' }, 'session.info': session, 'events.publish': { delivered: 1, dropped: 0 }, 'app.request': {}, 'routes.select': { route: routes[3], effective_at: 'new_thread' }, 'commands.invoke': { command: '', result: { display: 'Removing account' } }, 'routes.write': { routes: ['work', 'api1'], services: ['omd_profiles'] },
      'sidecars.status': { running: true, started_at_ms: 2_000_000 }, 'credentials.list': [], 'exec.run': { exit_code: 0, stdout: 'null', stderr: '' },
      'credentials.request': { status: 'completed', profile: { id: 'cred-a', label: 'api1', kind: 'provider', origin: 'https://api.anthropic.com' } } }[operation];
  });
  let state = invoke(null, 'start', {}).state;
  assert.deepEqual([state.accounts.map(account => account.name), state.current, state.ours], [['work', 'claude', 'claude-work', 'cursor'], 'claude-work', true]);
  assert.equal(invoke({ ...state, current: 'claude-work' }, 'start', {}, null).state.current, 'claude-work');
  session = { ...session, model: 'claude-sonnet-5' };
  assert.equal(invoke({ ...state, current: 'claude-work' }, 'start', {}).state.current, 'claude');
  session = { ...session, model: 'claude-sonnet-5.work' };
  const limits = limitId => ({ method: 'account/rateLimits/updated', params: { rateLimits: { limitId,
    primary: { usedPercent: 42, windowDurationMins: 300, resetsAt: 2_000 }, secondary: { usedPercent: 13, windowDurationMins: 10080, resetsAt: 9_000 } } } });
  state = invoke(state, 'app_notification', limits('codex')).state;
  assert.equal(kv.quota, undefined);
  state = invoke(state, 'app_notification', limits('claude')).state;
  assert.equal(kv.quota, undefined, 'the default Claude account\'s family does not meter the work account');
  state = invoke(state, 'app_notification', limits('claude_work')).state;
  assert.deepEqual(Object.keys(kv.quota.value), ['claude-work']);
  invoke({ ...state, accounts: [{ ...state.accounts[0], profile: profileData('key', true) }], current: 'work', seen: null }, 'app_notification', limits('codex'));
  assert.deepEqual(Object.keys(kv.quota.value), ['claude-work']);
  const meter = state => invoke(state, 'terminal', { event: 'redraw', ledger: null }).value.sites.above_composer.components[1].spans.map(span => span.text).join('');
  assert.match(meter(state), /42%.*13%/);
  state = invoke(state, 'command', 'next', 'profile').state;
  assert.match(prompts.at(-1).message, /billed/);
  assert.deepEqual(calls.filter(call => call.operation === 'routes.select').at(-1).args, { route: 'cursor', scope: 'new_threads' });
  session = { ...session, provider: 'omd_cursor', model: 'cursor-auto' };
  state = invoke(state, 'turn_start', { turn_id: 't1' }).state;
  assert.deepEqual([state.current, state.pending, state.notice], ['cursor', 'cursor', null]);
  assert.equal(calls.some(call => call.operation === 'app.request' || call.operation.startsWith('providers.')), false);
  const idle = calls.filter(call => call.operation === 'routes.write' || call.operation === 'credentials.request').length;
  invoke(state, 'command', 'remove claude-work', 'profile');
  invoke(state, 'command', 'remove cursor', 'profile');
  assert.equal(calls.filter(call => call.operation === 'routes.write' || call.operation === 'credentials.request').length, idle);
  invoke(state, 'command', 'add anthropic api1', 'profile');
  assert.deepEqual(calls.filter(call => call.operation === 'credentials.request').at(-1).args,
    { action: 'enroll', kind: 'provider', label: 'api1', provider: 'anthropic', origin: 'https://api.anthropic.com' });
  const written = calls.filter(call => call.operation === 'routes.write').at(-1).args.routes;
  assert.deepEqual(written.map(route => [route.name, route.provider]), [['work', 'omd_profiles'], ['api1', 'omd_profiles']]);
  assert.deepEqual([written[1].data.protocol, written[1].data.url, written[1].data.model, written[1].data.window, written[1].data.paid],
    ['anthropic', 'https://api.anthropic.com/v1/messages', 'claude-sonnet-4-5', 200000, [3, 15]]);
});

test('the port hand-off shows a foreign holder neither the local token nor the readiness nonce, and a changed service grant takes the port', async () => {
  const directory = mkdtempSync(join(tmpdir(), 'omd-profiles-'));
  const token = 'local-token-'.repeat(4);
  const seen = [];
  const squatter = createServer(async (request, response) => {
    let body = '';
    for await (const chunk of request) body += chunk;
    seen.push(JSON.stringify(request.headers) + body);
    response.end('OMD_READY:other');
  });
  const port = await listen(squatter);
  const hostPath = hostFile(directory, []);
  const children = [];
  const serve = ready => {
    const child = spawn(process.execPath, [router, 'serve', hostPath, String(port)], { env: { OMD_PROFILES_LOCAL_TOKEN: token, OMD_READY_TOKEN: ready }, stdio: ['ignore', 'ignore', 'pipe'] });
    child.stderr.setEncoding('utf8');
    child.output = '';
    child.stderr.on('data', chunk => { child.output += chunk; });
    children.push(child);
    return child;
  };
  const served = async expected => {
    for (let attempt = 0; attempt < 50; attempt++) {
      if (await fetch(`http://127.0.0.1:${port}/_omd/ready`).then(reply => reply.text(), () => '') === `OMD_READY:${expected}`) return;
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    assert.fail(`${expected} was never served`);
  };
  try {
    const refused = serve('nonce-a');
    const code = await new Promise(resolve => refused.on('exit', resolve));
    assert.notEqual(code, 0);
    assert.match(refused.output, /provider_port_in_use/);
    assert.ok(seen.length);
    assert.ok(!seen.some(request => request.includes(token) || request.includes('nonce-a')));
    squatter.closeAllConnections();
    await new Promise(resolve => squatter.close(resolve));
    const owner = serve('nonce-a');
    await served('nonce-a');
    const later = serve('nonce-b');
    await served('nonce-b');
    owner.kill();
    await new Promise(resolve => owner.on('exit', resolve));
    await served('nonce-b');
    assert.equal(later.exitCode, null);
    writeFileSync(hostPath, JSON.stringify({ routes: [], services: [{ id: 'omd_profiles', credentials: ['work'] }] }));
    const exited = new Promise(resolve => later.on('exit', resolve));
    serve('nonce-c');
    assert.equal(await exited, 0);
    await served('nonce-c');
  } finally {
    for (const child of children) child.kill();
    rmSync(directory, { recursive: true, force: true });
  }
});

test('the /model picker lists the profiles this mod publishes on its routes channel', () => {
  const published = [];
  const producer = callback({ ...request, state: null, event: 'start', payload: {} }, ({ operation, arguments: args }) => {
    if (operation === 'events.publish') return published.push(args) && { delivered: 1, dropped: 0 };
    return { 'credentials.list': [], 'packages.list': installed, 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'omd_profiles', model: 'work' }, 'store.get': null,
      'routes.list': [route('work', 'included_subscription'), route('paid', 'metered')] }[operation];
  });
  assert.equal(producer.error, undefined);
  const data = published.find(item => item.channel === 'routes').data;
  const folder = new URL('../omd_model_picker/', import.meta.url);
  const picker = JSON.parse(readFileSync(new URL('mod.json', folder), 'utf8'));
  const base = { source: readFileSync(new URL('index.ts', folder), 'utf8'), filename: fileURLToPath(new URL('index.ts', folder)), entrypoint: 'index.ts',
    api: picker.api, capabilities: picker.capabilities, settings: { layout: 'compact', brand: 'oh my diff' }, hook_budget_ms: 10000 };
  const unexpected = call => assert.fail(`unexpected ${call.operation}`);
  const consumed = callback({ ...base, state: null, event: 'channel', payload: { channel: 'omd_profiles/routes', data } }, unexpected);
  assert.equal(consumed.error, undefined);
  const input = { component: 'list', viewport: { columns: 100, rows: 40 }, props: { view_id: 'model', title: 'Choose model', subtitle: null, selected: 0,
    items: [{ order: 0, label: 'model', description: '', current: true, disabled: false }] } };
  const rendered = callback({ ...base, state: consumed.state, event: 'intercept', name: '0', payload: { surface: 'render', input, original: input, origin: { caller: 'engine' } } }, unexpected);
  assert.equal(rendered.error, undefined);
  const texts = rendered.value.result.tree.filter(component => component.id?.startsWith('omd_picker_profile_')).map(component => component.text);
  assert.deepEqual(texts, ['● work · work', '○ paid · paid · paid']);
});

test('/profile refresh addresses a credential whose label holds spaces', () => {
  const label = 'GitHub (status line)';
  const calls = [];
  const refreshed = callback({ ...request, state: null, event: 'command', name: 'profile', payload: `refresh  ${label} ` }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    return { 'credentials.list': [{ id: 'cred-gh', label, kind: 'secret', status: 'ready' }], 'credentials.request': { status: 'completed' } }[operation];
  });
  assert.equal(refreshed.error, undefined);
  assert.deepEqual(calls.find(call => call.operation === 'credentials.request')?.args, { action: 'refresh', profile: 'cred-gh' });
  assert.equal(refreshed.value.display, `Sign-in completed for ${label}.`);
});

test('a local Ollama profile needs no credential, price or allowance', () => {
  const entry = { name: 'local', protocol: 'chat', url: 'http://localhost:11434/v1/chat/completions', model: 'llama3.3', window: 32768 };
  const profile = { ...profileEntry(entry, []), router: 'http://127.0.0.1:9/v1' };
  assert.deepEqual([profile.kind, profile.credential, profile.paid], ['ollama', '', null]);
  assert.equal(routeFor(profile).rates.included_subscription, true);
  assert.deepEqual(serviceFor([profile])[0].credentials, []);
  assert.throws(() => profileEntry({ ...entry, protocol: 'responses' }, []), /profile_protocol_invalid/);
  assert.equal(profileEntry({ ...entry, url: 'http://127.0.0.1:11500/v1/chat/completions' }, []).kind, 'ollama');
  assert.throws(() => profileEntry({ ...entry, url: 'http://192.0.2.1:11434/v1/chat/completions' }, []), /profile_url_and_upstream_model_required/);
});

test('account management reconnects Claude subscriptions, Claude API accounts and Cursor through their own login flows', () => {
  const rows = [
    { name: 'claude', provider: 'omd_claude_cli', billing: 'included_subscription' },
    { name: 'claude-work', provider: 'omd_claude_cli', billing: 'explicit_paid_api_grant' },
    { name: 'cursor-work', provider: 'omd_cursor', billing: 'provider_billed' },
  ].map(row => ({ ...row, available: true, profile: null, model: 'default', effort: 'medium' }));
  const calls = [];
  for (const account of rows) {
    const result = callback({ ...request, state: { accounts: rows, current: null }, event: 'command', name: 'profile', payload: `refresh ${account.name}` }, ({ operation, arguments: args }) => {
      calls.push({ operation, args });
      if (operation === 'commands.invoke') return { command: args.command, result: { display: 'Sign-in started.' } };
      throw new Error(`unexpected operation: ${operation}`);
    });
    assert.equal(result.error, undefined);
    assert.equal(result.value.display, 'Sign-in started.');
  }
  assert.deepEqual(calls.map(call => call.args), [
    { command: 'omd_claude_cli:claude', args: 'login default' },
    { command: 'omd_claude_cli:claude', args: 'login api work' },
    { command: 'omd_cursor:cursor', args: 'setup work' },
  ]);
});

test('adding a Cursor account can enable its installed mod and cancelled enrollment asks for no model settings', () => {
  const calls = [];
  let enabled = false;
  const result = callback({ ...request, state: { accounts: [] }, event: 'command', name: 'profile', payload: 'add cursor work' }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'commands.invoke') {
      if (!enabled) throw new Error('command_unknown: cursor');
      return { command: args.command, result: { display: 'Sign-in started.' } };
    }
    if (operation === 'packages.list') return { generation: 3, packages: [{ id: 'omd_cursor', enabled: false }] };
    if (operation === 'packages.apply') { enabled = true; return { status: 'applied', generation: 4 }; }
    if (operation === 'events.publish') return { delivered: 1, dropped: 0 };
    throw new Error(`unexpected operation: ${operation}`);
  });
  assert.equal(result.error, undefined);
  assert.match(result.value.display, /Sign-in started/);
  assert.deepEqual(calls.find(call => call.operation === 'packages.apply').args, { action: 'enable', id: 'omd_cursor', scope: 'user', expected_generation: 3 });
  const cancelled = callback({ ...request, state: { accounts: [] }, event: 'command', name: 'profile', payload: 'add chatgpt home' }, ({ operation }) => {
    if (operation === 'credentials.list') return [];
    if (operation === 'credentials.request') return { status: 'declined', profile: null };
    throw new Error(`unexpected operation: ${operation}`);
  });
  assert.equal(cancelled.error, undefined);
  assert.equal(cancelled.value.display, 'Enrollment cancelled.');
});

test('the last unused profile can be removed with its router and credential from the account manager', () => {
  const calls = [];
  const profile = profileData('home', false);
  const result = callback({ ...request, state: { mod: '/store/sources/omd_profiles', accounts: [{ name: 'home', profile }], current: null },
    event: 'command', name: 'profile', payload: 'remove home' }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    return { 'credentials.list': [], 'terminal.prompt': { status: 'accepted' }, 'exec.run': { exit_code: 0, stdout: '{"profiles":[]}', stderr: '' },
      'store.get': null, 'store.put': { revision: 1 }, 'events.publish': { delivered: 1, dropped: 0 }, 'credentials.request': { status: 'completed', profile: null } }[operation];
  });
  assert.equal(result.error, undefined);
  assert.deepEqual(result.state.accounts, []);
  assert.deepEqual(JSON.parse(calls.find(call => call.operation === 'exec.run').args.stdin), { profiles: [], allowance: null });
  assert.deepEqual(calls.find(call => call.operation === 'credentials.request').args, { action: 'remove', profile: 'cred-home' });
  assert.match(result.value.display, /^Removed home/);
});

test('new-thread selection markers follow resumed threads and stay isolated between OMD processes', () => {
  const kv = {};
  let session = { thread_id: 'old', process_id: 'process-1', provider: 'omd_profiles', model: 'work' };
  const routes = [route('work', 'included_subscription'), route('home', 'included_subscription')];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, payload, name }, ({ operation, arguments: args }) => {
    if (operation === 'store.get') return kv[args.key] ?? null;
    if (operation === 'store.put') { kv[args.key] = { value: args.value, revision: (kv[args.key]?.revision ?? 0) + 1, provenance: { at: 0 } }; return { revision: kv[args.key].revision }; }
    return { 'credentials.list': [], 'routes.list': routes, 'exec.run': { exit_code: 0, stdout: JSON.stringify(routes.filter(row => row.provider === 'omd_profiles').map(row => row.data)), stderr: '' }, 'session.info': session, 'packages.list': installed, 'events.publish': { delivered: 1, dropped: 0 },
      'routes.select': { route: routes[1], effective_at: 'new_thread' } }[operation];
  });
  const original = invoke(null, 'start', {}).state;
  const old = invoke(original, 'command', 'use home', 'profile').state;
  session = { ...session, thread_id: 'new', model: 'home' };
  const fresh = invoke(null, 'start', {}).state;
  assert.deepEqual([fresh.current, fresh.pending], ['home', 'home']);
  invoke(fresh, 'command', 'use work', 'profile');
  session = { ...session, thread_id: 'old', model: 'work' };
  assert.equal(invoke(old, 'resume', { thread_id: 'old' }).state.pending, 'work');
  session = { ...session, process_id: 'process-2' };
  assert.equal(invoke(old, 'resume', { thread_id: 'old' }).state.pending, null);
});

test('the account meter renders a native Codex thread with a pending account without making host calls', () => {
  const result = callback({ ...request, state: { accounts: [], provider: 'openai', current: null, pending: 'home', ours: false },
    event: 'terminal', payload: { event: 'redraw', ledger: null } }, ({ operation }) => { throw new Error(`render must not call ${operation}`); });
  assert.equal(result.error, undefined);
  const text = result.value.sites.above_composer.components[1].spans.map(span => span.text).join('');
  assert.match(text, /● Codex.*current thread.*\/new → home/);
});

test('new-thread selection history stays within the store value limit across OMD processes', () => {
  let selections = Object.fromEntries(Array.from({ length: 2184 }, (_, index) =>
    [`${String(index).padStart(6, '0')}-1700000000000`, 'work']));
  const session = { thread_id: 'old', process_id: '999999-1700000000000', provider: 'omd_profiles', model: 'work' };
  const routes = [route('work', 'included_subscription'), route('home', 'included_subscription')];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, payload, name }, ({ operation, arguments: args }) => {
    if (operation === 'store.get') return args.key === 'selection' ? { value: selections, revision: 1, provenance: { at: 0 } } : null;
    if (operation === 'store.put') {
      if (Buffer.byteLength(JSON.stringify(args.value)) > 65536) throw new Error('store_value_limit');
      selections = args.value;
      return { revision: 2 };
    }
    return { 'credentials.list': [], 'routes.list': routes, 'exec.run': { exit_code: 0, stdout: JSON.stringify(routes.filter(row => row.provider === 'omd_profiles').map(row => row.data)), stderr: '' }, 'session.info': session, 'packages.list': installed, 'events.publish': { delivered: 1, dropped: 0 },
      'routes.select': { route: routes[1], effective_at: 'new_thread' } }[operation];
  });
  const original = invoke(null, 'start', {}).state;
  const selected = invoke(original, 'command', 'use home', 'profile');
  assert.match(selected.value.display, /selected for new threads/);
  assert.equal(invoke(null, 'start', {}).state.pending, 'home');
  assert.ok(Buffer.byteLength(JSON.stringify(selections)) <= 65536);
});

test('profile routes publish their sign-in status and /profile list shows every account route status, including routes added after start', () => {
  const calls = [];
  const claude = { name: 'claude-work', model: 'claude-opus-5.work', provider: 'omd_claude_cli', reasoning: 'high', roles: ['lead'], billing: 'included_subscription', tools: [], available: true, credential: null,
    status: { installed: true, signed_in: false, version: '2.1.400', models: ['claude-opus-5.work', 'claude-sonnet-5.work'], usage: [{ label: '5h', used_percent: 42, window_minutes: 300, resets_at: null }], detail: 'not signed in; run /claude login work', checked_at: 1_000_000 - 120_000 } };
  const routes = [route('work', 'included_subscription'), route('spare', 'included_subscription')];
  const invoke = (state, event, payload, name) => callback({ ...request, state, event, name, payload, virtual_time_ms: 1_000_000 }, ({ operation, arguments: args }) => {
    calls.push({ operation, args });
    if (operation === 'routes.status') {
      const row = routes.find(item => item.name === args.route);
      const { route: _, ...published } = args;
      row.status = { version: null, usage: null, detail: null, ...published, checked_at: 1_000_000 };
      return { route: args.route, checked_at: 1_000_000 };
    }
    return { 'credentials.list': [{ id: 'cred-work', label: 'work', kind: 'chatgpt', status: 'ready' }], 'packages.list': installed, 'routes.list': routes,
      'exec.run': { exit_code: 0, stdout: JSON.stringify(routes.filter(row => row.data).map(row => row.data)), stderr: '' }, 'events.publish': { delivered: 1, dropped: 0 }, 'events.schedule': {},
      'sidecars.status': { running: true }, 'store.get': null, 'session.info': { thread_id: 'thread-1', process_id: 'process-1', provider: 'openai', model: 'gpt-6.1-sol' } }[operation];
  });
  const state = invoke(null, 'start', {}).state;
  assert.deepEqual(calls.filter(call => call.operation === 'routes.status').map(call => call.args), [
    { route: 'work', installed: true, signed_in: true, models: ['work'] },
    { route: 'spare', installed: true, signed_in: false, models: ['spare'], detail: 'its sign-in is missing; run /profile refresh spare' }]);
  routes.push(claude);
  const lines = invoke(state, 'command', 'list', 'profile').value.display.split('\n');
  assert.match(lines.find(line => line.includes(' work ')), /signed in · 1 model · checked just now/);
  assert.match(lines.find(line => line.includes(' spare ')), / · its sign-in is missing; run \/profile refresh spare · /);
  assert.match(lines.find(line => line.includes('claude-work')), / · not signed in; run \/claude login work · 2 models · 5h 42% · checked 2m ago/);
  claude.status.detail = 'x'.repeat(256);
  calls.length = 0;
  invoke(state, 'command', '', 'profile');
  const items = calls.find(call => call.operation === 'terminal.panel').args.items;
  assert.ok(items.every(item => Buffer.byteLength(item.description) <= 256), 'a long route status still fits the panel');
  calls.length = 0;
  invoke({ ...state, current: 'work' }, 'app_notification', { method: 'account/rateLimits/updated', params: { rateLimits: { limitId: 'codex', primary: { usedPercent: 95, windowDurationMins: 300, resetsAt: 2_000 } } } });
  assert.deepEqual(calls.filter(call => call.operation === 'routes.status').map(call => call.args), [{ route: 'work', installed: true, signed_in: true, models: ['work'],
    usage: [{ label: '5h', used_percent: 95, window_minutes: 300, resets_at: 2_000_000 }] }], 'a ChatGPT profile reports its own codex usage on its route');
});
