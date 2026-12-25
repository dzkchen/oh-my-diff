import type { Json, ModAPI, ProviderModel, RouteStatus, RouteUsageWindow } from '../../api.d.ts';

const service = 'cursor';
const provider = 'omd_cursor';
const session = 'cursor_setup';
const settleKey = 'settle';
const setupKey = 'setup';
const probeKey = 'probe';
const PROBE_MS = 10 * 60_000;
const setupWindow = 30 * 60_000;
// The shared log only grows; its newest rows fit one host result with room for the settle calls.
const LOG_TAIL_BYTES = 32_768;
const LOG_TAIL_TIMEOUT_MS = 5_000;
const SETTLE_POLLS = 6;
const OUTPUT_BYTES = 12_288;
export const ACCOUNT = /^[a-z][a-z0-9_-]{0,23}$/;
const NODE_MISSING = 'Node.js was not found on PATH. Install it with your package manager or from nodejs.org, restart OMD, then try again';

type Settle = { thread: string; applied: string[]; polls: number };
type Account = { name: string; account: string | null; expires: number | null; default: string; secret: string; models: number };
type SetupRun = { out: string; shown: boolean; account: string };
type State = { sdk?: string; data?: string; accounts?: Account[]; models?: ProviderModel[]; published?: boolean; mod?: string; setup?: SetupRun | null; settle?: Settle };
type Slot = { usedPercent?: number; windowDurationMins?: number | null; resetsAt?: number | null };
type Usage = { inputTokens?: number; outputTokens?: number; cacheReadTokens?: number; cacheWriteTokens?: number; reasoningTokens?: number };
type Plan = { kind: 'plan'; account: string; observed_at: number; unavailable?: string; billing_cycle_start?: string; billing_cycle_end?: string; plan_usage?: Json; spend_limit_usage?: Json; message?: string; auto_bucket_models?: string[] };
type Settlement = { kind: 'settlement'; status?: string; thread?: string; request_id?: string; source: string; agent_id: string; model: string; at: number; usage?: Usage; cost?: { raw_cents: number; charged_cents: number } };

const plain = (value: unknown): value is Record<string, Json> => value !== null && typeof value === 'object' && !Array.isArray(value);
const expired = (account: Account) => typeof account.expires === 'number' && account.expires < Date.now();
const setupCommand = (name: string) => `/cursor setup${name === 'default' ? '' : ` ${name}`}`;
const marker = (out: string, kind: 'RESULT' | 'ERROR') => new RegExp(`^OMD_CURSOR_${kind} (.+)$`, 'm').exec(out)?.[1];

function lines(text: string): (Plan | Settlement)[] {
  return text.split('\n').flatMap(line => { try { const row: unknown = JSON.parse(line); return row && typeof row === 'object' ? [row as Plan | Settlement] : []; } catch { return []; } });
}

export const accountRoute = (name: string) => name === 'default' ? 'cursor' : `cursor-${name}`;
// Codex looks a family's headers up with `_` as `-` and reports its limit id with `-` as `_`.
export const limitFamily = (name: string) => accountRoute(name).replaceAll('_', '-');
export const limitId = (name: string) => limitFamily(name).replaceAll('-', '_');
export const usageWindows = (limits: { primary?: Slot }): RouteUsageWindow[] => {
  const slot = limits.primary;
  if (typeof slot?.usedPercent !== 'number') return [];
  return [{ label: 'billing cycle', used_percent: Math.min(100, Math.max(0, slot.usedPercent)),
    window_minutes: typeof slot.windowDurationMins === 'number' ? slot.windowDurationMins : null,
    resets_at: typeof slot.resetsAt === 'number' ? (slot.resetsAt < 1e12 ? slot.resetsAt * 1000 : slot.resetsAt) : null }];
};

const cents = (value: number) => `${value.toFixed(2)}¢`;

function leaves(value: unknown, prefix: string): string[] {
  if (value && typeof value === 'object') return Object.entries(value).flatMap(([key, child]) => leaves(child, prefix ? `${prefix}.${key}` : key));
  return value === null || value === undefined || value === '' ? [] : [`${prefix}: ${value}`];
}

