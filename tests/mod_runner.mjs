import { AssertionError } from 'node:assert';
import { spawn } from 'node:child_process';
import { closeSync, constants, existsSync, openSync, readdirSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { once } from 'node:events';
import { delimiter, dirname, join } from 'node:path';
import { MessageChannel, Worker, receiveMessageOnPort } from 'node:worker_threads';

const EXE = process.platform === 'win32' ? '.exe' : '';

function engineOnPath() {
  for (const directory of (process.env.PATH ?? '').split(delimiter)) {
    const candidate = join(directory, `omd-mod${EXE}`);
    if (!existsSync(candidate)) continue;
    const launcher = readFileSync(candidate, 'latin1');
    if (!launcher.startsWith('#!')) return candidate;
    const match = launcher.match(/^exec (?:'([^']+)'|(\S+)) /m);
    return match?.[1] ?? match?.[2];
  }
}

function built(root) {
  const trees = existsSync(root) ? readdirSync(root).filter(name => name.startsWith('omd-b')).map(tree => join(root, tree)) : [];
  trees.push(join(root, 'omd-cache/warm-target'));
  return trees.flatMap(tree => ['artifacts', 'target/release', 'target/debug', 'debug'].map(place => join(tree, place, `omd-runner${EXE}`)))
    .filter(path => existsSync(path) && statSync(path).isFile());
}

function locate() {
  if (process.env.OMD_TEST_RUNNER) return realpathSync(process.env.OMD_TEST_RUNNER);
  const engine = process.env.OMD_MOD_BIN ?? engineOnPath();
  const beside = engine && join(dirname(realpathSync(engine)), `omd-runner${EXE}`);
  const installed = beside && existsSync(beside) ? realpathSync(beside) : undefined;
  const root = process.env.OMD_WORK_ROOT ?? (process.platform === 'darwin' ? '/private/tmp' : realpathSync(tmpdir()));
  const local = [...(installed ? [installed] : []), ...built(root)].sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
  if (local) {
    if (local !== installed) process.stderr.write(`Using omd-runner from ${local}; set OMD_TEST_RUNNER to choose another\n`);
    return local;
  }
  throw new Error(`omd-runner not found: set OMD_TEST_RUNNER to a built omd-runner, build one with \`python3 .github/scripts/build.py cargo NAME LOG build --locked -p codex-omd-extension -p codex-omd-runner --bins\` (searched ${root}/omd-b*/), or install Oh My Diff so one sits beside omd-mod`);
}

export const runner = locate();

export async function holdStoreLock(store) {
  const path = join(store, 'store.lock');
  const exclusive = { darwin: 0x20, win32: 0x10000000 }[process.platform];
  if (exclusive) {
    const held = openSync(path, constants.O_WRONLY | constants.O_CREAT | exclusive);
    return () => closeSync(held);
  }
  const child = spawn('flock', ['-xn', path, 'sh', '-c', 'echo locked; read _'], { stdio: ['pipe', 'pipe', 'inherit'] });
  await once(child.stdout, 'data');
  return () => { child.stdin.end(); return once(child, 'close'); };
}
const host = readFileSync(process.env.OMD_TEST_HOST_SOURCE ?? new URL('../runtime/omd/src/mods.rs', import.meta.url), 'utf8');
const table = name => host.match(new RegExp(`pub const ${name}: &\\[[^\\]]*\\] = &\\[([\\s\\S]*?)\\];`))[1];
const pairs = name => Object.fromEntries([...table(name).matchAll(/\("([a-z_]+)", "([a-z_.]+)"\)/g)].map(match => [match[1], match[2]]));
const names = name => [...table(name).matchAll(/"([a-z_]+)"/g)].map(match => match[1]);
const constant = name => Number(host.match(new RegExp(`pub const ${name}: usize = ([\\d_]+);`))[1].replaceAll('_', ''));
const HOST_RECEIPT_BYTES = constant('HOST_RECEIPT_BYTES');
const MAX_HOST_CALLS = constant('MAX_HOST_CALLS');

export const surface = {
  events: pairs('MOD_EVENTS'),
  replacements: names('MOD_REPLACEMENT_POINTS'),
  middleware: names('MOD_MIDDLEWARE_EVENTS'),
  intercept: pairs('MOD_INTERCEPT_SURFACES'),
  state: 'store', contracts: 'contracts',
};

const { port1: port, port2 } = new MessageChannel();
const bell = new Int32Array(new SharedArrayBuffer(4));
const pool = new Worker(new URL('./mod_runner_worker.mjs', import.meta.url), { workerData: { port: port2, bell, runner }, transferList: [port2], execArgv: [] });
pool.unref();
let sessions = 0;

function ask(message, ms) {
  port.postMessage(message);
  for (;;) {
    const seen = Atomics.load(bell, 0);
    const reply = receiveMessageOnPort(port);
    if (reply) return reply.message;
    if (Atomics.wait(bell, 0, seen, ms) === 'timed-out') throw new Error('runner_pool_unresponsive');
  }
}

function frame(id, ms) {
  const { line, timed, stderr } = ask({ id, read: true }, ms + 10_000);
  if (line) return JSON.parse(line);
  if (timed) throw new Error('runner_timed_out');
  throw new Error(`runner_exited_without_result: ${stderr.trim()}`);
}

export function callback(request, host, receipts = [], { capture = error => !error.crash && !(error instanceof AssertionError) } = {}) {
  const id = sessions++;
  const ms = 2 * (request.hook_budget_ms ?? 1000) + 3000;
  port.postMessage({ id, take: ms });
  let spent = Buffer.byteLength(JSON.stringify(receipts));
  try {
    port.postMessage({ id, write: JSON.stringify({ surface, max_host_calls: MAX_HOST_CALLS, ...request, receipts }) + '\n' });
    for (;;) {
      const output = frame(id, ms);
      if (!('call' in output) && !('call_batch' in output)) return output;
      const [single, batch] = [output.call ?? null, output.call_batch ?? null];
      if ((single === null) === (batch === null) || batch !== null && (!Array.isArray(batch) || batch.length < 1
        || batch.length > 16 || batch.some(call => call?.operation === 'continuation.next'))) throw new Error('invalid_host_call_sequence');
      const answered = [];
      for (const call of output.call_batch ?? [output.call]) {
        if (receipts.length >= MAX_HOST_CALLS) throw new Error('host_call_limit');
        let receipt;
        try {
          receipt = { value: host(call) };
        } catch (error) {
          if (!capture(error)) throw error;
          receipt = { error: [...String(error.message)].slice(0, 768).join('') };
        }
        let bytes = Buffer.byteLength(JSON.stringify({ call, ...receipt }));
        const separator = receipts.length ? 1 : 0;
        if (bytes > HOST_RECEIPT_BYTES - spent - separator) {
          receipt = { error: `host_result_limit: the ${bytes}-byte result exceeds the ${HOST_RECEIPT_BYTES - spent - separator} bytes left in this callback; the operation ran, request a smaller page or an artifact` };
          bytes = Buffer.byteLength(JSON.stringify({ call, ...receipt }));
        }
        spent += bytes + separator;
        receipts.push({ call, ...receipt });
        if (spent > HOST_RECEIPT_BYTES) throw new Error('host_receipt_limit');
        answered.push(receipt);
      }
      port.postMessage({ id, write: JSON.stringify(output.call_batch ? answered : answered[0]) + '\n' });
    }
  } finally {
    port.postMessage({ id, close: true });
  }
}
