import { loadCollection, parseScene } from './custom.ts';
import type { SceneFile } from './custom.ts';
import type { Json, ModAPI, TerminalPanel, TerminalPanelItem, TerminalPatch } from '../../api.d.ts';
import { FRAME_SECONDS, catalog, STILL_SECONDS, changedRows, compose, pack, place, revealProgress, rowDigests, samplePalette, scene, shade } from './scenes.ts';
import type { Palette, Rect, Sample } from './scenes.ts';
import { ENVIRONMENT, LABELS, TERMINALS, TOPICS, detect, steps } from './steps.ts';
import type { Terminal, Topic } from './steps.ts';

type Speed = 'off' | 'slow' | 'normal';
type Density = 'sparse' | 'normal' | 'dense';
type Prefs = { library?: SceneFile[]; removed?: string[]; scene: string; speed: Speed; density: Density; calm: boolean; image: Sample | null; family: string };
type StoredPrefs = Omit<Prefs, 'library'> & { library?: string[] };
type Area = { x: number; y: number; columns: number; rows: number };
type View = { columns: number; rows: number; reduced: boolean; color: boolean; colors: string; phase: string | null; surface: string | null; chat: Area | null; raster: string };
type State = { thread?: string; needsFrame?: boolean; inactive?: boolean; idle?: boolean; prefs: Prefs | null; view: View | null; run: number; origin?: number; frame?: number; switched: { from: string; at: number } | null; busy: boolean; ended?: number; keep?: { id: string; cell: string } };
type Remembered = { selected?: string; query?: string };
type Tick = { run: number; drawn: number; rest?: number; rows?: number[]; width: number; height: number; look: string; misses: number; lost?: number };

const SPEEDS: Speed[] = ['normal', 'slow', 'off'];
const DENSITIES: Density[] = ['normal', 'sparse', 'dense'];
const DENSITY: Record<Density, number> = { sparse: 0.5, normal: 1, dense: 1.8 };
const FRAME_MS = 125;
const SLOW_MS = 250;
const RASTER = 'omd_theme_scene';
const MIN_COLUMNS = 60;
const MAX_COLUMNS = 512;
const MAX_ROWS = 256;
const DEFAULT_FONT = 'JetBrains Mono';
const BEHIND = 0.55;
const BEHIND_CAP = 64;
const WELCOME_CAP = 150;
const BAND_CELLS = 14_000;
const BLIT_BYTES = 768 * 1024;
const STARTUP_MS = 3000;
const RETRY_MS = 50;
const FLARE_MS = 1800;
const HIDDEN_MS = 1000;
const LOST_FRAMES = 3;
const STILL_POLL_MS = 1500;
const PAUSE_POLL_MS = 400;
const UNKNOWN_RETRIES = 40;
const WAIT_MS = 2000;
const WAKE_MS = 30_000;
const SAMPLE = { columns: 60, rows: 24 };
const FALLBACK_PALETTE: Palette = { tint: [0x202020, 0x101010], accent: 0xffffff };
const TABS = [{ id: 'scenes', title: 'Scenes' }, { id: 'motion', title: 'Motion' }, { id: 'terminal', title: 'Terminal' }];
const encoder = new TextEncoder();
const clip = (text: string, bytes: number) => encoder.encode(text).length <= bytes ? text : text.slice(0, encoder.encodeInto(text, new Uint8Array(bytes - 3)).read) + '…';

const size = (view: View) => ({ width: Math.min(MAX_COLUMNS, view.columns), height: Math.min(MAX_ROWS, view.rows) });
const chatArea = (view: View, width: number, height: number): Area => {
  const chat = view.chat;
  if (!chat || chat.x >= width || chat.y >= height) return { x: 0, y: 0, columns: width, rows: height };
  return { x: chat.x, y: chat.y, columns: Math.max(1, Math.min(chat.columns, width - chat.x)), rows: Math.max(1, Math.min(chat.rows, height - chat.y)) };
};
const blocked = (view: View) => !view.color || view.colors === '16' || view.surface === 'inline';
const drawable = (s: State) => !!s.prefs && !!s.view && s.prefs.scene !== 'off' && (s.prefs.scene !== 'image' || !!s.prefs.image)
  && !blocked(s.view) && s.view.columns >= MIN_COLUMNS;