function planReport(plan: Plan): string[] {
  const heading = `Plan of account ${plan.account} (undocumented Cursor dashboard RPC, ${new Date(plan.observed_at).toISOString()})`;
  if (plan.unavailable) return [heading, `  unavailable: ${plan.unavailable}`, ''];
  return [heading, ...leaves({ billing_cycle: [plan.billing_cycle_start, plan.billing_cycle_end].filter(Boolean).join(' – '),
    plan_usage: plan.plan_usage, spend_limit_usage: plan.spend_limit_usage, message: plan.message,
    auto_bucket_models: (plan.auto_bucket_models ?? []).join(', ') }, '').slice(0, 40).map(line => `  ${line}`), ''];
}

// Settled runs of one session thread that its ledger has not received yet, as `ledger.settle` arguments.
export function pendingSettlements(log: string, thread: string, applied: string[]): { request_id: string; microusd: number; source: string }[] {
  return lines(log).flatMap(row => row.kind === 'settlement' && row.status === 'settled' && row.thread === thread && row.cost
    && typeof row.request_id === 'string' && !applied.includes(row.request_id)
    ? [{ request_id: row.request_id, microusd: Math.round(row.cost.charged_cents * 10_000), source: row.source }] : []);
}

export function usageReport(log: string): string {
  const settlements: Settlement[] = [];
  const plans = new Map<string, Plan>();
  for (const row of lines(log)) {
    if (row.kind === 'plan') plans.set(row.account, row);
    else if (row.kind === 'settlement') settlements.push(row);
  }
  const plan = [...plans.values()].flatMap(planReport);
  if (!settlements.length) return [...plan, 'No Cursor usage recorded yet.'].join('\n');
  let raw = 0;
  let charged = 0;
  let pending = 0;
  const rows = settlements.slice(-20).reverse().map(row => {
    const usage = row.usage ?? {};
    const tokens = `in ${usage.inputTokens ?? 0}, out ${usage.outputTokens ?? 0}, cache read ${usage.cacheReadTokens ?? 0}, cache write ${usage.cacheWriteTokens ?? 0}, reasoning ${usage.reasoningTokens ?? 0}`;
    const where = `${row.agent_id}  ${row.request_id ?? 'no request'}  ${row.model}  ${tokens}`;
    if (!row.cost) { pending++; return `${where}  cost unsettled  (${new Date(row.at).toISOString()})`; }
    raw += row.cost.raw_cents;
    charged += row.cost.charged_cents;
    return `${where}  raw ${cents(row.cost.raw_cents)}, charged ${cents(row.cost.charged_cents)}  (${new Date(row.at).toISOString()})`;
  });
  return [...plan, ...rows, '',
    `Recent runs: raw list cost ${cents(raw)}, charged ${cents(charged)}${pending ? `; ${pending} run(s) unsettled after 5 minutes` : ''}. Charges reach the OMD ledger as provider_reported costs.`,
    'Charged is what Cursor bills beyond included usage. Zero charge can mean plan-included, BYOK or credit-grant usage; the SDK does not say which pool paid a run. Plan pools and spend limits come only from the undocumented dashboard RPC above, and no Cursor source reports cache expiry or context windows.'].join('\n');
}

