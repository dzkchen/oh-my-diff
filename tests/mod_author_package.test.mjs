import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cpSync, existsSync, mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync, chmodSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { invoke, state, text } from '../mods/author/testing.mjs';

test('importing the SDK testing helpers preserves the process warning handler', () => {
  const result = spawnSync(process.execPath, ['--input-type=module', '-e', `
import assert from 'node:assert/strict';
const warning = process.emitWarning;
await import(${JSON.stringify(new URL('../mods/author/testing.mjs', import.meta.url).href)});
assert.equal(process.emitWarning, warning);
`], { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, '');
  assert.equal(result.stderr, '');
});

test('author check enforces the host entrypoint and aggregate package limits without TypeScript', { skip: !process.env.OMD_MOD_BIN && 'needs OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-limits-'));
  const api = JSON.parse(readFileSync(new URL('../mods/package.json', import.meta.url))).omd.api;
  const manifest = { schema: 1, id: 'limits', version: '1.0.0', api, state_version: 1, capabilities: ['commands'], assets: ['a.json', 'b.json', 'c.json'] };
  const author = () => spawnSync(process.execPath, [new URL('../mods/author/cli.mjs', import.meta.url).pathname, 'check', root], { encoding: 'utf8' });
  try {
    writeFileSync(join(root, 'mod.json'), JSON.stringify(manifest));
    writeFileSync(join(root, 'index.ts'), "export default api => api.command('hello', () => 'hi');\n");
    for (const asset of manifest.assets) writeFileSync(join(root, asset), JSON.stringify('x'.repeat(400_000)));
    const aggregate = author();
    assert.notEqual(aggregate.status, 0, aggregate.stderr);
    assert.match(aggregate.stderr, /package_text_input_limit/);
    writeFileSync(join(root, 'mod.json'), JSON.stringify({ ...manifest, assets: [] }));
    writeFileSync(join(root, 'index.ts'), `export default () => {};\n${' '.repeat(524_288)}`);
    const entrypoint = author();
    assert.notEqual(entrypoint.status, 0, entrypoint.stderr);
    assert.match(entrypoint.stderr, /file_limit/);
    writeFileSync(join(root, 'index.ts'), 'export default () => {};\n');
    const valid = author();
    assert.equal(valid.status, 0, valid.stderr);
    assert.match(valid.stderr, /check: ok/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('author packaging preserves custom entrypoints, assets and lifecycle scripts and inspects the output', () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-package-'));
  try {
    const api = JSON.parse(readFileSync(new URL('../mods/package.json', import.meta.url))).omd.api;
    const manifest = { schema: 1, id: 'fixture', version: '1.0.0', api, state_version: 1, capabilities: [], entrypoint: 'src/main.ts', assets: ['assets/data.json'], lifecycle: { install: 'scripts/install.ts' } };
    for (const directory of ['src', 'assets', 'scripts']) mkdirSync(join(root, directory));
    writeFileSync(join(root, 'mod.json'), JSON.stringify(manifest));
    writeFileSync(join(root, 'src/main.ts'), 'export default () => {};');
    writeFileSync(join(root, 'assets/data.json'), '{"value":1}');
    writeFileSync(join(root, 'scripts/install.ts'), 'export default () => {};');
    const engine = join(root, 'inspect.mjs');
    writeFileSync(engine, `#!${process.execPath}\nimport { readFileSync, appendFileSync } from 'node:fs';\nimport { join } from 'node:path';\nimport { createHash } from 'node:crypto';\nconst directory = process.argv[3];\nconst manifest = JSON.parse(readFileSync(join(directory, 'mod.json')));\nconst hash = createHash('sha256');\nfor (const path of ['mod.json', manifest.entrypoint, ...manifest.assets, ...Object.values(manifest.lifecycle)]) hash.update(readFileSync(join(directory, path)));\nappendFileSync(${JSON.stringify(join(root, 'inspections'))}, directory + '\\n');\nconsole.log(JSON.stringify({ manifest, sha256: hash.digest('hex') }));\n`);
    chmodSync(engine, 0o700);
    const pack = () => spawnSync(process.execPath, [new URL('../mods/author/cli.mjs', import.meta.url).pathname, 'package', root], { encoding: 'utf8', env: { ...process.env, OMD_MOD_BIN: process.env.OMD_MOD_BIN ?? engine } });
    const conflict = { ...manifest, assets: [...manifest.assets, 'package-report.json'] };
    writeFileSync(join(root, 'mod.json'), JSON.stringify(conflict));
    writeFileSync(join(root, 'package-report.json'), 'author-owned');
    const refused = pack();
    assert.equal(refused.status, 1);
    assert.match(refused.stderr, /package_generated_file_conflict/);
    assert.equal(existsSync(join(root, 'dist/fixture-1.0.0')), false);
    writeFileSync(join(root, 'mod.json'), JSON.stringify(manifest));
    const result = pack();
    assert.equal(result.status, 0, result.stderr);
    const report = JSON.parse(result.stdout);
    for (const path of [manifest.entrypoint, ...manifest.assets, ...Object.values(manifest.lifecycle)]) assert.equal(readFileSync(join(report.package, path), 'utf8'), readFileSync(join(root, path), 'utf8'));
    if (!process.env.OMD_MOD_BIN) {
      const inspected = readFileSync(join(root, 'inspections'), 'utf8').trim().split('\n');
      assert.equal(inspected.filter(path => path === root).length, 2);
      assert.equal(inspected.length, 3);
    }
    assert.match(pack().stderr, /package_target_exists/);
    assert.equal(JSON.parse(readFileSync(join(report.package, 'package-report.json'))).sha256, report.sha256);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('scaffold points authors to dependency installation when pnpm fails', () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-create-'));
  try {
    writeFileSync(join(root, 'pnpm'), '#!/bin/sh\nexit 1\n', { mode: 0o755 });
    const project = join(root, 'my project');
    const created = spawnSync(process.execPath, [new URL('../mods/author/cli.mjs', import.meta.url).pathname, 'create', project, 'fixture'], {
      encoding: 'utf8', env: { ...process.env, PATH: root + delimiter + process.env.PATH },
    });
    assert.equal(created.status, 0, created.stderr);
    assert.ok(existsSync(join(project, 'package.json')));
    assert.match(created.stderr, /pnpm install/);
    assert.doesNotMatch(created.stderr, /pnpm test/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('author example and diagnostic commands preserve their public arguments', () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-commands-'));
  try {
    const engine = join(root, 'engine.mjs');
    writeFileSync(engine, `#!${process.execPath}\nconsole.log(JSON.stringify({ args: process.argv.slice(2) }));\n`);
    chmodSync(engine, 0o700);
    const author = (...args) => {
      const result = spawnSync(process.execPath, [new URL('../mods/author/cli.mjs', import.meta.url).pathname, ...args], { encoding: 'utf8', env: { ...process.env, OMD_MOD_BIN: engine } });
      assert.equal(result.status, 0, result.stderr);
      return result.stdout;
    };
    const store = join(root, 'store');
    for (const command of ['report', 'events']) assert.deepEqual(JSON.parse(author(command, store)).args, [command, store]);
    const output = join(root, 'diagnostics.json');
    assert.deepEqual(JSON.parse(author('diagnostics', store, output)).args, ['diagnostics', store, output]);
    assert.deepEqual(JSON.parse(author('explain', 'capability_denied')).args, ['explain', 'capability_denied']);
    const single = join(root, 'single');
    for (const args of [[], ['absent']]) {
      const result = spawnSync(process.execPath, [new URL('../mods/author/cli.mjs', import.meta.url).pathname, 'example', single, ...args], { encoding: 'utf8' });
      assert.equal(result.status, 1);
      assert.match(result.stderr, /Available examples: .*terminal/);
      assert.equal(existsSync(single), false);
    }
    author('example', single, 'terminal');
    assert.equal(JSON.parse(readFileSync(join(single, 'mod.json'))).id, 'terminal');
    const all = join(root, 'all');
    author('examples', all);
    assert.equal(JSON.parse(readFileSync(join(all, 'routing', 'mod.json'))).id, 'routing');
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('scaffold commands and mapped failures work for custom and example-named IDs', { skip: !process.env.OMD_MOD_BIN && 'needs the omd-mod engine in OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-scaffold-'));
  const author = (...args) => spawnSync(process.execPath, ['--no-warnings', new URL('../mods/author/cli.mjs', import.meta.url).pathname, ...args], { encoding: 'utf8' });
  try {
    for (const id of ['my_mod', 'routing']) {
      const project = join(root, id);
      const created = author('create', project, id);
      assert.equal(created.status, 0, created.stderr);
      const tested = author('test', project);
      assert.equal(tested.status, 0, tested.stderr);
      assert.match(JSON.stringify(JSON.parse(tested.stdout)), /Hello author/);
      const summarized = author('test', project, '--summary');
      assert.equal(summarized.status, 0, summarized.stderr);
      assert.equal(summarized.stdout, 'test: 1 passed, 0 failed (1 scenario step)\n');
      const checked = author('check', project);
      assert.equal(checked.status, 0, checked.stderr);
      const scenario = author('run', project);
      assert.equal(scenario.status, 0, scenario.stderr);
      assert.match(scenario.stdout, /Hello author/);
      const debugged = author('debug', project);
      assert.equal(debugged.status, 0, debugged.stderr);
      assert.match(debugged.stdout, /INTENTIONAL_AUTHOR_FAILURE/);
      assert.match(debugged.stdout, /index\.ts:\d+:\d+/);
      assert.match(readFileSync(join(project, 'AGENTS.md'), 'utf8'), /github\.com\/dzkchen\/oh-my-diff\/blob\/main\/docs\/AGENT_MOD_GUIDE\.md/);
      assert.equal(readFileSync(join(project, '.gitignore'), 'utf8'), '.omd/\n');
    }
    const project = join(root, 'my_mod');
    assert.equal(readFileSync(join(project, '.gitignore'), 'utf8'), 'node_modules/\n.omd/\ndist/\n');
    writeFileSync(join(project, 'extra.ts'), 'export const title = document.title;\n');
    const dom = author('check', project);
    assert.notEqual(dom.status, 0);
    assert.match(dom.stdout + dom.stderr, /Cannot find name 'document'/);
    writeFileSync(join(project, 'extra.ts'), "export const id = [crypto.randomUUID(), new TextEncoder().encode('a').length];\nconsole.log(id);\n");
    writeFileSync(join(project, 'extra.test.ts'), "import { test } from 'node:test';\ntest('runs', () => {});\n");
    const tests = author('check', project);
    assert.equal(tests.status, 0, tests.stderr);
    assert.match(tests.stderr, /Test files not type-checked; add Node types/);
    const packaged = author('package', project);
    assert.notEqual(packaged.status, 0);
    assert.match(packaged.stderr, /provenance_placeholder: set provenance\.maintainer and provenance\.source/);
    const dashed = join(root, 'my-mod');
    const created = author('create', dashed);
    assert.equal(created.status, 0, created.stderr);
    assert.equal(JSON.parse(readFileSync(join(dashed, 'mod.json'))).id, 'my_mod');
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('test refuses scenario files it would not run, and watch --once fails when the mod does not activate', { skip: !process.env.OMD_MOD_BIN && 'needs the omd-mod engine in OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-honest-'));
  const project = join(root, 'project');
  const store = join(root, 'store');
  const author = (...args) => spawnSync(process.execPath, ['--no-warnings', new URL('../mods/author/cli.mjs', import.meta.url).pathname, ...args], { encoding: 'utf8', cwd: root });
  try {
    assert.equal(author('create', project, 'fixture').status, 0);
    writeFileSync(join(project, 'extra.test.json'), JSON.stringify({ schema: 1, steps: [] }));
    const refused = author('test', project);
    assert.equal(refused.status, 1);
    assert.match(refused.stderr, /unsupported_scenario_files: extra\.test\.json would not run/);
    assert.doesNotMatch(refused.stdout, /"steps"/);
    assert.equal(spawnSync(process.env.OMD_MOD_BIN, ['init', store]).status, 0);
    writeFileSync(join(project, 'index.ts'), "export default function activate() { throw new Error('ACTIVATION_BOOM'); }\n");
    const watched = author('watch', project, store, '--once');
    assert.equal(watched.status, 1, watched.stdout);
    assert.match(watched.stderr, /activation_failed: fixture: Error: ACTIVATION_BOOM/);
    assert.doesNotMatch(watched.stdout, /reloaded/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('check warns about every missing capability, --strict fails on them and --fix declares them; test warns on unknown scenario keys and reports failing test files', { skip: !process.env.OMD_MOD_BIN && 'needs the omd-mod engine in OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-capabilities-'));
  const project = join(root, 'project');
  const author = (...args) => spawnSync(process.execPath, ['--no-warnings', new URL('../mods/author/cli.mjs', import.meta.url).pathname, ...args], { encoding: 'utf8' });
  try {
    assert.equal(author('create', project, 'fixture').status, 0);
    writeFileSync(join(project, 'index.ts'), `export default function activate(api: any) {
  api.command('hello', () => {
    api.host.call('store.get', { key: 'x' });
    api.host.call('workspace.read', { paths: ['x'] });
    return { display: 'hi' };
  });
}
`);
    const checked = author('check', project);
    assert.equal(checked.status, 0, checked.stderr);
    assert.match(checked.stderr, /check: warning: missing_capabilities: add "store", "fs\.read" to capabilities/);
    assert.match(checked.stderr, /store\.get at index\.ts:3/);
    assert.match(checked.stderr, /check: ok/);
    const strict = author('check', project, '--strict');
    assert.equal(strict.status, 1, strict.stderr);
    assert.match(strict.stderr, /missing_capabilities: add "store", "fs\.read" to capabilities/);
    const fixed = author('check', project, '--fix');
    assert.equal(fixed.status, 0, fixed.stderr);
    assert.deepEqual(JSON.parse(readFileSync(join(project, 'mod.json'), 'utf8')).capabilities, ['commands', 'store', 'fs.read']);
    writeFileSync(join(project, 'mod.test.json'), JSON.stringify({ schema: 1, steps: [{ type: 'status', expct: {} }] }));
    for (const mode of [[], ['--summary']]) {
      const warned = author('test', project, ...mode);
      assert.equal(warned.status, 0, warned.stderr);
      assert.match(warned.stderr, /warning: mod\.test\.json: steps\[0\]\.expct: unknown key \(did you mean "expect"\?\)/);
    }
    writeFileSync(join(project, 'a.test.mjs'), "import { test } from 'node:test';\ntest('passes', () => {});\ntest('fails', () => { throw new Error('TEST_BOOM'); });\n");
    rmSync(join(project, 'mod.test.json'));
    const traced = author('test', project);
    assert.equal(traced.status, 1);
    assert.match(traced.stdout + traced.stderr, /TEST_BOOM/);
    const tested = author('test', project, '--summary');
    assert.equal(tested.status, 1);
    assert.match(tested.stderr, /TEST_BOOM/);
    assert.match(tested.stderr, /test: 1 failed, 1 passed in a\.test\.mjs/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('watch updates an installed local package without changing its grants, scope or disabled choice', { skip: !process.env.OMD_MOD_BIN && 'needs the omd-mod engine in OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-watch-'));
  const project = join(root, 'project');
  const store = join(root, 'store');
  const author = (...args) => spawnSync(process.execPath, ['--no-warnings', new URL('../mods/author/cli.mjs', import.meta.url).pathname, ...args], { encoding: 'utf8', cwd: args[0] === 'create' ? root : project });
  const engine = (...args) => {
    const result = spawnSync(process.env.OMD_MOD_BIN, args, { encoding: 'utf8', cwd: project });
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  };
  try {
    assert.equal(author('create', project, 'fixture').status, 0);
    const manifest = JSON.parse(readFileSync(join(project, 'mod.json'), 'utf8'));
    manifest.settings_schema = { type: 'object', properties: { label: { type: 'string', default: 'Initial' } } };
    manifest.capabilities = ['commands', 'fs.read', 'fs.external'];
    manifest.fs_access = { roots: [{ path: project }] };
    engine('init', store);
    const dependency = join(root, 'dependency');
    mkdirSync(dependency);
    writeFileSync(join(dependency, 'mod.json'), JSON.stringify({ ...manifest, id: 'dependency', capabilities: [], fs_access: undefined }));
    writeFileSync(join(dependency, 'index.ts'), 'export default () => {};');
    const inspected = engine('inspect', dependency);
    const index = join(root, 'index.json');
    writeFileSync(index, JSON.stringify({ schema: 1, packages: { dependency: [{ version: '0.1.0', source: { kind: 'local', path: dependency }, integrity: inspected.sha256 }] } }));
    manifest.dependencies = [{ id: 'dependency', version: '^0.1.0' }];
    writeFileSync(join(project, 'mod.json'), JSON.stringify(manifest));
    const request = JSON.stringify({ source: { kind: 'local', path: project }, scope: 'project', index, trust: { packages: { fixture: { capabilities: manifest.capabilities, dependencies: true }, dependency: { capabilities: [] } } }, settings: { fixture: { label: 'Kept' } } });
    const preview = engine('package-plan', store, request);
    engine('package-apply', store, request, preview.confirmation);
    engine('package-enable', store, 'dependency');
    engine('package-enable', store, 'fixture');
    const originalPackages = engine('package-lock', store).packages;
    const original = originalPackages.fixture;
    assert.equal(original.scope, 'project');
    const source = readFileSync(join(project, 'index.ts'), 'utf8');
    writeFileSync(join(project, 'index.ts'), source.replace('Hello ', 'Edited '));
    const watched = author('watch', project, '--', store, '--once');
    assert.equal(watched.status, 0, watched.stderr);
    const updated = engine('package-lock', store).packages.fixture;
    assert.notEqual(updated.integrity, original.integrity);
    assert.equal(updated.scope, original.scope);
    assert.deepEqual(updated.trust, original.trust);
    assert.deepEqual(updated.settings, { label: 'Kept' });
    assert.equal(updated.enabled, true);
    assert.deepEqual(engine('package-lock', store).packages.dependency, originalPackages.dependency);
    assert.deepEqual(engine('command', store, 'fixture', 'hello', '"author"'), { display: 'Edited author' });
    writeFileSync(join(project, 'index.ts'), source + '?');
    const broken = author('watch', project, store, '--once');
    assert.notEqual(broken.status, 0);
    assert.match(broken.stderr, /ERR_INVALID_TYPESCRIPT_SYNTAX/);
    assert.equal(engine('package-lock', store).packages.fixture.integrity, updated.integrity);
    writeFileSync(join(project, 'index.ts'), source.replace('Hello ', 'Edited '));
    engine('package-disable', store, 'fixture');
    assert.equal(author('watch', project, store, '--once').status, 0);
    assert.equal(engine('package-lock', store).packages.fixture.enabled, false);
    writeFileSync(join(project, 'mod.json'), JSON.stringify({ ...manifest, capabilities: [...manifest.capabilities, 'exec'] }));
    const denied = author('watch', project, store, '--once');
    assert.notEqual(denied.status, 0);
    assert.match(denied.stderr, /explicit_exact_capability_grant_required/);
    assert.deepEqual(engine('package-lock', store).packages.fixture.trust, original.trust);
    writeFileSync(join(project, 'mod.json'), JSON.stringify({ ...manifest, fs_access: { roots: [{ path: root }] } }));
    const authority = author('watch', project, store, '--once');
    assert.notEqual(authority.status, 0);
    assert.match(authority.stderr, /watch_approval_required/);
    assert.deepEqual(engine('package-lock', store).packages.fixture.authority, original.authority);
    writeFileSync(join(project, 'mod.json'), JSON.stringify({ ...manifest, state_version: 2 }));
    const migration = author('watch', project, store, '--once');
    assert.notEqual(migration.status, 0);
    assert.match(migration.stderr, /watch_approval_required/);
    assert.equal(engine('package-lock', store).packages.fixture.state_version, 1);
    const other = join(root, 'other');
    mkdirSync(other);
    writeFileSync(join(other, 'mod.json'), JSON.stringify(manifest));
    writeFileSync(join(other, 'index.ts'), source);
    const replaced = author('watch', other, store, '--once');
    assert.notEqual(replaced.status, 0);
    assert.match(replaced.stderr, /watch_source_mismatch/);
    assert.equal(engine('package-lock', store).packages.fixture.integrity, updated.integrity);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('watch refuses to move a shared dependency from project to user scope', { skip: !process.env.OMD_MOD_BIN && 'needs the omd-mod engine in OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-watch-scope-'));
  const project = join(root, 'project');
  const store = join(root, 'store');
  const author = (...args) => spawnSync(process.execPath, ['--no-warnings', new URL('../mods/author/cli.mjs', import.meta.url).pathname, ...args], { encoding: 'utf8', cwd: root });
  const engine = (...args) => {
    const result = spawnSync(process.env.OMD_MOD_BIN, args, { encoding: 'utf8', cwd: project });
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  };
  const install = request => {
    const serialized = JSON.stringify(request);
    const preview = engine('package-plan', store, serialized);
    engine('package-apply', store, serialized, preview.confirmation);
  };
  try {
    assert.equal(author('create', project, 'fixture').status, 0);
    const manifest = JSON.parse(readFileSync(join(project, 'mod.json'), 'utf8'));
    const dependency = join(root, 'dependency');
    mkdirSync(dependency);
    writeFileSync(join(dependency, 'mod.json'), JSON.stringify({ ...manifest, id: 'dependency', capabilities: [] }));
    writeFileSync(join(dependency, 'index.ts'), 'export default () => {};');
    const inspected = engine('inspect', dependency);
    const index = join(root, 'index.json');
    writeFileSync(index, JSON.stringify({ schema: 1, packages: { dependency: [{ version: '0.1.0', source: { kind: 'local', path: dependency }, integrity: inspected.sha256 }] } }));
    writeFileSync(join(project, 'mod.json'), JSON.stringify({ ...manifest, dependencies: [{ id: 'dependency', version: '^0.1.0' }] }));
    engine('init', store);
    const trust = { packages: { fixture: { capabilities: manifest.capabilities, dependencies: true }, dependency: { capabilities: [] } } };
    install({ source: { kind: 'local', path: project }, scope: 'user', index, trust });
    // Seed inconsistent dependency scopes directly: installing a second scope fails before watch runs.
    const mixedScopes = engine('package-lock', store);
    mixedScopes.packages.dependency.scope = 'project';
    writeFileSync(join(store, 'packages.lock.json'), JSON.stringify(mixedScopes));
    const config = JSON.parse(readFileSync(join(store, 'mods.json'), 'utf8'));
    config.mods.find(selection => selection.path === mixedScopes.packages.dependency.path).scope = 'project';
    writeFileSync(join(store, 'mods.json'), JSON.stringify(config));
    engine('package-enable', store, 'dependency');
    const before = engine('package-lock', store);
    assert.equal(before.packages.fixture.scope, 'user');
    assert.equal(before.packages.dependency.scope, 'project');
    const selections = readFileSync(join(store, 'mods.json'), 'utf8');
    const source = readFileSync(join(project, 'index.ts'), 'utf8');
    writeFileSync(join(project, 'index.ts'), source.replace('Hello ', 'Edited '));
    const watched = author('watch', project, store, '--once');
    assert.notEqual(watched.status, 0, watched.stdout);
    assert.match(watched.stderr, /package_scope_conflict: dependency is installed in project scope/);
    assert.deepEqual(engine('package-lock', store), before);
    assert.equal(readFileSync(join(store, 'mods.json'), 'utf8'), selections);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('watch picks up a manifest asset created after the reload that named it failed', { skip: !process.env.OMD_MOD_BIN && 'needs the omd-mod engine in OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-watch-new-'));
  const project = join(root, 'project');
  const store = join(root, 'store');
  const cli = new URL('../mods/author/cli.mjs', import.meta.url);
  const driver = `import fs, { readFileSync, writeFileSync } from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
let changed;
fs.watch = (_directory, _options, listener) => (changed = listener, { close() {} });
syncBuiltinESMExports();
const [project, store] = process.argv.slice(1);
const { watchProject } = await import(${JSON.stringify(cli.href)});
const event = filename => (changed('change', filename), new Promise(resolve => setTimeout(resolve, 300)));
watchProject(project, store, false);
writeFileSync(project + '/mod.json', JSON.stringify({ ...JSON.parse(readFileSync(project + '/mod.json', 'utf8')), assets: ['extra.json'] }));
await event('mod.json');
writeFileSync(project + '/extra.json', '{}');
await event('extra.json');
process.exit(0);`;
  try {
    assert.equal(spawnSync(process.execPath, ['--no-warnings', cli.pathname, 'create', project, 'fixture'], { cwd: root }).status, 0);
    assert.equal(spawnSync(process.env.OMD_MOD_BIN, ['init', store]).status, 0);
    const watched = spawnSync(process.execPath, ['--no-warnings', '--input-type=module', '-e', driver, project, store], { cwd: root, encoding: 'utf8' });
    assert.equal(watched.status, 0, watched.stderr);
    assert.match(watched.stderr, /"reload_failed"/);
    assert.equal(watched.stdout.match(/"reloaded"/g)?.length, 2, watched.stdout + watched.stderr);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('cost measures a package alone in a scratch store', { skip: !process.env.OMD_MOD_BIN && 'needs the omd-mod engine in OMD_MOD_BIN' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-cost-'));
  try {
    const api = JSON.parse(readFileSync(new URL('../mods/package.json', import.meta.url))).omd.api;
    writeFileSync(join(root, 'mod.json'), JSON.stringify({ schema: 1, id: 'fixture', version: '1.0.0', api, state_version: 1, license: 'UNLICENSED',
      provenance: { maintainer: 'test', source: 'test' }, capabilities: ['commands'] }));
    writeFileSync(join(root, 'index.ts'), "export default api => api.command('go', () => 1);");
    const result = spawnSync(process.execPath, [new URL('../mods/author/cli.mjs', import.meta.url).pathname, 'cost', root, 'go', '--runs', '2'], { encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    const report = JSON.parse(result.stdout);
    assert.equal(report.mod, 'fixture');
    assert.equal(report.runs, 2);
    assert.ok(report.activation_ms.p50 > 0 && report.fresh_callback_ms.p50 > 0 && report.reused_callback_ms.p50 > 0, result.stdout);
    assert.ok(report.runners >= 1, result.stdout);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('author help and errors print without a stack', () => {
  const cli = new URL('../mods/author/cli.mjs', import.meta.url).pathname;
  const help = spawnSync(process.execPath, [cli, '--help'], { encoding: 'utf8' });
  assert.equal(help.status, 0);
  const unknown = spawnSync(process.execPath, [cli, 'nonsense'], { encoding: 'utf8' });
  assert.equal(unknown.status, 1);
  const root = mkdtempSync(join(tmpdir(), 'omd-author-fail-'));
  try {
    const failed = spawnSync(process.execPath, [cli, 'create', join(root, 'bad'), 'BAD-ID!'], { encoding: 'utf8' });
    assert.equal(failed.status, 1);
    assert.equal(failed.stderr, 'invalid_mod_id: BAD-ID!\n');
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('text() reads document lines and diff content', () => {
  assert.equal(text([
    { type: 'document', id: 'd', label: 'd', lines: [[{ text: 'one' }, { text: ' two' }], [{ text: 'three' }]] },
    { type: 'diff', id: 'u', label: 'u', unified: '@@ -1 +1 @@\n-a\n+b' },
  ]), 'one two\nthree\n@@ -1 +1 @@\n-a\n+b');
});

test('thread ids map on every step helper', () => {
  assert.equal(state('m', { threadId: 't' }).thread_id, 't');
  assert.equal(invoke('m', 'command', 'c', null, { threadId: 't' }).thread_id, 't');
});

test('a managed release install scaffolds the SDK from its release asset and a dev install links its files', () => {
  const root = mkdtempSync(join(tmpdir(), 'omd-author-sdk-spec-'));
  try {
    const bin = join(root, 'bin');
    mkdirSync(bin);
    writeFileSync(join(bin, 'pnpm'), '#!/bin/sh\n');
    chmodSync(join(bin, 'pnpm'), 0o700);
    const scaffold = (prefix, record) => {
      const sdk = join(prefix, 'author/package');
      mkdirSync(sdk, { recursive: true });
      cpSync(new URL('../mods/author', import.meta.url).pathname, join(sdk, 'author'), { recursive: true });
      cpSync(new URL('../mods/package.json', import.meta.url).pathname, join(sdk, 'package.json'));
      if (record) writeFileSync(join(prefix, 'install.json'), JSON.stringify(record));
      const project = join(prefix, 'project');
      const { OMD_MOD_SDK_SPEC, ...env } = process.env;
      const result = spawnSync(process.execPath, [join(sdk, 'author/cli.mjs'), 'create', project, 'demo'], { encoding: 'utf8', env: { ...env, PATH: `${bin}:${process.env.PATH}` } });
      assert.equal(result.status, 0, result.stderr);
      return JSON.parse(readFileSync(join(project, 'package.json'))).devDependencies;
    };
    const managed = scaffold(join(root, 'managed'), { version: '1.2.3', update: {} });
    assert.equal(managed['@oh-my-diff/mod-api'], 'https://github.com/dzkchen/oh-my-diff/releases/download/v1.2.3/mod-api.tgz');
    assert.equal(managed.typescript, '5.9.3');
    assert.match(scaffold(join(root, 'dev'), { version: '1.2.3' })['@oh-my-diff/mod-api'], /^file:/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});
