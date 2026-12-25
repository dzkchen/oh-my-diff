import type { ModAPI, ProviderModel, RouteStatus, RouteUsageWindow } from '../../api.d.ts';

const service = 'claude_cli';
const provider = 'omd_claude_cli';
const loginWindow = 30 * 60_000;
const PROBE_MS = 10 * 60_000;
const WINDOW_LABELS: Record<number, string> = { 300: '5h', 10080: '7d' };
const utf8 = new TextEncoder();
const clip = (text: string, max: number) => text.slice(0, utf8.encodeInto(text, new Uint8Array(max)).read);
export const accountRoute = (name: string) => name === 'default' ? 'claude' : `claude-${name}`;
// Codex looks a family's headers up with `_` as `-` and reports its limit id with `-` as `_`.
export const limitFamily = (name: string) => accountRoute(name).replaceAll('_', '-');
export const limitId = (name: string) => limitFamily(name).replaceAll('-', '_');
type Slot = { usedPercent?: number; windowDurationMins?: number | null; resetsAt?: number | null };
type Limits = { limitId?: string; primary?: Slot; secondary?: Slot };
export const usageWindows = (limits: Limits): RouteUsageWindow[] => [limits.primary, limits.secondary].flatMap(slot => {
    if (typeof slot?.usedPercent !== 'number') return [];
    const minutes = typeof slot.windowDurationMins === 'number' ? slot.windowDurationMins : null;
    return [{ label: minutes === null ? 'window' : WINDOW_LABELS[minutes] ?? `${minutes} min`, used_percent: Math.min(100, Math.max(0, slot.usedPercent)),
      window_minutes: minutes, resets_at: typeof slot.resetsAt === 'number' ? (slot.resetsAt < 1e12 ? slot.resetsAt * 1000 : slot.resetsAt) : null }];
  });
export const CLI_MINIMUM = '2.1.307';
export const cliSupported = (version: string | null | undefined) => {
  const [major, minor, patch] = /^(\d+)\.(\d+)\.(\d+) \(Claude Code\)$/.exec(version?.trim() ?? '')?.slice(1).map(Number) ?? [];
  const [, wantMinor, wantPatch] = CLI_MINIMUM.split('.').map(Number);
  return major === 2 && (minor > wantMinor || minor === wantMinor && patch >= wantPatch);
};
export const CLI_INSTALL = 'curl -fsSL https://claude.ai/install.sh | bash';
export const CLI_ENV_OVERRIDE = /^ANTHROPIC_|^CLAUDE_(CONFIG_DIR|SECURESTORAGE_CONFIG_DIR)$|^CLAUDE_CODE_(USE_|SKIP_|SIMPLE$|OAUTH_|API_KEY|CUSTOM_OAUTH|PROVIDER_MANAGED|HOST_AUTH|ACCOUNT_UUID$|ORGANIZATION_UUID$|USER_EMAIL$)/;
export const PLANS: Record<string, string> = { pro: 'Pro', max: 'Max', team: 'Team', enterprise: 'Enterprise' };
export const signedIn = (status: Record<string, unknown>, billing: unknown) => status.loggedIn === true && status.apiProvider === 'firstParty' && (billing === 'api'
  ? status.authMethod === 'api_key' && status.apiKeySource === '/login managed key'
  : status.authMethod === 'claude.ai' && typeof status.subscriptionType === 'string' && status.subscriptionType in PLANS);
