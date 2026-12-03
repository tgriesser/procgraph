// Edits to a procgraph YAML document that keep its comments, key order and styles. No DOM
// access, so it runs (and is tested) under node too.

import { parseDocument, isMap, isSeq, isScalar, stringify } from './vendor/yaml.mjs';

const OUT = { lineWidth: 0, flowCollectionPadding: false };

const keyOf = (pair) => (isScalar(pair.key) ? String(pair.key.value) : String(pair.key));
const isEmpty = (v) =>
  v === undefined ||
  v === null ||
  v === '' ||
  (Array.isArray(v) && v.length === 0) ||
  (typeof v === 'object' && !Array.isArray(v) && Object.keys(v).length === 0);

export class ConfigDoc {
  constructor(text) {
    this.load(text);
  }

  load(text) {
    this.text = text;
    this.doc = parseDocument(text);
    this.syntaxErrors = this.doc.errors.map((e) => ({
      message: e.message.split('\n')[0],
      line: e.linePos?.[0]?.line,
      column: e.linePos?.[0]?.col,
    }));
  }

  /** Forms can only edit a document that parses and is a mapping (or empty). */
  get editable() {
    const c = this.doc.contents;
    return this.syntaxErrors.length === 0 && (c == null || isMap(c));
  }

  data() {
    try {
      return this.doc.toJS() ?? {};
    } catch {
      return {};
    }
  }

  get(path) {
    const node = this.doc.getIn(path, true);
    if (node === undefined) return undefined;
    return node?.toJSON ? node.toJSON() : node;
  }

  /** Whether the node at `path` is written in flow style (`[a, b]`, `{ a: 1 }`). */
  isFlow(path) {
    return !!this.doc.getIn(path, true)?.flow;
  }

  keys(path) {
    const node = this.doc.getIn(path, true);
    return isMap(node) ? node.items.map(keyOf) : [];
  }

  /**
   * Applies `fn` to a copy of the document, then splices only the changed lines into the
   * original text, so untouched lines keep their exact formatting.
   */
  edit(fn) {
    if (!this.editable) throw new Error('Fix the YAML syntax errors first.');
    const before = this.doc.toString(OUT);
    const next = this.doc.clone();
    if (next.contents == null) next.contents = next.createNode({});
    const result = fn(next);
    const after = next.toString(OUT);
    if (after !== before) this.load(mergeText(this.text, before, after));
    return result;
  }

  /** Sets (or, for empty values, removes) the value at `path`. */
  set(path, value, opts = {}) {
    this.edit((doc) => setIn(doc, path, value, opts));
  }

  delete(path) {
    this.edit((doc) => deleteIn(doc, path));
  }

  renameKey(mapPath, from, to) {
    if (from === to) return;
    this.edit((doc) => {
      const map = doc.getIn(mapPath, true);
      if (!isMap(map)) return;
      if (map.items.some((p) => keyOf(p) === to)) throw new Error(`\`${to}\` already exists`);
      const pair = map.items.find((p) => keyOf(p) === from);
      if (!pair) return;
      if (isScalar(pair.key)) pair.key.value = to;
      else pair.key = doc.createNode(to);
    });
  }

  /** Appends `key: value` to the mapping at `mapPath`, creating it if needed. */
  add(mapPath, key, value) {
    this.edit((doc) => {
      let map = doc.getIn(mapPath, true);
      if (!isMap(map)) {
        doc.setIn(mapPath, doc.createNode({}));
        map = doc.getIn(mapPath, true);
      }
      if (map.items.some((p) => keyOf(p) === key)) throw new Error(`\`${key}\` already exists`);
      const pair = doc.createPair(key, value);
      // Follow the file's habit of separating entries with blank lines.
      const spaced = map.items.length > 1 && map.items[1].key?.spaceBefore;
      if (spaced && isScalar(pair.key)) pair.key.spaceBefore = true;
      tidy(doc, pair.value);
      map.items.push(pair);
    });
  }

  duplicate(mapPath, key, newKey) {
    this.edit((doc) => {
      const map = doc.getIn(mapPath, true);
      const i = map.items.findIndex((p) => keyOf(p) === key);
      if (i < 0) return;
      const copy = doc.createPair(newKey, null);
      copy.value = map.items[i].value.clone();
      if (isScalar(copy.key)) copy.key.spaceBefore = map.items[i].key?.spaceBefore;
      map.items.splice(i + 1, 0, copy);
    });
  }

