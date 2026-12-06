const containers = ['box', 'pane', 'dialog'];
const textual = ['text', 'button', 'markdown', 'code'];
const kinds = [...containers, ...textual, 'line', 'input', 'select', 'multiselect', 'list', 'document', 'diff', 'image', 'raster', 'module', 'terminal', 'slot', 'native'];

const flatten = children => [children].flat(Infinity).filter(child => child !== null && child !== undefined && typeof child !== 'boolean');
const derived = new WeakMap();

const hash = text => {
  let value = 0x811c9dc5;
  for (let index = 0; index < text.length; index += 1) value = Math.imul(value ^ text.charCodeAt(index), 0x01000193) >>> 0;
  return value.toString(16).padStart(8, '0');
};

const clip = (text, limit) => {
  let bytes = 0;
  let out = '';
  for (const char of text) {
    const code = char.codePointAt(0);
    bytes += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
    if (bytes > limit) break;
    out += char;
  }
  return out;
};

const identify = node => {
  const text = String(node.text ?? '');
  if (node.label === undefined) node.label = clip(text.replace(/[\x00-\x1f\x7f-\x9f]/g, ' ').replace(/\s+/g, ' ').trim(), 128) || 'Text';
  if (node.id === undefined) {
    const slug = text.toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_+/, '').slice(0, 34).replace(/_+$/, '') || 'text';
    node.id = `${slug}_${hash(text)}`;
    derived.set(node, node.id);
  }
  return node;
};

const deduplicate = (items, seen = new Set(), placed = new Set()) => {
  for (let at = 0; at < items.length; at += 1) {
    let item = items[at];
    if (typeof item !== 'object') continue;
    const base = derived.get(item);
    if (base !== undefined) {
      if (placed.has(item)) {
        item = items[at] = { ...item };
        derived.set(item, base);
      }
      let id = base;
      for (let index = 2; seen.has(id); index += 1) id = `${base}_${index}`;
      item.id = id;
      placed.add(item);
    }
    if (typeof item.id === 'string') seen.add(item.id);
    if (Array.isArray(item.children)) deduplicate(item.children, seen, placed);
  }
  return items;
};

const build = (tag, props) => {
  if (typeof tag === 'function') return tag(props);
  if (!kinds.includes(tag)) throw new Error(`jsx_unsupported_element: ${String(tag)}`);
  const { children, ...rest } = props;
  const items = flatten(children);
  if (items.length === 0) return { type: tag, ...rest };
  if (containers.includes(tag)) return { type: tag, ...rest, children: items };
  if (textual.includes(tag)) return { type: tag, ...rest, text: items.join('') };
  if (tag === 'line') return { type: tag, ...rest, spans: items.map(item => (typeof item === 'object' ? item : { text: String(item) })) };
  throw new Error(`jsx_children_unsupported: ${tag}`);
};

/** @type {typeof import('../jsx-runtime.d.ts').jsx} */
export const jsx = (tag, props) => {
  const node = build(tag, props);
  if (tag === 'text') return identify(node);
  if (containers.includes(tag) && node.children) deduplicate(node.children);
  return node;
};

export const jsxs = jsx;

/** @type {typeof import('../jsx-runtime.d.ts').Fragment} */
export const Fragment = ({ children }) => deduplicate(flatten(children));
