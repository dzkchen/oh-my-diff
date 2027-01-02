import type { FinalRequestEdit, FinalRequestPage, FinalRequestSegment, Json, ModAPI } from '../../api.d.ts';

type Exemptions = { domains: string[]; paths: PathPattern[]; ignored: number };
type Context = { exempt: Exemptions; before: number; leftOpen: boolean; rightOpen: boolean };
type Rule = (text: string, context: Context) => [number, number][];
type Check = (value: string, groups: Record<string, string | undefined>, exempt: Exemptions) => boolean;
type Saved = { counts?: Record<string, number>; denied?: number; last?: string; salt?: string };

const PLACEHOLDER = /\[REDACTED:[a-z0-9_]+:[a-z2-7]{12,52}\]/g;
const HOLDER = new RegExp(PLACEHOLDER.source);
const SAMPLES = new Set([['sk', '_test_4eC39HqLyjWDarjtT1zdp7dc'].join(''),
  'eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c']);
const SAMPLE_WORDS = new Set(['test', 'fake', 'mock', 'dummy', 'sample', 'demo', 'csrf', 'xsrf']);
const SAMPLE_VALUE = /^(?:test|fake|mock|dummy|sample|demo)(?:[^a-z]|$|pass|pw|key|secret|token)/i;
const PLAIN = /example|placeholder|changeme|dummy|redacted|your[_-]|xxxx|\*\*\*/gi;
const RESERVED_DOMAINS = ['example.com', 'example.net', 'example.org', 'example', 'test', 'invalid', 'localhost'];
const TEST_CARDS = new Set(['4242424242424242', '4111111111111111', '5555555555554444', '378282246310005', '6011111111111117']);
const PEM_BEGIN = /-----BEGIN[ A-Z0-9]*PRIVATE KEY(?: BLOCK)?-----/g;
const PEM_END = /-----END[ A-Z0-9]*PRIVATE KEY(?: BLOCK)?-----/g;
const JWT = /(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}(?![A-Za-z0-9_-])/g;
const JWT_OPEN_RIGHT = /(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]*){0,2}$/;
const JWT_OPEN_LEFT = /^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+){1,2}(?![A-Za-z0-9_.-])/;
const GOOGLE_TOKEN = /(?<![A-Za-z0-9_-])ya29\.[A-Za-z0-9._-]{20,}(?![A-Za-z0-9_-])/g;
const GOOGLE_OPEN_LEFT = /^[A-Za-z0-9._-]*[A-Za-z0-9_-]/;
const BASE32 = 'abcdefghijklmnopqrstuvwxyz234567';

const plain = (value: string) => value.replace(PLAIN, '') !== value && !/\d.*\d/.test(value.replace(PLAIN, ''));
const varied = (value: string, distinct = 8) => new Set(value).size >= distinct && !plain(value);
const mixed = (value: string) => /\d/.test(value) && /[A-Za-z]/.test(value) && varied(value);
const opaque = (value: string) => /[A-Z]/.test(value) || /^[0-9a-f._~+/-]+$/.test(value) || value.split(/[._~+/-]/).some(part => part.length >= 16);
const named = (value: string) => value.split(/[_-]/).every(part => part.length <= 20 && /^(?:[A-Z]?[a-z]+|[A-Z]+)?\d{0,6}$/.test(part));

function regex(pattern: RegExp, check?: Check, groups: string[] = []): Rule {
  return (text, { exempt }) => [...text.matchAll(pattern)].flatMap(match => {
    const span = groups.map(group => match.indices!.groups![group]).find(Boolean);
    const [start, end] = span ?? [match.index, match.index + match[0].length];
    const value = text.slice(start, end);
    return !SAMPLES.has(value) && (!check || check(value, match.groups ?? {}, exempt)) ? [[start, end] as [number, number]] : [];
  });
}