  uniqueKey(mapPath, base) {
    const taken = new Set(this.keys(mapPath));
    if (!taken.has(base)) return base;
    for (let n = 2; ; n++) if (!taken.has(`${base}-${n}`)) return `${base}-${n}`;
  }

  // ---- references between tasks, targets and profiles ----

  /** Places that refer to task (or task group) `name`. */
  taskRefs(name) {
    const matches = (ref) => ref === name || (this.#prefixed(name) && ref.startsWith(name + ':'));
    return this.#refs((data) => taskRefSites(data), matches);
  }

  targetRefs(name) {
    return this.#refs(
      (data) => targetListSites(data).filter((s) => s.path[1] !== name),
      (ref) => ref === name,
    );
  }

  profileRefs(name) {
    return this.#refs((data) => profileSites(data), (ref) => ref === name);
  }

  #refs(sites, matches) {
    const out = [];
    for (const site of sites(this.data())) {
      const values = Array.isArray(site.value) ? site.value : [site.value];
      values.forEach((v, i) => {
        if (typeof v === 'string' && matches(v)) {
          out.push({
            path: Array.isArray(site.value) ? [...site.path, i] : site.path,
            label: site.label,
            value: v,
          });
        }
      });
    }
    return out;
  }

  /** Whether a matrix task's instances are named `<task>:...` (the default, or a template like it). */
  #prefixed(name) {
    if (!this.get(['tasks', name, 'matrix'])) return false;
    const template = this.get(['tasks', name, 'name']);
    return template == null || String(template).startsWith(name + ':');
  }

  renameTask(from, to) {
    const template = this.get(['tasks', from, 'name']);
    const refs = this.taskRefs(from);
    if (this.#prefixed(from) && template != null) {
      refs.push({ path: ['tasks', from, 'name'], label: `${from} → name`, value: String(template) });
    }
    this.#rename(['tasks'], from, to, refs, (v) => (v === from ? to : to + v.slice(from.length)));
  }

  renameTarget(from, to) {
    this.#rename(['targets'], from, to, this.targetRefs(from), () => to);
  }

  renameProfile(from, to) {
    this.#rename(['profiles'], from, to, this.profileRefs(from), () => to);
  }

  #rename(mapPath, from, to, refs, replace) {
    if (!to || from === to) return;
    if (this.keys(mapPath).includes(to)) throw new Error(`\`${to}\` already exists`);
    // Targets and tasks are looked up by the same names.
    const other = { tasks: 'targets', targets: 'tasks' }[mapPath[0]];
    if (other && this.keys([other]).includes(to)) throw new Error(`\`${to}\` is already a ${other.slice(0, -1)}`);
    this.edit((doc) => {
      for (const r of refs) {
        const node = doc.getIn(r.path, true);
        if (isScalar(node)) node.value = replace(String(node.value));
      }
      const map = doc.getIn(mapPath, true);
      const pair = map.items.find((p) => keyOf(p) === from);
      if (isScalar(pair.key)) pair.key.value = to;
      else pair.key = doc.createNode(to);
    });
  }

  /** Removes a task and every reference to it. Returns the references that were removed. */
  deleteTask(name) {
    return this.#delete(['tasks', name], this.taskRefs(name));
  }

  deleteTarget(name) {
    return this.#delete(['targets', name], this.targetRefs(name));
  }

  deleteProfile(name) {
    return this.#delete(['profiles', name], this.profileRefs(name));
  }

  #delete(path, refs) {
    this.edit((doc) => {
      // Remove list items from the end so earlier indexes stay valid.
      const index = (r) => (typeof r.path.at(-1) === 'number' ? r.path.at(-1) : -1);
      const ordered = [...refs].sort((a, b) => index(b) - index(a));
      for (const r of ordered) {
        const parent = doc.getIn(r.path.slice(0, -1), true);
        const last = r.path.at(-1);
        if (isSeq(parent) && typeof last === 'number') {
          parent.items.splice(last, 1);
          const keepEmpty = r.path[0] === 'targets';
          if (parent.items.length === 0 && !keepEmpty) deleteIn(doc, r.path.slice(0, -1));
        } else {
          deleteIn(doc, r.path);
        }
      }
      deleteIn(doc, path);
    });
    return refs;
  }

  // ---- positions ----

  /** The deepest path whose node contains 1-based `line`/`column`, e.g. `['tasks', 'api', 'cmd']`. */
  pathAt(line, column = 1) {
    const offset = offsetOf(this.text, line, column);
    let path = [];
    const walk = (node, at) => {
      if (isMap(node)) {
        for (const pair of node.items) {
          const start = pair.key?.range?.[0] ?? pair.value?.range?.[0];
          const end = pair.value?.range?.[2] ?? pair.key?.range?.[2];
          if (start !== undefined && offset >= start && offset <= end) {
            path = [...at, keyOf(pair)];
            if (pair.value) walk(pair.value, path);
            return;
          }
        }
      } else if (isSeq(node)) {
        node.items.forEach((item, i) => {
          if (item?.range && offset >= item.range[0] && offset <= item.range[2]) {
            path = [...at, i];
            walk(item, path);
          }
        });
      }
    };
    walk(this.doc.contents, []);
    return path;
  }

  /** 1-based line where `path` is written (its key, for map entries), or null. */
  lineOf(path) {
    let best = null;
    for (let n = path.length; n > 0 && best === null; n--) {
      const parent = this.doc.getIn(path.slice(0, n - 1), true) ?? this.doc.contents;
      const last = path[n - 1];
      let start;
      if (isMap(parent)) start = parent.items.find((p) => keyOf(p) === String(last))?.key?.range?.[0];
      else if (isSeq(parent)) start = parent.items[last]?.range?.[0];
      if (start !== undefined) best = lineAt(this.text, start);
    }
    return best;
  }
}