const still = (s: State) => !!s.view?.reduced || s.prefs?.speed === 'off';
const paused = (s: State) => s.busy && !!s.prefs?.calm;
const behind = (s: State) => s.view?.phase !== 'fresh';
const energy = (s: State, at: number) => Math.max(s.busy && !s.prefs?.calm ? 1 : 0, s.ended !== undefined && at >= s.ended ? Math.exp(-(at - s.ended) / FLARE_MS) : 0);
const fontName = (value: string) => clip(value.replace(/["\\\n\r]/g, '').trim(), 128);
const rasterFor = (thread: string | null | undefined) => thread ? `omd_theme_${thread.toLowerCase().replace(/[^a-z0-9]/g, '')}`.slice(0, 48) : RASTER;
const digest = (text: string) => [...text].reduce((hash, char) => Math.imul(hash ^ char.charCodeAt(0), 0x01000193), 0x811c9dc5) >>> 0;
const restarted = (reply: { ok: true; value: { frame: number; queued: number } | { status: string } } | { ok: false }) =>
  reply.ok && !('status' in reply.value) && reply.value.frame === 1 && reply.value.queued > 0;
const bands = (rect: Rect): Rect[] => {
  const rows = Math.max(1, Math.floor(BAND_CELLS / rect.width));
  const out: Rect[] = [];
  for (let y = rect.y; y < rect.y + rect.height; y += rows) out.push({ ...rect, y, height: Math.min(rows, rect.y + rect.height - y) });
  return out;
};

export default function activate(api: ModAPI) {
  api.builtins({ commands: { replace: { theme: 'theme' } } });

  const bundled = loadCollection(name => api.assets.read(name).text);
  const installed = (prefs: Pick<Prefs, 'removed'>) => bundled.filter(file => !prefs.removed?.includes(file.id));
  const palette = (prefs: Prefs) => prefs.scene === 'image' && prefs.image ? samplePalette(prefs.image) : scene(prefs.scene, prefs.library, installed(prefs))?.palette ?? FALLBACK_PALETTE;
  const stepsFor = (prefs: Prefs, terminal: Terminal, topic: Topic, family = prefs.family) =>
    steps(terminal, topic, palette(prefs), prefs.scene, family || DEFAULT_FONT);

  const read = (): State => ({ prefs: null, view: null, run: 0, switched: null, busy: false, ...api.state.get() as Partial<State> | null });
  const write = (patch: Partial<State>) => api.state.set({ ...read(), ...patch });
  const bindThread = (s: State, thread: string | null | undefined) => {
    if (!thread || thread === s.thread) return s;
    const raster = s.view?.raster;
    const provisional = s.view?.phase === 'fresh' && raster?.startsWith('omd_theme_fresh');
    const inherited = s.thread !== undefined || (raster && !provisional && raster !== rasterFor(thread));
    const patch = inherited
      ? { thread, view: null, needsFrame: true, inactive: false, idle: false, busy: false }
      : { thread };
    write(patch);
    return { ...s, ...patch };
  };
  const stored = () => {
    const record = api.host.tryCall('store.get', { key: 'prefs', scope: 'user' });
    return record.ok ? record.value : null;
  };
  let prefsRevision: number | null = null;
  const sceneKeys = new Map<string, string>();
  const load = (record = stored()): Prefs => {
    prefsRevision = record?.revision ?? null;
    const value = (record?.value ?? {}) as Partial<StoredPrefs>;
    const image = value.image && typeof value.image.rgb === 'string' && value.image.rgb.length === value.image.width * value.image.height * 6 ? value.image : null;
    const library: SceneFile[] = [];
    sceneKeys.clear();
    for (const key of Array.isArray(value.library) ? value.library.slice(0, 8) : []) {
      if (typeof key !== 'string' || !/^scene:[a-z][a-z0-9-]{0,31}:[0-9a-f]{64}$/.test(key)) continue;
      const id = key.split(':')[1];
      const file = api.host.call('store.get', { key, scope: 'user' });
      if (!file) continue;
      try {
        const parsed = parseScene(file.value);
        if (parsed.id === id && !library.some(item => item.id === id)) {
          library.push(parsed);
          sceneKeys.set(id, key);
        }
      } catch (error) {
        if (!(error instanceof Error)) throw error;
      }
    }
    const removed = Array.isArray(value.removed) ? bundled.filter(file => value.removed!.includes(file.id)).map(file => file.id) : [];
    const available = installed({ removed });
    const known = value.scene === 'off' || (value.scene === 'image' ? !!image : !!scene(value.scene, library, available));
    const pick = <T extends string>(found: unknown, allowed: T[]) => allowed.includes(found as T) ? found as T : allowed[0];
    return { library, removed, scene: known ? value.scene! : available[0]?.id ?? 'off', speed: pick(value.speed, SPEEDS), density: pick(value.density, DENSITIES),
      calm: value.calm !== false, image, family: typeof value.family === 'string' ? fontName(value.family) : '' };
  };
  const save = (prefs: Prefs, patch: Partial<State> = {}) => {
    const value = { ...prefs, library: (prefs.library ?? []).map(file => sceneKeys.get(file.id)!) };
    const saved = api.host.call('store.put', { key: 'prefs', value: value, expected_revision: prefsRevision, scope: 'user' });
    prefsRevision = saved.revision;
    settle(prefs, patch.switched === null);
  };
  let settling = false;
  const settle = (prefs: Prefs, cut = false) => {
    if (settling) return;
    settling = api.host.tryCall('events.schedule', { key: 'prefs', data: { cut, lost: 0 }, delay_ms: 16 }).ok;
    if (!settling) applyPrefs(prefs, { switched: cut ? null : reveal(prefs) });
  };
  const applySaved = ({ cut, lost }: { cut: boolean; lost: number }) => {
    const prefs = load(api.host.call('store.get', { key: 'prefs', scope: 'user' }));
    if (JSON.stringify(read().prefs) === JSON.stringify(prefs)) return;
    if (lost < LOST_FRAMES) api.host.tryCall('events.schedule', { key: 'prefs', data: { cut, lost: lost + 1 }, delay_ms: HIDDEN_MS << lost });
    applyPrefs(prefs, { switched: cut ? null : reveal(prefs) });
  };
  const schedule = (tick: Tick, delay: number) => {
    const s = read();
    if (s.prefs?.scene === 'off') return false;
    const reply = api.host.tryCall('events.schedule', { key: 'frame', data: tick, delay_ms: Math.max(16, Math.round(delay)) });
    const needsFrame = !reply.ok;
    if ((s.needsFrame ?? false) !== needsFrame) write({ needsFrame });
    return reply.ok;
  };
  const first = (run: number): Tick => ({ run, drawn: -1, width: 0, height: 0, look: '0', misses: 0 });
  const nextRun = () => Math.max(Date.now(), read().run + 1);
  const bump = (resize: boolean, run = nextRun()) => {
    const s = read();
    write({ run, origin: resize ? s.origin ?? s.run : run, frame: resize ? s.frame : -1 });
    return run;
  };
  const restart = (resize = false, fallback = false) => {
    const run = nextRun();
    if (fallback) schedule(first(run), HIDDEN_MS);
    const wake = api.host.tryCall('events.publish', { channel: 'wake', data: run });
    if ((wake.ok && wake.value.delivered > 0) || schedule(first(run), 16)) bump(resize, run);
  };
  const active = () => {
    const s = read();
    if (!s.inactive && s.prefs) schedule(first(s.run), 16);
    if (!s.inactive || !s.idle) return;
    write({ inactive: false, idle: false });
    schedule(first(bump(true)), 16);
  };
  const begin = () => {
    const run = nextRun();
    write({ prefs: load(), run, origin: run, frame: -1, busy: false });
    schedule(first(run), 16);
  };

  api.on('start', begin);
  api.on('resume', begin);
  api.on('view', ({ phase, view, view_id }) => {
    if (phase !== 'opened' || view !== 'thread') return;
    const s = bindThread(read(), view_id);
    if (s.prefs) {
      if (s.prefs.scene !== 'off') restart(true);
      return;
    }
    write({ prefs: load() });
    restart();
  });
  api.on('channel', ({ channel, data }) => {
    if (channel === 'omd_theme/wake' && typeof data === 'number' && data >= read().run) schedule(first(data), 16);
  });
  api.on('focus', ({ focused, idle }) => {
    const inactive = !focused || idle === true;
    const wasInactive = read().inactive;
    write({ inactive, idle: focused && idle === true });
    if (wasInactive && !inactive) restart(true, true);
  });
  api.on('turn_start', () => {
    active();
    const s = read();
    if (s.busy) return;
    const shown = s.prefs && !still(s) ? Math.max(1, Math.floor((Date.now() - (s.origin ?? s.run)) / (s.prefs.speed === 'slow' ? SLOW_MS : FRAME_MS))) : s.frame;
    write({ busy: true, frame: Math.max(s.frame ?? -1, shown ?? -1) });
  });
  api.on('turn_end', () => {
    write({ busy: false, ended: Date.now() });
    active();
  });

  api.on('timer', ({ key, data }) => {
    if (!data || typeof data !== 'object' || Array.isArray(data)) return;
    if (key === 'prefs') applySaved({ cut: data.cut === true, lost: Number(data.lost) || 0 });
    if (key !== 'frame') return;
    const tick = data as Tick;
    const s = read();
    if (tick.run < s.run || !s.prefs) return;
    const now = Date.now();
    const again = (delay: number, next: Partial<Tick> = {}) => schedule({ ...first(tick.run), ...next }, delay);
    if (tick.run > s.run) {
      if (now - tick.run < WAKE_MS) again(tick.misses < UNKNOWN_RETRIES ? RETRY_MS : WAIT_MS, { misses: tick.misses + 1 });
      return;
    }
    if (s.inactive) {
      again(WAIT_MS);
      return;
    }
    if (!drawable(s)) {
      again(now - s.run < STARTUP_MS ? RETRY_MS : s.view && blocked(s.view) ? WAIT_MS : HIDDEN_MS);
      return;
    }
    const lost = tick.lost ?? 0;
    if (lost < LOST_FRAMES) api.host.tryCall('events.schedule', { key: 'frame', data: { ...first(tick.run), lost: lost + 1 }, delay_ms: HIDDEN_MS << lost });
    try {
      draw(s, now, tick, again);
    } catch (error) {
      if (!(error instanceof Error)) throw error;
      again(HIDDEN_MS);
    }
  });

  const draw = (s: State, now: number, tick: Tick, again: (delay: number, next?: Partial<Tick>) => void) => {
    const view = s.view!;
    const prefs = s.prefs!;
    const { width, height } = size(view);
    const chat = chatArea(view, width, height);
    const look = [digest(view.raster).toString(36), behind(s) ? 1 : 0, chat.x, chat.y, chat.columns, chat.rows].join('-');
    const same = tick.width === width && tick.height === height && tick.look === look;
    const quiet = still(s);
    const period = prefs.speed === 'slow' ? SLOW_MS : FRAME_MS;
    const origin = s.origin ?? s.run;
    const drawn = Math.max(s.frame ?? -1, tick.drawn);
    const rest = same ? tick.rest : undefined;
    const k = rest !== undefined ? tick.drawn : quiet ? 0 : paused(s) && drawn > 0 ? drawn : Math.max(1, Math.floor((now - origin) / period));
    const poll = quiet ? STILL_POLL_MS : PAUSE_POLL_MS;
    const shown = { width, height, look };
    const frame = (n: number) => {
      const art = compose(prefs.scene, quiet ? null : s.switched?.from ?? null, s.switched ? revealProgress(origin + n * period - s.switched.at) : 1,
        chat.columns, chat.rows, DENSITY[prefs.density], prefs.image, quiet ? STILL_SECONDS : n * FRAME_SECONDS, quiet ? 0 : energy(s, origin + n * period), prefs.library, installed(prefs));
      const canvas = chat.columns === width && chat.rows === height ? art : place(art, width, height, chat.x, chat.y);
      return behind(s) ? shade(canvas, BEHIND, BEHIND_CAP) : shade(canvas, 0, WELCOME_CAP);
    };
    let reset = false;
    let bytes = 0;
    if ((quiet || paused(s)) && same && tick.drawn === k && rest === undefined) {
      const cell = { x: 0, y: 0, width: 1, height: 1 };
      const id = [tick.run, k, width, height, look].join('.');
      const keep = s.keep?.id === id ? s.keep : { id, cell: pack(frame(k), cell) };
      if (keep !== s.keep) write({ keep });
      const kept = api.host.tryCall('terminal.blit', { key: view.raster, rect: cell, packed: keep.cell });
      reset = restarted(kept);
      if (!reset) {
        again(poll, { ...shown, drawn: k, ...tick.rows && { rows: tick.rows } });
        return;
      }
      bytes += keep.cell.length;
    }
    const next = frame(k);
    const rows = rowDigests(next);
    let partial = !reset && (rest !== undefined || !quiet && same && tick.drawn > 0 && tick.rows?.length === height);
    let rects = rest !== undefined ? bands({ x: 0, y: rest, width, height: height - rest })
      : partial ? changedRows(tick.rows!, rows, width, BAND_CELLS) : bands({ x: 0, y: 0, width, height });
    if (!rects.length) rects.push({ x: 0, y: 0, width: 1, height: 1 });
    while (rects.length) {
      const band = rects.shift()!;
      const packed = pack(next, band);
      bytes += packed.length;
      if (bytes > BLIT_BYTES) {
        again(RETRY_MS, { ...shown, drawn: k, rest: band.y, rows });
        return;
      }
      const reply = api.host.tryCall('terminal.blit', { key: view.raster, rect: band, packed });
      if (reply.ok && !('status' in reply.value)) {
        if (partial && restarted(reply)) {
          rects = bands({ x: 0, y: 0, width, height });
          partial = false;
        }
        continue;
      }
      const misses = tick.misses + 1;
      again(reply.ok && 'status' in reply.value ? Math.max(HIDDEN_MS, reply.value.retry_after_ms) : misses > UNKNOWN_RETRIES ? HIDDEN_MS : RETRY_MS, { ...shown, misses });
      return;
    }
    if (paused(s) && s.frame !== k) write({ frame: k });
    again(quiet || paused(s) ? poll : origin + (k + 1) * period - now, { ...shown, drawn: k, rows });
  };

  api.on('terminal', (input): TerminalPatch | null => {
    const current = read();
    const s = bindThread(current, input.ledger?.thread_id ?? current.thread ?? input.presentation?.thread_id);
    const client = input.client;
    if (typeof client?.active === 'boolean' && s.inactive !== !client.active) {
      write({ inactive: !client.active, idle: false });
      if (s.inactive && client.active) restart(true);
    }
    const view: View | null = client ? { columns: client.columns, rows: client.rows, reduced: client.reduced_motion, color: client.graphics !== 'text', colors: client.colors ?? 'truecolor',
      phase: input.presentation?.phase ?? null, surface: input.presentation?.surface ?? null, chat: client.chat ?? null,
      raster: s.view?.raster ?? rasterFor(s.thread ?? `fresh${s.run}`) } : s.view;
    if (JSON.stringify(view) !== JSON.stringify(s.view)) write({ view });
    const prefs = s.prefs;
    if (!prefs || !view) return null;
    if (!drawable({ ...s, view })) return {};
    const patch: TerminalPatch = { underlay: { raster: view.raster } };
    if (view.phase !== 'fresh') return patch;
    return { ...patch, welcome: { show_while_composing: true, hidden: true } };
  });

  const remembered = (): Remembered => api.uiState.get() as Remembered | null ?? {};
  const terminalHere = (): Terminal | null => {
    const read = api.host.tryCall('environment.read', { names: ENVIRONMENT });
    return read.ok ? detect(read.value.values) : null;
  };
  const item = (entry: TerminalPanelItem): TerminalPanelItem => ({ ...entry, label: clip(entry.label, 128), ...entry.description ? { description: clip(entry.description, 256) } : {}, ...entry.detail ? { detail: clip(entry.detail, 512) } : {} });
  const listing = (prefs: Prefs, notice: string | null): TerminalPanel => {
    const here = terminalHere();
    const showing = prefs.scene === 'off' ? 'no scene' : prefs.scene === 'image' ? prefs.image?.label ?? 'your image' : scene(prefs.scene, prefs.library, installed(prefs))?.name;
    const scenes = catalog(prefs.library, installed(prefs)).filter(entry => entry.id !== 'image' || prefs.image).map(entry => item({
      id: `scene:${entry.id}`, tab: 'scenes', group: 'Scenes', kind: 'action', label: `${entry.id === prefs.scene ? '● ' : ''}${entry.id === 'image' ? `${entry.name}: ${prefs.image!.label}` : entry.name}`,
      description: entry.id === prefs.scene ? 'showing' : undefined, keywords: entry.id, detail: entry.detail,
    }));
    const order = here ? [here, ...TERMINALS.filter(name => name !== here)] : TERMINALS;
    const terminal = order.flatMap(name => TOPICS[name].filter(topic => topic !== 'font').map(topic => item({
      id: `steps:${name}:${topic}`, tab: 'terminal', group: name === here ? `${name} (this terminal)` : name, kind: 'action', label: LABELS[topic], description: 'Shows the lines to add; changes nothing',
    })));
    const { selected, query } = remembered();
    return {
      title: 'Theme', subtitle: clip([`Showing: ${showing} · motion ${prefs.speed}`, notice].filter(Boolean).join('\n'), 2000),
      tabs: TABS, search: true, action: { command: 'theme', args: 'panel' }, close_args: 'closed', ...selected ? { selected } : {}, ...query ? { query } : {},
      items: [
        item({ id: 'syntax', tab: 'scenes', kind: 'action', label: 'Syntax colours…', description: "Codex's own syntax-highlighting theme picker", detail: 'Opens the /theme picker Codex ships; this mod takes over /theme while it is on.' }),
        ...scenes,
        item({ id: 'import', tab: 'scenes', kind: 'text', value: '', label: 'Import scene…', description: 'Path to an .omd-scene.json file in this workspace' }),
        ...catalog(prefs.library, installed(prefs)).filter(entry => entry.id !== 'image').flatMap(file => [
          item({ id: `share:${file.id}`, tab: 'scenes', group: 'Manage scenes', kind: 'action', label: `Copy ${file.name} scene file` }),
          item({ id: `remove:${file.id}`, tab: 'scenes', group: 'Manage scenes', kind: 'action', label: `Remove ${file.name}` }),
        ]),
        ...bundled.filter(file => prefs.removed?.includes(file.id)).map(file => item({
          id: `restore:${file.id}`, tab: 'scenes', group: 'Removed bundled scenes', kind: 'action', label: `Restore ${file.name}`,
        })),
        item({ id: 'scene:off', tab: 'scenes', group: 'Scenes', kind: 'action', label: `${prefs.scene === 'off' ? '● ' : ''}No scene`, detail: 'Sessions show the usual welcome and colours.' }),
        item({ id: 'image', tab: 'scenes', kind: 'text', value: '', label: 'Your image…', description: 'A PNG or JPEG path, drawn as glyph tiles', detail: 'Asks before reading the file and keeps only a small colour sample.' }),
        item({ id: 'speed', tab: 'motion', kind: 'choice', value: prefs.speed, label: 'Animation', options: [{ value: 'normal', label: 'Normal' }, { value: 'slow', label: 'Slow' }, { value: 'off', label: 'Off (one still frame)' }] }),
        item({ id: 'density', tab: 'motion', kind: 'choice', value: prefs.density, label: 'Drifting glyphs', options: [{ value: 'sparse', label: 'Sparse' }, { value: 'normal', label: 'Normal' }, { value: 'dense', label: 'Dense' }] }),
        item({ id: 'calm', tab: 'motion', kind: 'toggle', value: prefs.calm, label: 'Calm while working', description: 'Pauses the scene while a turn runs' }),
        item({ id: 'font', tab: 'terminal', kind: 'text', value: prefs.family, label: 'Font family…', description: here ? `Steps for ${here}` : 'Steps for each terminal' }),
        ...terminal,
      ],
    };
  };
  const stepsPanel = (prefs: Prefs, terminal: Terminal | null, topic: Topic, notice: string | null): TerminalPanel => {
    const shown = (terminal ? [terminal] : TERMINALS).map(name => stepsFor(prefs, name, topic));
    return {
      title: terminal ? shown[0].title : LABELS[topic], action: { command: 'theme', args: `steps ${terminal ?? 'all'} ${topic}` },
      subtitle: clip([...shown.map(entry => terminal ? entry.text : `${entry.title}\n${entry.text}`), notice].filter(Boolean).join('\n\n'), 2000),
      items: [item({ id: 'copy', kind: 'action', label: 'Copy to the clipboard', description: topic === 'shader' ? 'Copies the shader' : 'Copies the lines above; Esc returns to Theme' })],
    };
  };
  const show = (panel: TerminalPanel) => {
    const shown = api.host.tryCall('terminal.panel', panel);
    return shown.ok ? null : { display: `/theme is unavailable here: ${shown.error}` };
  };
  const reveal = (prefs: Prefs) => {
    const from = read().prefs?.scene ?? 'off';
    return from === 'off' || scene(from, prefs.library, installed(prefs)) ? { from, at: Date.now() } : null;
  };
  const applyPrefs = (prefs: Prefs, patch: Partial<State> = {}) => {
    const changed = JSON.stringify(read().prefs) !== JSON.stringify(prefs);
    write({ ...patch, prefs, inactive: false, idle: false });
    if (changed) restart(false, true);
  };
  const showListing = (prefs: Prefs, notice: string | null) => {
    if (JSON.stringify(read().prefs) !== JSON.stringify(prefs)) settle(prefs);
    return show(listing(prefs, notice));
  };
  const choose = (prefs: Prefs, id: string) => {
    if (id === prefs.scene && JSON.stringify(read().prefs) === JSON.stringify(prefs)) return;
    save({ ...prefs, scene: id });
  };
  const sample = (prefs: Prefs, path: string): string => {
    const resource = api.host.call('terminal.import_file', { path, max_bytes: 8 * 1024 * 1024 });
    if ('status' in resource) return 'Image import declined; the scene is unchanged';
    const { width, height, rgba } = api.host.call('terminal.image_sample', { resource, ...SAMPLE });
    let rgb = '';
    for (let i = 0; i < width * height; i++) {
      const alpha = rgba[i * 4 + 3] / 255;
      rgb += [0, 1, 2].map(channel => Math.round(rgba[i * 4 + channel] * alpha).toString(16).padStart(2, '0')).join('');
    }
    const label = clip(path.split('/').at(-1) || path, 64);
    save({ ...prefs, image: { label, width, height, rgb }, scene: 'image' });
    return `Scene set to ${label}`;
  };
  const importScene = (prefs: Prefs, path: string) => {
    if (!path || path.startsWith('/') || path.split('/').includes('..')) return 'Use a scene file path relative to this workspace';
    const result = api.host.tryCall('workspace.read', { paths: [path] });
    if (!result.ok) return `Cannot read scene: ${result.error}`;
    const file = result.value.files[path];
    if (!file) return `Scene file not found: ${path}`;
    if (encoder.encode(file.text).length > 16384) return 'Scene exceeds 16 KiB';
    const imported = parseScene(JSON.parse(file.text));
    const library = prefs.library ?? [];
    if (library.some(file => file.id === imported.id)) return `Scene ${imported.id} is already imported; remove it before importing a replacement`;
    if (library.length >= 8) return 'Your library holds eight scenes; remove one before importing another';
    const next = { ...prefs, library: [...library, imported], scene: `custom:${imported.id}` };
    const key = `scene:${imported.id}:${file.sha256}`;
    const previous = api.host.call('store.get', { key, scope: 'user' });
    const saved = api.host.call('store.put', { key, value: imported, expected_revision: previous?.revision ?? null, scope: 'user' });
    sceneKeys.set(imported.id, key);
    try {
      save(next);
    } catch (error) {
      if (error instanceof Error && !previous) api.host.tryCall('store.delete', { key, expected_revision: saved.revision, scope: 'user' });
      throw error;
    }
    return `Imported ${imported.name}`;
  };
  const bundledScene = (prefs: Prefs, id: string) => installed(prefs).find(file => file.id === id);
  const removeScene = (prefs: Prefs, id: string) => {
    if (bundledScene(prefs, id)) {
      save({ ...prefs, removed: [...(prefs.removed ?? []), id], scene: prefs.scene === id ? 'off' : prefs.scene }, { switched: null });
      return `Removed ${id}`;
    }
    const keyId = id.replace(/^custom:/, '');
    const library = prefs.library ?? [];
    if (!library.some(file => file.id === keyId)) return `No scene named ${id}`;
    const next = { ...prefs, library: library.filter(file => file.id !== keyId), scene: prefs.scene === `custom:${keyId}` ? 'off' : prefs.scene };
    const key = sceneKeys.get(keyId)!;
    const previous = api.host.call('store.get', { key, scope: 'user' });
    save(next, { switched: null });
    if (previous) api.host.tryCall('store.delete', { key, expected_revision: previous.revision, scope: 'user' });
    return `Removed ${id}`;
  };
  const restoreScene = (prefs: Prefs, id: string) => {
    if (!bundled.some(file => file.id === id)) return `No bundled scene named ${id}`;
    save({ ...prefs, removed: (prefs.removed ?? []).filter(removed => removed !== id) });
    return `Restored ${id}`;
  };
  const shareScene = (prefs: Prefs, id: string) => {
    const file = bundledScene(prefs, id) ?? prefs.library?.find(file => file.id === id.replace(/^custom:/, ''));
    if (!file) return `No scene named ${id}`;
    const copied = api.host.tryCall('terminal.copy', { text: JSON.stringify(file) });
    return copied.ok && ['confirmed', 'pending'].includes(copied.value.status)
      ? `Scene copied; save as ${file.id}.omd-scene.json to share it`
      : `Could not copy scene: ${copied.ok ? copied.value.status : copied.error}`;
  };
  const change = (prefs: Prefs, id: string, value: string): string | null => {
    if (id.startsWith('restore:')) return restoreScene(prefs, id.slice(8));
    if (id.startsWith('share:')) return shareScene(prefs, id.slice(6));
    if (id === 'import') return importScene(prefs, value);
    if (id.startsWith('remove:')) return removeScene(prefs, id.slice(7));
    if (id.startsWith('scene:')) {
      if (id !== 'scene:off' && !scene(id.slice(6), prefs.library, installed(prefs))) return 'Scene is unavailable';
      choose(prefs, id.slice(6));
      return null;
    }
    if (id === 'image') return value ? sample(prefs, value) : null;
    if (id === 'speed' && SPEEDS.includes(value as Speed) || id === 'density' && DENSITIES.includes(value as Density)) {
      save({ ...prefs, [id]: value });
      return null;
    }
    if (id === 'calm') save({ ...prefs, [id]: value === 'true' });
    if (id === 'font') save({ ...prefs, family: fontName(value) });
    return null;
  };
  api.command('theme', input => {
    const raw = String(input ?? '').trim();
    const [, verb, id, value] = raw.match(/^(\S*)\s*(\S*)\s*([\s\S]*)$/)!;
    try {
      const prefs = load(api.host.call('store.get', { key: 'prefs', scope: 'user' }));
      if (verb === 'closed') {
        api.uiState.set({ selected: id && id !== '-' ? id : undefined, query: clip(value, 128) || undefined } as Json);
        return null;
      }
      if (verb === 'syntax' || verb === 'panel' && id === 'syntax') {
        const invoked = api.host.tryCall('commands.invoke', { command: 'theme' });
        if (invoked.ok && !('status' in invoked.value)) return null;
        return { display: `Codex's theme picker is unavailable: ${invoked.ok ? 'declined' : invoked.error}` };
      }
      if (verb === 'panel' && id.startsWith('steps:')) {
        const [, terminal, topic] = id.split(':');
        return show(stepsPanel(prefs, terminal as Terminal, topic as Topic, null));
      }
      if (verb === 'panel' && id === 'font' && value) {
        change(prefs, id, value);
        return show(stepsPanel({ ...prefs, family: fontName(value) }, terminalHere(), 'font', null));
      }
      if (verb === 'panel') {
        let notice: string | null = null;
        try {
          notice = id ? change(prefs, id, value) : null;
        } catch (error) {
          if (!(error instanceof Error)) throw error;
          notice = error.message;
        }
        return showListing(load(api.host.call('store.get', { key: 'prefs', scope: 'user' })), notice);
      }
      if (verb === 'steps') {
        const [terminal, topic, action] = [id, ...value.split(/\s+/)] as [string, Topic, string];
        const who = terminal === 'all' ? null : terminal as Terminal;
        if (action !== 'copy') return show(stepsPanel(prefs, who, topic, null));
        const text = (who ? [who] : TERMINALS).map(name => stepsFor(prefs, name, topic).copy).filter(Boolean).join('\n\n');
        const copied = api.host.tryCall('terminal.copy', { text });
        const done = copied.ok && (copied.value.status === 'confirmed' || copied.value.status === 'pending');
        return show(stepsPanel(prefs, who, topic, done ? 'Copied. Nothing else was changed.' : `Copy ${copied.ok ? `not confirmed (${copied.value.status})` : `failed: ${copied.error}`}`));
      }
      if (verb === 'import') return { display: importScene(prefs, raw.slice(6).trim()) };
      if (verb === 'share') return { display: shareScene(prefs, id) };
      if (verb === 'restore') return { display: restoreScene(prefs, id) };
      if (verb === 'remove') return { display: removeScene(prefs, id) };
      if (verb === 'image' && id) return { display: sample(prefs, raw.replace(/^image\s+/, '')) };
      if (verb === 'off' || scene(verb, prefs.library, installed(prefs))) {
        if (verb === 'image' && !prefs.image) return { display: 'Pick an image first: /theme image PATH' };
        choose(prefs, verb);
        return null;
      }
      if (verb === 'font' || verb === 'terminal') {
        const here = terminalHere();
        const family = verb === 'font' ? fontName([id, value].filter(Boolean).join(' ')) : '';
        if (verb === 'font' && !family) return { display: 'Usage: /theme font FAMILY' };
        if (family) change(prefs, 'font', family);
        const topics: Topic[] = verb === 'font' ? ['font'] : here ? TOPICS[here] : ['font', 'glass'];
        const text = (here ? [here] : TERMINALS).flatMap(name => topics.filter(topic => TOPICS[name].includes(topic))
          .map(topic => stepsFor(prefs, name, topic, family || prefs.family)))
          .map(entry => `${entry.title}\n${entry.text}${entry.copy.includes('mainImage') ? `\n\n${entry.copy}` : ''}`);
        return { display: [here ? null : 'Terminal not detected; the steps for each supported terminal:', ...text].filter(Boolean).join('\n\n') };
      }
      if (verb) return { display: `Usage: /theme [${catalog(prefs.library, installed(prefs)).map(entry => entry.id).join('|')}|off|syntax|import PATH|share ID|remove ID|restore ID|image PATH|font FAMILY|terminal]` };
      return showListing(prefs, null);
    } catch (error) {
      if (!(error instanceof Error)) throw error;
      return { display: error.message };
    }
  }, { description: 'Living scenes behind the whole screen, motion and terminal background steps; Syntax colours opens Codex\'s picker', args_hint: '[scene|off|syntax|terminal]' });
}
