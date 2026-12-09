import type { Json, ModAPI, TerminalPatch } from '../../api.d.ts';

type State = { running: boolean; lease: string | null; since: number; idle_since: number; paused: string | null; failed: boolean };

const CHECK_MS = 60_000;
const MIN_HOLD_MS = 60_000;
const HEAVY_THERMAL_PRESSURE = 2;
const THERMAL = 'com.apple.system.thermalpressurelevel';
const LOW_POWER = 'com.apple.system.lowpowermode';
const LINUX_BATTERY = 'for b in /sys/class/power_supply/BAT*; do [ -r "$b/capacity" ] && echo "$(cat "$b/status") $(cat "$b/capacity")%"; done; true';
const TITLE = 'Oh My Diff awake';
const IDLE: Partial<State> = { running: false, lease: null, since: 0, idle_since: 0, paused: null };
const USAGE = '/awake on|off · grace <seconds> · battery <percent> · hours <1-24>';

export default function activate(api: ModAPI) {
  api.builtins({ features: { remove: ['prevent_idle_sleep'] } });
  const enabled = api.settings.enabled !== false;
  const graceMs = Math.round(Math.max(0, Number(api.settings.grace_seconds ?? 120)) * 1000);
  const floor = Number(api.settings.battery_floor ?? 20);
  const hours = Math.min(24, Math.max(1, Number(api.settings.max_hours ?? 4)));
  const load = (): State => ({ running: false, lease: null, since: 0, idle_since: 0, paused: null, failed: false,
    ...(api.state.get() as Partial<State> | null) });
  const run = (program: string, argv: string[]) => {
    const result = api.host.tryCall('exec.run', { program, argv, timeout_ms: 20_000, max_output_bytes: 16_384 });
    return result.ok && result.value.exit_code === 0 && !result.value.timed_out ? result.value.stdout : null;
  };
  const tell = (text: string, kind: 'info' | 'warning' | 'error' = 'warning') => {
    api.host.tryCall('terminal.notice', { text, kind, placement: 'toast', ttl_ms: 15_000, id: 'awake' });
    api.host.tryCall('terminal.notify', { title: TITLE, body: text });
  };
  const agentsRunning = () => {
    const inventory = api.host.tryCall('agents.inventory', null);
    return inventory.ok && inventory.value.agents.some(agent => agent.status === 'running');
  };

  const safeguard = (state: State): string | null => {
    if (Date.now() - state.since >= hours * 3_600_000) return `reached the ${hours} h limit`;
    const mac = run('/usr/bin/pmset', ['-g', 'batt']);
    const battery = mac ?? run('/bin/sh', ['-c', LINUX_BATTERY]) ?? '';
    const level = battery.match(/(\d+)%/);
    const discharging = mac === null ? battery.startsWith('Discharging ') : battery.includes("'Battery Power'");
    if (discharging && level && Number(level[1]) <= floor) return `battery at ${level[1]}%`;
    const flags = run('/usr/bin/notifyutil', ['-g', THERMAL, '-g', LOW_POWER]) ?? '';
    const flag = (key: string) => Number(flags.split('\n').find(line => line.startsWith(`${key} `))?.slice(key.length + 1) ?? 0);
    if (flag(LOW_POWER) > 0) return 'Low Power Mode is on';
    if (flag(THERMAL) >= HEAVY_THERMAL_PRESSURE) return 'the computer is under heavy thermal pressure';
    return null;
  };

  const release = (state: State) => {
    if (state.lease) api.host.tryCall('power.release', { lease: state.lease });
    state.lease = null;
  };

  const acquire = (state: State) => {
    const remaining = Math.floor(Math.max(MIN_HOLD_MS, state.since + hours * 3_600_000 - Date.now()));
    const held = api.host.tryCall('power.hold', { reason: 'Oh My Diff agents are working', max_duration_ms: remaining,
      ...(state.lease ? { lease: state.lease } : {}) });
    if (!held.ok) {
      if (!state.failed) tell(`Couldn't keep the computer awake: ${held.error}`, 'error');
      state.failed = true;
      return;
    }
    const previous = state.lease;
    Object.assign(state, { lease: held.value.lease, failed: false });
    api.state.set(state);
    if (previous && previous !== state.lease) api.host.tryCall('power.release', { lease: previous });
  };

  const tick = (state: State) => {
    const now = Date.now();
    if (!enabled) {
      release(state);
      api.state.set({ ...state, ...IDLE, running: state.running });
      return;
    }
    const active = state.running || agentsRunning();
    if (!active) {
      state.idle_since ||= now;
      if (now - state.idle_since >= graceMs) {
        release(state);
        Object.assign(state, { paused: null, since: 0 });
      }
    } else {
      state.idle_since = 0;
      state.since ||= now;
      const reason = state.paused ? null : safeguard(state);
      if (reason) {
        release(state);
        state.paused = reason;
        tell(`Stopped keeping the computer awake: ${reason}. It sleeps normally until the agents finish.`);
      } else if (!state.paused) {
        acquire(state);
      }
    }
    if (state.lease || state.paused) {
      const idleLeft = state.idle_since ? Math.max(1000, state.idle_since + graceMs - now) : CHECK_MS;
      api.host.tryCall('events.schedule', { key: 'check', delay_ms: Math.min(idleLeft, CHECK_MS) });
    }
    api.state.set(state);
  };

  api.on('turn_start', () => tick({ ...load(), running: true }));
  api.on('turn_end', () => tick({ ...load(), running: false }));
  api.on('timer', event => { if (event.key === 'check') tick(load()); });
  api.on('channel', event => { if (event.channel === 'omd_awake/apply') api.host.tryCall('events.schedule', { key: 'check', delay_ms: 1000 }); });

  api.command('awake', input => {
    const [verb = '', ...rest] = String(input ?? '').trim().split(/\s+/).filter(Boolean);
    const value = rest.join(' '), number = Number(value);
    const values: Record<string, Json> | null =
      verb === 'on' || verb === 'off' ? { enabled: verb === 'on' }
      : verb === 'grace' && value && Number.isInteger(number) && number >= 0 && number <= 3600 ? { grace_seconds: number }
      : verb === 'battery' && value && Number.isInteger(number) && number >= 0 && number <= 100 ? { battery_floor: number }
      : verb === 'hours' && value && Number.isInteger(number) && number >= 1 && number <= 24 ? { max_hours: number }
      : null;
    if (verb && !values) return { display: `Usage: ${USAGE}` };
    const settings = { enabled, grace_seconds: graceMs / 1000, battery_floor: floor, max_hours: hours, ...values };
    if (values) {
      api.host.tryCall('events.publish', { channel: 'apply', data: null });
      const written = api.host.tryCall('settings.write', { values });
      if (!written.ok) return { display: `Not saved (${written.error})` };
    }
    const state = load();
    const now = !settings.enabled ? 'off' : state.paused ? `paused: ${state.paused}` : !state.lease ? 'on, waiting for agents' : 'holding';
    return { display: [
      `Stay awake while agents work: ${now}`,
      `Grace ${settings.grace_seconds} s · battery floor ${settings.battery_floor}% · max ${settings.max_hours} h`,
      USAGE,
    ].join('\n') };
  }, { description: 'Keep the computer awake while agents work (replaces Prevent sleep while running)', args_hint: 'on|off|grace|battery|hours' });
  for (const event of ['start', 'resume'] as const) {
    api.on(event, () => {
      const state = load();
      release(state);
      api.state.set({ ...state, ...IDLE });
    });
  }

  api.on('terminal', (): TerminalPatch | null => {
    const state = load();
    if (state.paused) return { status: [`awake off: ${state.paused}`.slice(0, 40)] };
    if (!state.lease) return null;
    return { status: [state.idle_since ? 'awake: winding down' : 'awake'] };
  });
}