/** Where the YAML refers to tasks by name. */
function taskRefSites(data) {
  const sites = [];
  for (const [key, task] of entries(data.tasks)) {
    if (!task || typeof task !== 'object') continue;
    if (task.depends_on != null) {
      sites.push({ path: ['tasks', key, 'depends_on'], value: task.depends_on, label: `${key} → depends_on` });
    }
    if (typeof task.retry?.before === 'string') {
      sites.push({ path: ['tasks', key, 'retry', 'before'], value: task.retry.before, label: `${key} → retry.before` });
    }
  }
  return [...sites, ...targetListSites(data)];
}

function targetListSites(data) {
  const sites = [];
  for (const [key, t] of entries(data.targets)) {
    if (Array.isArray(t)) sites.push({ path: ['targets', key], value: t, label: `target ${key}` });
    else if (t && t.tasks != null) {
      sites.push({ path: ['targets', key, 'tasks'], value: t.tasks, label: `target ${key}` });
    }
  }
  return sites;
}

function profileSites(data) {
  const sites = [];
  for (const [key, t] of entries(data.targets)) {
    if (t && !Array.isArray(t) && typeof t.profile === 'string') {
      sites.push({ path: ['targets', key, 'profile'], value: t.profile, label: `target ${key} → profile` });
    }
  }
  for (const [key, task] of entries(data.tasks)) {
    if (task?.when?.profile != null) {
      sites.push({ path: ['tasks', key, 'when', 'profile'], value: task.when.profile, label: `${key} → when.profile` });
    }
  }
  return sites;
}

const entries = (obj) => (obj && typeof obj === 'object' && !Array.isArray(obj) ? Object.entries(obj) : []);

// ---- node helpers ----

function setIn(doc, path, value, { oneOrMany = false, block = false, keepEmpty = false } = {}) {
  if (keepEmpty && value === '') return setScalar(doc, path, doc.getIn(path, true), '');
  if (isEmpty(value)) return deleteIn(doc, path);
  const existing = doc.getIn(path, true);
  if (Array.isArray(value)) {
    const scalars = value.every((v) => v === null || typeof v !== 'object');
    if (oneOrMany && scalars && value.length === 1 && !isSeq(existing)) {
      return setScalar(doc, path, existing, value[0]);
    }
    if (isSeq(existing) && scalars) {
      // Reuse nodes for unchanged items so their quoting and comments survive.
      const pool = [...existing.items];
      existing.items = value.map((v) => {
        const i = pool.findIndex((n) => isScalar(n) && n.value === v);
        return i >= 0 ? pool.splice(i, 1)[0] : doc.createNode(v);
      });
      return;
    }
    const node = doc.createNode(value);
    tidy(doc, node);
    return replace(doc, path, existing, node);
  }
  if (typeof value === 'object') {
    const node = doc.createNode(value);
    tidy(doc, node);
    if (block) node.flow = false;
    return replace(doc, path, existing, node);
  }
  setScalar(doc, path, existing, value);
}

