import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { callback } from '../../../tests/mod_runner.mjs';

const source = readFileSync(new URL('./index.ts', import.meta.url), 'utf8');
const manifest = JSON.parse(readFileSync(new URL('./mod.json', import.meta.url), 'utf8'));
const defaults = Object.fromEntries(Object.entries(manifest.settings_schema.properties).map(([name, schema]) => [name, schema.default]));
const PLACEHOLDER = /\[REDACTED:([a-z0-9_]+):([a-z2-7]{12,52})\]/g;

const body = (length, seed = 0) => Array.from({ length }, (_, index) => 'aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY3zC8'[(index + seed) % 36]).join('');
const fake = {
  github: (seed = 0) => ['gh', 'p_', body(36, seed)].join(''),
  aws: () => ['AK', 'IA', 'Q3EGRTZ5WX7Y2KJ4'].join(''),
  openai: () => ['sk', '-proj-', body(40, 3)].join(''),
  stripe: () => ['sk', '_live_', body(24, 5)].join(''),
  pem: () => ['-----BEGIN ', 'RSA PRIVATE KEY-----\n', Array.from({ length: 26 }, (_, line) => body(64, line)).join('\n'), '\n-----END RSA PRIVATE KEY-----'].join(''),
  jwt: length => ['ey', 'JhbGciOiJIUzI1NiJ9', '.ey', 'J', body(length, 7), '.', body(43, 9)].join(''),
};

function run(event, name, payload, { state = null, settings = {}, host = call => assert.fail(`unexpected ${call.operation}`) } = {}) {
  const output = callback({ source, filename: 'index.ts', api: manifest.api, capabilities: manifest.capabilities, environment: ['crypto'],
    settings: { ...defaults, ...settings }, state, event, name, payload, hook_budget_ms: manifest.hook_budget_ms }, host);
  if (output.error) throw new Error(output.error);
  return output;
}

const segment = (id, text, extra = {}) => ({ id, kind: 'user.text', role: 'user', editable: true, text, bytes: Buffer.byteLength(text), sha256: '0'.repeat(64), ...extra });

function send(segments, { state = null, settings = {}, inner = [], cache, scope = { thread_id: 'thread-a', agent_id: null, kind: 'main' }, opaque = [], attempt = 1 } = {}) {
  const input = { request_id: 'request', attempt, scope, provider: 'fixture', route: 'lead', model: 'lead', page: 1, pages: 1, cached: 0, segments, opaque };
  const output = run('intercept', '0', { surface: 'model_send', input, original: input, origin: { caller: 'engine' } }, { state, settings, host: call => {
    assert.equal(call.operation, 'continuation.next');
    return { result: { edits: inner, ...(cache === false ? { cache } : {}) }, trace: [] };
  } });
  return { result: output.value.result, state: output.state };
}

function applied(segments, edits) {
  return Object.fromEntries(segments.map(({ id, text }) => [id, edits.filter(edit => edit.segment === id)
    .sort((a, b) => b.start - a.start).reduce((out, edit) => out.slice(0, edit.start) + edit.text + out.slice(edit.end), text)]));
}