export const ACCOUNT = /^[a-z][a-z0-9_-]{0,23}$/;
export const loginCommand = (billing: unknown, name?: unknown) => `/claude login${billing === 'api' ? ' api' : ''}${typeof name === 'string' && name !== 'default' ? ` ${name}` : ''}`;
const NODE_MISSING = 'Node.js was not found on PATH. Install it with your package manager or from nodejs.org, restart OMD, then try again';
const nodeError = (error: string) => error.startsWith('exec_program_unavailable') ? NODE_MISSING : error;
const auth = (text: string | null | undefined): Auth => {
  try { return JSON.parse(text ?? '{}') as Auth; } catch { return {}; }
};
const ansi = /\x1b\[[0-9;?]*[A-Za-z]/g;
const cliEnvSource = `const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !${CLI_ENV_OVERRIDE}.test(name)));`;
const probe = `const { execFile } = await import('node:child_process');
const run = (argv, dir) => new Promise(done => { ${cliEnvSource} if (dir) env.CLAUDE_CONFIG_DIR = dir;
  execFile('claude', argv, { encoding: 'utf8', timeout: 10000, env }, (error, stdout) => done(error ? null : stdout)).stdin?.end(); }).catch(() => null);
const version = await run(['--version'], '');
const auth = await Promise.all(JSON.parse(process.argv[2]).map(dir => version === null ? null : run(['auth', 'status'], dir)));
console.log(JSON.stringify({ version: version === null ? null : version.trim(), auth }));`;
const loginScript = `const { spawn } = await import('node:child_process');
${cliEnvSource}
if (process.argv[2]) env.CLAUDE_CONFIG_DIR = process.argv[2];
const child = spawn('claude', JSON.parse(process.argv[1]), { stdio: ['pipe', 'pipe', 'pipe'], env });
process.stdin.pipe(child.stdin);
child.stdout.pipe(process.stdout);
child.stderr.pipe(process.stdout);
child.on('error', error => { console.log(error.code === 'ENOENT' ? 'Claude CLI not found on PATH' : error.message); process.exit(1); });
child.on('close', code => process.exit(code ?? 1));`;

type Billing = 'api' | 'subscription';
type Account = { name: string; billing: Billing; email?: string | null; cli_version?: string; config_dir?: string | null; models: number };
type Login = { billing: Billing; account: string; dir: string; out: string; shown: boolean; started: number };
type State = { accounts?: Account[]; models?: ProviderModel[]; published?: boolean; setup?: string; setup_failed?: string; login?: Record<string, Login> };
type Probe = { version?: string | null; auth?: (string | null)[]; error?: string };
type Auth = { loggedIn?: unknown; authMethod?: unknown; subscriptionType?: unknown; email?: string };
type Setup = { accounts: Account[]; models: ProviderModel[]; signed_out?: boolean | null };
type Tool = { namespace: string; name: string; kind: 'function' | 'custom' | 'search' };
type Text = { type: 'text'; text: string };
type Block = Text | { type: 'image'; source: { type: 'base64'; media_type: string; data: string } };
type Content = Block | { type: 'tool_use'; id: string; name: string; input: object } | { type: 'tool_result'; tool_use_id: string; content: string | Block[]; is_error: boolean };
type Role = 'user' | 'assistant';
type Message = { role: 'system' | 'developer'; text: string } | { role: Role; content: Content[] };
type Frame = { type: Role; message: { role: Role; content: Content[] } };
type Spec = { type?: string; name?: string; namespace?: string; description?: unknown; parameters?: unknown; tools?: Spec[] };
type Item = { type?: string; role?: string; content?: unknown; namespace?: string; name?: string; call_id?: string; id?: string; input?: unknown; arguments?: unknown;
  output?: unknown; tools?: Spec[]; is_error?: unknown; author?: string; recipient?: string; action?: unknown; revised_prompt?: string };
type Request = { stream?: unknown; model?: unknown; previous_response_id?: unknown; conversation?: unknown; instructions?: unknown; input?: unknown; tools?: Spec[]; reasoning?: unknown; max_output_tokens?: unknown };
type Usage = { input_tokens: number; output_tokens: number; cache_read_input_tokens?: number; cache_creation_input_tokens?: number;
  cache_creation?: { ephemeral_5m_input_tokens?: number; ephemeral_1h_input_tokens?: number }; output_tokens_details?: { reasoning_tokens?: number } };
type Answer = { type?: string; thinking?: string; text?: string; name?: unknown; id: string; input?: { input?: unknown } };
const TEXTS = ['input_text', 'output_text', 'text'];
const CALLS = { function_call: 'function', custom_tool_call: 'custom', tool_search_call: 'search' } as const;

function plain(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function image(url: unknown): Block {
  const match = typeof url === 'string' ? /^data:(image\/(?:png|jpeg|gif|webp));base64,([A-Za-z0-9+/]+=*)$/.exec(url) : null;
  if (!match) throw new Error('unsupported_image_input');
  return { type: 'image', source: { type: 'base64', media_type: match[1], data: match[2] } };
}

function blocks(content: unknown): Block[] {
  if (typeof content === 'string') return content ? [{ type: 'text', text: content }] : [];
  if (!Array.isArray(content)) throw new Error('message_content_must_be_blocks');
  return content.map((block: unknown): Block => {
    if (plain(block) && block.type === 'input_image') return image(block.image_url);
    if (!plain(block) || typeof block.type !== 'string' || !TEXTS.includes(block.type) || typeof block.text !== 'string') {
      throw new Error('unsupported_message_content');
    }
    return { type: 'text', text: block.text };
  }).filter(block => block.type !== 'text' || block.text);
}

function text(content: unknown): string {
  return blocks(content).map(block => {
    if (block.type !== 'text') throw new Error('instructions_must_be_text');
    return block.text;
  }).join('');
}

const scope = (spec: Spec): string => spec.name === 'functions' ? '' : String(spec.name);

function toolName(namespace: string, name: string | undefined): string {
  const value = namespace ? `${namespace}__${name}` : String(name);
  if (!/^[A-Za-z0-9_-]{1,50}$/.test(value)) throw new Error('unsupported_host_tool_name');
  return value;
}

export function localId(id: string): string {
  return id.replaceAll('_', '-');
}

const SEALED = new Set(['collaboration/spawn_agent', 'collaboration/send_message', 'collaboration/followup_task']);

export function flatSchema(schema: unknown): unknown {
  if (!plain(schema)) return schema;
  const { anyOf, oneOf, allOf, ...rest } = schema;
  const branches = [anyOf, oneOf, allOf].flatMap(list => Array.isArray(list) ? list.filter(plain) : []);
  if (!branches.length) return schema;
  const properties: object = Object.assign({}, ...branches.map(branch => plain(branch.properties) ? branch.properties : {}), plain(rest.properties) ? rest.properties : {});
  const required = [...new Set([...(Array.isArray(rest.required) ? rest.required : []), ...(Array.isArray(allOf) ? allOf.filter(plain).flatMap(branch => Array.isArray(branch.required) ? branch.required : []) : [])])];
  return { ...rest, type: 'object', properties, ...required.length ? { required } : {} };
}

export function reasoningItem(block: { thinking?: string }, id: string) {
  return { type: 'reasoning', id, summary: block.thinking ? [{ type: 'summary_text', text: block.thinking }] : [] };
}

export function translateRequest(request: Request, model: string | undefined) {
  if (!plain(request) || request.stream !== true || !model || request.model !== model) {
    throw new Error('unsupported_claude_request');
  }
  if (request.previous_response_id || request.conversation) throw new Error('remote_conversation_unsupported');
  const instructions = request.instructions;
  if (instructions !== undefined && typeof instructions !== 'string') throw new Error('instructions_must_be_text');
  if (!Array.isArray(request.input)) throw new Error('request_input_must_be_array');
  const input = request.input as Item[];
  const reverse: Record<string, Tool> = Object.create(null);
  const manifest: { name: string; description: string; inputSchema: object }[] = [];
  const tools: { name: string; description: string; input_schema: object }[] = [];
  const addTool = (spec: Spec, namespace = '') => {
    if (spec.type === 'namespace') {
      for (const child of spec.tools ?? []) addTool(child, scope(spec));
      return;
    }
    if (spec.type === 'web_search') return;
    if (spec.type !== 'function' && spec.type !== 'custom' && spec.type !== 'tool_search') throw new Error('unsupported_host_tool');
    const kind = spec.type === 'tool_search' ? 'search' : spec.type;
    const name = kind === 'search' ? 'tool_search' : toolName(namespace, spec.name);
    if (reverse[name]?.kind === kind && reverse[name].namespace === namespace) return;
    if (reverse[name]) throw new Error('duplicate_host_tool');
    const schema = spec.type === 'custom'
      ? { type: 'object', properties: { input: { type: 'string' } }, required: ['input'] }
      : flatSchema(spec.parameters ?? { type: 'object', properties: {} });
    if (!plain(schema)) throw new Error('invalid_host_tool_schema');
    reverse[name] = { namespace, name: spec.name ?? name, kind };
    const description = typeof spec.description === 'string' ? spec.description : '';
    manifest.push({ name, description, inputSchema: schema });
    tools.push({ name: `mcp__omd__${name}`, description, input_schema: schema });
  };
  for (const spec of request.tools ?? []) addTool(spec, spec.namespace ?? '');
  for (const item of input) {
    if (item?.type === 'additional_tools') {
      for (const group of item.tools ?? []) for (const spec of group.tools ?? []) addTool(spec, group.name);
    }
    if (item?.type === 'tool_search_output') for (const spec of item.tools ?? []) addTool(spec, spec.namespace ?? '');
  }
  const messages: Message[] = [];
  if (instructions) messages.push({ role: 'system', text: instructions });
  const assistant = (): Content[] => {
    const last = messages.at(-1);
    if (last && 'content' in last && last.role === 'assistant') return last.content;
    const content: Content[] = [];
    messages.push({ role: 'assistant', content });
    return content;
  };
  const pending = new Set<string>();
  const textual = new Set<string>();
  for (const item of input) {
    if (!plain(item)) throw new Error('invalid_response_item');
    if (item.type === 'additional_tools' || item.type === 'reasoning') continue;
    if (item.type === 'message') {
      if (item.role === 'system' || item.role === 'developer') messages.push({ role: item.role, text: text(item.content ?? []) });
      else if (item.role === 'assistant') assistant().push(...blocks(item.content ?? []));
      else if (item.role === 'user') messages.push({ role: 'user', content: blocks(item.content ?? []) });
      else throw new Error('unsupported_message_role');
    } else if (item.type === 'function_call' || item.type === 'custom_tool_call' || item.type === 'tool_search_call') {
      const expected = CALLS[item.type];
      const name = expected === 'search' ? 'tool_search' : toolName(item.namespace ?? '', item.name);
      const id = item.call_id ?? item.id;
      if (typeof id !== 'string' || pending.has(id)) throw new Error('invalid_tool_call_id');
      const args: unknown = expected === 'custom' ? { input: item.input } : expected === 'search' ? item.arguments : JSON.parse(String(item.arguments));
      if (!plain(args)) throw new Error('invalid_tool_arguments');
      if (reverse[name]?.kind === expected) {
        assistant().push({ type: 'tool_use', id, name: `mcp__omd__${name}`, input: args });
      } else {
        textual.add(id);
        assistant().push({ type: 'text', text: `[called ${name} ${JSON.stringify(args)}]` });
      }
      pending.add(id);
    } else if (item.type === 'function_call_output' || item.type === 'custom_tool_call_output' || item.type === 'tool_search_output') {
      if (typeof item.call_id !== 'string' || !pending.delete(item.call_id)) throw new Error('tool_result_without_call');
      const loaded = (item.tools ?? []).flatMap(spec => spec.type === 'namespace'
        ? (spec.tools ?? []).map(child => `mcp__omd__${toolName(scope(spec), child.name)}`) : [`mcp__omd__${toolName(spec.namespace ?? '', spec.name)}`]);
      const output = item.type === 'tool_search_output' ? (loaded.length ? `Loaded tools: ${loaded.join(', ')}` : 'No matching tools.')
        : Array.isArray(item.output) ? blocks(item.output) : typeof item.output === 'string' ? item.output : JSON.stringify(item.output);
      messages.push({ role: 'user', content: textual.has(item.call_id)
        ? [{ type: 'text', text: `[result of ${item.call_id}]` }, ...(typeof output === 'string' ? blocks(output) : output)]
        : [{ type: 'tool_result', tool_use_id: item.call_id, content: output, is_error: item.is_error === true }] });
    } else if (item.type === 'agent_message') {
      const parts = ((item.content ?? []) as { type?: string; text?: string }[]).map(part => part.type === 'input_text' ? part.text
        : `[This message was sealed by the sender's provider and cannot be read here; infer your task from the conversation and your name, ${item.recipient}.]`);
      messages.push({ role: 'user', content: [{ type: 'text', text: `Message from ${item.author} to ${item.recipient}:\n${parts.join('\n')}` }] });
    } else if (item.type === 'web_search_call') {
      assistant().push({ type: 'text', text: `[searched the web ${JSON.stringify(item.action ?? {})}]` });
    } else if (item.type === 'image_generation_call') {
      assistant().push({ type: 'text', text: `[generated an image${item.revised_prompt ? `: ${item.revised_prompt}` : ''}]` });
    } else {
      throw new Error(`unsupported_response_item:${item.type}`);
    }
  }
  if (pending.size) throw new Error('request_must_end_with_user_or_tool_result');
  const system: string[] = [];
  const frames: Frame[] = [];
  const late: Text[] = [];
  const attach = () => {
    const last = frames.at(-1);
    if (late.length && last?.type === 'user') last.message.content.push(...late.splice(0));
  };
  for (const message of messages) {
    if ('text' in message) {
      if (!frames.length) system.push(message.text);
      else if (message.text) {
        late.push({ type: 'text', text: `<${message.role}_message>\n${message.text}\n</${message.role}_message>` });
        attach();
      }
      continue;
    }
    if (!message.content.length) continue;
    const last = frames.at(-1);
    if (message.role === 'user' && last?.type === 'user') last.message.content.push(...message.content);
    else frames.push({ type: message.role, message: { role: message.role, content: message.content } });
    attach();
  }
  const last = frames.at(-1);
  if (last?.type !== 'user' || !last.message.content.length) throw new Error('invalid_claude_history');
  const reasoning = request.reasoning ?? {};
  if (!plain(reasoning) || Object.keys(reasoning).some(key => !['effort', 'summary', 'context'].includes(key)) ||
      (reasoning.context !== undefined && reasoning.context !== 'all_turns')) throw new Error('unsupported_reasoning');
  const extra: { tools: typeof tools; max_tokens?: number } = { tools };
  const limit = request.max_output_tokens;
  if (limit != null) {
    if (typeof limit !== 'number' || !Number.isInteger(limit) || limit < 1) throw new Error('invalid_output_limit');
    extra.max_tokens = limit;
  }
  return { system: system.join('\n\n'), frames, manifest, extra, reverse, effort: reasoning.effort };
}

export function responseEvents(assistant: { id?: unknown; model?: unknown; content?: unknown; usage?: Usage }, admission: object, model: string,
                               reverse: Record<string, Tool>, streamed = false, listCostUsd?: number,
                               billing = 'subscription'): object[] {
  const usage = assistant.usage;
  if (!plain(usage) || !Number.isInteger(usage.input_tokens) || !Number.isInteger(usage.output_tokens)) {
    throw new Error('native_usage_missing');
  }
  const cacheRead = usage.cache_read_input_tokens ?? 0;
  const cacheWrite = usage.cache_creation_input_tokens ?? 0;
  const inputTokens = usage.input_tokens + cacheRead + cacheWrite;
  const id = typeof assistant.id === 'string' ? assistant.id : 'claude-native';
  const events: object[] = streamed ? [] : [{ type: 'response.created', response: { id } }];
  const item = localId(id);
  const content = (Array.isArray(assistant.content) ? assistant.content.filter(Boolean) : []) as Answer[];
  if (!streamed) {
    for (const [index, block] of content.entries()) {
      if (block.type === 'thinking' || block.type === 'redacted_thinking') {
        events.push({ type: 'response.output_item.done', item: reasoningItem(block, `${item}-reasoning-${index}`) });
      }
    }
    const output = content.filter(block => block.type === 'text').map(block => block.text).join('');
    if (output) {
      const message = { type: 'message', id: `${item}-text`, role: 'assistant',
                        content: [{ type: 'output_text', text: output }] };
      events.push({ type: 'response.output_item.added', item: { ...message, content: [] } });
      events.push({ type: 'response.output_text.delta', delta: output });
      events.push({ type: 'response.output_item.done', item: message });
    }
  }
  for (const block of content) {
    if (block.type !== 'tool_use') continue;
    if (typeof block.name !== 'string' || !block.name.startsWith('mcp__omd__')) throw new Error('unknown_native_tool');
    const tool = reverse[block.name.slice('mcp__omd__'.length)];
    if (!tool) throw new Error('tool_outside_host_inventory');
    if (tool.kind === 'custom' && typeof block.input?.input !== 'string') throw new Error('invalid_custom_tool_input');
    const call = tool.kind === 'search'
      ? { type: 'tool_search_call', id: localId(block.id), call_id: block.id, execution: 'client', arguments: block.input }
      : tool.kind === 'custom'
        ? { type: 'custom_tool_call', id: localId(block.id), call_id: block.id, namespace: tool.namespace,
            name: tool.name, input: block.input?.input }
        : { type: 'function_call', id: localId(block.id), call_id: block.id, namespace: tool.namespace,
            name: tool.name, arguments: JSON.stringify(block.input),
            ...SEALED.has(`${tool.namespace}/${tool.name}`) ? { encrypted_function_args: [] } : {} };
    events.push({ type: 'response.output_item.added', item: call });
    events.push({ type: 'response.output_item.done', item: call });
  }
  const creation = usage.cache_creation;
  const ttl = (creation?.ephemeral_5m_input_tokens ?? 0) > 0 ? 300 : (creation?.ephemeral_1h_input_tokens ?? 0) > 0 ? 3600 : null;
  events.push({ type: 'response.completed', response: { id, model: typeof assistant.model === 'string' ? assistant.model : model,
    usage: { input_tokens: inputTokens, input_tokens_details: { cached_tokens: cacheRead,
             cache_write_tokens: cacheWrite }, output_tokens: usage.output_tokens,
             output_tokens_details: { reasoning_tokens: usage.output_tokens_details?.reasoning_tokens ?? 0 },
             total_tokens: inputTokens + usage.output_tokens, omd_native_usage: usage,
             omd_native_admission: admission, ...billing === 'api' ? {} : { omd_subscription_charge: 'unknown' },
             ...ttl ? { omd_cache_ttl_seconds: ttl } : {},
             ...Number.isFinite(listCostUsd) ? { omd_reported_cost: { usd: listCostUsd, basis: 'client_list_estimate' },
               ...billing === 'api' ? { cost_microusd: Math.round(listCostUsd! * 1_000_000) } : {} } : {} } } });
  return events;
}

const cliProblem = (version: string | null | undefined) => !version ? `the Claude CLI was not found on PATH; install it with ${CLI_INSTALL}`
  : cliSupported(version) ? null : `Claude CLI ${version.trim()} is installed, but ${provider} needs ${CLI_MINIMUM} or a newer 2.x; update it with claude update (or ${CLI_INSTALL})`;

export default function activate(api: ModAPI): void {
  const saved = (): State => plain(api.state.get()) ? api.state.get() as State : {};
  const logins = () => saved().login ?? {};
  const running = () => Object.keys(logins()).find(id => api.host.tryCall('process.status', { session: id }).ok);
  const setLogin = (id: string, login: Login | null) => {
    const live = (entry: Login) => entry.started > Date.now() - loginWindow;
    const others = Object.entries(logins()).filter(([key]) => key !== id);
    for (const [key, entry] of others) if (!live(entry)) api.host.tryCall('process.stop', { session: key });
    api.state.set({ ...saved(), login: { ...Object.fromEntries(others.filter(([, entry]) => live(entry))), ...login && { [id]: login } } });
  };
  const ensure = (restart = false) => {
    const status = api.host.tryCall('sidecars.status', { id: service });
    if (!restart && status.ok && status.value.running) return true;
    if (status.ok) api.host.tryCall('providers.unregister', { id: service });
    const models = saved().models;
    const published = Array.isArray(models) && api.host.tryCall('providers.register', { id: service }).ok &&
      api.host.tryCall('providers.models', { provider, name: 'Claude', models }).ok;
    api.state.set({ ...saved(), published });
    return published;
  };
  const cli = (dirs: string[]): Probe => {
    const run = api.host.tryCall('exec.run', { program: 'node', argv: ['--input-type=module', '-', JSON.stringify(dirs)], stdin: probe, sandbox: 'none',
      timeout_ms: Math.min(120_000, 15_000 + 12_000 * dirs.length) });
    if (!run.ok) return { error: nodeError(run.error) };
    if (run.value.exit_code !== 0) return { error: `node exited ${run.value.exit_code}: ${run.value.stderr.trim()}` };
    try { return JSON.parse(run.value.stdout) as Probe; } catch { return { error: 'unreadable probe output' }; }
  };
  const statuses = () => {
    const listed = api.host.tryCall('routes.list', null);
    return listed.ok && listed.value.every(route => 'status' in route)
      ? new Map<string, RouteStatus | null>(listed.value.map(route => [route.name, route.status ?? null])) : null;
  };
  const report = (accounts: Account[], probed: Probe, known: Map<string, RouteStatus | null>) => {
    const unusable = probed.error ?? cliProblem(probed.version);
    const slugs = (saved().models ?? []).map(model => model.slug);
    const now = Date.now();
    accounts.forEach((account, index) => {
      const signed = signedIn(auth(probed.auth?.[index]), account.billing);
      const route = accountRoute(account.name);
      const usage = known.get(route)?.usage?.filter(slot => (slot.resets_at ?? 0) > now);
      const models = slugs.filter(slug => account.name === 'default'
        ? !accounts.some(other => other.name !== 'default' && slug.endsWith(`.${other.name}`)) : slug.endsWith(`.${account.name}`));
      const detail = unusable ?? (signed ? null : `not signed in; run ${loginCommand(account.billing, account.name)}`);
      api.host.tryCall('routes.status', { route, installed: !probed.error && !!probed.version, signed_in: signed,
        ...probed.version ? { version: clip(probed.version.trim(), 128) } : {}, ...models.length && models.length <= 64 ? { models } : {},
        ...usage?.length ? { usage } : {}, ...detail ? { detail: clip(detail, 256) } : {} });
    });
  };
  const refresh = (force = false) => {
    const accounts = saved().accounts ?? [];
    const known = statuses();
    if (!known) return false;
    const fresh = accounts.every(account => (known.get(accountRoute(account.name))?.checked_at ?? 0) > Date.now() - PROBE_MS);
    if (!accounts.length || !force && fresh) return true;
    const probed = cli(accounts.map(account => account.config_dir ?? ''));
    report(accounts, probed, statuses() ?? known);
    return true;
  };
  const say = (text: string, error = false) =>
    api.host.tryCall('terminal.notice', { text, kind: error ? 'error' : 'info', placement: 'transcript' });
  const installed = () => {
    const listed = api.host.tryCall('packages.list', { fields: ['id', 'path'] });
    return listed.ok ? listed.value.packages.find(item => item.id === api.package.id)?.path ?? null : null;
  };
  const setup = (mod: string, args: string[]): Setup | string => {
    const run = api.host.tryCall('exec.run', { program: 'node', argv: [`${mod}/setup.mjs`, ...args], sandbox: 'none', timeout_ms: 120_000 });
    if (!run.ok || run.value.exit_code !== 0) return run.ok ? run.value.stderr.trim() : nodeError(run.error);
    try { return JSON.parse(run.value.stdout) as Setup; } catch { return 'setup returned no result'; }
  };
  const build = `${api.package.sha256 ?? ''} ${api.package.version ?? ''} `;
  const applied = (mod: string) => build + mod;
  const adopt = (result: Setup, mod: string) => {
    api.state.set({ ...saved(), accounts: result.accounts, models: result.models, setup: applied(mod) });
    if (result.accounts.length) return ensure(true);
    api.host.tryCall('providers.unregister', { id: service });
    api.state.set({ ...saved(), published: false });
    return true;
  };
  const apply = (mod: string | null, args: string[], retry: string, failed: (reason: string) => string) => {
    if (!mod) return say(`Claude setup could not find the installed mod; enable it in /mods and ${retry}`, true), null;
    const result = setup(mod, args);
    if (typeof result === 'string') return say(failed(result), true), null;
    const started = adopt(result, mod);
    if (!started) say('Claude setup finished, but the provider did not start; restart OMD+ and run /claude', true);
    return { ...result, started };
  };
  const finish = (login: Pick<Login, 'billing' | 'account' | 'dir'>, last: string) => {
    const result = apply(installed(), [login.account, login.billing, login.dir], `run ${loginCommand(login.billing, login.account)} again`,
      reason => `Claude setup failed: ${reason}${last ? `; the login printed: ${last}` : ''}`);
    if (!result?.started) return;
    refresh(true);
    const account = result.accounts.find(item => item.name === login.account);
    say(`Claude account ${login.account}${account?.email ? ` (${account.email})` : ''} is ready on ${login.billing === 'api' ? 'Console API credits' : 'your subscription'}; pick its models with /model or switch with /profile`);
  };
  const exchange = (session: string, login: Login, send?: string) => {
    let out = login.out;
    for (let reads = 0; reads < 16; reads++) {
      const read = api.host.tryCall('process.exchange', { session, wait_ms: 0, ...!reads && send !== undefined && { send: [send] } });
      if (!read.ok && !reads && send !== undefined) say(`The code did not reach the Claude login: ${read.error}`, true);
      const chunks = read.ok ? read.value.messages as { data?: string }[] : [];
      if (!chunks.length) break;
      out = (out + chunks.map(chunk => chunk.data ?? '').join('').replace(ansi, '')).slice(-4096);
    }
    return out;
  };
  api.on('process_event', ({ session: id, kind }) => {
    const login = logins()[id];
    if (!plain(login)) return;
    const out = exchange(id, login);
    const link = login.shown ? null : /https:\/\/\S+(?=\s)/.exec(kind === 'exit' ? `${out}\n` : out)?.[0];
    if (link) { say('Your browser should open; if not, open this link:'); say(link); say('If the page shows a code, run /claude code CODE'); }
    if (kind !== 'exit') return void setLogin(id, { ...login, out, shown: login.shown || !!link });
    api.host.tryCall('process.stop', { session: id });
    setLogin(id, null);
    finish(login, out.trim().split('\n').pop()!.trim());
  });
  const reapply = () => {
    const tried = [saved().setup, saved().setup_failed];
    if (!saved().accounts?.length || api.package.sha256 && tried.some(key => typeof key === 'string' && key.startsWith(build))) return ensure();
    const mod = installed();
    if (!mod || tried.includes(applied(mod))) return ensure();
    if (apply(mod, ['refresh'], '', reason => `Claude could not re-apply its setup after the update: ${reason}; run /claude login`)) return;
    api.state.set({ ...saved(), setup_failed: applied(mod) });
    ensure();
  };
  api.on('start', () => {
    reapply();
    api.host.tryCall('events.schedule', { key: 'probe', delay_ms: 1000 });
  });
  api.on('timer', ({ key }) => {
    if (key === 'probe' && refresh()) api.host.tryCall('events.schedule', { key: 'probe', delay_ms: PROBE_MS });
  });
  api.on('app_notification', ({ method, params }) => {
    const limits = method === 'account/rateLimits/updated' ? (params as { rateLimits?: Limits } | null)?.rateLimits ?? {} : {};
    const account = (saved().accounts ?? []).find(item => limitId(item.name) === limits.limitId);
    const route = account ? accountRoute(account.name) : null;
    const current = route ? statuses()?.get(route) : null;
    const seen = usageWindows(limits);
    if (!route || !current || !seen.length) return;
    const { version, models } = current;
    const usage = [...seen, ...(current.usage ?? []).filter(slot => (slot.resets_at ?? 0) > Date.now() && !seen.some(fresh => fresh.label === slot.label))].slice(0, 4);
    api.host.tryCall('routes.status', { route, installed: true, signed_in: true, usage, ...version ? { version } : {}, ...models ? { models } : {} });
  });
  api.on('resume', () => { reapply(); });
  api.on('turn_start', () => {
    if (api.session().provider === provider) ensure();
  });
  api.on('channel', ({ channel, data }) => {
    if (channel === `${api.package.id}/remove`) {
      const name = String((data as { account: string }).account);
      const result = apply(installed(), [name, 'remove'], 'try again', reason => `Claude account ${name} was not removed: ${reason}`);
      if (!result) return;
      refresh(true);
      return void say(`Removed Claude account ${name}${result.signed_out === null ? '; your Claude Code login is kept' : result.signed_out ? ' and signed it out' : '; signing it out failed, so its saved sign-in may remain'}`);
    }
    if (channel !== `${api.package.id}/login`) return;
    if (running()) return void say('A Claude login is already running; finish it or wait for it to end', true);
    const { billing, account } = data as { billing: Billing; account: unknown };
    if (typeof account !== 'string' || !ACCOUNT.test(account) || account === 'api') return void say('Claude login did not start: invalid account name', true);
    const twin = (saved().accounts ?? []).find(item => item.name !== account && limitId(item.name) === limitId(account));
    if (twin) return void say(`Claude login did not start: account ${account} would share usage limits with account ${twin.name}; pick a name that differs by more than _ and -`, true);
    const mod = account === 'default' ? '' : installed();
    if (mod === null) return void say('Claude setup could not find the installed mod; enable it in /mods and try again', true);
    const found = api.host.tryCall('process.which', { names: ['node'], sandbox: 'none' });
    const node = found.ok ? found.value.found[0] : null;
    if (!node) return void say(`Claude login did not start: ${found.ok ? NODE_MISSING : found.error}`, true);
    const dir = mod && `${mod.replace(/\/(?:sources\/[^/]+|package-cache\/[^/]+\/[^/]+)\/?$/, '')}/routes/claude/accounts/${account}`;
    const checked = cli([dir]);
    const unusable = checked.error ?? cliProblem(checked.version);
    if (unusable) return void say(`Claude login did not start: ${unusable}`, true);
    const status = auth(checked.auth?.[0]);
    if (signedIn(status, billing)) {
      say(`Already signed in to Claude${status.email ? ` as ${status.email}` : ''}; skipping the browser login`);
      return void finish({ billing, account, dir }, '');
    }
    const argv = billing === 'api' ? ['auth', 'login', '--console'] : ['auth', 'login'];
    const id = `claude_login_${api.session().process_id.replace(/[^\w-]/g, '_').slice(0, 32)}_${Date.now()}`;
    const started = api.host.tryCall('process.start', { session: id, name: 'node', path: node.path, sha256: node.sha256,
      arguments: ['--input-type=module', '-e', loginScript, JSON.stringify(argv), dir], sandbox: 'none', framing: 'raw', notify: ['output', 'exit'] });
    if (!started.ok) return void say(`Claude login did not start: ${started.error}`, true);
    setLogin(id, { billing, account, dir, out: '', shown: false, started: Date.now() });
  });
  api.command('claude', args => {
    const text = String(args).trim();
    const [action, mode, extra, ...more] = (text === 'status' ? '' : text).split(/\s+/);
    const usage = 'Usage: /claude (status) | /claude login [api] [NAME] | /claude remove NAME | /claude code CODE';
    if (action === 'login') {
      const billing = mode === 'api' ? 'api' : 'subscription';
      const [account = 'default', surplus] = mode === 'api' ? [extra, ...more] : [mode, extra];
      if (surplus !== undefined || !ACCOUNT.test(account) || account === 'api') return { display: `Account names start with a letter and use lowercase letters, digits, _ or - (at most 24). ${usage}` };
      const hop = api.host.tryCall('events.publish', { channel: 'login', data: { billing, account } });
      if (!hop.ok || hop.value.delivered === 0) return { display: 'Claude login could not be started; run /claude login again' };
      return { display: `Starting Claude login for account ${account} (${billing === 'api' ? 'Console API credits' : 'subscription'}); progress shows below` };
    }
    if (action === 'remove' && mode && !extra) {
      if (!(saved().accounts ?? []).some(item => item.name === mode)) return { display: `Unknown Claude account ${mode}` };
      const hop = api.host.tryCall('events.publish', { channel: 'remove', data: { account: mode } });
      return { display: hop.ok && hop.value.delivered > 0 ? `Removing Claude account ${mode}` : 'The account could not be removed; try again' };
    }
    if (action === 'code' && mode) {
      const id = running();
      if (!id) return { display: 'No Claude login is waiting for a code; run /claude login' };
      setLogin(id, { ...logins()[id], out: exchange(id, logins()[id], `${mode}\n`) });
      return { display: 'Sent the code to the Claude login' };
    }
    if (action) return { display: usage };
    const accounts = saved().accounts ?? [];
    const probed = cli(accounts.map(account => account.config_dir ?? ''));
    const { version, error } = probed;
    const known = accounts.length ? statuses() : null;
    if (known) report(accounts, probed, known);
    const { models, published } = saved();
    const wrong = !error && version ? cliProblem(version) : null;
    const login = (index: number) => {
      const status = auth(probed.auth?.[index]);
      return status.loggedIn === true ? `${status.authMethod}${status.subscriptionType ? ` (${status.subscriptionType})` : ''}${status.email ? ` ${status.email}` : ''}` : 'not signed in';
    };
    return { display: [
      `CLI: ${error ? `check failed: ${error}` : wrong ? `${wrong}; /claude login and Claude requests are refused until then` : version ?? cliProblem(null)}`,
      ...accounts.length ? accounts.map((account, index) => `Account ${account.name}: ${login(index)} · ${account.billing === 'api' ? 'Console API credits' : 'subscription'} · ${account.models} models${account.cli_version && version && !wrong && account.cli_version !== version ? `; read with Claude CLI ${account.cli_version}, run ${loginCommand(account.billing, account.name)} to refresh` : ''}`)
        : ['Accounts: none; run /claude login [api] [NAME]'],
      `Models: ${published === true ? `${(models ?? []).length} published to /model${wrong ? ', unusable until the CLI is updated' : ''}` : 'none published'}`].join('\n') };
  }, { description: 'Sign in to Claude accounts (login [api] [NAME] | remove NAME | code CODE) or show their status', args_hint: '[login [api] [NAME] | remove NAME | code CODE]' });
}
