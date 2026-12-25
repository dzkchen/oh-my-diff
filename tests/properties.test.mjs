import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cacheLifetime } from '../mods/first-party/omd_idle_compact/cache_ttl.ts';
import { parseStatus, splitPatch } from '../mods/first-party/omd_git/git.ts';
import { linesOf, pathFromUri, rewrite, uri } from '../mods/first-party/omd_lsp_sync/protocol.ts';
import { cells, clamp, decode, fitView, glyphs, wrap } from '../mods/first-party/omd_preview/text.ts';
import { origin } from '../mods/first-party/omd_profiles/profiles.ts';
import { frames } from '../mods/first-party/omd_profiles/router.mjs';
import { visible } from '../mods/first-party/omd_statusline/segments.ts';
import { failed, leaves, mirror, move, parseNode, place, swap } from '../mods/first-party/omd_workspace/tree.ts';

const SEED = Number(process.env.OMD_PROPERTY_SEED ?? 0x5eed);
const bytes = text => Buffer.byteLength(text);
const POINTS = ['a', 'b', ' ', '\n', '\t', '\x1b', '[', 'm', '&', '#', ';', '1', 'é', '中', '😀', '🇺', '🇸', '\u{301}', '\u{fe0f}', '\u{200d}'];

function forAll(name, count, property) {
  test(name, () => {
    let state = SEED;
    const int = limit => {
      state = state + 0x6d2b79f5 | 0;
      let mixed = Math.imul(state ^ state >>> 15, 1 | state);
      mixed = mixed + Math.imul(mixed ^ mixed >>> 7, 61 | mixed) ^ mixed;
      return ((mixed ^ mixed >>> 14) >>> 0) % limit;
    };
    const pick = list => list[int(list.length)];
    const text = (alphabet, max) => Array.from({ length: int(max + 1) }, () => pick(alphabet)).join('');
    for (let index = 0; index < count; index += 1) property({ int, pick, text }, `seed ${SEED}, case ${index}`);
  });
}

forAll('visible text stays whole characters within its limit', 5000, ({ int, text }, at) => {
  const [value, limit] = [text(POINTS, 40), 1 + int(30)];
  const shown = visible(value, limit);
  assert.ok(shown.isWellFormed(), at);
  assert.ok([...shown].length <= limit, at);
  assert.equal(visible(shown, limit), shown, at);
});

test('a numeric entity never decodes to half a character, for every code unit around the surrogate range', () => {
  for (let code = 0xd000; code <= 0xe100; code += 1) assert.ok(decode(`&#${code};`).isWellFormed(), String(code));
  assert.equal(decode('#128512;'), '😀');
});

forAll('clamp keeps the longest whole-character prefix that fits, and fitView stays inside both budgets', 5000, ({ int, text }, at) => {
  const [value, limit, lines] = [text(POINTS, 14), int(24), 1 + int(4)];
  const kept = clamp(value, limit);
  const next = value.slice(kept.text.length).codePointAt(0);
  assert.ok(value.startsWith(kept.text) && bytes(kept.text) <= limit, at);
  assert.equal(kept.cut, next !== undefined, at);
  if (next !== undefined) assert.ok(bytes(kept.text + String.fromCodePoint(next)) > limit, at);
  const view = fitView(value, limit, lines).text;
  assert.ok(bytes(view) <= limit && view.split('\n').length <= lines, at);
});

forAll('wrapping keeps every visible character and only a single wide glyph may exceed the width', 5000, ({ int, text }, at) => {
  const [value, width] = [text(['a', 'b', ' ', '中', '😀', 'é', '\n'], 16), 1 + int(6)];
  const lines = wrap(value, width);
  assert.equal(lines.join('').replace(/\s/g, ''), value.replace(/\s/g, ''), at);
  for (const line of lines) assert.ok(cells(line) <= width || glyphs(line).length === 1, at);
});

forAll('a Git status cut anywhere lists only files the full status lists', 400, ({ int, pick, text }, at) => {
  const records = ['# branch.head main'];
  for (let count = 1 + int(5); count; count -= 1) {
    const path = `f${text(['a', ' ', 'é', '/x'], 5)}`;
    records.push(...pick([[`? ${path}`], [`1 .M N... 100644 100644 100644 a b ${path}`], [`2 R. N... 100644 100644 100644 a b R100 ${path}`, `old ${path}`], [`u UU N... 1 1 1 1 a b c ${path}`]]));
  }
  const output = `${records.join('\0')}\0`;
  const full = parseStatus(output).files.map(file => JSON.stringify(file));
  for (let cut = 0; cut <= output.length; cut += 1) {
    for (const file of parseStatus(output.slice(0, cut), true).files) assert.ok(full.includes(JSON.stringify(file)), `${at}, cut ${cut}`);
  }
});

forAll('splitting a patch loses nothing', 3000, ({ int, pick, text }, at) => {
  let patch = 'diff --git a/x b/x\n--- a/x\n+++ b/x\n';
  for (let hunk = int(4); hunk; hunk -= 1) {
    patch += '@@ -1 +1 @@\n';
    for (let line = int(4); line; line -= 1) patch += `${pick([' ', '+', '-'])}${text(['a', '@', ' '], 4)}\n`;
  }
  const { head, parts } = splitPatch(patch, false);
  assert.equal(head + parts.join(''), patch, at);
});

