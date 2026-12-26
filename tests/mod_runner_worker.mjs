import { spawn } from 'node:child_process';
import { workerData } from 'node:worker_threads';

const { port, bell, runner } = workerData;
const spares = [];
const open = new Map();

function reply(message) {
  port.postMessage(message);
  Atomics.add(bell, 0, 1);
  Atomics.notify(bell, 0);
}

function boot() {
  const child = spawn(runner, [], { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
  const session = { child, lines: [], chunks: [], errors: [], budget: 0, ready: false, ended: false, timed: false, waiting: false };
  child.stdin.on('error', () => {});
  child.stderr.on('data', chunk => session.errors.push(chunk));
  child.stdout.on('data', chunk => {
    for (let end; (end = chunk.indexOf(10)) >= 0; chunk = chunk.subarray(end + 1)) {
      const line = Buffer.concat([...session.chunks.splice(0), chunk.subarray(0, end)]).toString();
      if (line === '{"ready":true}') { session.ready = true; arm(session); }
      else session.lines.push(line);
    }
    if (chunk.length) session.chunks.push(chunk);
    deliver(session);
  });
  child.on('error', error => { session.errors.push(Buffer.from(error.message)); session.ended = true; deliver(session); });
  child.on('close', () => {
    if (session.chunks.length) session.lines.push(Buffer.concat(session.chunks.splice(0)).toString());
    session.ended = true;
    deliver(session);
  });
  return session;
}

function arm(session) {
  if (!session.ready || !session.budget) return;
  session.watchdog = setTimeout(() => { session.timed = true; session.child.kill('SIGKILL'); }, session.budget);
}

function deliver(session) {
  if (!session.waiting || !(session.lines.length || session.ended)) return;
  session.waiting = false;
  reply({ line: session.lines.shift(), timed: session.timed, stderr: Buffer.concat(session.errors).toString() });
}

port.on('message', message => {
  if (message.take) {
    const session = spares.shift() ?? boot();
    while (spares.length < 2) spares.push(boot());
    open.set(message.id, session);
    session.budget = message.take;
    arm(session);
    return;
  }
  const session = open.get(message.id);
  if (message.write) session.child.stdin.write(message.write);
  else if (message.read) { session.waiting = true; deliver(session); }
  else {
    open.delete(message.id);
    clearTimeout(session.watchdog);
    session.child.kill('SIGKILL');
  }
});
