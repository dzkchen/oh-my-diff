import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const members = { operations: 'interface HostOperations', events: 'interface Events', intercepts: 'interface InterceptSurfaces', render_sites: 'interface RenderProps', view_fields: 'interface TerminalView' };
const unions = { capabilities: 'type Capability', classic_hooks: 'type ClassicHook', view_sites: 'type TerminalSiteName', components: 'type TerminalComponent' };
const untyped = new Set(['operations:mods.service']);
const tag = '@experimental';
const note = 'Experimental in Mod API 1.0.0:';
const escape = text => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

export function strip(source) {
  return source
    .replace(/^[ \t]*\/\*\* (?:@experimental|Experimental in Mod API 1\.0\.0: [^*]*) \*\/\n/gm, '')
    .replace(/ @experimental(?= \*\/)/g, '')
    .replace(/ Experimental in Mod API 1\.0\.0: [^*]*?(?= \*\/)/g, '');
}

function experimental(contract) {
  const grouped = {};
  for (const [surface, entry] of Object.entries(contract.surfaces)) {
    if (entry.status !== 'experimental') continue;
    const [category, name] = surface.split(/:(.*)/s);
    if (category === 'author_commands' || untyped.has(surface)) continue;
    if (!members[category] && !unions[category]) throw new Error(`${surface}: no api.d.ts declaration for category ${category}`);
    (grouped[category] ??= []).push(name);
  }
  return grouped;
}

function line(lines, pattern, from = 0, to = lines.length, what = String(pattern)) {
  const found = [];
  for (let index = from; index < to; index += 1) if (pattern.test(lines[index])) found.push(index);
  if (found.length !== 1) throw new Error(`${what}: expected one line in mods/api.d.ts, found ${found.length}`);
  return found[0];
}

export function annotate(source, contract) {
  const lines = strip(source).split('\n');
  const targets = new Map();
  for (const [category, names] of Object.entries(experimental(contract))) {
    if (unions[category]) {
      const index = line(lines, new RegExp(`^export ${unions[category]}\\b`), 0, lines.length, unions[category]);
      targets.set(index, `${note} ${names.map(name => `\`${name}\``).join(', ')}.`);
      continue;
    }
    const start = line(lines, new RegExp(`^export ${members[category]} \\{`), 0, lines.length, members[category]);
    const end = lines.findIndex((text, index) => index > start && text.startsWith('}'));
    for (const name of names) {
      targets.set(line(lines, new RegExp(`^\\s+'?${escape(name)}'?\\??:`), start + 1, end, `${category}:${name} must start its own line in ${members[category]}`), tag);
    }
  }
  for (const index of [...targets.keys()].sort((a, b) => b - a)) {
    const previous = lines[index - 1];
    if (previous.trimEnd().endsWith('*/')) lines[index - 1] = previous.trimEnd().replace(/ ?\*\/$/, ` ${targets.get(index)} */`);
    else lines.splice(index, 0, `${lines[index].match(/^\s*/)[0]}/** ${targets.get(index)} */`);
  }
  return lines.join('\n');
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  if (args.some(arg => arg !== '--check')) throw new Error('Usage: mod_api_experimental.mjs [--check]');
  const path = `${root}mods/api.d.ts`;
  const source = readFileSync(path, 'utf8');
  const annotated = annotate(source, JSON.parse(readFileSync(`${root}mods/conformance/contract.json`, 'utf8')));
  if (args.includes('--check')) {
    if (annotated !== source) {
      process.stderr.write('mods/api.d.ts @experimental tags differ from mods/conformance/contract.json; run node scripts/mod_api_experimental.mjs\n');
      process.exit(1);
    }
  } else if (annotated !== source) {
    writeFileSync(path, annotated);
  }
}