function assigned(value: string, groups: Record<string, string | undefined>) {
  const name = (groups.name ?? '').replace(/([a-z])([A-Z])/g, '$1_$2').toLowerCase().split(/[^a-z]+/);
  if (name.some(word => SAMPLE_WORDS.has(word)) || SAMPLE_VALUE.test(value)) return false;
  if (/^(?:\$|%|process\.env|os\.environ|env\.)/i.test(value) || !varied(value, 4)) return false;
  if (/^(?:~|\.{1,2})?\/[\w.@~+-]+(?:\/[\w.@~+-]+)+$/.test(value)) return false;
  if (/^(?:true|false|null|none|nil|undefined|string|number|boolean|bool|str|int|bytes|required|optional|secret|password|token|test|empty|unset|hidden)$/i.test(value)) return false;
  if (groups.quoted !== undefined) return !/\s/.test(value) || /[^A-Za-z\s.,!?'"-]/.test(value);
  return /[^A-Za-z_]/.test(value) && !/^[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)+$/.test(value);
}

const pem: Rule = (text, { leftOpen }) => {
  const ends = [...text.matchAll(PEM_END)].map(match => match.index + match[0].length);
  const found: [number, number][] = [];
  let from = 0;
  for (const begin of text.matchAll(PEM_BEGIN)) {
    if (begin.index < from) continue;
    from = ends.find(end => end > begin.index + begin[0].length) ?? text.length;
    found.push([begin.index, from]);
  }
  const orphan = ends.find(end => end <= (found[0]?.[0] ?? text.length));
  if (leftOpen && orphan !== undefined) found.push([0, orphan]);
  return found;
};

const jwt: Rule = (text, context) => {
  const found = regex(JWT)(text, context);
  const right = context.rightOpen ? JWT_OPEN_RIGHT.exec(text) : null;
  if (right) found.push([right.index, text.length]);
  const left = context.leftOpen ? JWT_OPEN_LEFT.exec(text) : null;
  if (left && left[0].length > context.before) found.push([0, left[0].length]);
  return found;
};

const google: Rule = (text, context) => {
  const found = regex(GOOGLE_TOKEN, value => varied(value))(text, context);
  const left = context.leftOpen ? GOOGLE_OPEN_LEFT.exec(text)?.[0] ?? '' : '';
  if (left.length > context.before && /[A-Z]/.test(left) && /[a-z]/.test(left) && mixed(left)) found.push([0, left.length]);
  return found;
};

function publicV4(text: string) {
  const [a, b, c] = text.split('.').map(Number);
  return !(a === 0 || a === 10 || a === 127 || a >= 224 || a === 100 && b >= 64 && b < 128 || a === 169 && b === 254
    || a === 172 && b >= 16 && b < 32 || a === 192 && (b === 168 || b === 0 && (c === 0 || c === 2))
    || a === 198 && (b === 18 || b === 19 || b === 51 && c === 100) || a === 203 && b === 0 && c === 113);
}

function words(part: string, tail: boolean): number[] | null {
  if (part === '') return [];
  const out: number[] = [];
  const groups = part.split(':');
  for (const [index, group] of groups.entries()) {
    if (tail && index === groups.length - 1 && group.includes('.')) {
      const octets = group.split('.');
      if (octets.length !== 4 || octets.some(octet => !/^\d{1,3}$/.test(octet) || Number(octet) > 255)) return null;
      const [a, b, c, d] = octets.map(Number);
      out.push(a * 256 + b, c * 256 + d);
    } else if (/^[0-9A-Fa-f]{1,4}$/.test(group)) out.push(parseInt(group, 16));
    else return null;
  }
  return out;
}

function ipv6(text: string): number[] | null {
  const halves = text.split('::');
  if (halves.length > 2) return null;
  const compressed = halves.length === 2;
  const left = words(halves[0], !compressed);
  const right = compressed ? words(halves[1], true) : [];
  if (!left || !right) return null;
  const fill = 8 - left.length - right.length;
  if (compressed ? fill < 1 : fill !== 0) return null;
  return [...left, ...new Array<number>(compressed ? fill : 0).fill(0), ...right];
}

function publicV6(text: string) {
  const value = ipv6(text);
  if (!value || text.replace(/[^0-9A-Fa-f]/g, '').length < 4 || !/[0-9A-Fa-f]{3}/.test(text)) return false;
  if (value.slice(0, 7).every(word => word === 0) && value[7] <= 1) return false;
  if (value.slice(0, 5).every(word => word === 0) && value[5] === 0xffff) {
    return publicV4(`${value[6] >> 8}.${value[6] & 255}.${value[7] >> 8}.${value[7] & 255}`);
  }
  const [first, second] = value;
  return !((first & 0xffc0) === 0xfe80 || (first & 0xfe00) === 0xfc00 || (first & 0xff00) === 0xff00 || first === 0x2001 && second === 0x0db8);
}

function luhn(text: string) {
  const digits = text.replace(/\D/g, '');
  if (digits.length < 13 || digits.length > 19 || !/^[3-6]/.test(digits) || TEST_CARDS.has(digits)) return false;
  let sum = 0;
  for (let index = 0; index < digits.length; index++) {
    let digit = Number(digits[digits.length - 1 - index]);
    if (index % 2) digit = digit * 2 > 9 ? digit * 2 - 9 : digit * 2;
    sum += digit;
  }
  return sum % 10 === 0;
}

const domainExempt = (domain: string, exempt: Exemptions) => [...RESERVED_DOMAINS, ...exempt.domains]
  .some(reserved => domain.toLowerCase() === reserved || domain.toLowerCase().endsWith(`.${reserved}`));

const SECRETS: Record<string, Rule> = {
  private_key: pem,
  aws_access_key: regex(/(?<![A-Za-z0-9])(?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}(?![A-Za-z0-9])/g, value => varied(value.slice(4), 6)),
  github_token: regex(/(?<![A-Za-z0-9_])(?:gh[pousr]_[A-Za-z0-9]{36,251}|github_pat_[A-Za-z0-9_]{22,242})(?![A-Za-z0-9_])/g, value => varied(value)),
  gitlab_token: regex(/(?<![A-Za-z0-9_-])glpat-[A-Za-z0-9_-]{20,64}(?![A-Za-z0-9_-])/g, value => varied(value)),
  slack_token: regex(/(?<![A-Za-z0-9-])(?:(?:xox[abposr]|xapp-\d)-[A-Za-z0-9-]{10,250}|https:\/\/hooks\.slack\.com\/services\/[A-Za-z0-9/]{20,120})(?![A-Za-z0-9-])/g, value => varied(value)),
  stripe_key: regex(/(?<![A-Za-z0-9_])(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,247}(?![A-Za-z0-9])/g, value => varied(value)),
  ai_api_key: regex(/(?<![A-Za-z0-9_-])sk-(?:ant-|proj-|svcacct-|admin-)?[A-Za-z0-9_-]{20,250}(?![A-Za-z0-9_-])/g,
    value => mixed(value) && !named(value) && (opaque(value.slice(3)) || /[0-9a-f]{8}(?:-[0-9a-f]{4}){3}/.test(value))),
  google_api_key: regex(/(?<![A-Za-z0-9_-])AIza[0-9A-Za-z_-]{35}(?![A-Za-z0-9_-])/g, value => varied(value)),
  npm_token: regex(/(?<![A-Za-z0-9_])npm_[A-Za-z0-9]{36}(?![A-Za-z0-9])/g, value => varied(value)),
  huggingface_token: regex(/(?<![A-Za-z0-9_])hf_[A-Za-z0-9]{34,64}(?![A-Za-z0-9])/g, value => varied(value)),
  sendgrid_key: regex(/(?<![A-Za-z0-9_])SG\.[A-Za-z0-9_-]{16,32}\.[A-Za-z0-9_-]{32,64}(?![A-Za-z0-9_-])/g, value => varied(value)),
  google_oauth_token: google,
  pypi_token: regex(/(?<![A-Za-z0-9_-])pypi-AgE[A-Za-z0-9_-]{50,1024}(?![A-Za-z0-9_-])/g, value => varied(value)),
  shopify_token: regex(/(?<![A-Za-z0-9_])shp(?:at|ca|pa|ss|ua)_[A-Fa-f0-9]{32,64}(?![A-Za-z0-9])/g, value => varied(value)),
  digitalocean_token: regex(/(?<![A-Za-z0-9_])do[opr]_v1_[a-f0-9]{64}(?![A-Za-z0-9])/g, value => varied(value)),
  webhook_secret: regex(/(?<![A-Za-z0-9_])whsec_[A-Za-z0-9+/]{24,128}={0,2}(?![A-Za-z0-9+/=])/g, value => varied(value)),
  twilio_key: regex(/(?<![A-Za-z0-9_])SK[a-f0-9]{32}(?![A-Za-z0-9])/g, value => varied(value)),
  jwt,
  bearer_token: regex(/\b(?:Bearer\s+(?<value>[A-Za-z0-9._~+/-]{16,1024}=*)|Basic\s+(?<basic>[A-Za-z0-9+/]{16,1024}={0,2}))(?![A-Za-z0-9._~+/=-])/dgi,
    value => mixed(value) && opaque(value), ['value', 'basic']),
  url_credentials: regex(/\b[a-z][a-z0-9+.-]{1,20}:\/\/[^\s:@/"'<>[\]\\]{1,128}:(?<value>[^\s@/"'<>[\]\\]{1,256})@(?<host>\[[0-9A-Fa-f:.]{2,45}\]|[^\s/:?#"'<>[\]\\]{1,253})?/dgi,
    (value, groups, exempt) => !/^(?:\*+|\$\{?[A-Za-z_]+\}?)$/.test(value) && !domainExempt(groups.host ?? '', exempt) && !/^(?:127\.|0\.0\.0\.0$|\[::1\]$)/.test(groups.host ?? ''), ['value']),
  assigned_secret: regex(/(?<![A-Za-z0-9_.-])(?<name>[A-Za-z0-9_.-]*(?:password|passwd|secret|token|api[_-]?key|(?:access|account|private)[_-]?key|secret[_-]?key(?:[_-]?base)?|credentials?)(?:[_.-]?(?:prod(?:uction)?|staging|dev(?:elopment)?|old|new))?)(?:\\*["'])?\s*(?::=|=>|=|:)(?![^\S\n]*\n\s*["']?[\w.-]+["']?(?::\s|=[^\s=]))\s*(?:(?<quote>\\*["'])(?<quoted>(?:(?!\k<quote>|\[REDACTED:)[^\n\\]){6,256})\k<quote>|(?<value>[^\s"'`,;&{}()<>[\]\\]{6,256})(?![^\s"'`,;&{}()<>[\]\\])(?!\s*\())/dgi,
    assigned, ['quoted', 'value']),
};

const PII: Record<string, Rule> = {
  email: regex(/(?<![A-Za-z0-9._%+-])[A-Za-z0-9._%+-]{1,64}@(?<domain>(?:[A-Za-z0-9-]{1,63}\.){1,8}[A-Za-z]{2,24})(?![A-Za-z0-9-])/g,
    (_, groups, exempt) => !domainExempt(groups.domain ?? '', exempt)),
  phone: regex(/(?<![\w+])(?:\+[1-9](?:[ .-]?\d){6,14}|\(?[2-9]\d{2}\)?[ .-]\d{3}[ .-]\d{4})(?!\w)/g, value => !/555[ .-]?01\d\d$/.test(value)),
  ipv4: regex(/(?<![\w.])(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?!\w|\.\d)/g, publicV4),
  ipv6: regex(/(?<![\w:.])(?:[0-9A-Fa-f]{0,4}:){2,7}(?:[0-9A-Fa-f]{1,4}|(?:\d{1,3}\.){3}\d{1,3})?(?![\w:]|\.\d)/g, publicV6),
  card: regex(/(?<![\d-])\d(?:[ -]?\d){12,18}(?![\d-])/g, luhn),
  us_ssn: regex(/(?<![\d-])(?!000|666|9\d\d)\d{3}-(?!00)\d{2}-(?!0000)\d{4}(?![\d-])/g),
};

const strings = (value: Json | undefined) => Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : [];

function configure(settings: Readonly<Record<string, Json>>) {
  const secrets = strings(settings.secrets);
  const pii = strings(settings.pii);
  const exempt: Exemptions = { domains: [], paths: [], ignored: 0 };
  for (const entry of strings(settings.exempt)) {
    const at = entry.indexOf(':');
    const [kind, value] = [entry.slice(0, at), entry.slice(at + 1).trim()];
    if (kind === 'domain' && value) exempt.domains.push(value.toLowerCase());
    else if (kind === 'path' && value) exempt.paths.push(pathPattern(value));
    else exempt.ignored++;
  }
  const known = { secrets: secrets.filter(name => name in SECRETS), pii: pii.filter(name => name in PII) };
  return {
    rules: [...known.secrets.map(name => [name, SECRETS[name]] as const), ...known.pii.map(name => [name, PII[name]] as const)],
    ...known,
    unknown: [...secrets.filter(name => !(name in SECRETS)), ...pii.filter(name => !(name in PII))],
    scopes: strings(settings.scopes), paths: String(settings.paths), sensitive: strings(settings.sensitive_paths).map(pattern => pathPattern(pattern)),
    unscanned: String(settings.unscanned), exempt,
  };
}

const utf8 = new TextEncoder();
function base32(data: Uint8Array) {
  let out = '';
  let buffer = 0;
  let bits = 0;
  for (const byte of data) {
    buffer = buffer << 8 | byte;
    bits += 8;
    while (bits >= 5) out += BASE32[buffer >> (bits -= 5) & 31];
  }
  return bits ? out + BASE32[buffer << (5 - bits) & 31] : out;
}
const scopeOf = (segment: FinalRequestSegment) => segment.kind.startsWith('tool_call.') || segment.kind === 'tool_output' ? 'tools'
  : segment.kind === 'user.text' || segment.kind === 'message.user' ? 'prompt' : segment.role === 'assistant' ? 'replies' : 'context';

function wellFormed(page: FinalRequestPage) {
  return !!page && Array.isArray(page.segments) && Array.isArray(page.opaque) && !!page.scope
    && page.segments.every(segment => !!segment && typeof segment.id === 'string' && typeof segment.kind === 'string'
      && typeof segment.text === 'string' && typeof segment.editable === 'boolean'
      && (segment.offset === undefined || Number.isInteger(segment.offset) && typeof segment.before === 'string' && typeof segment.after === 'string'));
}

function apply(text: string, edits: FinalRequestEdit[]) {
  return [...edits].sort((a, b) => b.start - a.start).reduce((out, edit) => out.slice(0, edit.start) + edit.text + out.slice(edit.end), text);
}

type Pending = { segment: FinalRequestSegment; own: FinalRequestEdit[]; taken: FinalRequestEdit[] };

function coalesce({ segment, own, taken }: Pending) {
  const out: FinalRequestEdit[] = [];
  for (const edit of own) {
    const last = out[out.length - 1];
    const text = last ? last.text + segment.text.slice(last.end, edit.start) + edit.text : '';
    if (last && utf8.encode(text).length <= 4096 && !taken.some(other => other.start <= edit.start && other.end >= last.end)) Object.assign(last, { end: edit.end, text });
    else out.push({ ...edit });
  }
  return out;
}

type PathPattern = { pattern: string; parts: string[]; want: RegExp[]; directory: boolean; parent?: PathPattern };

const pathEntry = (pattern: string, source: string, parent?: PathPattern): PathPattern => {
  const parts = source.split('/');
  while (parts.length > 1 && !parts[parts.length - 1]) parts.pop();
  return { pattern, parts, directory: source.endsWith('/'), parent,
    want: parts.map(part => new RegExp(`^${part.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*')}$`, 'i')) };
};

const pathPattern = (pattern: string, windows = false) => {
  const source = windows ? pattern.replace(/\\/g, '/') : pattern;
  const parts = source.split('/');
  return pathEntry(pattern, source, !source.endsWith('/') && parts.length > 1 ? pathEntry(pattern, parts.slice(0, -1).join('/')) : undefined);
};

type Atom = '*' | ((char: string) => boolean);

const BRACES = /\{([^{},]*(?:,[^{},]*)+)\}/;

function braces(glob: string) {
  let out = [glob];
  for (let more = true; more && out.length <= 64;) {
    more = false;
    out = out.flatMap(item => {
      const match = BRACES.exec(item);
      if (!match) return [item];
      more = true;
      return match[1].split(',').map(choice => item.slice(0, match.index) + choice + item.slice(match.index + match[0].length));
    });
  }
  return out.length > 64 ? null : out;
}

function charClass(negate: boolean, body: string): Atom | null {
  const ranges: [string, string][] = [];
  for (let at = 0; at < body.length; at++) {
    const range = body[at + 1] === '-' && at + 2 < body.length;
    const high = range ? body[at + 2] : body[at];
    if (high < body[at]) return null;
    ranges.push([body[at], high]);
    if (range) at += 2;
  }
  return char => ranges.some(([low, high]) => char >= low && char <= high) !== negate;
}

function atoms(glob: string) {
  const out: Atom[] = [];
  for (let at = 0; at < glob.length; at++) {
    const char = glob[at];
    const set = char === '[' ? /^\[([!^]?)([^\]]+)\]/.exec(glob.slice(at)) : null;
    const klass = set && charClass(set[1] !== '', set[2]);
    if (char === '*') out.push('*');
    else if (char === '?') out.push(() => true);
    else if (set && klass) {
      out.push(klass);
      at += set[0].length - 1;
    } else out.push(other => other === char);
  }
  return out;
}

function globMatches(glob: Atom[], text: string) {
  let at = 0, position = 0, star = -1, mark = 0;
  while (position < text.length) {
    const atom = glob[at];
    if (atom && atom !== '*' && atom(text[position])) { at++; position++; }
    else if (atom === '*') { star = at++; mark = position; }
    else if (star >= 0) { at = star + 1; position = ++mark; }
    else return false;
  }
  while (glob[at] === '*') at++;
  return at === glob.length;
}

const globReaches = (token: string, part: string, windows: boolean) => {
  const glob = token.toLowerCase().replace(/\*+/g, '*');
  const wildcards = glob.match(/[*?[{]/g)?.length ?? 0;
  const plain = (value: string) => part.includes('*') && !/[^*?]/.test(value);
  if (wildcards === 0 || plain(glob)) return false;
  const choices = token.length > 256 || wildcards > 8 ? null : braces(glob);
  if (!choices) return true;
  const text = part.replace(/\*/g, '_').toLowerCase();
  return choices.map(choice => choice.replace(/\{[^{}]*\}/g, '*')).some(choice =>
    !plain(choice) && (choice.startsWith('.') ? choice !== '.*' : windows ? /[^*?.]/.test(choice) : !text.startsWith('.')) && globMatches(atoms(choice), text));
};

const INTERPRETER = /^(?:python[\d.]*|node|bun|deno|ruby|perl|php)$/;
const CODE_OR_HEREDOC = /\b(?:python[\d.]*\b[^\n;|&]{0,200}?\s-c|(?:node|bun|ruby|perl)\b[^\n;|&]{0,200}?\s(?:-e|--eval)|deno\b[^\n;|&]{0,200}?\seval|php\b[^\n;|&]{0,200}?\s-r)\s+(["'])([\s\S]*?)\1|<<-?[ \t]*(["']?)([A-Za-z_]\w*)\3([^\n]{0,400}\n)/g;
const SUBSTITUTION = /\$\(|`/;
const SHELL_WRAPPER = /^\s*(?:\S*\/)?(?:sh|bash|zsh|ksh|dash)\s+-\w*c\s+["']?/;
const SHELL = /(?:^|[\s/(])(?:sh|bash|zsh|ksh|dash|ssh)(?=\s|$)/;
const LITERAL = /(["'`])(?:(?!\1)[^\\\n]|\\.)*\1?/g;
const literals = (code: string) => ` ${(code.match(LITERAL) ?? []).join(' ')} `;

function literalCode(command: string) {
  const closes = new Map<string, number[]>();
  for (const { 1: tag, index } of command.matchAll(/^[ \t]*([A-Za-z_]\w*)$/gm)) {
    if (!closes.has(tag)) closes.set(tag, []);
    closes.get(tag)!.push(index);
  }
  let out = '';
  let at = 0;
  CODE_OR_HEREDOC.lastIndex = 0;
  for (let match; (match = CODE_OR_HEREDOC.exec(command));) {
    const [whole, quote, code, quoted, tag, line] = match;
    out += command.slice(at, match.index);
    at = CODE_OR_HEREDOC.lastIndex;
    if (code !== undefined) {
      out += whole.slice(0, -code.length - 2) + (quote === '"' && SUBSTITUTION.test(code) ? code : literals(code));
      continue;
    }
    out += line;
    const header = command.slice(command.lastIndexOf('\n', match.index) + 1, match.index).split(/[;&(]/).pop()!.replace(SHELL_WRAPPER, '') + line;
    const program = header.trim().split(/\s+/).find(word => !/^\w+=/.test(word))?.split('/').pop() ?? '';
    if (header.includes('|') || SHELL.test(header) || !(INTERPRETER.test(program) || program === 'tee' || program === 'cat' && header.includes('>'))) continue;
    const ends = closes.get(tag) ?? [];
    while (ends.length && ends[0] < at) ends.shift();
    const end = ends[0] ?? command.length;
    const body = command.slice(at, end);
    out += !quoted && SUBSTITUTION.test(body) ? body : literals(body);
    at = CODE_OR_HEREDOC.lastIndex = end;
  }
  return out + command.slice(at);
}

const unixFolder = (value: Json | undefined) => typeof value === 'string' && /^(?:file:\/\/)?\/(?!\/|[a-z](?::|%3a)(?:\/|$)|%00\/)/i.test(value);
const escaped = (word: string) => pathParts(word.replace(/['"`\\]/g, ''));
const separated = (word: string) => pathParts(word.replace(/['"`^]/g, '').replace(/\\/g, '/'));
const powershell = (command: string) => command.replace(/[\u2018-\u201e]/g, '').replace(/(\$?)\{([^{}\s]*)\}|[{}]/g, (all, dollar, inner) => inner === undefined || dollar ? ` ${inner ?? ''} ` : all)
  .split(/[\s;|&<>()=:,]+/).map(word => pathParts(word.replace(/['"`^]/g, '').replace(/\\/g, '/').replace(/([^./*])\.+(?=\/|$)/g, '$1')));

function pathParts(path: string) {
  const parts: string[] = [];
  for (const part of path.split('/')) {
    if (part === '..') parts.pop();
    else if (part && part !== '.') parts.push(part);
  }
  return parts;
}

function readings(command: string, windows: boolean): string[][][] {
  const words = command.split(/[\s;|&<>()=:]+/);
  if (!windows) return words.map(word => [escaped(word)]);
  return [...words.map(word => [escaped(word), separated(word)]), ...command.split(/[\s;|&<>()=:,]+/).map(word => [separated(word)]), ...powershell(command).map(parts => [parts])];
}

function pathHit(command: string, windows: boolean, patterns: PathPattern[], exempt: PathPattern[]) {
  const names = (tokens: string[], { parts, want, directory }: PathPattern, globs = false) => {
    for (let at = 0; at + want.length <= tokens.length; at++) {
      if ((directory || at + want.length === tokens.length)
        && want.every((part, index) => part.test(tokens[at + index]) || globs && globReaches(tokens[at + index], parts[index], windows))) return true;
    }
    return false;
  };
  for (const reading of readings(command, windows)) {
    if (exempt.some(pattern => reading.some(parts => names(parts, pattern)))) continue;
    const [parts] = reading;
    const hit = patterns.find(pattern => names(parts, pattern, true) || pattern.parent && names(parts, pattern.parent, true));
    if (hit) return hit.pattern;
  }
  return null;
}

export default function activate(api: ModAPI) {
  const load = (): Saved => {
    const value = api.state.get();
    if (!value || typeof value !== 'object' || Array.isArray(value)) return {};
    const { counts, denied, last, salt } = value as Saved;
    return { counts, denied, last, salt };
  };

  api.intercept('model_send', { required: true }, async (page, next) => {
    if (!wellFormed(page)) return { deny: 'omd_privacy: malformed request page' };
    const inner = await next(page);
    const config = configure(api.settings);
    const saved = load();
    const before = JSON.stringify(api.state.get() ?? {});
    const where = page.scope.kind;
    const refuse = (reason: string) => {
      saved.denied = (saved.denied ?? 0) + 1;
      saved.last = `denied ${reason.split(';')[0]} (${where})`;
      api.state.set(saved);
      return { deny: `omd_privacy: ${reason}` };
    };
    const unscanned = config.unscanned === 'deny' ? page.opaque.find(item => item.kind !== 'encrypted_content') : undefined;
    if (unscanned) return refuse(`unscanned ${unscanned.kind} content; set unscanned to allow to send it outside the guarantee`);
    saved.salt ??= base32(crypto.getRandomValues(new Uint8Array(16)));
    const key = await crypto.subtle.importKey('raw', utf8.encode(saved.salt), { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
    const mint = async (rule: string, value: string) => base32(new Uint8Array(await crypto.subtle.sign('HMAC', key, utf8.encode(`${rule}\0${value}`)))).slice(0, 12);
    const pending: Pending[] = [];
    const counts: Record<string, number> = {};
    for (const segment of page.segments) {
      if (!config.scopes.includes(scopeOf(segment))) continue;
      const head = segment.before ?? '';
      const framed = head + segment.text + (segment.after ?? '');
      const context: Context = { exempt: config.exempt, before: head.length,
        leftOpen: (segment.offset ?? 0) > head.length, rightOpen: utf8.encode(segment.after ?? '').length > 1020 };
      const found = config.rules.flatMap(([rule, find]) => find(framed, context).map(([start, end]) => ({ rule, start, end })))
        .filter(({ start, end }) => end > start)
        .sort((a, b) => a.start - b.start || b.end - a.end);
      const merged: typeof found = [];
      for (const finding of found) {
        const last = merged[merged.length - 1];
        if (last && finding.start < last.end) last.end = Math.max(last.end, finding.end);
        else merged.push({ ...finding });
      }
      const taken = inner.edits.filter(edit => edit.segment === segment.id);
      const skip = [...taken, ...[...framed.matchAll(PLACEHOLDER)].map(match => ({ start: match.index - head.length, end: match.index + match[0].length - head.length }))]
        .sort((a, b) => a.start - b.start);
      const own: FinalRequestEdit[] = [];
      for (const { rule, start, end } of merged) {
        if (end <= head.length || start >= head.length + segment.text.length) continue;
        const pieces: [number, number][] = [];
        let from = Math.max(start, head.length) - head.length;
        const to = Math.min(end, head.length + segment.text.length) - head.length;
        for (const other of skip) {
          if (other.end <= from || other.start >= to) continue;
          if (other.start > from) pieces.push([from, other.start]);
          from = Math.max(from, other.end);
        }
        if (from < to) pieces.push([from, to]);
        if (!pieces.length) continue;
        const value = framed.slice(start, end);
        const id = await mint(rule, value);
        if (!segment.editable) return refuse(`${rule} in ${segment.kind} text, which cannot be redacted (placeholder ${id}); review the text before sending`);
        if (start >= head.length) counts[rule] = (counts[rule] ?? 0) + 1;
        pieces.forEach(([piece, until], index) => own.push({ segment: segment.id, start: piece, end: until,
          text: index === 0 && start >= head.length ? `[REDACTED:${rule}:${id}]` : '' }));
      }
      if (own.length && segment.kind === 'tool_call.arguments' && segment.offset === undefined) {
        let valid = true;
        try { JSON.parse(segment.text); } catch { valid = false; }
        if (valid) {
          try { JSON.parse(apply(segment.text, [...taken, ...own])); } catch { return refuse('redaction would break tool-call JSON arguments'); }
        }
      }
      pending.push({ segment, own, taken });
    }
    let edits = pending.flatMap(item => item.own);
    if (inner.edits.length + edits.length > 256) edits = pending.flatMap(coalesce);
    if (inner.edits.length + edits.length > 256) return refuse('more than 256 redaction edits on one request page');
    const redacted = Object.values(counts).reduce((sum, count) => sum + count, 0);
    if (redacted) {
      saved.counts ??= {};
      for (const [rule, count] of Object.entries(counts)) saved.counts[rule] = (saved.counts[rule] ?? 0) + count;
      saved.last = `redacted ${redacted} (${where})`;
    }
    if (JSON.stringify(saved) !== before) api.state.set(saved);
    return { edits: [...inner.edits, ...edits], ...(inner.cache === false ? { cache: false as const } : {}) };
  });

  const WRITERS = ['apply_patch', 'exec_command', 'shell', 'shell_command', 'local_shell', 'write_stdin'];
  api.intercept('tool', { match: { tool: WRITERS } }, (e, next) => {
    const hit = HOLDER.exec(e.raw_arguments);
    if (!hit) return next(e);
    const clip = (text: string) => Array.from(text).slice(0, 50).join('');
    const file = e.raw_arguments.split(/^(?=\*\*\* (?:Add|Update) File: )/m).find(part => HOLDER.test(part))?.match(/File: (.+)/)?.[1];
    return { deny: `omd_privacy: this ${e.tool} call would write a redaction placeholder (${clip(hit[0])}) into ${file ? clip(file) : 'a file or command'}. It stands for a value you can't see: leave that text unchanged or ask the user for the value.` };
  });

  api.middleware('approval', event => {
    const config = configure(api.settings);
    if (config.paths === 'off' || !['exec', 'stdin'].includes(event.kind)) return null;
    const details = (event.details ?? {}) as Record<string, Json>;
    const text = [details.command, details.input].map(value => Array.isArray(value) ? value.map(String).join(' ') : typeof value === 'string' ? value : '').join(' ');
    const unchecked = event.kind === 'stdin' && typeof details.input !== 'string';
    const windows = !unixFolder(details.cwd);
    const [sensitive, exempt] = [config.sensitive, config.exempt.paths].map(list => windows ? list.map(({ pattern }) => pathPattern(pattern, true)) : list);
    const hit = pathHit(literalCode(text), windows, sensitive, exempt);
    if (!hit && !unchecked) return null;
    const reason = hit ? `omd_privacy: this command names a sensitive path (${hit}), so its output would reach the model`
      : 'omd_privacy: this session input is too large to check for sensitive paths';
    return config.paths === 'deny' ? { deny: reason } : { ask: reason };
  });

  api.command('privacy', value => {
    const text = String(value ?? '').trim();
    const verb = /^\S*/.exec(text)![0];
    if (verb && verb !== 'status') return { display: 'Usage: /privacy [status]' };
    const config = configure(api.settings);
    const saved = load();
    const counts = Object.entries(saved.counts ?? {}).map(([rule, count]) => `${rule} ${count}`).join(', ') || 'none';
    const exempt = config.exempt;
    return { display: [
      'Pattern-based text redaction on every provider request except web search; while enabled, requests are refused if it is unavailable, fails or times out.',
      `Secret rules: ${config.secrets.join(', ') || 'none'}`,
      `PII rules: ${config.pii.join(', ') || 'off'}`,
      ...config.unknown.length ? [`Unknown rules ignored: ${config.unknown.join(', ')}`] : [],
      `Scopes: ${config.scopes.join(', ') || 'none'}`,
      `Sensitive paths: ${config.paths} (${config.sensitive.length} patterns)`,
      `Unscanned images, audio and files: ${config.unscanned}`,
      `Exemptions: ${exempt.domains.length} domains, ${exempt.paths.length} paths${exempt.ignored ? `, ${exempt.ignored} invalid ignored` : ''}`,
      'Terminal display: unchanged; the screen, transcript, rollout and resume data keep the originals.',
      `Redacted: ${counts} · denied ${saved.denied ?? 0} · last: ${saved.last ?? 'none'}`,
      'Placeholders: stable IDs keyed to a random local salt, no values stored',
    ].join('\n') };
  }, { description: 'Show privacy rules and counts', args_hint: '[status]' });
}
