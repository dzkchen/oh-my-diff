import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const mods = resolve(dirname(fileURLToPath(import.meta.url)), '../mods');
const cli = join(mods, 'author/cli.mjs');

function project(source, { typescript = true, typecheck = false } = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'omd-jsx-'));
  mkdirSync(join(directory, 'node_modules/@oh-my-diff'), { recursive: true });
  if (typescript) symlinkSync(join(mods, 'node_modules/typescript'), join(directory, 'node_modules/typescript'), 'junction');
  if (typecheck) {
    mkdirSync(join(directory, 'node_modules/.bin'));
    if (process.platform === 'win32') {
      writeFileSync(join(directory, 'node_modules/.bin/tsc'), '');
      writeFileSync(join(directory, 'node_modules/.bin/tsc.cmd'), '@node "%~dp0..\\typescript\\bin\\tsc" %*\r\n');
    } else {
      symlinkSync(join(mods, 'node_modules/typescript/bin/tsc'), join(directory, 'node_modules/.bin/tsc'));
    }
    symlinkSync(mods, join(directory, 'node_modules/@oh-my-diff/mod-api'), 'junction');
    writeFileSync(join(directory, 'tsconfig.json'), JSON.stringify({
      compilerOptions: { target: 'ES2022', module: 'NodeNext', moduleResolution: 'NodeNext', strict: true, noEmit: true, allowImportingTsExtensions: true, jsx: 'react-jsx', jsxImportSource: '@oh-my-diff/mod-api', types: [] },
      include: ['index.ts', 'index.tsx'],
    }));
  }
  writeFileSync(join(directory, 'package.json'), JSON.stringify({ type: 'module' }));
  writeFileSync(join(directory, 'mod.json'), JSON.stringify({ schema: 1, id: 'jsx_fixture', api: '1.0.0', state_version: 1, version: '0.1.0', description: 'JSX fixture', capabilities: ['terminal'] }));
  writeFileSync(join(directory, 'index.tsx'), `${source}\nexport default () => {};\n`);
  return directory;
}

function check(directory) {
  const result = spawnSync(process.execPath, ['--no-warnings', cli, 'check', directory], { encoding: 'utf8' });
  return { status: result.status, output: `${result.stdout}${result.output}` };
}

async function evaluate(directory) {
  const compiled = join(directory, 'compiled.mjs');
  writeFileSync(compiled, stripTypeScriptTypes(readFileSync(join(directory, 'index.ts'), 'utf8')));
  return import(pathToFileURL(compiled));
}

async function withProject(source, options, body) {
  const directory = project(source, options);
  try {
    await body(directory);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

test('index.tsx compiles to a self-contained index.ts that builds the component tree', () => withProject(`
const Row = ({ name }: { name: string }) => <line id={name} label={name}>{name}: {{ text: 'ok', bold: true }}</line>;
const Pair = () => <><text id="p1" label="p1">one</text><text id="p2" label="p2">two</text></>;
export const tree = (
  <box id="root" label="Root">
    <text id="t" label="t">Count {3}</text>
    <Row name="a" />
    <Pair />
    {false && <slot />}
    <button id="b" label="b" action={{ command: 'go' }} text="Go" />
  </box>
);
`, {}, async directory => {
  const result = check(directory);
  assert.equal(result.status, 0, result.output);
  assert.doesNotMatch(readFileSync(join(directory, 'index.ts'), 'utf8'), /^import /m);
  const { tree } = await evaluate(directory);
  assert.deepEqual(tree, {
    type: 'box', id: 'root', label: 'Root',
    children: [
      { type: 'text', id: 't', label: 't', text: 'Count 3' },
      { type: 'line', id: 'a', label: 'a', spans: [{ text: 'a' }, { text: ': ' }, { text: 'ok', bold: true }] },
      { type: 'text', id: 'p1', label: 'p1', text: 'one' },
      { type: 'text', id: 'p2', label: 'p2', text: 'two' },
      { type: 'button', id: 'b', label: 'b', action: { command: 'go' }, text: 'Go' },
    ],
  });
}));

test('a hand-written index.ts is never overwritten by index.tsx', async () => {
  await withProject('export const tree = <slot />;', {}, directory => {
    const handWritten = '// @ts-nocheck\nexport default () => {};\n';
    writeFileSync(join(directory, 'index.ts'), handWritten);
    assert.match(check(directory).output, /jsx_entrypoint_conflict/);
    assert.equal(readFileSync(join(directory, 'index.ts'), 'utf8'), handWritten);
  });
});

test('type checking a JSX project leaves an author-owned tsconfig.omd-jsx.json alone', () => withProject('export const tree = <box id="r" label="r"><><slot /><text>derived</text></></box>;', { typecheck: true }, directory => {
  const owned = '{"extends": "./tsconfig.json"}\n';
  writeFileSync(join(directory, 'tsconfig.omd-jsx.json'), owned);
  const result = check(directory);
  assert.equal(result.status, 0, result.output);
  assert.equal(readFileSync(join(directory, 'tsconfig.omd-jsx.json'), 'utf8'), owned);
  assert.deepEqual(readdirSync(directory).filter(name => name.startsWith('tsconfig.omd-jsx')), ['tsconfig.omd-jsx.json']);
}));

test('text elements without id or label get valid derived ones, unique within the tree', () => import('../mods/author/jsx-runtime.mjs').then(({ jsx, Fragment }) => {
  const text = 'Hello, World!';
  const tree = jsx('box', { id: 'root', label: 'Root', children: [
    jsx('text', { children: text }),
    jsx('text', { children: text }),
    jsx('pane', { id: 'p', label: 'p', children: jsx('text', { children: text }) }),
    jsx('text', { id: 'own', children: 'x'.repeat(300) }),
  ] });
  const [first, second, pane, own] = tree.children;
  assert.match(first.id, /^hello_world_[0-9a-f]{8}$/);
  assert.equal(first.label, text);
  assert.equal(second.id, `${first.id}_2`);
  assert.equal(pane.children[0].id, `${first.id}_3`);
  assert.equal(jsx('text', { children: text }).id, first.id);
  assert.equal(own.id, 'own');
  assert.equal(own.label, 'x'.repeat(128));
  assert.match(jsx('text', { children: '' }).id, /^text_[0-9a-f]{8}$/);
  const [lone, repeat] = Fragment({ children: [jsx('text', { children: text }), jsx('text', { children: text })] });
  assert.equal(repeat.id, `${lone.id}_2`);
  const shared = jsx('text', { children: text });
  for (let render = 0; render < 3; render += 1) {
    const view = jsx('box', { id: 'r', children: [shared, jsx('box', { id: 'n', children: [shared, jsx('box', { id: 'm', children: shared })] })] });
    assert.deepEqual([view.children[0].id, view.children[1].children[0].id, view.children[1].children[1].children[0].id], [first.id, `${first.id}_2`, `${first.id}_3`]);
  }
}));

test('the runtime accepts every component kind declared by the API', () => {
  const api = readFileSync(join(mods, 'api.d.ts'), 'utf8');
  const union = api.slice(api.indexOf('export type TerminalComponent ='), api.indexOf('export type TerminalRange'));
  const kinds = [...union.matchAll(/\{ type: '(\w+)'/g)].map(match => match[1]);
  assert.ok(kinds.length >= 16);
  return import('../mods/author/jsx-runtime.mjs').then(({ jsx }) => {
    for (const kind of kinds) assert.equal(jsx(kind, {}).type, kind);
  });
});
