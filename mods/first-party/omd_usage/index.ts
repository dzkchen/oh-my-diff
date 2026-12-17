import type { CostBasis, Json, Ledger, ModAPI, ModelResponse, TerminalComponent, TerminalListRow, TerminalPatch } from '../../api.d.ts';
import { cacheIdentity, cacheLifetime } from './cache_ttl.ts';
import type { CacheMemo } from './cache_ttl.ts';

type Tokens = { input: number | null; cached: number | null; write: number | null; output: number | null; reasoning: number | null };
type Reported = { usd: number; basis: 'provider_billed' | 'client_list_estimate' };
type Entry = {
  key: string; request: string; attempt: number; billing: number | null; thread: string; agent: string | null; kind: string; turn: string | null;
  provider: string; credential: string | null; route: string; requested: string; served: string | null; status: string;
  tokens: Tokens | null; estimated: boolean; window: number | null; cost: { microusd: number | null; basis: CostBasis };
  reported: Reported | null; overage: boolean; ttl: number | null; cache: ModelResponse['cache']; started: number; at: number; synthetic: string | null; revision: number;
};
type Sample = { scope: string; minutes: number | null; used: number; resets: number | null; at: number; seen: number };
type Hud = {
  thread: string | null; entries: Entry[]; dropped: number; shed: number; leadShed: number; counted: [string, number][]; owed: [number, string, boolean][]; alerted: { budget: number; level: number } | null; since: number | null; turn: string | null; detail: boolean;
  current: { model: string | null; provider: string | null; effort: string | null }; tick: number; room: { size: number | null; compact: number | null };
  compaction: { started: number; installed: number; start: number | null; end: number | null; trigger: string | null };
  reverted: number | null; samples: Sample[]; credits: string | null; spend: string | null; native: number | null;
  agents: Record<string, { role: string; status: string; at: number }>; tools: Record<string, { tool: string; at: number }>;
  plan: { done: number; total: number; step: string | null } | null;
  assembled: { at: number; bytes: number; categories: [string, number][] } | null;
};
type Allowance = { used: number; limit: number; requests: number; max: number };
type Snapshot = { open: boolean; ledger: Ledger | null; error: string | null; allowance: Allowance | null; hud: Hud };
type Charge = { kind: 'billed' | 'estimate' | 'pending' | 'included' | 'unknown' | 'none'; usd: number | null; list: number | null };

const MAX_ENTRIES = 120;
const MAX_BYTES = 52_000;
const MAX_SAMPLES = 32;
const MAX_COUNTED = 512;
const tag = (key: string) => { let hash = 2166136261; for (const char of key) hash = Math.imul(hash ^ char.codePointAt(0)!, 16777619) >>> 0; return hash.toString(36); };
const HUD: Hud = {
  thread: null, entries: [], dropped: 0, shed: 0, leadShed: 0, counted: [], owed: [], alerted: null, since: null, turn: null, detail: false, current: { model: null, provider: null, effort: null }, tick: 0, room: { size: null, compact: null },
  compaction: { started: 0, installed: 0, start: null, end: null, trigger: null }, reverted: null, samples: [], credits: null, spend: null, native: null, agents: {}, tools: {}, plan: null, assembled: null,
};
const EMPTY: Snapshot = { open: false, ledger: null, error: null, allowance: null, hud: HUD };
const SPARK = ' .:-=+*#';