/** Puts `node` at `path`, keeping the comments that were attached to the node it replaces. */
function replace(doc, path, existing, node) {
  if (existing && typeof existing === 'object') {
    node.comment = existing.comment;
    node.commentBefore = existing.commentBefore;
  }
  doc.setIn(path, node);
}

function setScalar(doc, path, existing, value) {
  const multiline = typeof value === 'string' && value.includes('\n');
  if (isScalar(existing)) {
    if (existing.value === value) return;
    // Quotes that only an earlier value needed (e.g. a trailing space mid-typing) are dropped;
    // quotes the value never needed were deliberate and stay.
    const quoted = existing.type === 'QUOTE_DOUBLE' || existing.type === 'QUOTE_SINGLE';
    if (quoted && typeof value === 'string' && needsQuotes(String(existing.value)) && !needsQuotes(value)) {
      existing.type = undefined;
    }
    existing.value = value;
    if (multiline) existing.type = 'BLOCK_LITERAL';
    else if (existing.type === 'BLOCK_LITERAL' || existing.type === 'BLOCK_FOLDED') existing.type = undefined;
    return;
  }
  const node = doc.createNode(value);
  if (multiline) node.type = 'BLOCK_LITERAL';
  replace(doc, path, existing, node);
}

const needsQuotes = (s) => /^["']/.test(stringify(s, OUT));

/** New short lists of scalars read best inline: `depends_on: [a, b]`. */
function tidy(doc, node) {
  if (isSeq(node)) {
    const scalars = node.items.every(isScalar);
    if (scalars && node.items.map((n) => String(n.value)).join(', ').length < 60) node.flow = true;
    node.items.forEach((n) => tidy(doc, n));
  } else if (isMap(node)) {
    for (const pair of node.items) {
      if (isScalar(pair.value) && typeof pair.value.value === 'string' && pair.value.value.includes('\n')) {
        pair.value.type = 'BLOCK_LITERAL';
      }
      tidy(doc, pair.value);
    }
  }
}

/**
 * Deletes `path`, then containers it leaves empty: nested ones like a task's `env`, and
 * optional top-level sections. Tasks and targets themselves are never removed this way.
 */
function deleteIn(doc, path) {
  if (doc.getIn(path, true) === undefined) return;
  doc.deleteIn(path);
  for (let n = path.length - 1; n >= 1; n--) {
    if (n === 2 || (n === 1 && path[0] === 'tasks')) break;
    const parent = doc.getIn(path.slice(0, n), true);
    if ((isMap(parent) || isSeq(parent)) && parent.items.length === 0) doc.deleteIn(path.slice(0, n));
    else break;
  }
}

/** Env values that YAML would read as the same integer or boolean are written unquoted. */
export function envValue(text) {
  if (/^-?(0|[1-9]\d{0,14})$/.test(text)) return Number(text);
  if (text === 'true' || text === 'false') return text === 'true';
  return text;
}

// ---- positions ----

function offsetOf(text, line, column) {
  let offset = 0;
  for (let l = 1; l < line; l++) {
    const nl = text.indexOf('\n', offset);
    if (nl < 0) return text.length;
    offset = nl + 1;
  }
  return offset + Math.max(0, column - 1);
}

function lineAt(text, offset) {
  let line = 1;
  for (let i = 0; i < offset && i < text.length; i++) if (text.charCodeAt(i) === 10) line++;
  return line;
}

// ---- minimal-diff merge ----

/**
 * `base` and `next` are the document before and after an edit, both as the YAML library prints
 * them; `orig` is the text the user actually has, which may be formatted differently. Applies
 * the base→next changes to `orig`, keeping every untouched line of `orig` verbatim.
 */
export function mergeText(orig, base, next) {
  if (orig === base) return next;
  const A = orig.split('\n');
  const B = base.split('\n');
  const C = next.split('\n');
  const ab = matchLines(B, A);
  if (!ab) return next;
  const units = alignUnits(ab, A.length);
  const hunks = extendHunks(diffHunks(B, C), units);
  if (!hunks) return next;

  const out = [];
  let u = 0;
  for (const h of hunks) {
    while (u < units.length && units[u].be <= h.bs) out.push(...A.slice(units[u].as, units[u].ae)), u++;
    while (u < units.length && units[u].bs < h.be) u++;
    out.push(...C.slice(h.cs, h.ce));
  }
  while (u < units.length) out.push(...A.slice(units[u].as, units[u].ae)), u++;
  return out.join('\n');
}

/**
 * Splits B into units, each with the A lines it corresponds to: matched lines one to one, and
 * runs of unmatched lines (formatting differences) as groups.
 */
function alignUnits(ab, aLen) {
  const units = [];
  let aPos = 0;
  let i = 0;
  while (i < ab.length) {
    if (ab[i] >= 0) {
      if (ab[i] > aPos) units.push({ bs: i, be: i, as: aPos, ae: ab[i] });
      units.push({ bs: i, be: i + 1, as: ab[i], ae: ab[i] + 1 });
      aPos = ab[i] + 1;
      i++;
    } else {
      let j = i;
      while (j < ab.length && ab[j] < 0) j++;
      const nextA = j < ab.length ? ab[j] : aLen;
      if (nextA - aPos === j - i) {
        // Same number of lines on both sides: most likely each line was just reformatted.
        for (let k = 0; k < j - i; k++) units.push({ bs: i + k, be: i + k + 1, as: aPos + k, ae: aPos + k + 1 });
      } else {
        units.push({ bs: i, be: j, as: aPos, ae: nextA });
      }
      aPos = nextA;
      i = j;
    }
  }
  if (aPos < aLen) units.push({ bs: ab.length, be: ab.length, as: aPos, ae: aLen });
  return units;
}

/** Grows hunks to whole units, so a hunk never splits a group of reformatted lines. */
function extendHunks(hunks, units) {
  const out = [];
  for (const h of hunks) {
    let bs = h.bs;
    let be = h.be;
    for (const u of units) {
      if (u.bs === u.be) continue;
      const overlaps = h.bs < u.be && h.be > u.bs;
      const insideInsert = h.bs === h.be && u.bs < h.bs && h.bs < u.be;
      if (overlaps || insideInsert) {
        bs = Math.min(bs, u.bs);
        be = Math.max(be, u.be);
      }
    }
    const e = { bs, be, cs: h.cs - (h.bs - bs), ce: h.ce + (be - h.be) };
    const last = out.at(-1);
    if (last && e.bs < last.be) {
      if (e.be > last.be) {
        last.ce = e.ce;
        last.be = e.be;
      }
    } else {
      out.push(e);
    }
  }
  return out;
}

const MAX_CELLS = 4_000_000;

/** For each line of X, the index of its partner in Y under a longest common subsequence, or -1. */
function matchLines(X, Y) {
  const pairs = lcs(X, Y);
  if (!pairs) return null;
  const m = new Array(X.length).fill(-1);
  for (const [i, j] of pairs) m[i] = j;
  return m;
}

function diffHunks(X, Y) {
  const pairs = lcs(X, Y) ?? [];
  const hunks = [];
  let i = 0;
  let j = 0;
  for (const [pi, pj] of [...pairs, [X.length, Y.length]]) {
    if (pi > i || pj > j) hunks.push({ bs: i, be: pi, cs: j, ce: pj });
    i = pi + 1;
    j = pj + 1;
  }
  return hunks;
}

function lcs(X, Y) {
  let pre = 0;
  while (pre < X.length && pre < Y.length && X[pre] === Y[pre]) pre++;
  let suf = 0;
  while (suf < X.length - pre && suf < Y.length - pre && X[X.length - 1 - suf] === Y[Y.length - 1 - suf]) suf++;
  const n = X.length - pre - suf;
  const m = Y.length - pre - suf;
  if (n * m > MAX_CELLS) return null;
  const w = m + 1;
  const dp = new Uint32Array((n + 1) * w);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      dp[i * w + j] =
        X[pre + i] === Y[pre + j] ? dp[(i + 1) * w + j + 1] + 1 : Math.max(dp[(i + 1) * w + j], dp[i * w + j + 1]);
    }
  }
  const pairs = [];
  for (let k = 0; k < pre; k++) pairs.push([k, k]);
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (X[pre + i] === Y[pre + j]) pairs.push([pre + i++, pre + j++]);
    else if (dp[(i + 1) * w + j] >= dp[i * w + j + 1]) i++;
    else j++;
  }
  for (let k = suf; k > 0; k--) pairs.push([X.length - k, Y.length - k]);
  return pairs;
}