export default function activate(api: ModAPI): void {
  const saved = (): State => plain(api.state.get()) ? api.state.get() as State : {};
  const say = (text: string, error = false) =>
    api.host.tryCall('terminal.notice', { text, kind: error ? 'error' : 'info', placement: 'transcript' });
  const ensure = (restart = false) => {
    const status = api.host.tryCall('sidecars.status', { id: service });
    if (!restart && status.ok && status.value.running) return true;
    if (status.ok) api.host.tryCall('providers.unregister', { id: service });
    const models = saved().models;
    const profiles = api.host.tryCall('credentials.list', null);
    const owned = new Set((saved().accounts ?? []).map(account => account.secret));
    const secrets = profiles.ok ? profiles.value.filter(profile => profile.kind === 'secret' && owned.has(profile.id) && profile.status === 'ready')
      .map(profile => profile.id) : [];
    const recovered = saved().published !== true;
    const published = Array.isArray(models) && api.host.tryCall('providers.register', { id: service, secrets }).ok &&
      api.host.tryCall('providers.models', { provider, name: 'Cursor', models }).ok;
    api.state.set({ ...saved(), published });
    if (published && recovered) report(statuses());
    return published;
  };
  const statuses = () => {
    const listed = api.host.tryCall('routes.list', null);
    return listed.ok && Array.isArray(listed.value) && listed.value.every(route => 'status' in route)
      ? new Map<string, RouteStatus | null>(listed.value.map(route => [route.name, route.status ?? null])) : null;
  };
  const report = (known: Map<string, RouteStatus | null> | null) => {
    const state = saved();
    const accounts = state.accounts ?? [];
    if (!known || !accounts.length) return;
    const profiles = api.host.tryCall('credentials.list', null);
    if (!profiles.ok) return;
    const ready = new Set(profiles.value.filter(profile => profile.kind === 'secret' && profile.status === 'ready').map(profile => profile.id));
    const slugs = (Array.isArray(state.models) ? state.models : []).map(model => model.slug);
    const installed = typeof state.sdk === 'string';
    const now = Date.now();
    for (const account of accounts) {
      const route = accountRoute(account.name);
      const setup = `run ${setupCommand(account.name)}`;
      const signed = ready.has(account.secret) && !expired(account);
      const models = slugs.filter(slug => account.name === 'default'
        ? !accounts.some(other => other.name !== 'default' && slug.endsWith(`.${other.name}`)) : slug.endsWith(`.${account.name}`));
      const usage = known.get(route)?.usage?.filter(slot => (slot.resets_at ?? 0) > now);
      const detail = !installed ? `the Cursor SDK is not installed; ${setup}` : expired(account) ? `the API key expired; ${setup}`
        : !signed ? `no API key is stored; ${setup}` : state.published !== true ? 'the provider did not start; restart OMD+ and run /cursor' : null;
      api.host.tryCall('routes.status', { route, installed, signed_in: signed, ...installed ? { version: String(state.sdk).slice(0, 128) } : {},
        ...models.length && models.length <= 64 ? { models } : {}, ...usage?.length ? { usage } : {}, ...detail ? { detail: detail.slice(0, 256) } : {} });
    }
  };
  const refresh = () => {
    const accounts = saved().accounts ?? [];
    const known = statuses();
    if (!known) return false;
    if (!accounts.every(account => (known.get(accountRoute(account.name))?.checked_at ?? 0) > Date.now() - PROBE_MS)) report(known);
    return true;
  };
  const tail = (path: string) => {
    const run = api.host.tryCall('exec.run', { program: '/usr/bin/tail', argv: ['-c', String(LOG_TAIL_BYTES), path], timeout_ms: LOG_TAIL_TIMEOUT_MS });
    return run.ok && run.value.exit_code === 0 ? run.value.stdout : null;
  };
  // Cursor prices a run minutes after it ends; poll through six minutes and drain ready charges in bounded batches.
  const settle = (poll: boolean) => {
    const data = saved().data;
    if (typeof data !== 'string') return;
    const thread = api.session().thread_id;
    const previous = saved().settle;
    const current: Settle = plain(previous) && previous.thread === thread ? previous : { thread, applied: [], polls: 0 };
    const log = tail(`${data}/usage.jsonl`);
    const applied = [...current.applied];
    const pending = log ? pendingSettlements(log, thread, applied) : [];
    for (const settlement of pending.slice(0, 8)) {
      const result = api.host.tryCall('ledger.settle', settlement);
      if (result.ok || result.error.includes('not_awaiting_settlement')) applied.push(settlement.request_id);
    }
    const polls = poll ? Math.min(current.polls + 1, SETTLE_POLLS) : 0;
    const recent = log === null ? null : new Set(lines(log).flatMap(row => row.kind === 'settlement' && row.thread === thread ? [row.request_id] : []));
    api.state.set({ ...saved(), settle: { thread, applied: recent ? applied.filter(id => recent.has(id)) : applied, polls } });
    if (polls < SETTLE_POLLS || pending.length > 8 && applied.length > current.applied.length)
      api.host.tryCall('events.schedule', { key: settleKey, delay_ms: polls < SETTLE_POLLS ? 60_000 : 1_000 });
  };
  const output = (run: SetupRun) => {
    let out = String(run.out);
    for (let reads = 0; reads < 16; reads++) {
      const read = api.host.tryCall('process.exchange', { session, wait_ms: 0 });
      const chunks = read.ok ? read.value.messages as { data?: string }[] : [];
      if (!chunks.length) break;
      out = (out + chunks.map(chunk => chunk.data ?? '').join('')).slice(-OUTPUT_BYTES);
    }
    return out;
  };
  // The host reports no exit status for a managed process, so setup.mjs prints a result or error line as its last output.
  api.on('process_event', ({ session: id, kind }) => {
    const run = saved().setup;
    if (id !== session || !plain(run)) return;
    const out = output(run);
    if (kind !== 'exit') {
      const link = run.shown ? null : /^OMD_CURSOR_LINK (\S+)$/m.exec(out)?.[1];
      if (link) { say('Approve Oh My Diff in your browser to enroll Cursor; if it does not open, open this link:'); say(link); }
      return void api.state.set({ ...saved(), setup: { ...run, out, shown: run.shown || !!link } });
    }
    api.host.tryCall('process.stop', { session });
    api.host.tryCall('events.cancel', { key: setupKey });
    api.state.set({ ...saved(), setup: null });
    const result = marker(out, 'RESULT');
    if (!result) {
      const failure = marker(out, 'ERROR') ?? out.trim().split('\n').pop() ?? '';
      return void say(`Cursor setup failed: ${failure || 'no output'}`, true);
    }
    let done: Required<Pick<State, 'sdk' | 'data' | 'accounts' | 'models'>>;
    try { done = JSON.parse(result); } catch { return void say('Cursor setup returned an unreadable result; run /cursor setup again', true); }
    api.state.set({ ...saved(), ...done });
    const started = ensure(true);
    report(statuses());
    if (!started) return void say('Cursor setup finished, but the provider did not start; restart OMD+ and run /cursor', true);
    const account = done.accounts.find(item => item.name === run.account);
    say(`Cursor account ${run.account} is ready${account?.account ? ` for ${account.account}` : ''}; pick its models with /model or switch with /profile`);
  });
  api.on('channel', ({ channel, data }) => {
    const { account: name = 'default', result } = (data ?? {}) as { account?: string; result?: State & { accounts: Account[] } };
    if (channel === `${api.package.id}/removed` && result) {
      api.state.set({ ...saved(), ...result });
      if (result.accounts.length) { ensure(true); return void report(statuses()); }
      api.host.tryCall('providers.unregister', { id: service });
      return void api.state.set({ ...saved(), published: false });
    }
    if (channel !== `${api.package.id}/setup`) return;
    const twin = (saved().accounts ?? []).find(item => item.name !== name && limitId(item.name) === limitId(name));
    if (twin) return void say(`Cursor setup did not start: account ${name} would share usage limits with account ${twin.name}; pick a name that differs by more than _ and -`, true);
    const installed = api.host.tryCall('packages.list', { fields: ['id', 'path'] });
    const mod = installed.ok ? installed.value.packages.find(item => item.id === api.package.id)?.path : null;
    if (!mod) return void say('Cursor setup could not find the installed mod; enable it in /mods and run /cursor setup again', true);
    const found = api.host.tryCall('process.which', { names: ['node'], sandbox: 'none' });
    const node = found.ok ? found.value.found[0] : null;
    if (!node) return void say(`Cursor setup did not start: ${found.ok ? NODE_MISSING : found.error}`, true);
    api.host.tryCall('process.stop', { session });
    const started = api.host.tryCall('process.start', { session, name: 'node', path: node.path, sha256: node.sha256,
      arguments: [`${mod}/setup.mjs`, name], sandbox: 'none', framing: 'raw', notify: ['output', 'exit'] });
    if (!started.ok) return void say(`Cursor setup did not start: ${started.error}`, true);
    api.state.set({ ...saved(), mod, setup: { out: '', shown: false, account: name } });
    api.host.tryCall('events.schedule', { key: setupKey, delay_ms: setupWindow });
  });
  api.on('start', () => {
    if (plain(saved().setup)) {
      api.host.tryCall('events.cancel', { key: setupKey });
      api.state.set({ ...saved(), setup: null });
    }
    ensure();
    api.host.tryCall('events.schedule', { key: probeKey, delay_ms: 1000 });
  });
  api.on('app_notification', ({ method, params }) => {
    const limits = method === 'account/rateLimits/updated' ? (params as { rateLimits?: { limitId?: string; primary?: Slot } } | null)?.rateLimits ?? {} : {};
    const account = (saved().accounts ?? []).find(item => limitId(item.name) === limits.limitId);
    const route = account ? accountRoute(account.name) : null;
    const current = route ? statuses()?.get(route) : null;
    const seen = usageWindows(limits);
    if (!route || !current || !seen.length) return;
    const { version, models } = current;
    const usage = [...seen, ...(current.usage ?? []).filter(slot => (slot.resets_at ?? 0) > Date.now() && !seen.some(fresh => fresh.label === slot.label))].slice(0, 4);
    api.host.tryCall('routes.status', { route, installed: true, signed_in: true, usage, ...version ? { version } : {}, ...models ? { models } : {} });
  });
  api.on('resume', () => { ensure(); });
  api.on('turn_start', () => {
    if (api.session().provider === provider) ensure();
  });
  api.on('turn_end', () => {
    if (api.session().provider === provider) settle(false);
  });
  api.on('timer', ({ key }) => {
    if (key === settleKey) settle(true);
    if (key === probeKey && refresh()) api.host.tryCall('events.schedule', { key: probeKey, delay_ms: PROBE_MS });
    if (key === setupKey && plain(saved().setup)) {
      api.host.tryCall('process.stop', { session });
      api.state.set({ ...saved(), setup: null });
      say(`Cursor setup timed out after ${setupWindow / 60_000} minutes without finishing; check your network and that pnpm and omd-mod work, then run /cursor setup again`, true);
    }
  });
  api.command('cursor', (args): Json => {
    const [action = 'doctor', name, extra] = String(args ?? '').trim().split(/\s+/).filter(Boolean);
    const usage = 'Usage: /cursor (doctor) | /cursor setup [NAME] | /cursor remove NAME | /cursor usage';
    const state = saved();
    if (action === 'setup' || action === 'login') {
      const account = name ?? 'default';
      if (extra !== undefined || !ACCOUNT.test(account)) return { display: `Account names start with a letter and use lowercase letters, digits, _ or - (at most 24). ${usage}` };
      const hop = api.host.tryCall('events.publish', { channel: 'setup', data: { account } });
      if (!hop.ok || hop.value.delivered === 0) return { display: 'Cursor setup could not be started; run /cursor setup again' };
      return { display: `Starting Cursor setup for account ${account}: it installs the Cursor SDK, then asks you to approve Oh My Diff in the browser; progress shows below` };
    }
    if (action === 'remove' && name && extra === undefined) {
      const account = (state.accounts ?? []).find(item => item.name === name);
      const mod = state.mod;
      if (!account || typeof mod !== 'string') return { display: account ? 'Run /cursor setup once in this OMD install, then try again' : `Unknown Cursor account ${name}` };
      const run = api.host.tryCall('exec.run', { program: 'node', argv: [`${mod}/setup.mjs`, name, '--remove'], sandbox: 'none', timeout_ms: 120_000 });
      const result = run.ok ? marker(run.value.stdout, 'RESULT') : undefined;
      if (!result) return { display: `Cursor account ${name} was not removed: ${run.ok ? marker(run.value.stdout, 'ERROR') ?? 'no result' : run.error.startsWith('exec_program_unavailable') ? NODE_MISSING : run.error}` };
      api.host.tryCall('events.publish', { channel: 'removed', data: { result: JSON.parse(result) as Json } });
      const forgot = api.host.tryCall('credentials.request', { action: 'remove', profile: account.secret });
      const revoke = 'the key stays valid at Cursor until you revoke "Oh My Diff" under API keys in your Cursor dashboard';
      return { display: `Removed Cursor account ${name}${forgot.ok && forgot.value.status === 'completed' ? ` and OMD's copy of its key; ${revoke}` : `; OMD kept its copy of the key, and ${revoke}`}` };
    }
    if (action !== 'usage' && action !== 'doctor') return { display: usage };
    if (typeof state.data !== 'string') return { display: 'Cursor is not set up; run /cursor setup.' };
    if (action === 'usage') return { display: usageReport(tail(`${state.data}/usage.jsonl`) ?? '') };
    const models = Array.isArray(state.models) ? state.models : [];
    const accounts = state.accounts ?? [];
    report(statuses());
    return { display: [
      `Cursor SDK ${state.sdk}`,
      ...accounts.map(account => `account ${account.name}: ${account.account ?? 'not reported'}; key expires ${typeof account.expires === 'number' ? new Date(account.expires).toISOString() : 'not reported'}${expired(account) ? ` (expired; run ${setupCommand(account.name)})` : ''}; default ${account.default}`),
      `models: ${state.published === true ? `${models.length} published to /model` : 'none published'}: ${models.map(model => model.slug).join(', ')}`,
      'tools: Cursor built-ins, ambient settings and MCP servers disabled; only OMD tools under OMD approvals',
      'billing: provider-billed route; charges settle into the OMD ledger as provider_reported costs',
      'context window: not reported by Cursor; the catalog assumes 200K and Cursor manages its own context',
      'usage and settled cost: /cursor usage'].join('\n') };
  }, { description: 'Set up Cursor accounts (setup [NAME] | remove NAME), show their status (doctor) or usage', args_hint: '[setup [NAME] | remove NAME | usage]' });
}