forAll('an enrolled origin is only a scheme and host, and is its own origin', 5000, ({ pick, text }, at) => {
  const host = `h${text(['a', 'B', '-', '.'], 6)}x`;
  const user = pick(['', 'user@', 'user:pass@']);
  const url = `${pick(['https', 'HTTPS'])}://${user}${host}${pick(['', ':443', ':8443'])}${pick(['', '/', '/v1@2', '?q=@', '#a'])}`;
  const found = origin(url);
  if (user) return assert.equal(found, null, `${at}: ${url}`);
  assert.match(found, /^https:\/\/[a-z.-]+(:8443)?$/, `${at}: ${url}`);
  assert.equal(origin(found), found, at);
});

forAll('a cache lifetime is never negative and never ends before it starts', 5000, ({ pick }, at) => {
  const response = { provider: pick(['openai', 'anthropic', 'ollama']), route: 'r', credential: pick(['a', 'b']), requested_model: 'm', served_model: 'm',
    usage: pick([null, {}, ...[-1, 0, 300, NaN, Infinity, '300'].map(value => ({ omd_cache_ttl_seconds: value }))]),
    cache: { read_tokens: pick([null, 0, 5]), write_tokens: pick([null, 0, 5]) }, cost: { basis: pick(['settled', 'included_subscription', 'unpriced']) } };
  const now = 1_800_000_000_000;
  const previous = pick([null, cacheLifetime(response, pick([0, 720]), now - 60_000, null)]);
  const { ttl, expires } = cacheLifetime(response, pick([0, 5, 720]), now, previous);
  assert.ok(Number.isFinite(ttl) && ttl >= 0 && expires >= now, at);
});

forAll('server-sent events decode the same however the bytes are split', 1000, ({ int, pick, text }, at) => {
  const line = pick(['\n', '\r\n']);
  let stream = '';
  for (let count = 1 + int(4); count; count -= 1) stream += `event: x${line}data: ${JSON.stringify({ value: text(['a', 'é', '😀', '中'], 5) })}${line}${line}`;
  const wire = Buffer.from(stream);
  const [whole, split] = [[], []];
  frames(event => whole.push(event))(wire);
  const feed = frames(event => split.push(event));
  for (let start = 0; start < wire.length;) {
    const end = start + 1 + int(5);
    feed(wire.subarray(start, end));
    start = end;
  }
  assert.deepEqual(split, whole, at);
});

forAll('a repository path survives its file URI', 5000, ({ int, text }, at) => {
  const alphabet = ['a', ' ', '%', '#', '?', 'é', '😀', ':', '@', '+', '.'];
  const path = Array.from({ length: 1 + int(3) }, () => `x${text(alphabet, 4)}`).join('/');
  assert.equal(pathFromUri('/repo', uri('/repo', path)), path, at);
});

test('one edit equals a string splice, for every text of up to four units over a letter, CR, LF and an emoji', () => {
  let layer = [''];
  const texts = [''];
  for (let size = 1; size <= 4; size += 1) texts.push(...layer = layer.flatMap(prefix => ['a', '\r', '\n', '😀'].map(unit => prefix + unit)));
  for (const value of texts) {
    const starts = linesOf(value);
    const position = offset => {
      const line = starts.findLastIndex(start => start <= offset);
      return { line, character: offset - starts[line] };
    };
    const offsets = Array.from({ length: value.length + 1 }, (_, offset) => offset)
      .filter(offset => !/[\ud800-\udbff]$/.test(value.slice(0, offset)) && !(value[offset - 1] === '\r' && value[offset] === '\n'));
    for (const start of offsets) for (const end of offsets.filter(offset => offset >= start)) {
      assert.equal(rewrite(value, [{ range: { start: position(start), end: position(end) }, newText: 'Z' }]), `${value.slice(0, start)}Z${value.slice(end)}`, JSON.stringify([value, start, end]));
    }
  }
});

forAll('arranging panels never loses or duplicates one, and mirroring twice changes nothing', 5000, ({ int, pick }, at) => {
  const build = items => {
    if (items.length === 1) return items[0];
    const parts = Array.from({ length: Math.min(items.length, 2 + int(3)) }, () => []);
    items.forEach((item, index) => parts[index < parts.length ? index : int(parts.length)].push(item));
    return { split: pick(['horizontal', 'vertical']), children: parts.map(build) };
  };
  const tree = build(['chat', ...['p1', 'p2', 'p3', 'p4', 'p5'].filter(() => int(2))]);
  if (failed(parseNode(tree))) return;
  const ids = leaves(tree);
  assert.deepEqual(mirror(mirror(tree)), tree, at);
  const [first, second] = [pick(ids), pick(ids)];
  const results = [[swap(tree, first, second), ids], [move(tree, first, pick(['left', 'right', 'up', 'down', 'tab'])), ids],
    [place(structuredClone(tree), 'p9', second, pick(['left', 'right', 'top', 'bottom', 'tab'])), [...ids, 'p9']]];
  for (const [result, expected] of results) if (!failed(result)) assert.deepEqual(leaves(result).sort(), [...expected].sort(), at);
});