export default function activate(api: ModAPI) {
  api.builtins({ commands: { replace: { usage: 'usage' } } });
  const categories = api.settings.categories === true;
  const budget = typeof api.settings.budget_usd === 'number' && api.settings.budget_usd > 0 ? api.settings.budget_usd : null;
  const saved = (): Snapshot => {
    const stored = api.state.get() as Partial<Snapshot> | null ?? {};
    return { ...EMPTY, ...stored, hud: { ...HUD, ...stored.hud } };
  };
  const save = (state: Snapshot) => api.state.set(state as unknown as Json);
  const hud = (change: (hud: Hud) => void) => { const state = saved(); change(state.hud); save(state); };
  const object = (value: unknown): Record<string, any> => value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, any> : {};
  const number = (value: unknown) => typeof value === 'number' && Number.isFinite(value) ? value : null;
  const visible = (value: string, limit = 160) => [...value.replace(/[\u0000-\u001f\u007f-\u009f]/g, '?')].slice(0, limit).join('');
  const fit = (text: string, max: number) => [...text].length > max ? `${[...text].slice(0, max - 1).join('')}…` : text;
  const paid = (cost: Record<string, Json> | null) => typeof cost?.settled_task_charge_microusd === 'number' && cost.settled_task_charge_microusd > 0 ? `Paid API use: $${(cost.settled_task_charge_microusd / 1e6).toFixed(2)}` : null;
  const usd = (value: number) => `$${value < 10 ? value.toFixed(2) : value.toFixed(1)}`;
  const count = (n: number) => { const r = Math.round(n); return r < 1000 ? String(r) : r < 9_950 ? `${(r / 1e3).toFixed(1)}k` : r < 999_500 ? `${Math.round(r / 1e3)}k` : `${(r / 1e6).toFixed(1)}M`; };
  const span = (ms: number) => {
    const minutes = Math.max(0, Math.round(ms / 60000));
    return minutes < 60 ? `${minutes}m` : minutes < 2880 ? `${Math.floor(minutes / 60)}h${String(minutes % 60).padStart(2, '0')}m` : `${Math.round(minutes / 1440)}d`;
  };
  const account = (scope: string) => `${visible(scope.charAt(0).toUpperCase() + scope.slice(1), 24)} account`;
  const windowName = (minutes: number | null) => minutes === null ? 'window' : minutes % 1440 === 0 ? `${minutes / 1440}d` : minutes % 60 === 0 ? `${minutes / 60}h` : `${minutes}m`;
  const text = (id: string, label: string, body: string): TerminalComponent => ({ type: 'text', id, label, text: visible(body, 4000) });
  const multiline = (id: string, label: string, lines: string[]): TerminalComponent => ({ type: 'text', id, label, text: lines.map(line => line.replace(/[\u0000-\u0009\u000b-\u001f\u007f-\u009f]/g, '?')).join('\n').slice(0, 4000) });

  const nativeUsd = (thread: string | null, fallback: number | null) => {
    const read = thread ? api.host.tryCall('app.request', { method: 'account/usage/read', params: { threadId: thread } }) : null;
    if (!read?.ok) return fallback;
    const micros = number(object(object(read.value).threadUsage).nativeUsageUsdMicros);
    return micros === null ? null : micros / 1e6;
  };
  const capture = (state: Snapshot, usage = true): Snapshot => {
    const task = api.host.tryCall('task.status', null);
    const cost = object(task.ok ? task.value.ledger.cost : null);
    const limits = object(task.ok ? task.value.limits : null);
    const attempts: Record<string, any>[] = Array.isArray(cost.attempts) ? cost.attempts.map(object) : [];
    const entries = state.hud.entries.map(entry => {
      const settled = attempts.find(attempt => attempt.request === entry.billing);
      return entry.cost.basis === 'unsettled' && settled && number(settled.settled_microusd) !== null
        ? { ...entry, cost: { microusd: settled.settled_microusd, basis: (settled.provider_billed === true ? 'provider_reported' : 'settled') as CostBasis }, revision: entry.revision + 1 } : entry;
    });
    let shed = state.hud.shed;
    let leadShed = state.hud.leadShed;
    let counted = state.hud.counted;
    const owed = state.hud.owed.filter(([id, name, lead]) => {
      const attempt = attempts.find(attempt => attempt.request === id);
      const microusd = number(attempt?.settled_microusd);
      if (microusd === null) return true;
      const seen = counted.find(([other]) => other === name)?.[1] ?? 0;
      shed += Math.max(0, microusd / 1e6 - seen);
      if (lead && attempt?.provider_billed !== true) leadShed += Math.max(0, microusd / 1e6 - seen);
      counted = [...counted.filter(([other]) => other !== name), [name, Math.max(microusd / 1e6, seen)] as [string, number]].slice(-MAX_COUNTED);
      return false;
    });
    return {
      ...state,
      ledger: task.ok ? { ...task.value.ledger, cost: { settled_task_charge_microusd: number(cost.settled_task_charge_microusd) } } : state.ledger,
      error: task.ok ? null : `Task status unavailable: ${visible(task.error, 120)}`,
      allowance: task.ok && number(limits.exposure_microusd) ? { used: number(cost.retained_exposure_upper_bound_microusd) ?? 0, limit: limits.exposure_microusd, requests: attempts.length, max: number(limits.requests) ?? 0 } : null,
      hud: { ...state.hud, entries, owed, shed, leadShed, counted, native: usage ? nativeUsd(state.hud.thread, state.hud.native) : state.hud.native },
    };
  };

  const charge = (entry: Entry): Charge => {
    const list = entry.reported?.basis === 'client_list_estimate' ? entry.reported.usd : null;
    if (entry.synthetic || entry.cost.basis === 'synthetic') return { kind: 'none', usd: null, list: null };
    if (entry.reported?.basis === 'provider_billed') return { kind: 'billed', usd: entry.reported.usd, list: null };
    if (entry.cost.basis === 'provider_reported' && entry.cost.microusd !== null) return { kind: 'billed', usd: entry.cost.microusd / 1e6, list: null };
    if (entry.cost.basis === 'settled' && entry.cost.microusd !== null) return { kind: 'estimate', usd: entry.cost.microusd / 1e6, list };
    if (entry.cost.basis === 'unsettled') return { kind: 'pending', usd: null, list };
    if (entry.cost.basis === 'included_subscription') return { kind: 'included', usd: null, list };
    return { kind: 'unknown', usd: null, list };
  };
  const totals = (entries: Entry[]) => entries.map(charge).reduce((sum, item) => ({
    billed: sum.billed + (item.kind === 'billed' ? item.usd! : 0), estimate: sum.estimate + (item.kind === 'estimate' ? item.usd! : 0),
    pending: sum.pending + (item.kind === 'pending' ? 1 : 0), included: sum.included + (item.kind === 'included' ? 1 : 0),
    list: sum.list + (item.list ?? 0), unknown: sum.unknown + (item.kind === 'unknown' ? 1 : 0),
  }), { billed: 0, estimate: 0, pending: 0, included: 0, list: 0, unknown: 0 });
  const requests = (n: number) => `${n} request${n === 1 ? '' : 's'}`;
  const spendText = (sum: ReturnType<typeof totals>, native: number | null = null) => [
    sum.billed ? `${usd(sum.billed)} billed` : '', native !== null ? `${usd(native)} native` : sum.estimate ? `~${usd(sum.estimate)} configured-rate est.` : '',
    sum.included ? `${requests(sum.included)} included${sum.list ? ` (~${usd(sum.list)} list-equivalent)` : ''}` : '',
    sum.pending ? `${requests(sum.pending)} unsettled` : '', sum.unknown ? `${requests(sum.unknown)}, cost unknown` : '',
  ].filter(Boolean).join(' · ') || 'no priced requests';

  const outlay = (hud: Hud) => {
    const sum = totals(hud.entries);
    const native = hud.native === null ? 0 : hud.native - totals(hud.entries.filter(entry => isLead(hud, entry))).estimate - hud.leadShed;
    return sum.billed + sum.estimate + hud.shed + native;
  };
  const unpriced = (hud: Hud) => { const sum = totals(hud.native === null ? hud.entries : hud.entries.filter(entry => !isLead(hud, entry))); return sum.pending + sum.unknown; };
  const gap = (hud: Hud) => unpriced(hud) ? `; ${unpriced(hud)} ${unpriced(hud) === 1 ? 'request has' : 'requests have'} no price yet, so the real spend is higher` : '';
  const level = (spent: number) => budget === null ? 0 : spent >= budget ? 100 : spent >= budget * 0.8 ? 80 : 0;

  const isLead = (hud: Hud, entry: Entry) => entry.kind === 'main' && !entry.agent && (hud.thread === null || entry.thread === hud.thread);
  const leads = (hud: Hud) => hud.entries.filter(entry => isLead(hud, entry) && entry.tokens?.input !== null && entry.tokens !== null);
  const context = (hud: Hud) => {
    const last = leads(hud).at(-1);
    if (!last) return null;
    const used = (last.tokens!.input ?? 0) + (last.tokens!.output ?? 0);
    const stale = hud.compaction.end !== null && hud.compaction.end > last.at ? 'compacted since'
      : hud.reverted !== null && hud.reverted > last.at ? 'rewound since'
        : hud.current.model && hud.current.model !== last.requested || hud.current.provider && hud.current.provider !== last.provider ? 'route switched since' : null;
    return { last, used, window: last.window ?? hud.room.size, stale };
  };
  const cacheTtl = (hud: Hud, last: Entry) => {
    const observation = (entry: Entry) => ({ provider: entry.provider, route: entry.route, credential: entry.credential,
      requested_model: entry.requested, served_model: entry.served, usage: { omd_cache_ttl_seconds: entry.ttl }, cache: entry.cache, cost: entry.cost });
    const identity = cacheIdentity(observation(last));
    const same = hud.entries.filter(entry => entry.cache && Number.isFinite(entry.started) && isLead(hud, entry) && !entry.synthetic && (entry.status === 'completed' || entry.status === 'incomplete')
      && cacheIdentity(observation(entry)) === identity).sort((a, b) => a.started - b.started || a.at - b.at);
    let memo: CacheMemo | null = null;
    for (const entry of same) memo = cacheLifetime(observation(entry), 0, entry.started, memo);
    return memo && memo.ttl > 0 ? { at: memo.expires, reported: memo.reported } : null;
  };
  const quota = (hud: Hud, now: number) => {
    const groups = new Map<string, Sample[]>();
    for (const sample of hud.samples) groups.set(`${sample.scope}/${sample.minutes}`, [...groups.get(`${sample.scope}/${sample.minutes}`) ?? [], sample]);
    return [...groups.values()].map(samples => {
      const current = samples.at(-1)!;
      const passed = current.resets !== null && now > current.resets;
      const period = samples.filter(sample => sample.resets === current.resets || sample.resets !== null && current.resets !== null && Math.abs(sample.resets - current.resets) < 60000);
      const first = period[0];
      const horizon = Math.max(300000, (current.minutes ?? 0) * 6000);
      const rate = period.length > 1 && current.at - first.at >= horizon ? (current.used - first.used) / (current.at - first.at) : null;
      const projected = rate !== null && current.resets !== null && !passed ? Math.max(0, Math.round(current.used + rate * (current.resets - now))) : null;
      return { name: `${account(current.scope)} ${windowName(current.minutes)}`, current, passed, projected, samples: period.length, spanned: current.at - first.at };
    }).sort((a, b) => a.current.scope.localeCompare(b.current.scope) || (a.current.minutes ?? 0) - (b.current.minutes ?? 0));
  };

  const record = (hud: Hud, entry: Entry) => {
    const rank = (item: Entry) => (item.tokens && !item.estimated ? 2 : 0) + (item.cost.basis === 'settled' ? 1 : 0);
    const plain = (item: Entry) => JSON.stringify({ ...item, revision: 0, turn: null });
    const index = hud.entries.findIndex(item => item.key === entry.key);
    const old = hud.entries[index];
    if (!old) hud.entries.push(entry);
    else if (rank(entry) >= rank(old) && plain(entry) !== plain(old)) hud.entries[index] = { ...entry, turn: old.turn, revision: old.revision + 1 };
    hud.entries.sort((a, b) => a.at - b.at);
    const before = hud.entries.length;
    let size = JSON.stringify(hud).length;
    while (hud.entries.length > 1 && (hud.entries.length > MAX_ENTRIES || size > MAX_BYTES)) {
      const gone = hud.entries.shift()!;
      const item = charge(gone);
      const cost = item.kind === 'billed' || item.kind === 'estimate' ? item.usd! : 0;
      const name = tag(gone.key);
      const seen = hud.counted.find(([other]) => other === name)?.[1] ?? 0;
      hud.shed += Math.max(0, cost - seen);
      if (item.kind === 'estimate' && isLead(hud, gone)) hud.leadShed += Math.max(0, cost - seen);
      if (cost) hud.counted = [...hud.counted.filter(([other]) => other !== name), [name, Math.max(cost, seen)] as [string, number]].slice(-MAX_COUNTED);
      if (item.kind === 'pending' && gone.billing !== null) hud.owed = [...hud.owed.filter(([, other]) => other !== name), [gone.billing, name, isLead(hud, gone)] as [number, string, boolean]].slice(-64);
      size -= JSON.stringify(gone).length + 1;
    }
    const extra = before - hud.entries.length;
    if (extra > 0) {
      hud.dropped += extra;
      hud.since = hud.entries[0].at;
    }
  };

  const limits = (hud: Hud, params: Record<string, any>, now: number) => {
    const snapshot = object(params.rateLimits);
    const scope = typeof snapshot.limitId === 'string' && snapshot.limitId ? snapshot.limitId : 'codex';
    for (const name of ['primary', 'secondary']) {
      const slot = object(snapshot[name]);
      const used = number(slot.usedPercent);
      if (used === null) continue;
      const minutes = number(slot.windowDurationMins);
      const at = number(slot.resetsAt);
      const resets = at === null ? null : at < 1e12 ? at * 1000 : at;
      const group = hud.samples.filter(sample => sample.scope === scope && sample.minutes === minutes);
      const latest = group.at(-1);
      if (latest && latest.used === used && latest.resets === resets) latest.seen = now;
      else hud.samples.push({ scope, minutes, used, resets, at: now, seen: now });
    }
    const credits = object(snapshot.credits);
    if (scope === 'codex' && 'individualLimit' in snapshot) {
      const cap = object(snapshot.individualLimit);
      const amount = (value: unknown) => typeof value === 'string' ? `${cap.unit === 'usd' ? '$' : ''}${visible(value, 16)}${cap.unit === 'usd' ? '' : ' credits'}` : null;
      const [used, limit, at] = [amount(cap.used), cap.limit === 'unlimited' ? 'unlimited' : amount(cap.limit), number(cap.resetsAt)];
      hud.spend = used && limit ? `${limit === 'unlimited' ? `${used} spent, no cap` : `${used} of ${limit} (${number(cap.remainingPercent) ?? '?'}% left)`}${at === null ? '' : ` · resets in ${span((at < 1e12 ? at * 1000 : at) - now)}`}` : null;
    }
    if (scope === 'codex' && Object.keys(credits).length) hud.credits = credits.unlimited ? 'unlimited' : credits.hasCredits ? `balance ${visible(String(credits.balance ?? '?'), 24)}` : 'none';
    const kept: Sample[] = [];
    for (const sample of [...hud.samples].reverse()) {
      const peers = kept.filter(item => item.scope === sample.scope && item.minutes === sample.minutes).length;
      if (peers < MAX_SAMPLES && now - sample.at <= Math.max((sample.minutes ?? 0) * 60000, 3600000)) kept.unshift(sample);
    }
    hud.samples = kept.slice(-4 * MAX_SAMPLES);
  };

  const warn = () => {
    if (budget === null) return;
    const state = saved(); const spent = outlay(state.hud); const reached = level(spent);
    const seen = state.hud.alerted?.budget === budget ? state.hud.alerted.level : 0;
    if (reached === seen) return;
    const shown = reached < seen || api.host.tryCall('terminal.notice', { id: 'omd_usage_budget', text: `Usage: ${reached}% of the ${usd(budget)} soft budget reached (${usd(spent)} spent${gap(state.hud)})`, kind: reached === 100 ? 'error' : 'warning', placement: 'toast', ttl_ms: 10_000 }).ok;
    if (shown) hud(h => { h.alerted = { budget, level: reached }; });
  };

  const expanded = (state: Snapshot, now: number): TerminalComponent[] => {
    const h = state.hud; const current = context(h);
    const lead = h.entries.filter(entry => isLead(h, entry)); const workers = h.entries.filter(entry => !isLead(h, entry) && (entry.kind !== 'main' || entry.agent));
    const inherited = h.entries.filter(entry => entry.kind === 'main' && !entry.agent && h.thread !== null && entry.thread !== h.thread);
    const tokens = (entries: Entry[]) => entries.reduce((sum, entry) => ({ input: sum.input + (entry.tokens?.input ?? 0), cached: sum.cached + (entry.tokens?.cached ?? 0), write: sum.write + (entry.tokens?.write ?? 0), output: sum.output + (entry.tokens?.output ?? 0), unmeasured: sum.unmeasured + (entry.tokens ? 0 : 1), writes: sum.writes || entry.tokens?.write !== null && entry.tokens?.write !== undefined }), { input: 0, cached: 0, write: 0, output: 0, unmeasured: 0, writes: false });
    const leadTokens = tokens(lead);
    const contextLines: string[] = [];
    if (current) {
      const last = current.last;
      contextLines.push(`Model ${visible(last.served ?? last.requested, 60)}${last.served && last.served !== last.requested ? ` (requested ${visible(last.requested, 40)})` : ''} · ${visible(last.provider, 30)} · route ${visible(last.route, 30)}${h.current.effort ? ` · reasoning ${visible(h.current.effort, 20)}` : ''}`);
      contextLines.push(`Last response: input ${count(last.tokens!.input ?? 0)} + output ${count(last.tokens!.output ?? 0)}${current.window ? ` of ${count(current.window)} (${Math.round(current.used / current.window * 100)}%)` : ' · window unknown'}${last.estimated ? ' · estimated by the adapter' : ''} · ${span(now - last.at)} ago${current.stale ? ` · stale: ${current.stale}` : ''}`);
      if (h.room.compact && current.window) contextLines.push(`Auto-compact at ${count(h.room.compact)} · reserve ${count(Math.max(0, current.window - h.room.compact))} · headroom ${count(Math.max(0, h.room.compact - current.used))}`);
      else if (current.window) contextLines.push(`Headroom ${count(Math.max(0, current.window - current.used))} · no auto-compact limit configured`);
      const recent = lead.filter(entry => entry.tokens?.input !== null && entry.tokens !== null && (h.compaction.end === null || entry.at > h.compaction.end)).slice(-6);
      const steps = recent.slice(1).map((entry, index) => (entry.tokens!.input ?? 0) - (recent[index].tokens!.input ?? 0)).filter(step => step > 0);
      if (steps.length >= 2) {
        const growth = steps.reduce((a, b) => a + b, 0) / steps.length;
        const room = (h.room.compact ?? current.window ?? 0) - current.used;
        contextLines.push(`Observed growth ~${count(Math.round(growth))}/request${room > 0 ? ` · approx. ${Math.floor(room / growth)} more requests at this rate before ${h.room.compact ? 'auto-compact' : 'the window fills'}` : ''}`);
      }
    } else contextLines.push('No response observed in this conversation yet');
    if (h.assembled) contextLines.push(`Assembled request ${span(now - h.assembled.at)} ago: ~${count(Math.round(h.assembled.bytes / 4))} tokens (bytes/4, approximate) · ${h.assembled.categories.map(([kind, bytes]) => `${kind} ${Math.round(bytes / h.assembled!.bytes * 100)}%`).join(' · ')}`);
    const { compaction } = h;
    if (compaction.started) contextLines.push(`Compaction: ${compaction.installed} installed of ${compaction.started} started${compaction.start !== null && (compaction.end === null || compaction.end < compaction.start) ? ' · last one running or not installed (vetoed or failed)' : ''}`);

    const last = current?.last;
    const cache = last ? cacheTtl(h, last) : null;
    const expires = cache?.at ?? null;
    const cacheLines = [
      `Conversation input ${count(leadTokens.input)} · cache read ${count(leadTokens.cached)} (${leadTokens.input ? Math.round(leadTokens.cached / leadTokens.input * 100) : 0}% of input) · cache write ${leadTokens.writes ? count(leadTokens.write) : 'not reported'} · output ${count(leadTokens.output)}${leadTokens.unmeasured ? ` · ${leadTokens.unmeasured} without usage` : ''}`,
      ...(last?.tokens?.input ? [`Last request: ${Math.round((last.tokens.cached ?? 0) / last.tokens.input * 100)}% cache hit`] : []),
      ...(expires === null ? [] : [expires > now ? `Cache expiry: ~${span(expires - now)} left (${cache!.reported ? 'provider TTL' : 'estimated TTL'}; projection, not guaranteed)` : 'Cache expiry: TTL passed; the next request likely writes the prefix again']),
    ];
    const workerTokens = tokens(workers);
    const costLines = [`This conversation: ${spendText(totals(lead), h.native)}`, ...(workers.length ? [`Workers: ${spendText(totals(workers))} · ${count(workerTokens.input + workerTokens.output)} tokens`] : []),
      ...(inherited.length ? [`Inherited from the parent session: ${inherited.length} requests (${spendText(totals(inherited))})`] : []),
      ...(h.entries.some(entry => entry.overage) ? ['Subscription overage: not reported by the provider (unknown)'] : []),
      ...[paid(state.ledger?.cost && typeof state.ledger.cost === 'object' && !Array.isArray(state.ledger.cost) ? state.ledger.cost : null)].filter(line => line !== null),
      ...(state.allowance ? [`Task allowance: up to ${usd(state.allowance.used / 1e6)} of ${usd(state.allowance.limit / 1e6)} (${Math.round(state.allowance.used / state.allowance.limit * 100)}%)`] : []),
      `Retained: ${h.entries.length} requests${h.since ? ` since ${span(now - h.since)} ago` : ''}${h.dropped ? ` · ${h.dropped} older dropped (not in these totals)` : ''}; totals are not lifetime spend`,
      ...(budget !== null ? [`Soft budget ${usd(budget)}: ${usd(outlay(h))} spent${gap(h)} (warning only, not a spending limit)`] : [])];
    const quotaLines = quota(h, now).map(slot => `${slot.name}: ${slot.current.used}% used${slot.current.resets ? slot.passed ? ` · reset passed ${span(now - slot.current.resets)} ago, awaiting a new reading` : ` · resets in ${span(slot.current.resets - now)}` : ' · reset time not reported'} · observed ${span(now - slot.current.seen)} ago${slot.projected !== null ? ` · projection ~${Math.min(slot.projected, 999)}% at reset (${slot.samples} samples over ${span(slot.spanned)})` : ' · insufficient data for a projection'}`);
    if (h.credits) quotaLines.push(`Codex account Extra-usage credits: ${h.credits}`);
    if (h.spend) quotaLines.push(`Codex account monthly spend: ${h.spend}`);
    const agents = Object.entries(h.agents);
    const activity = [
      ...(h.plan ? [`Task progress ${h.plan.done}/${h.plan.total}${h.plan.step ? ` · now: ${visible(h.plan.step, 80)}` : ''}`] : []),
      ...agents.slice(-6).map(([id, agent]) => {
        const spend = totals(workers.filter(entry => entry.agent === id));
        return `${visible(agent.role, 30)} ${id.slice(0, 8)} · ${agent.status} · ${spendText(spend)}`;
      }),
      ...(Object.keys(h.tools).length ? [`Running tools: ${Object.values(h.tools).map(tool => visible(tool.tool, 40)).join(', ')}`] : []),
    ];
    const children: TerminalComponent[] = ([
      ['omd_usage_context', 'Context', contextLines], ['omd_usage_cache', 'Tokens and cache', cacheLines],
      ['omd_usage_spend', 'Cost', costLines], ['omd_usage_quota', 'Quota windows', quotaLines], ['omd_usage_activity', 'Tasks, agents and tools', activity],
    ] as const).filter(([, , lines]) => lines.length).map(([id, label, lines]) => multiline(id, label, [...lines]));
    if (h.detail) {
      const recent = h.entries.slice(-20);
      const peak = Math.max(1, ...recent.map(entry => (entry.tokens?.input ?? 0) + (entry.tokens?.output ?? 0)));
      children.push(text('omd_usage_spark', 'Tokens per request, last 20', `Tokens/request ${recent.map(entry => entry.tokens ? SPARK[Math.round(((entry.tokens.input ?? 0) + (entry.tokens.output ?? 0)) / peak * (SPARK.length - 1))] : '?').join('')} (peak ${count(peak)})`));
      const rows: TerminalListRow[] = h.entries.slice(-40).reverse().map(entry => {
        const item = charge(entry);
        const label = fit(`${isLead(h, entry) ? 'chat' : entry.agent ? `agent ${entry.agent.slice(0, 6)}` : entry.kind} #${entry.billing ?? '-'}.${entry.attempt} ${entry.served ?? entry.requested} ${entry.tokens ? `in ${count(entry.tokens.input ?? 0)} c ${count(entry.tokens.cached ?? 0)} out ${count(entry.tokens.output ?? 0)}` : 'no usage'} ${item.usd !== null ? usd(item.usd) : ''} ${item.kind}${entry.revision ? ` r${entry.revision}` : ''} ${span(now - entry.at)}`, 120);
        return { value: entry.key.slice(0, 120), label: visible(label, 120), spans: [{ text: visible(label, 120), tone: item.kind === 'unknown' || item.kind === 'pending' ? 'attention' : 'normal' }] };
      });
      if (rows.length) children.push({ type: 'list', id: 'omd_usage_requests', label: 'Recent requests', rows, height: Math.min(10, rows.length), action: { command: 'usage', args: 'noop' } });
    }
    return children;
  };

  const view = (ledger: Ledger | null): TerminalPatch => {
    const state = saved();
    const keybindings = { 'Alt+a': { command: 'usage', args: 'toggle' } };
    if (!state.open) return { keybindings };
    const now = Date.now();
    const effective = ledger ?? state.ledger;
    const children: TerminalComponent[] = [
      ...(state.error ? [text('omd_usage_error', 'Status', state.error)] : []),
      text('omd_usage_keys', 'Keys', 'Esc or Alt+a closes · Tab moves between buttons · Enter presses one'),
      ...expanded({ ...state, ledger: effective }, now),
      { type: 'button', id: 'omd_usage_refresh', label: 'Refresh usage', text: 'Refresh', action: { command: 'usage', args: 'refresh' } },
      { type: 'button', id: 'omd_usage_detail', label: state.hud.detail ? 'Show compact usage' : 'Show expanded usage', text: state.hud.detail ? 'Compact' : 'Expanded', action: { command: 'usage', args: state.hud.detail ? 'compact' : 'expanded' } },
      { type: 'button', id: 'omd_usage_codex', label: "Open Codex's usage menu", text: 'Codex usage', action: { command: 'usage', args: 'codex' } },
      { type: 'button', id: 'omd_usage_close', label: 'Close usage', text: 'Close', action: { command: 'usage', args: 'close' } },
    ];
    return { sites: { dialog: { mode: 'replace', components: [{ type: 'dialog', id: 'omd_usage_dialog', label: 'Usage', title: 'Usage', children }] } }, keybindings };
  };

  const write = (values: { [key: string]: Json }, done: string) => {
    const written = api.host.tryCall('settings.write', { values });
    return { display: written.ok ? `${done}; applies when the mod reloads at the next turn` : `Usage settings unchanged: ${written.error}` };
  };
  api.command('usage', value => {
    const [argument = '', choice = ''] = String(value ?? '').trim().split(/\s+/);
    if (argument === 'budget') {
      return choice !== '' && Number.isFinite(Number(choice)) && Number(choice) >= 0 ? write({ budget_usd: Number(choice) }, Number(choice) ? `Soft budget ${usd(Number(choice))}` : 'Soft budget removed')
        : { display: `usage: /usage budget USD (0 removes it; now ${budget === null ? 'none' : usd(budget)})` };
    }
    if (argument === 'roles') {
      return choice === 'on' || choice === 'off' ? write({ categories: choice === 'on' }, `Category drilldown ${choice}`)
        : { display: `usage: /usage roles on|off (now ${categories ? 'on' : 'off'})` };
    }
    const state = saved();
    if (argument === 'codex') {
      save({ ...state, open: false });
      const invoked = api.host.tryCall('commands.invoke', { command: 'usage' });
      if (invoked.ok && !('status' in invoked.value)) return null;
      return { display: `Codex's usage menu is unavailable: ${invoked.ok ? 'declined' : invoked.error}` };
    }
    if (argument === 'noop') return null;
    if (argument === 'close' || argument === 'toggle' && state.open) save({ ...state, open: false });
    else if (argument === 'expanded' || argument === 'compact') save({ ...state, hud: { ...state.hud, detail: argument === 'expanded' } });
    else save({ ...state, open: true });
    const asked = api.host.tryCall('events.publish', { channel: 'refresh', data: null });
    return asked.ok ? null : { display: `Usage refresh unavailable: ${asked.error}` };
  }, { description: 'Usage dialog: context, cache, cost and quota; budget USD sets a soft budget, roles on|off the per-role breakdown, codex opens Codex\'s usage menu', args_hint: '[toggle|budget USD|roles on|off|codex]' });
  api.on('channel', ({ channel }) => {
    if (channel !== 'omd_usage/refresh') return;
    const fresh = capture(saved());
    save({ ...fresh, hud: { ...fresh.hud, tick: fresh.hud.tick + 1 } });
    if (expiry() !== null) ticker.start();
  });
  api.on('terminal', input => view(input.ledger));
  api.on('component_event', event => {
    if (event.component === 'omd_usage_dialog' && event.kind === 'close') save({ ...saved(), open: false });
  });

  const configure = () => {
    const session = api.host.tryCall('session.info', null);
    const config = api.host.tryCall('app.request', { method: 'config/read', params: {} });
    const values = object(config.ok ? object(config.value).config : null);
    hud(state => {
      const thread = session.ok ? session.value.thread_id : state.thread;
      if (thread !== state.thread) state.leadShed = 0;
      state.thread = thread;
      state.current = { model: session.ok ? session.value.model : state.current.model, provider: session.ok ? session.value.provider : state.current.provider,
        effort: typeof values.model_reasoning_effort === 'string' ? values.model_reasoning_effort : state.current.effort };
      state.room = { size: number(values.model_context_window), compact: number(values.model_auto_compact_token_limit) };
      state.samples = [];
      state.credits = null;
      state.spend = null;
      state.native = null;
    });
    const read = api.usage.rateLimits();
    if (read.available) hud(state => limits(state, object(read.value), Date.now()));
  };
  api.on('start', configure);
  api.on('resume', configure);
  const expiry = () => { const state = saved(); const last = context(state.hud)?.last; return last ? cacheTtl(state.hud, last)?.at ?? null : null; };
  const ticker = api.time.every('countdown', 60_000, () => {
    if (!saved().open) return false;
    hud(state => { state.tick += 1; });
    return (expiry() ?? 0) > Date.now();
  });
  api.on('model_response', response => {
    const usage = object(response.usage);
    const summary = api.usage.summarize(response);
    const reported = object(usage.omd_reported_cost);
    hud(state => record(state, {
      key: `${response.request_id}#${response.attempt}`, request: response.request_id, attempt: response.attempt, billing: response.ledger_request,
      thread: response.scope.thread_id, agent: response.scope.agent_id, kind: response.scope.kind, turn: response.scope.kind === 'main' ? state.turn : null,
      provider: response.provider, credential: response.credential, route: response.route, requested: response.requested_model, served: response.served_model, status: response.status,
      tokens: summary.measured ? { input: summary.tokens.input, cached: summary.tokens.cached, write: summary.tokens.cache_write, output: summary.tokens.output, reasoning: summary.tokens.reasoning } : null,
      estimated: usage.omd_usage_estimated === true, window: response.context_window, cost: { microusd: response.cost.microusd, basis: response.cost.basis },
      reported: number(reported.usd) !== null && (reported.basis === 'provider_billed' || reported.basis === 'client_list_estimate') ? { usd: reported.usd, basis: reported.basis } : null,
      overage: usage.omd_subscription_charge === 'unknown', ttl: number(usage.omd_cache_ttl_seconds), cache: response.cache, started: response.timing.started_at_ms,
      at: response.timing.started_at_ms + response.timing.duration_ms, synthetic: response.synthetic, revision: 0,
    }));
    warn();
    if (expiry() !== null) ticker.start();
  });
  api.on('turn_start', ({ turn_id }) => hud(state => { state.turn = turn_id; }));
  api.on('turn_end', () => {
    const state = capture(saved(), saved().open || budget !== null);
    state.hud.tools = {};
    save(state);
    warn();
  });
  api.on('compaction_start', ({ trigger }) => hud(state => { state.compaction = { ...state.compaction, started: state.compaction.started + 1, start: Date.now(), trigger }; }));
  api.on('compaction_end', () => hud(state => { state.compaction = { ...state.compaction, installed: state.compaction.installed + 1, end: Date.now() }; }));
  api.on('agent', ({ agent }) => {
    const state = saved();
    const id = agent.agent_id ?? agent.thread_id;
    const role = agent.role ?? agent.origin;
    const known = state.hud.agents[id];
    if (known?.role === role && known.status === agent.status) return;
    state.hud.agents[id] = { role, status: agent.status, at: Date.now() };
    const ids = Object.keys(state.hud.agents).sort((a, b) => state.hud.agents[b].at - state.hud.agents[a].at);
    for (const old of ids.slice(12)) delete state.hud.agents[old];
    save(state);
  });
  api.on('tool_call', ({ call_id, tool }) => {
    const state = saved();
    if (!state.open) return;
    state.hud.tools[call_id] = { tool, at: Date.now() };
    for (const id of Object.keys(state.hud.tools).slice(0, -16)) delete state.hud.tools[id];
    save(state);
  });
  api.on('tool_result', ({ call_id }) => {
    const state = saved();
    if (!(call_id in state.hud.tools)) return;
    delete state.hud.tools[call_id];
    save(state);
  });
  api.on('app_notification', ({ method, params, thread_id }) => {
    const update = object(params);
    const thread = thread_id ?? update.threadId ?? null;
    if (method === 'account/updated') {
      hud(state => { state.samples = []; state.credits = null; state.spend = null; });
      return;
    }
    if (method === 'account/rateLimits/updated') {
      hud(state => limits(state, update, Date.now()));
      return;
    }
    const state = saved();
    if (state.hud.thread !== null && thread !== state.hud.thread) return;
    if (method === 'thread/settings/updated') {
      const settings = object(update.threadSettings);
      hud(h => { h.current = { model: typeof settings.model === 'string' ? settings.model : h.current.model, provider: typeof settings.modelProvider === 'string' ? settings.modelProvider : h.current.provider, effort: typeof settings.effort === 'string' ? settings.effort : h.current.effort }; });
    } else if (method === 'thread/tokenUsage/updated') {
      const size = number(object(update.tokenUsage).modelContextWindow);
      if (size !== null && size !== state.hud.room.size) hud(h => { h.room = { ...h.room, size }; });
    } else if (method === 'thread/reverted') hud(h => { h.reverted = Date.now(); });
    else if (method === 'turn/plan/updated' && Array.isArray(update.plan)) {
      const steps = update.plan.map(object);
      const active = steps.find(step => step.status === 'inProgress' && typeof step.step === 'string');
      hud(h => { h.plan = steps.length ? { done: steps.filter(step => step.status === 'completed').length, total: steps.length, step: active ? visible(active.step, 60) : null } : null; });
    }
  });
  if (categories) {
    api.intercept('model_request', { match: { scope: { kind: 'main' } } }, async (event, next) => {
      const result = await next(event);
      if (event.scope.agent_id) return result;
      const categories = new Map<string, number>();
      for (const section of event.sections) {
        const kind = section.role === 'tool' ? 'tool output' : section.role === 'user' && !section.kind.startsWith('user') ? 'context' : section.role;
        categories.set(kind, (categories.get(kind) ?? 0) + section.bytes);
      }
      const bytes = [...categories.values()].reduce((a, b) => a + b, 0);
      hud(state => { state.assembled = bytes ? { at: Date.now(), bytes, categories: [...categories].sort((a, b) => b[1] - a[1]).slice(0, 6) } : state.assembled; });
      return result;
    });
  }
}
