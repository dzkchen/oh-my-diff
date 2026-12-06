import type { Json, ModAPI, TerminalComponent, TerminalPatch, TerminalTone } from '../../api.d.ts';

type Release = { version: string; prerelease?: boolean; notes?: string; page?: string; user_mods?: string[]; mod_api?: string };
type Mods = { omd: string; serial: number; changed?: string[]; added?: string[]; notes?: string; page?: string };
type Changes = { retired?: string[]; left_off?: string[]; capabilities?: Record<string, string[]>; catalog_updated?: string[]; needs_review?: string[]; added?: string[]; kept?: string[]; refused?: string[] };
type Info = {
  installed?: string; checked_at?: number | null; available?: Release | null; blocked?: { version: string; reasons?: string[] } | null;
  error?: string | null; pending?: { version: string } | null; failed?: { version: string; error?: string; at: number } | null;
  last?: { from: string; to: string; at: number } & Changes | null; held?: { version: string } | null; request_done?: string | null;
  withdrawn?: { version: string; run?: string | null } | null; mods?: Mods | null;
  last_mods?: { serial: number; changed?: string[]; at: number } & Changes | null; failed_mods?: { omd?: string; serial: number; error?: string; at: number } | null;
  held_mods?: { omd: string; serial: number } | null; pending_mods?: { omd: string; serial: number } | null;
};
type Saved = {
  info: Info | null; open: boolean; notice: string | null; banner: string[]; overrides: Record<string, string>;
  snoozed: { version: string; until: number } | null; skipped: string | null; shown: { version: string; at: number } | null;
  seen: number; requests: number; mark: { shown: { version: string; at: number } | null; seen: number } | null;
};
const EMPTY: Saved = { info: null, open: false, notice: null, banner: [], overrides: {}, snoozed: null, skipped: null, shown: null, seen: 0, requests: 0, mark: null };
const DAY = 86_400_000;
const ASCII = /^[\x20-\x7e]*$/;
const WIDE = /[ᄀ-ᅟ\u17A4⺀-꓏ꥠ-꥿가-퟿豈-﫿︰-﹏＀-｠￠-￦\u{20000}-\u{3ffff}]|\p{Extended_Pictographic}|\p{Emoji_Presentation}/u;
const ZERO = /[\u1160-\u11ff\uD7B0-\uD7FF\p{Grapheme_Extend}\p{Default_Ignorable_Code_Point}]/u;
const EMOJI = /^(?:[\p{Extended_Pictographic}\p{Regional_Indicator}]|[#*0-9]\uFE0F?\u20E3)[\p{Extended_Pictographic}\p{Regional_Indicator}\p{Emoji_Modifier}\p{Grapheme_Extend}\p{Default_Ignorable_Code_Point}]*$/u;
let segments: Intl.Segmenter | undefined;
const graphemes = (text: string) => [...(segments ??= new Intl.Segmenter()).segment(text)].map(item => item.segment);
const widthOf = (text: string) => ASCII.test(text) ? text.length : graphemes(text).reduce((sum, grapheme) => sum + (EMOJI.test(grapheme) ? 2
  : [...grapheme.replace(/([‘’“”])\uFE01/gu, '$1$1')].reduce((width, char) => width + (char !== '\u115F' && ZERO.test(char) ? 0 : char === '\u17D8' ? 3 : WIDE.test(char) ? 2 : 1), 0)), 0);
const clip = (text: string, max: number) => {
  if (widthOf(text) <= max) return text;
  let kept = '';
  for (const grapheme of graphemes(text)) {
    if (widthOf(kept + grapheme) > max - 1) break;
    kept += grapheme;
  }
  return `${kept}…`;
};
const CHOICES: Record<string, string[]> = { checks: ['on', 'off'], auto: ['off', 'on'], channel: ['stable', 'prerelease', 'nightly'], cadence: ['daily', 'weekly'] };

export default function activate(api: ModAPI) {
  const saved = (): Saved => ({ ...EMPTY, ...(api.state.get() as Partial<Saved> | null ?? {}) });
  const save = (patch: Partial<Saved>) => api.state.set({ ...saved(), ...patch } as unknown as Json);
  const visible = (value: unknown, limit: number) => typeof value === 'string' ? [...value.replace(/[\u0000-\u0009\u000b-\u001f\u007f-\u009f]/g, ' ')].slice(0, limit).join('') : '';
  const withdrawn = (info: Info | null) => info?.withdrawn
    ? `Oh My Diff ${visible(info.withdrawn.version, 40)} was withdrawn${info.withdrawn.run ? `; run ${visible(info.withdrawn.run, 40)} in a shell` : ''}.` : '';
  const setting = (state: Saved, name: string) => state.overrides[name] ?? String(api.settings[name] ?? '');
  const starts = (release: Release) => release.mod_api && release.mod_api !== api.version
    ? 'the next time OMD starts with no other session open, because it changes the mod API'
    : 'the next time OMD starts; its first-party mod changes apply at the first start with no other session open';
  const names = (list: string[] | undefined) => (list ?? []).map(name => visible(name, 64)).join(', ');
  const changes = (value: Changes | null | undefined) => [
    ...(value?.retired?.length ? [`Retired and turned off: ${names(value.retired)}.`] : []),
    ...(value?.left_off?.length ? [`New default mods, left off (turn them on in /mods): ${names(value.left_off)}.`] : []),
    ...(Object.keys(value?.capabilities ?? {}).length ? [`New permissions: ${Object.entries(value?.capabilities ?? {}).map(([name, added]) => `${visible(name, 64)} (${names(added)})`).join('; ')}.`] : []),
    ...(value?.catalog_updated?.length ? [`Updated mods you installed from the catalog: ${names(value.catalog_updated)}.`] : []),
    ...(value?.needs_review?.length ? [`These installed mods need your review before they update; run omd mods update ID for each: ${names(value.needs_review)}.`] : []),
    ...(value?.added?.length ? [`New mods, off until you install them (omd install ID or /mods): ${names(value.added)}.`] : []),
    ...(value?.kept?.length ? [`Kept the new mods you installed from this update: ${names(value.kept)}.`] : []),
    ...(value?.refused?.length ? [`These mods need a newer Oh My Diff and wait for the next release: ${names(value.refused)}.`] : []),
  ].join(' ');
  const out = (mods: Mods | null | undefined) => {
    const updates = (mods?.changed ?? []).filter(name => !(mods?.added ?? []).includes(name));
    return [...(updates.length ? [`Updates to first-party mods are out: ${names(updates)}.`] : []),
      ...(mods?.added?.length ? [`New first-party mods are out: ${names(mods.added)}.`] : [])].join(' ');
  };
  const modKey = (mods: Mods) => `mods-${mods.omd}-${mods.serial}`;
  const same = (mods: Mods, other?: { omd?: string; serial: number } | null) => other?.omd === mods.omd && other.serial === mods.serial;
  const offer = (state: Saved, info: Info | null) => info?.available?.version ?? (info?.mods && (setting(state, 'auto') !== 'on'
    || same(info.mods, info.failed_mods) || same(info.mods, info.held_mods) || same(info.mods, info.pending_mods)) ? modKey(info.mods) : null);

  const read = (): Info | null => {
    const env = api.host.tryCall('environment.read', { names: ['OH_MY_DIFF_UPDATE'] });
    const row = env.ok ? env.value.values.OH_MY_DIFF_UPDATE?.value : null;
    try {
      const value = row ? JSON.parse(row) as unknown : null;
      return value && typeof value === 'object' && !Array.isArray(value) ? value as Info : null;
    } catch {
      return null;
    }
  };

  const detect = (resumed: boolean) => {
    const info = read();
    const previous = saved();
    const overrides = resumed ? Object.fromEntries(Object.entries(previous.overrides).filter(([name, value]) => String(api.settings[name] ?? '') !== value)) : {};
    const state = { ...previous, overrides };
    const now = Date.now();
    const available = info?.available;
    const banner: string[] = info?.withdrawn ? [withdrawn(info)] : [];
    if (info?.failed && info.failed.at > state.seen) banner.push(`The update to Oh My Diff ${visible(info.failed.version, 40)} failed and nothing changed. /update shows why.`);
    if (info?.last && info.last.at > state.seen) banner.push(`Oh My Diff was updated from ${visible(info.last.from, 40)} to ${visible(info.last.to, 40)}. ${changes(info.last)}`.trim());
    if (info?.failed_mods && info.failed_mods.at > state.seen) banner.push('The first-party mod update failed and nothing changed. /update shows why.');
    if (info?.last_mods && info.last_mods.at > state.seen) {
      banner.push([...(info.last_mods.changed?.length ? [`First-party mods were updated: ${names(info.last_mods.changed)}.`] : []), changes(info.last_mods)]
        .filter(Boolean).join(' ') || 'The mod directory was updated.');
    }
    const offered = offer(state, info);
    const due = offered && setting(state, 'checks') !== 'off' && state.skipped !== offered
      && !(state.snoozed?.version === offered && now < state.snoozed.until)
      && !(state.shown?.version === offered && now - state.shown.at < DAY);
    if (due) banner.push(!available ? (info?.mods && same(info.mods, info.pending_mods)
      ? `Updates to first-party mods (${names(info.mods.changed)}) are downloaded and install the next time OMD starts with no other session open.`
      : `${out(info?.mods)} Run omd update in a shell, or /update.`)
      : info?.pending?.version === available.version
      ? `Oh My Diff ${visible(available.version, 40)} is downloaded and installs ${starts(available)}.`
      : `Oh My Diff ${visible(available.version, 80)}${available.prerelease ? ' (prerelease)' : ''} is out; you have ${visible(info?.installed, 80)}. Run omd update in a shell, or /update for the notes.`);
    save({ info, banner, overrides, notice: null, open: false, mark: { shown: due ? { version: offered, at: now } : state.shown,
      seen: Math.max(state.seen, info?.last?.at ?? 0, info?.failed?.at ?? 0, info?.last_mods?.at ?? 0, info?.failed_mods?.at ?? 0) } });
    const request = info?.request_done ? api.host.tryCall('store.get', { key: 'request', scope: 'user' }) : null;
    if (request?.ok && request.value && (request.value.value as { id?: string } | null)?.id === info?.request_done) {
      api.host.tryCall('store.delete', { key: 'request', expected_revision: request.value.revision, scope: 'user' });
    }
  };
  api.on('start', () => detect(false));
  api.on('resume', () => detect(true));

  const act = (state: Saved, verb: string, value: string): Partial<Saved> => {
    const available = state.info?.available;
    if (Object.hasOwn(CHOICES, verb)) {
      if (!CHOICES[verb].includes(value)) return { notice: `${verb} takes ${CHOICES[verb].join(' or ')}` };
      const written = api.host.tryCall('settings.write', { values: { [verb]: value } });
      return written.ok ? { overrides: { ...state.overrides, [verb]: value }, notice: 'Saved; it applies from the next check.' } : { notice: `Not saved (${written.error})` };
    }
    if (!['request', 'mods', 'later', 'skip'].includes(verb)) return { notice: null };
    const offered = available?.version ?? (state.info?.mods ? modKey(state.info.mods) : null);
    if (!offered) return { notice: 'No update is known yet; run omd update check in a shell.' };
    if (verb === 'later') return { snoozed: { version: offered, until: Date.now() + 7 * DAY }, notice: 'You will be reminded in a week.' };
    if (verb === 'skip') return { skipped: offered, notice: available ? `Version ${visible(available.version, 40)} will not be mentioned again.` : 'These mod updates will not be mentioned again.' };
    const mods = verb === 'mods' ? state.info?.mods : null;
    if (verb === 'mods' ? !mods : !available) return { notice: 'That update is no longer offered; run omd update check in a shell.' };
    const current = api.host.tryCall('store.get', { key: 'request', scope: 'user' });
    const queued: Json = mods ? { id: `${modKey(mods)}#${state.requests + 1}`, mods: mods.serial, omd: mods.omd } : { id: `${offered}#${state.requests + 1}`, version: offered };
    const put = current.ok ? api.host.tryCall('store.put', { key: 'request', value: queued, expected_revision: current.value?.revision ?? null, scope: 'user' }) : current;
    return put.ok
      ? { requests: state.requests + 1, notice: mods ? 'The mod updates install the next time OMD starts. Quit this session to update now.'
        : `Oh My Diff ${visible(offered, 40)} installs ${starts(available!)}. Quit this session to update now.` }
      : { notice: `The update could not be queued (${put.error}); run omd update in a shell.` };
  };
  api.command('update', input => {
    const [verb = '', value = ''] = String(input ?? '').trim().split(/\s+/);
    if (verb === 'close') { save({ open: false, notice: null }); return null; }
    const state = saved();
    save({ ...act(state, verb, value), open: true });
    return null;
  }, { description: 'See whether a newer Oh My Diff is out and change update checks and automatic updates' });
  api.on('component_event', event => {
    if (event.component.startsWith('omd_update_') && event.kind === 'close') save({ open: false, notice: null });
  });

  // Dialog height counts text lines, so long text is wrapped here instead of by the renderer.
  const wrapRows = (value: string, width: number) => visible(value, 2000).split('\n').flatMap(paragraph => {
    const rows = [''];
    for (const word of paragraph.split(' ').filter(Boolean)) {
      const joined = rows[rows.length - 1] ? `${rows[rows.length - 1]} ${word}` : word;
      if (widthOf(joined) <= width) { rows[rows.length - 1] = joined; continue; }
      if (rows[rows.length - 1]) rows.push('');
      for (const grapheme of graphemes(word)) {
        if (widthOf(rows[rows.length - 1] + grapheme) > width) rows.push('');
        rows[rows.length - 1] += grapheme;
      }
    }
    return rows;
  });
  const wrap = (value: string, lines: number, width: number) => {
    const rows = wrapRows(value, width);
    return (rows.length > lines ? [...rows.slice(0, lines - 1), clip(`${rows[lines - 1]}…`, width)] : rows).join('\n');
  };
  const lineAt = (width: number) => (id: string, label: string, value: string, tone: TerminalTone = 'normal', lines = 3): TerminalComponent =>
    ({ type: 'text', id: `omd_update_${id}`, label, text: wrap(value, lines, width), tone });
  const welcome = (entries: string[], width: number, limit: number): TerminalComponent[] => {
    const rows = entries.flatMap((value, index) => wrapRows(value, width).map(text => ({ text, tone: index === entries.length - 1 ? 'accent' : 'muted' as TerminalTone })));
    const cut = rows.length > limit;
    return (limit < 2 ? [] : [...rows.slice(0, cut ? limit - 1 : limit), ...cut ? [{ text: clip('… /update shows all', width), tone: 'muted' as TerminalTone }] : []])
      .map((row, index): TerminalComponent => ({ type: 'text', id: `omd_update_welcome_${index}`, label: 'Update', text: row.text, tone: row.tone }));
  };
  const button = (verb: string, label: string): TerminalComponent =>
    ({ type: 'button', id: `omd_update_${verb.replace(/\W+/g, '_')}`, label, text: label, action: { command: 'omd_update:update', args: verb } });
  const when = (seconds: number | null | undefined) => seconds ? new Date(seconds * 1000).toISOString().slice(0, 16).replace('T', ' ') + ' UTC' : 'never';

  const release = (line: ReturnType<typeof lineAt>, state: Saved, available: Release): TerminalComponent[] => [
    line('available', 'Available', `Oh My Diff ${visible(available.version, 80)}${available.prerelease ? ' (prerelease)' : ''} is out. Choose Update now, then restart codex; or quit and run omd update in a shell.`, 'accent', 2),
    ...(available.notes ? [line('notes', 'Release notes', available.notes, 'normal', 8)] : []),
    ...(available.page ? [line('page', 'Release page', available.page, 'muted', 2)] : []),
    ...(available.user_mods?.length ? [line('user_mods', 'Incompatible mods', `These enabled mods do not support mod API ${visible(available.mod_api, 40)} and stop loading after the update: ${available.user_mods.map(name => visible(name, 64)).join(', ')}.`, 'attention', 3)] : []),
    ...(state.info?.pending?.version === available.version ? [line('pending', 'Downloaded', `Downloaded and verified; it installs ${starts(available)}.`, 'success', 2)]
      : [button('request', 'Update now (installs when OMD next starts)')]),
    button('later', 'Remind me in a week'),
    button('skip', 'Skip this version'),
  ];
  const modUpdates = (line: ReturnType<typeof lineAt>, info: Info, mods: Mods): TerminalComponent[] => [
    line('mods_out', 'Mod updates', `${out(mods)} Your Oh My Diff version stays the same.`, 'accent', 3),
    ...(same(mods, info.pending_mods) ? [line('mods_pending', 'Downloaded', 'Downloaded and verified; they install the next time OMD starts with no other session open.', 'success', 2)] : []),
    ...(same(mods, info.held_mods) ? [line('mods_held', 'Rolled back', 'You rolled these back; automatic updates skip them. Choose Update mods to install them again.', 'muted', 2)] : []),
    ...(mods.notes ? [line('mods_notes', 'Notes', mods.notes, 'normal', 8)] : []),
    ...(mods.page ? [line('mods_page', 'Release page', mods.page, 'muted', 2)] : []),
    button('mods', 'Update mods (installs when OMD next starts)'),
    button('later', 'Remind me in a week'),
    button('skip', 'Skip these updates'),
  ];
  const dialog = (state: Saved, width: number): TerminalComponent => {
    const line = lineAt(width);
    const info = state.info;
    const checks = setting(state, 'checks'), auto = setting(state, 'auto'), channel = setting(state, 'channel'), cadence = setting(state, 'cadence');
    const status = !info ? [line('unmanaged', 'Installation', 'This Oh My Diff was not installed by the OMD installer, so it has no update checks.', 'muted')]
      : [
        line('installed', 'Installed', `Installed ${visible(info.installed, 40)} · last check ${when(info.checked_at)}`, 'normal', 1),
        ...(info.last && changes(info.last) ? [line('last', 'Last update', `From ${visible(info.last.from, 40)}: ${changes(info.last)}`, 'normal', 4)] : []),
        ...(info.last_mods && changes(info.last_mods) ? [line('last_mods', 'Last mod update', changes(info.last_mods), 'normal', 4)] : []),
        ...(info.withdrawn ? [line('withdrawn', 'Withdrawn', withdrawn(info), 'attention', 2)] : []),
        ...(info.held ? [line('held', 'Rolled back', `You rolled back from ${visible(info.held.version, 40)}; automatic updates skip it. Run omd update to install it again.`, 'muted', 2)] : []),
        ...(info.failed ? [line('failed', 'Last update', `The update to ${visible(info.failed.version, 40)} failed and nothing changed: ${visible(info.failed.error, 300)}`, 'failure', 4)] : []),
        ...(info.failed_mods ? [line('failed_mods', 'Last mod update', `The first-party mod update failed and nothing changed: ${visible(info.failed_mods.error, 300)}`, 'failure', 4)] : []),
        ...(info.available ? release(line, state, info.available) : info.mods ? modUpdates(line, info, info.mods) : info.blocked && !info.error ? []
          : [line('current', 'Status', info.error ? `The last check failed: ${visible(info.error, 200)}` : info.checked_at ? 'You have the newest release for your settings.' : 'No check has run yet; run omd update check in a shell.', info.error ? 'attention' : 'muted', 3)]),
        ...(info.blocked ? [line('blocked', 'Not compatible', `Oh My Diff ${visible(info.blocked.version, 40)} needs: ${(info.blocked.reasons ?? []).map(reason => visible(reason, 120)).join('; ')}`, 'attention', 4)] : []),
      ];
    const children: TerminalComponent[] = [
      { type: 'line', id: 'omd_update_header', label: 'Updates', spans: [{ text: 'Updates', bold: true, tone: 'accent' }] },
      ...(state.notice ? [line('notice', 'Result', state.notice, 'attention')] : []),
      ...status,
      ...!info ? [] : [line('settings', 'Settings', `Checks ${checks}, ${cadence} · channel ${channel} · automatic updates ${auto} · pin ${visible(api.settings.pin, 40) || 'none'}`, 'muted', 2),
      button(`checks ${checks === 'off' ? 'on' : 'off'}`, checks === 'off' ? 'Turn update checks on' : 'Turn update checks off'),
      button(`auto ${auto === 'on' ? 'off' : 'on'}`, auto === 'on' ? 'Turn automatic updates off' : 'Turn automatic updates on'),
      ...CHOICES.channel.filter(value => value !== channel).map(value => button(`channel ${value}`, `Use ${value} releases`)),
      button(`cadence ${cadence === 'weekly' ? 'daily' : 'weekly'}`, cadence === 'weekly' ? 'Check daily' : 'Check weekly'),
      line('help', 'More', 'Automatic updates download in the background. A release installs when OMD next starts, beside open sessions; first-party mod updates install when OMD starts with no other session open. They never touch mods you installed. Pin with omd update pin VERSION. omd update rollback undoes the last update.', 'muted', 4)],
      button('close', 'Close'),
    ];
    return { type: 'dialog', id: 'omd_update_dialog', label: 'Oh My Diff updates', title: 'Updates', children };
  };

  api.on('terminal', (input): TerminalPatch | null => {
    const state = saved();
    const presentation = input.presentation;
    const intro = state.banner.length > 0 && presentation?.phase === 'fresh' && presentation.surface !== 'inline';
    const { client } = input;
    const room = client?.welcome;
    const banner = intro ? welcome(state.banner, Math.min(56, room?.columns ?? client?.columns ?? 56), Math.min(7, (room?.rows ?? 12) - 6)) : [];
    if (banner.length && state.mark && room !== null) save({ ...state.mark, mark: null });
    if (!banner.length && !state.open) return null;
    const stage = client?.chat && client.chat.columns >= 48 && client.chat.rows >= 14 ? client.chat.columns : client?.columns ?? 80;
    return { sites: {
      ...(banner.length ? { welcome: { mode: 'wrap', components: [{ type: 'slot' }, ...banner] } } : {}),
      ...(state.open ? { dialog: { mode: 'wrap', components: [{ type: 'slot' }, dialog(state, Math.max(10, Math.min(72, stage - 8)))] } } : {}),
    } };
  });
}
