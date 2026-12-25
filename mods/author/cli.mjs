#!/usr/bin/env node
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, watch } from 'node:fs';
import { writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { stripTypeScriptTypes } from 'node:module';
import { checkProject, checkSyntax, command, compileJsx, copyDeclarations, engine, engineJson, fail, jsxSources, runScenarioObject, trustPackage } from './project.mjs';

const sdkRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
// Installed generations are pruned after updates, so projects depend on the SDK through the installer's current link.
const stableSdkRoot = (() => {
  const match = /^(.*)\/releases\/[0-9a-f]{32}(\/prefix\/author\/package)$/.exec(sdkRoot);
  const current = match ? `${match[1]}/current${match[2]}` : null;
  return current && existsSync(current) && realpathSync(current) === realpathSync(sdkRoot) ? current : sdkRoot;
})();
// A managed (curl) install records its release, which publishes the SDK archive collaborators fetch without OMD.
const releaseSpec = (() => {
  try {
    const record = JSON.parse(readFileSync(join(sdkRoot, '../../install.json'), 'utf8'));
    return record.update && `https://github.com/dzkchen/oh-my-diff/releases/download/v${record.version}/mod-api.tgz`;
  } catch { return null; }
})();
const sdkSpec = process.env.OMD_MOD_SDK_SPEC || releaseSpec || `file:${stableSdkRoot}`;
const sdkPackage = JSON.parse(readFileSync(join(sdkRoot, 'package.json'), 'utf8'));
const apiVersion = sdkPackage.omd.api;
const node = process.env.OMD_MOD_NODE || process.execPath;
const publicExamples = sdkPackage.files.filter(file => file.startsWith('examples/')).map(file => file.slice('examples/'.length));
const knownCapabilities = () => new Set([...(/export type Capability =([^;]*);/.exec(readFileSync(join(sdkRoot, 'api.d.ts'), 'utf8'))?.[1] ?? '').matchAll(/'([^']+)'/g)].map(match => match[1]));

const USAGE = 'usage: omd-mod-author create DIR [ID] | example DIR NAME | examples DIR | check DIR [--fix] [--strict] | test DIR [--summary] | run/debug/package DIR | cost DIR [COMMAND [ARGS_JSON]] [--runs N] | dev DIR [STORE] | watch DIR STORE [--once] | report/events STORE | diagnostics STORE [OUTPUT] | explain DENIAL\n';
const DEFAULT_COST_RUNS = 10;
const MAX_COST_RUNS = 100;

function packageJson(name) {
  return {
    name: `omd-mod-${name}`,
    version: '0.1.0',
    private: true,
    type: 'module',
    files: ['mod.json', 'index.ts'],
    scripts: {
      check: 'omd-mod-author check .',
      test: 'omd-mod-author test .',
      run: 'omd-mod-author run .',
      debug: 'omd-mod-author debug .',
      package: 'omd-mod-author package .',
      watch: 'omd-mod-author watch .',
      dev: 'omd-mod-author dev .',
    },
    devDependencies: {
      '@oh-my-diff/mod-api': sdkSpec,
      typescript: process.env.OMD_MOD_TYPESCRIPT_SPEC || '5.9.3',
    },
  };
}

function tsconfig() {
  return {
    compilerOptions: {
      target: 'ES2022',
      module: 'NodeNext',
      moduleResolution: 'NodeNext',
      strict: true,
      noEmit: true,
      jsx: 'react-jsx',
      jsxImportSource: '@oh-my-diff/mod-api',
      allowImportingTsExtensions: true,
      lib: ['ES2024'],
      types: [],
    },
    include: ['*.ts', '*.tsx', '.omd/*.d.ts', 'node_modules/@oh-my-diff/mod-api/globals.d.ts'],
    exclude: ['*.test.ts'],
  };
}

function minimalSource() {
  return `import type { ModAPI } from '@oh-my-diff/mod-api';

export default function activate(api: ModAPI) {
  api.command('hello', input => {
    if (input === 'fail') throw new Error('INTENTIONAL_AUTHOR_FAILURE');
    return { display: \`Hello \${String(input || 'world')}\` };
  }, { description: 'Confirm the scaffold is running' });
}
`;
}

function minimalScenarios(name) {
  return {
    'mod.test.json': { schema: 1, virtual_time_ms: 1000, steps: [{ type: 'invoke', mod: name, event: 'command', name: 'hello', payload: 'author', expect: { display: 'Hello author' } }] },
    'debug.test.json': { schema: 1, steps: [{ type: 'invoke', mod: name, event: 'command', name: 'hello', payload: 'fail', expect_error: 'INTENTIONAL_AUTHOR_FAILURE' }] },
  };
}

const pretty = value => `${JSON.stringify(value, null, 2)}\n`;
const print = value => process.stdout.write(pretty(value));

async function writeJson(path, value) {
  await writeFile(path, pretty(value));
}

async function writeProjectFiles(directory, name, scenarios) {
  await writeJson(join(directory, 'package.json'), packageJson(name));
  await writeJson(join(directory, 'tsconfig.json'), tsconfig());
  if (!existsSync(join(directory, '.gitignore'))) await writeFile(join(directory, '.gitignore'), 'node_modules/\n.omd/\ndist/\n');
  for (const [file, scenario] of Object.entries(scenarios)) await writeJson(join(directory, file), scenario);
}

// A file: SDK installs without the network; any other spec needs it once to record the archive's integrity.
function lock(directory) {
  const result = spawnSync('pnpm', ['install', ...sdkSpec.startsWith('file:') ? ['--offline'] : [], '--silent'], { cwd: directory, encoding: 'utf8' });
  if (result.status !== 0) process.stderr.write(`Run pnpm install in ${directory} to finish linking the SDK.\n`);
  return result.status === 0;
}

function agentInstructions(name) {
  return `# ${name}

An Oh My Diff mod. Follow https://github.com/dzkchen/oh-my-diff/blob/main/docs/AGENT_MOD_GUIDE.md.

Check with \`pnpm check\`, test with \`pnpm test\`.
`;
}

async function createProject(directory, name) {
  if (!/^[a-z0-9_]{1,24}$/.test(name)) fail(`invalid_mod_id: ${name}`);
  if (existsSync(directory)) fail(`target_exists: ${directory}`);
  mkdirSync(directory, { recursive: true });
  await writeJson(join(directory, 'mod.json'), { schema: 1, id: name, version: '0.1.0', api: apiVersion, state_version: 1,
    license: 'UNLICENSED', provenance: { maintainer: 'CHANGE ME', source: 'CHANGE ME' }, capabilities: ['commands'] });
  await writeFile(join(directory, 'index.ts'), minimalSource());
  await writeFile(join(directory, 'AGENTS.md'), agentInstructions(name));
  await writeFile(join(directory, '.gitignore'), '.omd/\n');
  await writeProjectFiles(directory, name, minimalScenarios(name));
  const installed = lock(directory);
  if (installed) process.stderr.write(`Created ${directory}. Run pnpm test in that directory.\n`);
}

async function copyExample(directory, name) {
  if (!publicExamples.includes(name)) fail(`${name ? 'unknown_example: ' + name : 'example name required'}. Available examples: ${publicExamples.join(', ')}`);
  const source = join(sdkRoot, 'examples', name);
  if (existsSync(directory)) fail(`target_exists: ${directory}`);
  cpSync(source, directory, { recursive: true });
  const { id } = JSON.parse(readFileSync(join(directory, 'mod.json'), 'utf8'));
  const debug = { schema: 1, steps: [{ type: 'invoke', mod: id, event: 'command', name: '__intentional_missing__', payload: null, expect_error: 'unsupported_or_unregistered_operation' }] };
  await writeProjectFiles(directory, name, existsSync(join(directory, 'debug.test.json')) ? {} : { 'debug.test.json': debug });
}

async function copyExamples(directory) {
  if (existsSync(directory)) fail(`target_exists: ${directory}`);
  mkdirSync(directory, { recursive: true });
  for (const name of publicExamples) await copyExample(join(directory, name), name);
  await writeJson(join(directory, 'package.json'), { name: 'omd-mod-examples', private: true, scripts: { check: 'pnpm -r check', test: 'pnpm -r test', package: 'pnpm -r package' } });
  await writeFile(join(directory, 'pnpm-workspace.yaml'), "packages:\n  - '*'\n");
  if (lock(directory)) process.stderr.write(`Copied ${publicExamples.length} examples to ${directory}. Run pnpm test in that directory.\n`);
}

function runScenario(directory, file) {
  const scenario = JSON.parse(readFileSync(resolve(directory, file), 'utf8'));
  const trace = runScenarioObject(directory, scenario, store => {
    copyDeclarations(store, directory);
    checkProject(directory);
  });
  for (const warning of trace.warnings) process.stderr.write(`warning: ${file}: ${warning}\n`);
  return trace;
}

const testEnv = () => Object.fromEntries(Object.entries(process.env).filter(([name]) => name !== 'NODE_TEST_CONTEXT'));

function nodeTests(directory, files) {
  const reporters = ['--test-reporter=tap', '--test-reporter-destination=stdout', '--test-reporter=spec', '--test-reporter-destination=stderr'];
  const result = spawnSync(node, ['--test', ...reporters, ...files], { cwd: directory, encoding: 'utf8', env: testEnv(), maxBuffer: 64 * 1024 * 1024 });
  if (result.error) throw result.error;
  const count = name => Number(new RegExp(`^# ${name} (\\d+)$`, 'm').exec(result.stdout)?.[1] ?? 0);
  if (result.status !== 0) {
    process.stderr.write(result.stderr);
    fail(`test: ${count('fail')} failed, ${count('pass')} passed in ${files.join(', ')}`);
  }
  return count('pass');
}

function runTests(directory, summary) {
  const scenario = existsSync(join(directory, 'mod.test.json'));
  const names = readdirSync(directory);
  const files = names.filter(name => /\.test\.(ts|mjs)$/.test(name));
  const skipped = names.filter(name => name.endsWith('.test.json') && !['mod.test.json', 'debug.test.json'].includes(name));
  if (skipped.length) fail(`unsupported_scenario_files: ${skipped.join(', ')} would not run; \`test\` runs only mod.test.json (put the scenarios in it), \`debug\` runs debug.test.json`);
  if (!scenario && !files.length) fail('no_tests: add mod.test.json or a *.test.ts file');
  const trace = scenario ? runScenario(directory, 'mod.test.json') : null;
  if (!summary && trace) print(trace);
  if (!summary) return void (files.length && command(node, ['--test', ...files], { cwd: directory, env: testEnv() }));
  const passed = (trace?.steps.length ?? 0) + (files.length ? nodeTests(directory, files) : 0);
  const parts = [trace && `${trace.steps.length} scenario step${trace.steps.length === 1 ? '' : 's'}`, files.length && `${files.length} test file${files.length === 1 ? '' : 's'}`].filter(Boolean);
  process.stdout.write(`test: ${passed} passed, 0 failed (${parts.join(', ')})\n`);
}

function loadError(directory) {
  const temporary = mkdtempSync(join(tmpdir(), 'omd-mod-author-'));
  const store = join(temporary, 'store');
  try {
    engineJson(['init', store]);
    let manifest;
    try {
      ({ manifest } = trustPackage(store, directory));
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (!message.startsWith('service_provider_missing')) throw error;
      process.stderr.write(`check: load skipped, because check loads the mod without the mods it needs: ${message}\n`);
      return null;
    }
    const status = engineJson(['status', store]);
    return status.mods.find(mod => mod.id === manifest.id)?.error ?? status.rejected?.find(entry => entry.id === manifest.id)?.reason ?? null;
  } finally {
    rmSync(temporary, { recursive: true, force: true });
  }
}

const missingCapabilities = error => [...new Set([
  ...[...error.matchAll(/\(declare ([^)]*)\)/g)].flatMap(([, names]) => [...names.matchAll(/"([^"]+)"/g)].map(match => match[1]).slice(0, names.includes(' or ') ? 1 : undefined)),
  ...[...error.matchAll(/^capability_denied: ([\w.]+)/gm)].map(match => match[1]),
])];

async function checkLoad(directory, fix, strict) {
  const added = [];
  const known = knownCapabilities();
  let error = loadError(directory);
  let problem = /** @type {string | null} */ (null);
  for (let round = 0; error && round < 8; round += 1) {
    const manifest = JSON.parse(readFileSync(join(directory, 'mod.json'), 'utf8'));
    const missing = missingCapabilities(error).filter(name => known.has(name) && !manifest.capabilities?.includes(name));
    if (!missing.length) break;
    if (!fix) {
      problem = `missing_capabilities: add ${missing.map(name => `"${name}"`).join(', ')} to capabilities in mod.json, or run check --fix\n${error}`;
      break;
    }
    manifest.capabilities = [...manifest.capabilities ?? [], ...missing];
    await writeJson(join(directory, 'mod.json'), manifest);
    added.push(...missing);
    error = loadError(directory);
  }
  if (added.length) process.stderr.write(`check: added ${added.join(', ')} to capabilities in mod.json\n`);
  problem ??= error && `activation_failed: ${error}`;
  if (problem && strict) fail(problem);
  if (problem) process.stderr.write(`check: warning: ${problem}\n`);
}

function codexBinary() {
  const candidates = [join(stableSdkRoot, '../../artifacts/codex'), ...engine.includes('/') ? [join(dirname(engine), 'codex')] : []];
  return candidates.find(path => existsSync(path)) ?? null;
}

const shellQuote = value => /^[\w@%+=:,./-]+$/.test(value) ? value : `'${value.replaceAll("'", "'\\''")}'`;

function devProject(directory, store) {
  if (!existsSync(join(store, 'mods.json'))) {
    mkdirSync(dirname(store), { recursive: true });
    engineJson(['init', store]);
  }
  const codex = codexBinary();
  process.stderr.write(`dev: watching ${directory} in the scratch store ${store}. In another terminal, start codex on it:\n\n  OMD_MODE=omd OMD_MOD_STORE=${shellQuote(store)} ${codex ? shellQuote(codex) : 'PATH_TO_OMD_CODEX'}\n\n${codex ? '' : 'Replace PATH_TO_OMD_CODEX with the codex binary OMD installed (prefix/artifacts/codex).\n'}An idle codex applies each reload at once; a running turn applies it when the turn ends. Press Ctrl-C to stop.\n`);
  watchProject(directory, store, false);
}

async function packageProject(directory) {
  const inspected = checkProject(directory);
  const placeholders = Object.entries(inspected.manifest.provenance ?? {}).filter(([, value]) => value === 'CHANGE ME').map(([key]) => `provenance.${key}`);
  if (placeholders.length) fail(`provenance_placeholder: set ${placeholders.join(' and ')} in mod.json before packaging`);
  const name = `${inspected.manifest.id}-${inspected.manifest.version}`;
  const dist = join(directory, 'dist');
  const target = join(dist, name);
  if (existsSync(target)) fail(`package_target_exists: ${target}`);
  mkdirSync(dist, { recursive: true });
  const staging = mkdtempSync(join(dist, '.omd-package-'));
  try {
    const output = join(staging, name);
    mkdirSync(output);
    const report = await writePackage(directory, output, inspected);
    renameSync(output, target);
    print({ package: target, sha256: report.sha256, source_maps: report.source_maps.map(path => join(target, path)) });
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

async function writePackage(directory, target, inspected) {
  const entrypoint = inspected.manifest.entrypoint ?? 'index.ts';
  for (const path of new Set(['mod.json', entrypoint, ...(inspected.manifest.assets ?? []), ...Object.values(inspected.manifest.lifecycle ?? {})])) {
    mkdirSync(dirname(join(target, path)), { recursive: true });
    cpSync(join(directory, path), join(target, path));
  }
  if (existsSync(join(target, 'package-report.json'))) fail('package_generated_file_conflict');
  const sourceMaps = [];
  for (const path of [entrypoint, ...(inspected.manifest.assets ?? [])].filter(path => path.endsWith('.ts'))) {
    const transformed = stripTypeScriptTypes(readFileSync(join(target, path), 'utf8'), { mode: 'transform', sourceMap: true, sourceUrl: basename(path) });
    const [javascript, encoded] = transformed.split('\n//# sourceMappingURL=data:application/json;base64,');
    const output = path.slice(0, -3) + '.js';
    if (existsSync(join(target, output)) || existsSync(join(target, output + '.map'))) fail('package_generated_file_conflict');
    await writeFile(join(target, output), `${javascript}\n//# sourceMappingURL=${basename(output)}.map\n`);
    await writeFile(join(target, output + '.map'), Buffer.from(encoded.trim(), 'base64'));
    sourceMaps.push(output + '.map');
  }
  const packaged = engineJson(['inspect', target]);
  if (packaged.sha256 !== inspected.sha256) fail('package_integrity_changed');
  const report = { api: apiVersion, sha256: packaged.sha256, source_maps: sourceMaps, manifest: packaged.manifest };
  await writeJson(join(target, 'package-report.json'), report);
  return report;
}

function costProject(directory, args) {
  const at = args.indexOf('--runs');
  const runs = at === -1 ? String(DEFAULT_COST_RUNS) : args[at + 1] ?? '';
  if (!/^[1-9]\d*$/.test(runs) || Number(runs) > MAX_COST_RUNS) fail(`cost --runs takes a whole number from 1 to ${MAX_COST_RUNS}`);
  const call = at === -1 ? args : [...args.slice(0, at), ...args.slice(at + 2)];
  if (call.length > 2) fail(USAGE.trim());
  compileJsx(directory);
  const temporary = mkdtempSync(join(tmpdir(), 'omd-mod-author-'));
  const store = join(temporary, 'store');
  try {
    engineJson(['init', store]);
    const { manifest } = trustPackage(store, directory);
    print(JSON.parse(command(engine, ['cost', store, manifest.id, runs, ...call], { capture: true, cwd: temporary })));
  } finally {
    rmSync(temporary, { recursive: true, force: true });
  }
}

export function watchProject(directory, store, once) {
  let files = new Set(['mod.json']);
  const reload = () => {
    const manifest = JSON.parse(readFileSync(join(directory, 'mod.json'), 'utf8'));
    const sources = jsxSources(directory);
    files = new Set(['mod.json', manifest.entrypoint ?? 'index.ts', ...(manifest.assets ?? []), ...Object.values(manifest.lifecycle ?? {}), ...sources]);
    checkSyntax(directory, sources);
    const inspected = engineJson(['inspect', directory]);
    const locked = engineJson(['package-lock', store]).packages;
    const installed = locked[inspected.manifest.id];
    if (installed) {
      if (installed.source.kind !== 'local' || realpathSync(installed.source.path) !== inspected.path || realpathSync(installed.path) !== inspected.path) fail('watch_source_mismatch: use a scratch store with this local package');
      const index = installed.dependencies.map(dependency => locked[dependency.id]?.source).find(source => source?.kind === 'package')?.index;
      const request = JSON.stringify({ action: 'update', source: { kind: 'local', path: inspected.path }, scope: installed.scope, offline: true, index,
        trust: { packages: Object.fromEntries(Object.entries(locked).map(([id, entry]) => [id, entry.trust])) } });
      const preview = engineJson(['package-plan', store, request]);
      if (preview.packages.some(packageEntry => locked[packageEntry.id] && locked[packageEntry.id].scope !== packageEntry.scope)) fail('watch_approval_required: review package scope changes before watching');
      if (preview.changes.packages.some(change => change.renewed_approval || change.state_version.migration_required)) fail('watch_approval_required: review changed package grants, authority or state versions before watching');
      engineJson(['package-apply', store, request, preview.confirmation]);
    } else {
      trustPackage(store, directory);
    }
    const result = engineJson(['reload', store]);
    copyDeclarations(store, directory);
    const status = engineJson(['status', store]);
    const error = status.mods.find(mod => mod.id === inspected.manifest.id)?.error ?? status.rejected?.find(entry => entry.id === inspected.manifest.id)?.reason;
    if (error) {
      if (once) fail(`activation_failed: ${inspected.manifest.id}: ${error}`);
      process.stderr.write(`${JSON.stringify({ activation_failed: inspected.manifest.id, error })}\n`);
      return;
    }
    process.stdout.write(`${JSON.stringify({ reloaded: directory, sha256: inspected.sha256, result })}\n`);
  };
  reload();
  if (once) return;
  // Editors save in several writes, so a later reload can see a half-written file; report it and keep watching.
  const tryReload = () => {
    try {
      reload();
    } catch (error) {
      process.stderr.write(`${JSON.stringify({ reload_failed: directory, error: error instanceof Error ? error.message : String(error) })}\n`);
    }
  };
  let pending;
  const watcher = watch(directory, { recursive: true }, (_event, filename) => {
    const name = String(filename).replaceAll('\\', '/');
    if (!files.has(name) || files.has(`${name}x`)) return;
    clearTimeout(pending);
    pending = setTimeout(tryReload, 100);
  });
  process.on('SIGINT', () => watcher.close());
}

async function main() {
  const args = process.argv.slice(2).filter(argument => argument !== '--');
  const [action, rawDirectory = '.', nameOrStore, extra] = args.filter(argument => !['--fix', '--strict', '--summary'].includes(argument));
  if (['--help', '-h', 'help'].includes(action)) return void process.stdout.write(USAGE);
  const directory = resolve(rawDirectory);
  switch (action) {
    case 'create': return createProject(directory, nameOrStore || basename(directory).replaceAll('-', '_'));
    case 'example': return copyExample(directory, nameOrStore).then(() => lock(directory));
    case 'examples': return copyExamples(directory);
    case 'check':
      checkProject(directory);
      await checkLoad(directory, args.includes('--fix'), args.includes('--strict'));
      return void process.stderr.write('check: ok\n');
    case 'test': return runTests(directory, args.includes('--summary'));
    case 'run': return print(runScenario(directory, 'mod.test.json'));
    case 'debug': return print(runScenario(directory, 'debug.test.json'));
    case 'dev': return devProject(directory, resolve(nameOrStore || join(directory, '.omd', 'dev-store')));
    case 'package': return packageProject(directory);
    case 'cost': return costProject(directory, process.argv.slice(2).filter(argument => argument !== '--').slice(2));
    case 'watch': return watchProject(directory, resolve(nameOrStore || fail('watch requires STORE')), extra === '--once');
    case 'report':
    case 'events': return print(engineJson([action, directory]));
    case 'diagnostics': return print(engineJson(['diagnostics', directory, resolve(nameOrStore || 'omd-diagnostics.json')]));
    case 'explain': return print(engineJson(['explain', rawDirectory]));
    default:
      process.exitCode = 1;
      return void process.stderr.write(USAGE);
  }
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const emitWarning = process.emitWarning;
  process.emitWarning = (warning, ...rest) => String(warning).includes('stripTypeScriptTypes') ? undefined : emitWarning.call(process, warning, ...rest);
  try {
    await main();
  } catch (error) {
    process.exitCode = 1;
    const message = error instanceof Error ? error.message : String(error);
    const code = error instanceof Error && 'code' in error && typeof error.code === 'string' && !message.startsWith(error.code) ? `${error.code}: ` : '';
    process.stderr.write(`${code}${message}\n`);
  }
}