test('redacts supported secrets in editable text with random opaque placeholders and keeps inner edits', () => {
  const token = fake.github();
  const segments = [
    segment('/input/0/content/0/text', `export GITHUB_TOKEN=${token} and key ${fake.aws()}`),
    segment('/input/1/output', `${fake.pem()}\nstripe ${fake.stripe()}`, { kind: 'tool_output', role: 'tool' }),
    segment('/input/2/arguments', JSON.stringify({ cmd: `curl -H 'Authorization: Bearer ${body(32, 2)}' https://deploy:hunter2pw@ci.internal/x` }), { kind: 'tool_call.arguments', role: 'assistant' }),
    segment('/instructions', `Use ${fake.openai()} for the model and ${token} again`, { kind: 'instructions', role: 'system' }),
    segment('/input/3/content/0/text', 'other policy text', { kind: 'message.developer', role: 'developer' }),
  ];
  const inner = [{ segment: '/input/3/content/0/text', start: 0, end: 5, text: 'OTHER' }];
  const { result, state } = send(segments, { inner, cache: false });
  assert.equal(result.cache, false);
  assert.deepEqual(result.edits[0], inner[0]);
  const out = applied(segments, result.edits);
  for (const secret of [token, fake.aws(), fake.stripe(), fake.openai(), body(32, 2), 'hunter2pw', body(64, 3)]) {
    assert.ok(!Object.values(out).some(text => text.includes(secret)), secret.slice(0, 8));
  }
  assert.deepEqual(JSON.parse(out['/input/2/arguments']).cmd.match(/\[REDACTED:([a-z_]+):/g), ['[REDACTED:bearer_token:', '[REDACTED:url_credentials:']);
  assert.match(out['/input/1/output'], /^\[REDACTED:private_key:[a-z2-7]{12}\]\nstripe \[REDACTED:stripe_key:[a-z2-7]{12}\]$/);
  const ids = text => [...text.matchAll(PLACEHOLDER)].map(match => match[2]);
  const [first] = ids(out['/input/0/content/0/text']);
  assert.equal(ids(out['/instructions'])[1], first);
  assert.equal(out['/input/3/content/0/text'], 'OTHER policy text');
  assert.ok(!JSON.stringify(state).includes(token.slice(4)) && !JSON.stringify(state).includes('hunter2pw'));

  const retry = [segment('/input/9/content/0/text', `retrying with ${token}`)];
  const later = send(retry, { state });
  assert.equal(ids(applied(retry, later.result.edits)['/input/9/content/0/text'])[0], first);
  assert.notEqual(send([segment('/input/9/content/0/text', fake.github(9))], { state }).result.edits[0].text, later.result.edits[0].text);
  assert.notEqual(send(retry, { state: { ...state, salt: 'other' } }).result.edits[0].text, later.result.edits[0].text);
});

test('ordinary test values and well-known documentation samples are not redacted, real secrets still are', () => {
  const sample = ['ey', 'JhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.ey', 'JzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c'].join('');
  const kept = ['csrf_token: abc123def456ghi', 'TEST_PASSWORD=hunter2hunter', 'password = "testpass123"', 'const fakeApiKey = "a3f9c2d8e1b74f60"',
    'postgres://app:localdevpw@localhost:5432/db', 'redis://u:s3cretpw@127.0.0.1:6379', 'GOOGLE_APPLICATION_CREDENTIALS=/path/key.json',
    'credentials: ~/.aws/credentials', 'API_KEY=your_api_key_here', `Authorization: ${['sk', '_test_4eC39HqLyjWDarjtT1zdp7dc'].join('')}`, `jwt ${sample}`];
  const redacted = ['DB_PASSWORD=MyS3cretPass123!', 'DB_PASSWORD=Testament42!', 'api_key=Mockingbird#9x', 'postgres://u:S3cretReal@[2001:db8::1]/x', 'postgres://u:S3cretReal@/x', 'postgres://u:S3cretReal@db.prod.acme.io/x', 'API_TOKEN=a3f9c2d8e1b74f60x', `jwt ${fake.jwt(60)}`, fake.stripe(),
    'DB_PASSWORD=MyExamplePass123!', 'API_KEY=changeme-8f3k2j4h5g6d7s8a'];
  const segments = [...kept, ...redacted].map((text, index) => segment(`/s${index}`, text));
  const out = applied(segments, send(segments).result.edits);
  kept.forEach((text, index) => assert.equal(out[`/s${index}`], text, text));
  redacted.forEach((text, index) => assert.match(out[`/s${kept.length + index}`], /\[REDACTED:/, text));
});

const hex = length => 'a3f9c2d8e1b74f60'.repeat(4).slice(0, length);

test('AI keys are redacted, branch and package names that start with sk- are kept', () => {
  const kept = ['sk-feature-branch-for-issue-1234', 'sk-learn-pipeline-classifier-model-v2', 'sk-PROJ-1234-fix-login-redirect',
    'sk-i18n-support-for-settings-page', 'sk-internationalization-part-2'];
  const keys = [['sk', '-proj-', body(40)], ['sk', '-ant-api03-', body(60), '-', body(20)], ['sk', '-', hex(32)], ['sk', '-or-v1-', hex(64)],
    ['sk', '-lf-e6a2b75a-bbb8-42e4-a241-f8de7a5e189a']].map(parts => parts.join(''));
  const segments = [...kept, ...keys].map((text, index) => segment(`/s${index}`, text));
  assert.deepEqual(Object.values(applied(segments, send(segments).result.edits)).map(text => text.replace(PLACEHOLDER, '<$1>')), [...kept, ...keys.map(() => '<ai_api_key>')]);
});

test('bare service tokens and suffixed secret names are redacted, token settings stay', () => {
  const tokens = {
    huggingface_token: [['h', 'f_', body(34)]],
    sendgrid_key: [['S', 'G.', body(22), '.', body(43, 5)]],
    google_oauth_token: [['ya', '29.', body(120)], ['ya', '29.c.', body(300, 4)]],
    pypi_token: [['py', 'pi-AgEIcHlwaS5vcmc', body(120)]],
    shopify_token: [['shp', 'at_', hex(32)], ['shp', 'ss_', hex(32)]],
    digitalocean_token: [['do', 'p_v1_', hex(64)], ['do', 'o_v1_', hex(64)]],
    slack_token: [['xa', 'pp-1-A0', body(9), '-1234567890123-', hex(64)]],
    webhook_secret: [['wh', 'sec_', body(32)], ['wh', 'sec_', body(30), '+/==']],
    twilio_key: [['S', 'K', hex(32)]],
  };
  const bare = Object.entries(tokens).flatMap(([rule, values]) => values.map(value => [rule, value.join('')]));
  const named = [['DB_PASSWORD_PROD=', 'MyS3cretPass123!'], ['api_key_old: ', hex(16)], ['dbPasswordStaging=', 'MyS3cretPass123!'], ['secret_key_base: ', hex(64)],
    ['API_TOKEN_PRODUCTION=', hex(16)], ['API_TOKEN_DEV=', hex(16)], ['API_TOKEN_NEW=', hex(16)],
    ['credentials_prod:\n  password: ', 'Zq7mP2xL9v'], ['DB_PASSWORD_OLD=\nDB_PASSWORD=', 'Zq7mP2xL9v'], ['password_old:\n  ', 'Zq7mP2xL9v'],
    ['AccountName=acme;AccountKey=', `${body(64)}${body(22)}==`, ';EndpointSuffix=core.windows.net']];
  const kept = ['TOKEN_TTL_SECONDS=864000', 'token_base: https://auth.acme.io/v1', 'DB_PASSWORD_OLD=\nDB_HOST=db1.acme.io'];
  const segments = [...bare.map(([, value]) => `- ${value}, https://acme.io/?t=${value}`), ...named.map(parts => parts.join('')), ...kept].map((text, index) => segment(`/s${index}`, text));
  const out = Object.values(applied(segments, send(segments).result.edits));
  bare.forEach(([rule], index) => assert.equal(out[index].replace(PLACEHOLDER, '<$1>'), `- <${rule}>, https://acme.io/?t=<${rule}>`));
  named.forEach(([name, , rest = ''], index) => assert.equal(out[bare.length + index].replace(PLACEHOLDER, '<$1>'), `${name}<assigned_secret>${rest}`));
  assert.deepEqual(out.slice(bare.length + named.length), kept);
});

test('tool calls carrying a redaction placeholder are refused by name, others pass', () => {
  const placeholder = '[REDACTED:assigned_secret:q7xk2m6fhd4w]';
  const call = (tool, args) => {
    const raw = typeof args === 'string' ? args : JSON.stringify(args);
    const input = { tool, arguments: args, raw_arguments: raw, call_id: 'c', thread_id: 't', agent_id: null, schema: null, batch: null };
    return run('intercept', '1', { surface: 'tool', input, original: input, origin: { caller: 'model' } },
      { host: () => ({ result: { output: 'ok', success: true }, trace: [] }) }).value.result;
  };
  const patch = `*** Begin Patch\n*** Update File: src/app.env\n@@\n-X=1\n+X=${placeholder}\n*** End Patch`;
  const refused = call('apply_patch', patch);
  assert.match(refused.deny, /^omd_privacy: .*apply_patch.*into src\/app\.env/);
  assert.ok(Buffer.byteLength(refused.deny) <= 512);
  const long = call('apply_patch', patch.replace('src/app.env', `${'é'.repeat(300)}/app.env`).replace(placeholder, `[REDACTED:${'r'.repeat(300)}:q7xk2m6fhd4w]`));
  assert.ok(Buffer.byteLength(long.deny) <= 512, String(Buffer.byteLength(long.deny)));
  assert.match(call('exec_command', { cmd: `echo ${placeholder} > .env` }).deny, /omd_privacy: .*exec_command/);
  assert.deepEqual(call('apply_patch', patch.replace(placeholder, 'real')), { output: 'ok', success: true });
  assert.deepEqual(call('exec_command', { cmd: 'echo [REDACTED: ok' }), { output: 'ok', success: true });
});

test('quoted values with spaces or symbols and escaped JSON quotes are redacted without breaking tool-call JSON', () => {
  const nested = JSON.stringify({ cmd: `echo '${JSON.stringify({ password: 'hunter2xyz' })}' > conf.json` });
  const segments = [
    segment('/s', 'password = "Xk9&mP2(qL" and secret: \'my pass 9word\''),
    segment('/input/1/arguments', nested, { kind: 'tool_call.arguments', role: 'assistant' }),
    segment('/b', 'curl -H "Authorization: Basic dXNlcjpwYXNzd29yZDEyMw=="'),
  ];
  const out = applied(segments, send(segments).result.edits);
  assert.equal(out['/s'].replace(PLACEHOLDER, 'X').replace(PLACEHOLDER, 'X'), 'password = "X" and secret: \'X\'');
  assert.match(JSON.parse(out['/input/1/arguments']).cmd, /^echo '\{\\?"password\\?":\\?"\[REDACTED:assigned_secret:[a-z2-7]{12}\]\\?"\}' > conf\.json$/);
  assert.match(out['/b'], /Basic \[REDACTED:bearer_token:/);
  const value = 'a3f9c2d8e1b74f60';
  const forms = [`x-api-key: ${value}`, `--api-key=${value}`, `secret-key=${value}`, `--access-key=${value}`, `private-key: ${value}`]
    .map((text, index) => segment(`/h${index}`, `curl ${text} done`));
  for (const [id, text] of Object.entries(applied(forms, send(forms).result.edits))) assert.match(text, /^curl \S+[:=] ?\[REDACTED:assigned_secret:[a-z2-7]{12}\] done$/, id);
});

test('more findings than one page takes edits for are merged into fewer edits with the same result', () => {
  const text = Array.from({ length: 300 }, (_, index) => `user${index}@gmail.com logged in`).join('\n');
  const segments = [segment('/input/0/output', text, { kind: 'tool_output', role: 'tool' })];
  const inner = [{ segment: '/input/0/output', start: 0, end: 4, text: 'USER' }];
  const { result, state } = send(segments, { settings: { pii: ['email'] }, inner });
  assert.ok(result.edits.length <= 256);
  assert.ok(result.edits.every(edit => Buffer.byteLength(edit.text) <= 4096));
  assert.deepEqual(result.edits[0], inner[0]);
  const out = applied(segments, result.edits)['/input/0/output'];
  assert.ok(!/@gmail\.com/.test(out));
  assert.equal(out.split('\n').length, 300);
  assert.match(out, /^USER\[REDACTED:email:[a-z2-7]{12}\] logged in\n\[REDACTED:email:/);
  assert.equal(state.counts.email, 300);
});

function pieces(text, cuts) {
  const bounds = [0, ...cuts, text.length];
  return bounds.slice(0, -1).map((offset, index) => {
    const end = bounds[index + 1];
    return segment('/input/0/output', text.slice(offset, end), { kind: 'tool_output', role: 'tool', bytes: text.length,
      offset, before: text.slice(Math.max(0, offset - 1024), offset), after: text.slice(end, end + 1024) });
  });
}

test('secrets split across request pieces are fully redacted with one placeholder each', () => {
  const filler = length => Array.from({ length }, (_, index) => `line ${index} of ordinary build output`).join('\n').slice(0, length);
  const token = fake.github(4);
  const key = fake.pem();
  const long = fake.jwt(3000);
  const google = ['ya', '29.c.', body(3000, 4)].join('');
  const digest = hex(64).repeat(47);
  const text = `${filler(5000)} ${token} ${filler(5000)}\n${key}\n${filler(5000)} ${long} ${filler(3000)} ${google} ${filler(3000)} ${digest} ${filler(3000)}`;
  const at = value => text.indexOf(value);
  const cuts = [at(token) + 20, at(key) + 900, at(long) + 1800, at(google) + 1800, at(digest) + 1800];
  let state = null;
  const edits = [];
  for (const piece of pieces(text, cuts)) {
    const sent = send([piece], { state });
    state = sent.state;
    edits.push(...sent.result.edits.map(edit => ({ ...edit, start: edit.start + piece.offset, end: edit.end + piece.offset })));
  }
  const out = applied([segment('/input/0/output', text)], edits)['/input/0/output'];
  assert.deepEqual([...out.matchAll(PLACEHOLDER)].map(match => match[1]), ['github_token', 'private_key', 'jwt', 'google_oauth_token']);
  assert.equal(out.replace(PLACEHOLDER, 'X'), `${filler(5000)} X ${filler(5000)}\nX\n${filler(5000)} X ${filler(3000)} X ${filler(3000)} ${digest} ${filler(3000)}`);
});

test('refuses what it cannot redact: protected kinds, requested unscanned content, malformed pages and broken JSON', () => {
  const token = fake.github(2);
  const reasoning = send([segment('/input/0/summary/0/text', `thinking about ${token}`, { kind: 'reasoning', role: 'assistant', editable: false })]);
  assert.match(reasoning.result.deny, /github_token in reasoning/);
  assert.ok(!reasoning.result.deny.includes(token.slice(4)));
  assert.equal(reasoning.state.denied, 1);
  const image = { id: '/input/0/content/1/image_url', kind: 'image_url' };
  const encrypted = { id: '/input/1/encrypted_content', kind: 'encrypted_content' };
  assert.match(send([], { opaque: [encrypted, image], settings: { unscanned: 'deny' } }).result.deny, /unscanned image_url/);
  assert.deepEqual(send([], { opaque: [encrypted], settings: { unscanned: 'deny' } }).result, { edits: [] });
  assert.deepEqual(send([], { opaque: [image] }).result, { edits: [] });
  assert.match(send([{ id: '/x', kind: 'user.text', role: 'user', editable: true }]).result.deny, /malformed request page/);
  const truncated = JSON.stringify({ key: '-----BEGIN RSA PRIVATE KEY-----' });
  assert.match(send([segment('/input/0/arguments', truncated, { kind: 'tool_call.arguments', role: 'assistant' })]).result.deny, /would break tool-call JSON/);
});

test('sensitive path policy is off by default and, when opted in, asks only for commands naming a sensitive path', () => {
  const approval = (command, settings = {}, kind = 'exec', details = { command, cwd: '/repo' }) => run('approval', '', { id: 'a', kind, thread_id: 't',
    turn_id: null, agent_id: null, host_decision: 'skip', policy: 'on-request', details, assessment: false }, { settings: { paths: 'ask', ...settings } }).value;
  assert.equal(approval(['cat', '.env'], { paths: defaults.paths }), null);
  assert.match(approval(null, {}, 'stdin', { tool: 'write_stdin', process_id: 3, input: 'cat ~/.ssh/id_rsa\n', cwd: '/repo' }).ask, /id_rsa\*/);
  assert.equal(approval(null, {}, 'stdin', { tool: 'write_stdin', process_id: 3, input: 'y\n', cwd: '/repo' }), null);
  assert.match(approval(null, {}, 'stdin', { tool: 'write_stdin', process_id: 3, cwd: '/repo', truncated: true }).ask, /too large/);
  assert.match(approval(['bash', '-lc', 'cat .env']).ask, /sensitive path \(\.env\)/);
  assert.match(approval(['bash', '-lc', 'grep -r key ~/.ssh']).ask, /\.ssh\//);
  assert.match(approval('cat ./config/.env.local').ask, /\.env\.\*/);
  assert.match(approval(['cat', '/home/me/.aws/credentials']).ask, /\.aws\/credentials/);
  for (const command of ['cat .env.example', 'cat ~/.ssh/id_ed25519.pub', 'ls src', 'cat environment.md']) assert.equal(approval(['bash', '-lc', command]), null, command);
  assert.equal(approval(['cat', '.env'], {}, 'patch'), null);
  assert.match(approval(['cat', 'server.pem'], { paths: 'deny' }).deny, /\*\.pem/);
  assert.equal(approval(['cat', '.env'], { paths: 'off' }), null);
  assert.equal(approval(['cat', 'local.env'], { exempt: ['path:local.env'], sensitive_paths: ['*.env'] }), null);
  for (const command of ['cat .ENV', 'cat ID_RSA', 'cat ~/.AWS/Credentials', 'cat ~/.aws/*', 'cat ~/.aws/cred*', 'cat ~/.kube/c*', 'grep -r key ~/.aws',
    'grep -r token ~/.kube/', 'cat .env*', 'cat id_r*', 'cat *.pe?', 'cat ~/.config/gh/hosts.yml', 'cat .e*', 'cat ~/.docker/config.js?n', 'cat .env{,.local}', 'cat .[e]nv', 'cat ~/.ssh/id_{rsa,ed25519}', 'cat ~/.aws/[c]redentials', 'cat {.env,x}', 'cat ~/{.aws,.ssh}/credentials',
    'cat .e{n,x,a,b,c,d,e,f,g}{v,w,x,y,z,a,b,c}', `cat .e${'?'.repeat(9)}`, `cat .${'e'.repeat(260)}*`,
    'git show HEAD:.env', 'cat .?nv', 'cat .aws//credentials', 'cat ~/.aws/./credentials', 'cat ~/.aws/x/../credentials', "cat .e''nv", 'cat ".e"nv', 'cat .e\\nv', 'cat .env///',
    `cat {.env,${'abcdefghijklmnopqr'.split('').join(',')}}`, 'cat .e{n..n}v', `python3 -c "print(open('.env').read())"`, "node -e 'require(\"fs\").readFileSync(\".env\")'",
    "python3 - <<'EOF'\nprint(open('server.key').read())\nEOF", 'cat <<EOF > out.txt; cat .env\nhi\nEOF', "bash <<'EOF'\ncat .env\nEOF", 'cat <<EOF | sh\ncat .env\nEOF',
    "ssh host <<'EOF'\ncat .env\nEOF", "python3 - <<'EOF' | sh\nprint(cfg.key)\nEOF", "python3 -c 'x = 1 <<a'; bash <<a\ncat .env\na",
    'cat > out.txt <<EOF\n$(cat .env)\nEOF', 'python3 - <<EOF\n`cat .env`\nEOF', 'python3 -c "#$(cat .env >&2)"', "node -c '.env'", "php -c '.env' -r 'echo 1;'", 'node -r .env -e "1"']) {
    assert.match(approval(['bash', '-lc', command])?.ask ?? '', /sensitive path/, command);
  }
  for (const command of ['ls ~/.config', 'cat *', 'ls *.md', 'cat ~/src/c*', 'grep -r key --include=*.json src', 'cat ~/.kube-notes.md',
    'mkdir -p ~/.docker/cli-plugins', 'ls ~/.kube/cache', 'cat ~/.aws/config', "sed 's/foo/.*/' f", 'grep -E ".*" f', 'find . -name ".*"', 'ls -la .*', 'echo {a,b}', 'ls [z-a]', 'ls [^]', `cat ${'*'.repeat(60)}z`,
    'git show HEAD:src/index.ts', 'cat src//a.ts ./b.ts', "echo 'hi' \"there\"", 'find . -exec cat {} +', "awk '{print $1}' f", 'ls .?', 'cat *.ts', 'ls src/*',
    'python3 -c "print(api.key)"', 'python3 -c "self.key = 1"', 'node -e "console.log(req.key)"', "python3 - <<'EOF'\nprint(cfg.key)\nEOF", 'cat > notes.md <<EOF\nPut config in .env\nEOF', "cat > notes.md <<'EOF'\nrun $(cat .env)\nEOF"]) {
    assert.equal(approval(['bash', '-lc', command]), null, command);
  }
  const started = Date.now();
  assert.equal(approval(`cat ${'/'.repeat(80000)}x`), null);
  assert.equal(approval(`${"python3 -c '".repeat(5000)}${'<<x '.repeat(5000)}`), null);
  assert.equal(approval(`python3 - <<'EOF'\n"${'\\"'.repeat(40000)}\nEOF`), null);
  assert.equal(approval(`python3 -c '"${'\\"'.repeat(40000)}'`), null);
  assert.ok(Date.now() - started < 1000);
});

test('in a Windows folder a backslash also separates path parts, elsewhere it only escapes', () => {
  const ask = (command, cwd = 'file:///C:/repo', settings = {}, kind = 'exec', key = 'command') => run('approval', '', { id: 'a', kind, thread_id: 't', turn_id: null, agent_id: null,
    host_decision: 'skip', policy: 'on-request', details: { [key]: command, cwd }, assessment: false }, { settings: { paths: 'ask', ...settings } }).value?.ask ?? '';
  const powershell = command => ['powershell.exe', '-Command', command];
  for (const command of ['type config\\.env', 'type C:\\x\\.env', 'Get-Content .\\.env', 'gc "$env:USERPROFILE\\.ssh\\id_rsa"', 'cat ~\\.aws\\credentials', 'type %USERPROFILE%\\.kube\\config',
    'gc a.txt,config\\.env', 'gc a.txt,.env', '[IO.File]::ReadAllText("config\\.env")', 'cmd /c type config\\.e^nv', 'type C:\\proj\\sub\\..\\.env', 'gc config\\.e*', 'gc .env::$DATA', 'gc CONFIG\\.ENV',
    'python -c "print(open(\'config\\\\.env\').read())"', 'type \\\\?\\C:\\x\\.env', 'gc .env.example,config\\.env', 'cat .e\\nv',
    'dir | % {gc .env}', 'if($true){gc .env}', '&{cat .aws\\credentials}', 'gc server.pem.', 'gc .ssh.\\config', 'gc \u2018.env\u2019', 'gc \u201c.env\u201d', '${C:\\x\\.env}',
    'gc *.env', 'cmd /c type *env']) {
    for (const cwd of ['file:///C:/repo', 'file://server/share', 'file:///%00/bad/path/QzpccmVwbw', 'C:\\repo', null]) assert.match(ask(powershell(command), cwd), /sensitive path/, `${command} in ${cwd}`);
  }
  assert.match(ask('type config\\.env\r\n', undefined, {}, 'stdin', 'input'), /sensitive path/);
  for (const command of ['gc src\\environment.md', 'gc config\\.env.example', 'gc a.txt,b.txt', 'dir C:\\Users\\me\\src', 'gc .ssh-notes\\a.md', 'python -c "print(api.key)"', 'dir env: | %{$_.Key}', 'rg x -g "!{.env,node_modules}"', 'gc *', 'dir *.ts', 'dir *.*']) {
    assert.equal(ask(powershell(command)), '', command);
  }
  for (const exempt of ['path:config\\local.env', 'path:config/local.env']) assert.equal(ask(powershell('gc config\\local.env'), undefined, { exempt: [exempt], sensitive_paths: ['*.env'] }), '', exempt);
  assert.match(ask(powershell('gc deploy\\prod.json'), undefined, { sensitive_paths: ['deploy\\prod.json'] }), /sensitive path/);
  for (const name of ['{prod}.json', 'O\u2019Neil.txt']) assert.match(ask(powershell(`gc cfg\\${name}`), undefined, { sensitive_paths: [name] }), /sensitive path/, name);
  assert.equal(ask(powershell('rg x -g "*.{ts,tsx}"'), undefined, { sensitive_paths: ['secrets.json'] }), '');
  assert.equal(ask(powershell('gc {id}.env'), undefined, { exempt: ['path:{id}.env'], sensitive_paths: ['*.env'] }), '');
  for (const command of ["grep 'x\\.env$' f", "sed 's/a\\.ssh/b/' f", 'echo a,.env']) {
    for (const cwd of ['file:///home/me/repo', 'file:///a:b/repo', '/repo']) assert.equal(ask(['bash', '-lc', command], cwd), '', `${command} in ${cwd}`);
  }
  assert.equal(ask(['bash', '-lc', 'cat a/b.txt'], 'file:///home/me/repo', { sensitive_paths: ['c.txt', 'a\\b.txt'] }), '');
});

test('value exemptions do not persist guessable fingerprints', () => {
  const output = run('command', 'privacy', 'allow hunter2pw');
  assert.match(output.value.display, /Usage/);
  const sent = send([segment('/s', 'password=hunter2pw')], { state: { ids: { old: 'hash' } } });
  assert.equal(sent.state.ids, undefined);
  assert.ok(!JSON.stringify(sent.state).includes('hunter2pw'));
});
