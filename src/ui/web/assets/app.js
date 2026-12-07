import { drawGraph } from '/graph.js';
import { offlineOverlay, probe } from '/offline.js';
import { formatDashboard, navigate, parseDashboard } from '/router.js';
import { drawUsage, fmtBytes, fmtCpu } from '/usage.js';

const $ = (sel) => document.querySelector(sel);
const MAX_LINES = 5000;
const TAIL = 2000;
const TASK_COLORS = ['var(--a6)', 'var(--a5)', 'var(--a3)', 'var(--a2)', 'var(--a4)', 'var(--a9)'];
const SETTLED = new Set(['idle', 'skipped', 'succeeded', 'failed', 'blocked', 'stopped']);
const LABELS = { succeeded: 'done' };
const SIDE_DEFAULT = 280;
const SIDE_MIN = 180;
const SIDE_KEY = 'procgraph.sidebar-width';
const HIDDEN_KEY = 'procgraph.hidden-tasks';
const IO_KEY = 'procgraph.log-stream';
const IO_MODES = ['both', 'stdout', 'stderr'];

const state = {
  plan: null,
  statuses: [],
  run: {},
  selected: 'all',
  tab: 'logs',
  lines: [],
  pending: null,
  search: '',
  /** 'both', 'stdout' or 'stderr'; procgraph's own lines show only in 'both'. */
  io: 'both',
  follow: true,
  filter: '',
  /** Names of tasks left out of All output; by name so the choice survives config reloads. */
  hidden: new Set(),
  everConnected: false,
  /** CPU/memory history from /api/metrics, extended by `metrics` events. */
  metrics: null,
  /** Set while a reloaded plan is being fetched; task ids in events may not match yet. */
  reloading: false,
};

// ---------- helpers ----------

function esc(s) {
  return s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
}

function fmtDur(ms) {
  if (ms < 1000) return `${ms}ms`;
  if (ms < 60000) return `${(ms / 1000).toFixed(1)}s`;
  const s = Math.floor(ms / 1000);
  if (s < 3600) return `${Math.floor(s / 60)}m${String(s % 60).padStart(2, '0')}s`;
  return `${Math.floor(s / 3600)}h${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`;
}

function elapsed(st) {
  if (!st.started_at) return '';
  const live = st.state === 'running' || st.state === 'ready' || st.state === 'stopping';
  const end = live ? Date.now() : st.ended_at;
  return end ? fmtDur(Math.max(0, end - st.started_at)) : '';
}

function label(s) {
  return LABELS[s] || s;
}

function fmtTime(ts) {
  const d = new Date(ts);
  return d.toTimeString().slice(0, 8);
}

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === 'class') node.className = v;
    else if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null && v !== false) node.setAttribute(k, v);
  }
  for (const c of children) if (c !== null && c !== undefined) node.append(c);
  return node;
}

const URL_RE = /\bhttps?:\/\/[^\s<>"']*[^\s<>"'.,;:!?)\]]/g;

function linkify(text) {
  const out = [];
  let last = 0;
  for (const m of text.matchAll(URL_RE)) {
    out.push(text.slice(last, m.index), el('a', { href: m[0], target: '_blank', rel: 'noopener' }, m[0]));
    last = m.index + m[0].length;
  }
  out.push(text.slice(last));
  return out;
}

// ---------- ANSI → HTML ----------

const SGR = /\x1b\[([0-9;?]*)([A-Za-z])/g;
const OSC = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;

function xterm256(n) {
  if (n >= 232) {
    const v = 8 + (n - 232) * 10;
    return `rgb(${v},${v},${v})`;
  }
  n -= 16;
  const c = (v) => (v ? 55 + v * 40 : 0);
  return `rgb(${c(Math.floor(n / 36))},${c(Math.floor(n / 6) % 6)},${c(n % 6)})`;
}

function applySgr(st, params) {
  const p = params === '' ? [0] : params.split(';').map((x) => Number(x) || 0);
  for (let i = 0; i < p.length; i++) {
    const c = p[i];
    if (c === 0) { st.fg = st.bg = null; st.b = st.d = st.i = st.u = false; }
    else if (c === 1) st.b = true;
    else if (c === 2) st.d = true;
    else if (c === 3) st.i = true;
    else if (c === 4) st.u = true;
    else if (c === 22) st.b = st.d = false;
    else if (c === 23) st.i = false;
    else if (c === 24) st.u = false;
    else if (c >= 30 && c <= 37) st.fg = c - 30;
    else if (c === 39) st.fg = null;
    else if (c >= 40 && c <= 47) st.bg = c - 40;
    else if (c === 49) st.bg = null;
    else if (c >= 90 && c <= 97) st.fg = c - 90 + 8;
    else if (c >= 100 && c <= 107) st.bg = c - 100 + 8;
    else if (c === 38 || c === 48) {
      let val = null;
      if (p[i + 1] === 5) { const n = p[i + 2]; val = n < 16 ? n : xterm256(n); i += 2; }
      else if (p[i + 1] === 2) { val = `rgb(${p[i + 2]},${p[i + 3]},${p[i + 4]})`; i += 4; }
      if (c === 38) st.fg = val; else st.bg = val;
    }
  }
}

function span(text, st) {
  if (!text) return '';
  const cls = [];
  const style = [];
  if (st.b) cls.push('b');
  if (st.d) cls.push('d');
  if (st.i) cls.push('i');
  if (st.u) cls.push('u');
  if (typeof st.fg === 'number') cls.push(`f${st.fg}`); else if (st.fg) style.push(`color:${st.fg}`);
  if (typeof st.bg === 'number') cls.push(`g${st.bg}`); else if (st.bg) style.push(`background:${st.bg}`);
  const t = esc(text);
  if (!cls.length && !style.length) return t;
  return `<span${cls.length ? ` class="${cls.join(' ')}"` : ''}${style.length ? ` style="${style.join(';')}"` : ''}>${t}</span>`;
}

function ansiToHtml(text) {
  text = text.replace(OSC, '');
  const st = {};
  let out = '';
  let last = 0;
  for (const m of text.matchAll(SGR)) {
    out += span(text.slice(last, m.index), st);
    last = m.index + m[0].length;
    if (m[2] === 'm') applySgr(st, m[1]);
  }
  return out + span(text.slice(last), st);
}

function stripAnsi(text) {
  return text.replace(OSC, '').replace(SGR, '');
}

// ---------- API ----------

async function api(path, opts) {
  const res = await fetch(path, opts);
  if (!res.ok) throw new Error(`${res.status} ${path}`);
  return res.status === 202 ? null : res.json();
}

function act(id, action) {
  return api(`/api/tasks/${id}/${action}`, { method: 'POST' }).catch(console.error);
}

// ---------- rendering: header ----------

function renderHeader() {
  const { plan } = state;
  $('#title').textContent = plan.title;
  document.title = `${plan.title} · procgraph`;
  const prof = $('#profile');
  prof.hidden = !plan.profile;
  prof.textContent = plan.profile ? `profile ${plan.profile}` : '';
  renderBanner();
}

function renderBanner() {
  const b = $('#banner');
  const run = state.run;
  let text = '';
  let kind = 'ok';
  if (run.stopped) { text = 'procgraph has stopped'; kind = 'stop'; }
  else if (run.shutting_down) { text = 'Stopping…'; kind = 'stop'; }
  else if (run.finished === true) text = '✓ All tasks finished';
  else if (run.finished === false) { text = '✗ Finished with failures'; kind = 'fail'; }
  else if (run.ready) text = `✓ ${state.plan.ready_message || 'Ready'}`;
  b.hidden = !text;
  b.replaceChildren(...linkify(text));
  b.dataset.kind = kind;
  $('#stop-all').disabled = !!(run.shutting_down || run.stopped);
}

function setConn(s) {
  const c = $('#conn');
  c.dataset.state = s;
  c.textContent = { live: 'live', down: 'disconnected', locked: 'open the new link', connecting: 'connecting' }[s];
  c.title = s === 'locked' ? 'procgraph was restarted. Open the link it printed in the terminal; this tab reconnects by itself.' : '';
}

// ---------- rendering: sidebar ----------

function renderTasks() {
  const nav = $('#tasks');
  nav.textContent = '';
  const f = state.filter.toLowerCase();
  state.plan.layers.forEach((layer, n) => {
    const ids = layer.filter((id) => !f || state.plan.tasks[id].name.toLowerCase().includes(f));
    if (!ids.length) return;
    nav.append(el('div', { class: 'layer-label' }, `Layer ${n}`));
    for (const id of ids) nav.append(taskRow(id));
  });
  renderSelection();
  renderCounts();
}

function taskRow(id) {
  const t = state.plan.tasks[id];
  const tags = [];
  if (t.kind === 'service') tags.push('svc');
  if (t.watch) tags.push('watch');
  const item = el(
    'div',
    { class: 'item', 'data-id': id },
    el(
      'button',
      { class: 'row', type: 'button', title: t.description || t.name, onclick: () => select(id) },
      el('span', { class: 'dot' }),
      el('span', { class: 'name' }, t.name),
      ...tags.map((x) => el('span', { class: 'tag' }, x)),
      el('span', { class: 'badge' }),
      el('span', { class: 'aux' }),
    ),
    el('div', { class: 'ports', hidden: true }),
  );
  updateRow(item, id);
  return item;
}

function portLinks(id, ports, cls) {
  return ports.map((p) => {
    if (!p.debugger) {
      const url = `http://localhost:${p.number}`;
      return el('a', { class: cls, href: url, target: '_blank', rel: 'noopener', title: `Open ${url}` }, `:${p.number}`);
    }
    const open = el(
      'a',
      { class: cls, href: `/api/tasks/${id}/debugger/${p.number}/open`, target: '_blank', rel: 'noopener', title: `Open DevTools for :${p.number}` },
      `:${p.number}`,
      el('span', { class: 'dbg' }, 'debug'),
    );
    const copy = el(
      'button',
      { class: 'copy', type: 'button', title: "Copy the devtools:// link, for Chrome's address bar", 'aria-label': `Copy DevTools link for :${p.number}`, onclick: () => copyDevtools(id, p.number) },
      '⧉',
    );
    return el('span', { class: 'port-group' }, open, copy);
  });
}

async function copyDevtools(id, port) {
  try {
    const { native } = await api(`/api/tasks/${id}/debugger/${port}`);
    await navigator.clipboard.writeText(native);
    toast(native.startsWith('devtools:') ? "Copied the DevTools link; paste it into Chrome's address bar" : 'Copied the DevTools link');
  } catch {
    toast(`Couldn't get a DevTools link for :${port}`);
  }
}

function updateRow(item, id) {
  const st = state.statuses[id];
  item.querySelector('.dot').className = `dot st-${st.state}`;
  const live = st.state === 'running' || st.state === 'ready' || st.state === 'succeeded' || st.state === 'failed';
  item.querySelector('.aux').textContent = live ? elapsed(st) : label(st.state);
  item.querySelector('.badge').textContent = st.restarts ? `↻${st.restarts}` : '';
  // Rebuilt only on change so the once-a-second tick doesn't steal hover or focus.
  const key = st.ports.map((p) => `${p.number}${p.debugger ? 'd' : ''}`).join(',');
  if (item.dataset.ports !== key) {
    item.dataset.ports = key;
    const ports = item.querySelector('.ports');
    ports.replaceChildren(...portLinks(id, st.ports));
    ports.hidden = !st.ports.length;
  }
}

function renderRow(id) {
  const item = document.querySelector(`.item[data-id="${id}"]`);
  if (item) updateRow(item, id);
}

function renderCounts() {
  const ok = state.statuses.filter((s) => ['ready', 'succeeded', 'skipped'].includes(s.state)).length;
  const failed = state.statuses.filter((s) => s.state === 'failed').length;
  $('#counts').textContent = `${ok}/${state.statuses.length}${failed ? ` · ${failed} failed` : ''}`;
}

function renderSelection() {
  for (const item of document.querySelectorAll('#tasks .item')) {
    item.querySelector('.row').setAttribute('aria-current', String(Number(item.dataset.id) === state.selected));
  }
  $('#all-row').setAttribute('aria-current', String(state.selected === 'all'));
}

// ---------- rendering: task head ----------

function renderHead() {
  const sel = state.selected;
  const actions = $('#actions');
  if (sel === 'all') {
    $('#sel-dot').className = 'dot all-dot';
    $('#sel-name').textContent = 'All output';
    $('#sel-state').hidden = true;
    $('#sel-meta').textContent = `${state.plan.tasks.length} tasks · ${state.plan.layers.length} layers`;
    actions.hidden = true;
    return;
  }
  const t = state.plan.tasks[sel];
  const st = state.statuses[sel];
  $('#sel-dot').className = `dot st-${st.state}`;
  $('#sel-name').textContent = t.name;
  const pill = $('#sel-state');
  pill.hidden = false;
  pill.textContent = label(st.state);
  pill.dataset.state = st.state;
  const meta = [t.kind];
  if (st.pid) meta.push(`pid ${st.pid}`);
  const u = latestUsage(t.name);
  if (u) meta.push(`${fmtCpu(u.cpu)} CPU · ${fmtBytes(u.rss)}`);
  const e = elapsed(st);
  if (e) meta.push(e);
  if (st.runs > 1) meta.push(`run ${st.runs}`);
  if (st.restarts) meta.push(`${st.restarts} restarts`);
  if (st.message) meta.push(st.message);
  $('#sel-meta').textContent = meta.join(' · ');
  actions.hidden = false;
  const stopped = state.run.shutting_down || state.run.stopped;
  const toggle = $('#toggle-run');
  const startable = SETTLED.has(st.state) && st.state !== 'skipped';
  toggle.textContent = startable ? 'Start' : 'Stop';
  toggle.dataset.action = startable ? 'start' : 'stop';
  for (const b of actions.querySelectorAll('button')) b.disabled = stopped || st.state === 'skipped';
}

// ---------- logs ----------

let flushQueued = false;
let appendQueue = [];

function lineNode(line, showTask) {
  const node = el('div', { class: `ln ${line.stream}`, 'data-seq': line.seq });
  const jump = state.io !== 'both';
  node.append(el('span', jump ? { class: 'ts jump', title: 'Show in Both', onclick: () => showInBoth(line.seq) } : { class: 'ts' }, fmtTime(line.ts)));
  if (showTask) {
    const name = state.plan.tasks[line.task].name;
    const tk = el('span', { class: 'tk', style: `--c:${TASK_COLORS[line.task % TASK_COLORS.length]}`, onclick: () => select(line.task) }, name);
    node.append(tk);
  }
  const tx = el('span', { class: 'tx' });
  tx.innerHTML = line.stream === 'system' ? esc(line.text) : ansiToHtml(line.text);
  node.append(tx);
  return node;
}

function matches(line) {
  if (state.io !== 'both' && line.stream !== state.io) return false;
  return !state.search || stripAnsi(line.text).toLowerCase().includes(state.search);
}

function renderLogs() {
  const log = $('#log');
  log.textContent = '';
  const showTask = state.selected === 'all';
  if (showTask) {
    const w = Math.max(...state.plan.tasks.map((t) => t.name.length));
    log.style.setProperty('--tkw', `${w}ch`);
  }
  const frag = document.createDocumentFragment();
  const shown = state.lines.filter(matches).slice(-MAX_LINES);
  for (const l of shown) frag.append(lineNode(l, showTask));
  log.append(frag);
  renderEmpty(shown.length === 0);
  if (state.follow) scrollToBottom();
}

function renderEmpty(empty) {
  const e = $('#log-empty');
  e.hidden = !empty;
  if (!empty) return;
  const sel = state.selected;
  const st = sel === 'all' ? null : state.statuses[sel];
  e.textContent = state.search
    ? 'No matching lines.'
    : state.io !== 'both' ? `No ${state.io} output yet.`
    : !st && hiddenIds().length === state.plan.tasks.length ? 'Every task is hidden from All output.'
    : st && st.state === 'waiting' ? 'Waiting for dependencies…'
    : st && st.state === 'skipped' ? `Skipped: ${st.message || ''}`
    : st && st.state === 'idle' ? 'Not started. This task runs on demand.'
    : 'No output yet.';
}

function scheduleFlush() {
  if (flushQueued) return;
  flushQueued = true;
  requestAnimationFrame(flush);
}

function flush() {
  flushQueued = false;
  if (state.tab !== 'logs') { appendQueue = []; return; }
  const log = $('#log');
  const showTask = state.selected === 'all';
  const frag = document.createDocumentFragment();
  let added = 0;
  for (const l of appendQueue) {
    if (!matches(l)) continue;
    frag.append(lineNode(l, showTask));
    added++;
  }
  appendQueue = [];
  if (!added) return;
  log.append(frag);
  while (log.childElementCount > MAX_LINES) log.firstElementChild.remove();
  renderEmpty(false);
  if (state.follow) scrollToBottom();
}

function scrollToBottom() {
  const pane = $('#tab-logs');
  pane.scrollTop = pane.scrollHeight;
}

let logsGen = 0;

/** `reach`: a seq the fetched tail must reach back to, so that line can be scrolled to. */
async function loadLogs(reach) {
  const sel = state.selected;
  const gen = ++logsGen;
  state.pending = [];
  let url = sel === 'all' ? `/api/logs?tail=${TAIL}` : `/api/tasks/${sel}/logs?tail=${TAIL}`;
  if (sel === 'all' && state.hidden.size) url += `&exclude=${hiddenIds().join(',')}`;
  if (state.io !== 'both') url += `&stream=${state.io}`;
  if (reach) url += `&reach=${reach}`;
  let lines;
  try {
    lines = await api(url);
  } catch (e) {
    if (gen === logsGen) state.pending = null;
    return;
  }
  if (gen !== logsGen) return;
  const queued = state.pending || [];
  state.pending = null;
  const last = lines.length ? lines[lines.length - 1].seq : 0;
  state.lines = lines.concat(queued.filter((l) => l.seq > last));
  renderLogs();
  return true;
}

function onLog(line) {
  if (state.selected === 'all' ? isHidden(line.task) : line.task !== state.selected) return;
  if (state.pending) { state.pending.push(line); return; }
  state.lines.push(line);
  if (state.lines.length > MAX_LINES * 2) state.lines.splice(0, state.lines.length - MAX_LINES);
  appendQueue.push(line);
  scheduleFlush();
}

// ---------- stdout / stderr filter ----------

function loadIo() {
  try {
    const io = localStorage.getItem(IO_KEY);
    if (IO_MODES.includes(io)) state.io = io;
  } catch {}
}

/** Resolves true once the logs are shown in the new mode; `reach` as for loadLogs. */
function setIo(io, reach) {
  if (state.io === io) return Promise.resolve(false);
  state.io = io;
  try { localStorage.setItem(IO_KEY, io); } catch {}
  renderIo();
  return loadLogs(reach);
}

/** From a filtered view, switch to Both and scroll to the line the user clicked. */
async function showInBoth(seq) {
  state.follow = false;
  $('#follow').checked = false;
  if (!(await setIo('both', seq))) return;
  const node = $(`#log .ln[data-seq="${seq}"]`);
  if (!node) {
    toast('That line is too far back to show with both streams.');
    return;
  }
  node.scrollIntoView({ block: 'center' });
  node.classList.add('flash');
}

function renderIo() {
  for (const b of $('#io').querySelectorAll('button')) b.setAttribute('aria-pressed', String(b.dataset.io === state.io));
}

// ---------- All output task filter ----------

function isHidden(id) {
  return state.hidden.has(state.plan.tasks[id]?.name);
}

function hiddenIds() {
  return state.plan.tasks.filter((t) => state.hidden.has(t.name)).map((t) => t.id);
}

function loadHidden() {
  try {
    const names = JSON.parse(localStorage.getItem(HIDDEN_KEY));
    if (Array.isArray(names)) state.hidden = new Set(names.filter((n) => typeof n === 'string'));
  } catch {}
}

function setHidden(names, hide) {
  for (const n of names) {
    if (hide) state.hidden.add(n);
    else state.hidden.delete(n);
  }
  try { localStorage.setItem(HIDDEN_KEY, JSON.stringify([...state.hidden])); } catch {}
  renderStreams();
  if (state.selected === 'all') loadLogs();
}

function renderStreams() {
  $('#streams').hidden = state.selected !== 'all';
  const n = hiddenIds().length;
  const btn = $('#streams-btn');
  btn.textContent = n ? `Tasks · ${n} hidden` : 'Tasks';
  btn.toggleAttribute('data-active', n > 0);
  for (const box of $('#streams-pop').querySelectorAll('input[type="checkbox"]')) box.checked = !state.hidden.has(box.value);
}

function openStreams() {
  const rows = state.plan.layers.flat().map((id) => {
    const { name } = state.plan.tasks[id];
    return el(
      'label',
      { style: `--c:${TASK_COLORS[id % TASK_COLORS.length]}` },
      el('input', { type: 'checkbox', value: name, onchange: (e) => setHidden([name], !e.target.checked) }),
      name,
    );
  });
  const none = el('div', { class: 'menu-none', hidden: true }, 'No matching tasks');
  const shown = () => rows.filter((r) => !r.hidden).map((r) => r.firstChild.value);
  const showBtn = el('button', { class: 'btn ghost', type: 'button', onclick: () => setHidden(shown(), false) }, 'Show all');
  const hideBtn = el('button', { class: 'btn ghost', type: 'button', onclick: () => setHidden(shown(), true) }, 'Hide all');
  const search = el('input', {
    type: 'search',
    placeholder: 'Filter tasks',
    autocomplete: 'off',
    spellcheck: 'false',
    'aria-label': 'Filter tasks',
    oninput: () => {
      const q = search.value.trim().toLowerCase();
      for (const r of rows) r.hidden = !!q && !r.firstChild.value.toLowerCase().includes(q);
      const n = shown().length;
      none.hidden = n > 0;
      showBtn.textContent = q ? 'Show matching' : 'Show all';
      hideBtn.textContent = q ? 'Hide matching' : 'Hide all';
      showBtn.disabled = hideBtn.disabled = n === 0;
    },
    onkeydown: (e) => {
      if (e.key !== 'Escape' || !search.value) return;
      search.value = '';
      search.dispatchEvent(new Event('input'));
      e.stopPropagation();
    },
  });
  $('#streams-pop').replaceChildren(
    el('div', { class: 'menu-search' }, search),
    el('div', { class: 'menu-list' }, ...rows, none),
    el('div', { class: 'menu-foot' }, showBtn, hideBtn),
  );
  $('#streams-pop').hidden = false;
  $('#streams-btn').setAttribute('aria-expanded', 'true');
  renderStreams();
  search.focus();
}

function closeStreams() {
  $('#streams-pop').hidden = true;
  $('#streams-btn').setAttribute('aria-expanded', 'false');
}

// ---------- details ----------

function taskLinks(ids) {
  if (!ids.length) return document.createTextNode('—');
  const frag = document.createDocumentFragment();
  ids.forEach((id, i) => {
    if (i) frag.append(', ');
    frag.append(el('button', { class: 'link', type: 'button', onclick: () => select(id) }, state.plan.tasks[id].name));
  });
  return frag;
}

function dl(rows) {
  const list = el('dl');
  for (const [k, v] of rows) {
    if (v === undefined || v === null || v === '') continue;
    list.append(el('dt', {}, k), el('dd', {}, v));
  }
  return list;
}

function code(text) {
  return el('code', {}, text);
}

function renderDetails() {
  const pane = $('#tab-details');
  pane.textContent = '';
  const { plan } = state;
  if (state.selected === 'all') {
    pane.append(
      dl([
        ['Run', plan.title],
        ['Description', plan.description],
        ['Config', code(plan.config_path)],
        ['Profile', plan.profile || '—'],
        ['Root tasks', taskLinks(plan.roots)],
        ['Shell', code(plan.settings.shell.join(' '))],
        ['Ready message', plan.ready_message],
      ]),
    );
    return;
  }
  const t = plan.tasks[state.selected];
  const st = state.statuses[state.selected];
  const kind = t.kind === 'service' ? `service · restart ${t.restart}` : 'oneshot';
  pane.append(
    dl([
      ['Description', t.description],
      ['Kind', kind],
      ['State', `${label(st.state)}${st.message ? ` — ${st.message}` : ''}`],
      ['Working dir', code(t.cwd)],
      ['Depends on', taskLinks(t.deps)],
      ['Needed by', taskLinks(t.dependents)],
      ['Listening on', st.ports.length ? el('span', { class: 'ports-inline' }, ...portLinks(state.selected, st.ports, 'port')) : null],
      ['Ready when', readyWhen(t)],
      ['Fails when', t.fail_on ? code(`/${t.fail_on}/`) : null],
      ['Ready timeout', t.ready_timeout ? fmtDur(t.ready_timeout) : null],
      ['Watch', t.watch ? `${t.watch.paths.join(', ')} (debounce ${fmtDur(t.watch.debounce)})` : null],
      ['Ignore', t.watch && t.watch.ignore.length ? t.watch.ignore.join(', ') : null],
      ['Retry', t.retry ? `${t.retry.attempts}×${t.retry.before !== null ? ` after ${plan.tasks[t.retry.before].name}` : ''}` : null],
      ['Skipped', t.skip],
      ['Starts', t.autostart ? 'automatically' : 'on demand'],
      ['Stop timeout', fmtDur(t.stop_timeout)],
      ['Terminal', t.tty ? 'runs in a pseudo-terminal' : null],
      ['Runs', `${st.runs}${st.restarts ? ` (${st.restarts} automatic restarts)` : ''}`],
      ['Exit code', st.exit_code !== null ? String(st.exit_code) : null],
    ]),
  );
  pane.append(el('h2', {}, 'Command'), el('pre', {}, t.cmd.trim() ? t.cmd.trimEnd() : '(none; only waits for its ready_when check)'));
  const env = Object.entries(t.env);
  if (env.length) {
    const table = el('table');
    for (const [k, v] of env) table.append(el('tr', {}, el('td', {}, k), el('td', {}, v)));
    pane.append(el('h2', {}, 'Environment (from config)'), table);
  }
}

function readyWhen(t) {
  const parts = [];
  if (t.ready_on) parts.push(code(`/${t.ready_on}/`));
  if (t.ready_when) {
    const [kind, value] = Object.entries(t.ready_when.check)[0];
    if (parts.length) parts.push(' and ');
    parts.push(code(kind === 'http' ? value : `${kind} ${value}`), ' passes');
  }
  if (parts.length) return el('span', {}, ...parts);
  return t.kind === 'service' ? 'as soon as it starts' : 'it exits 0';
}

// ---------- graph ----------

function renderGraph() {
  drawGraph($('#graph'), state.plan, {
    state: (id) => state.statuses[id].state,
    label,
    selected: state.selected,
    onSelect: select,
  });
}

// ---------- resources ----------

function latestUsage(name) {
  const s = state.metrics?.tasks[name];
  return s ? s[s.length - 1] : null;
}

/** Mirrors the server's History::push so the live stream extends the fetched history. */
function pushSample(ev) {
  const m = state.metrics;
  if (!m) return;
  if (m.times.length >= m.capacity) {
    m.times.shift();
    for (const s of Object.values(m.tasks)) s.shift();
  }
  m.times.push(ev.t);
  for (const name of Object.keys(ev.tasks)) {
    if (!m.tasks[name]) m.tasks[name] = new Array(m.times.length - 1).fill(null);
  }
  for (const [name, s] of Object.entries(m.tasks)) {
    s.push(ev.tasks[name] || null);
    if (s.every((u) => u === null)) delete m.tasks[name];
  }
}

async function loadMetrics() {
  state.metrics = await api('/api/metrics');
  if (state.selected !== 'all') renderHead();
  if (state.tab === 'resources') renderResources();
}

/** Moments worth marking on the Resources charts: when the selection came up and when it ended. */
function usageMarkers() {
  if (state.selected === 'all') {
    const { run } = state;
    return [
      run.ready_at && { t: run.ready_at, label: 'Ready' },
      run.finished_at && { t: run.finished_at, label: run.finished ? 'All finished' : 'Finished with failures', fail: !run.finished },
    ].filter(Boolean);
  }
  const st = state.statuses[state.selected];
  if (!st?.started_at) return [];
  const ended = st.ended_at && !['running', 'ready', 'stopping', 'restarting'].includes(st.state);
  return [
    st.ready_at >= st.started_at && { t: st.ready_at, label: 'Ready' },
    ended && st.ended_at >= st.started_at && { t: st.ended_at, label: label(st.state).replace(/^./, (c) => c.toUpperCase()), fail: st.state === 'failed' },
  ].filter(Boolean);
}

function renderResources() {
  const pane = $('#tab-resources');
  if (!state.metrics) {
    pane.textContent = '';
    return;
  }
  const ids = state.selected === 'all' ? state.plan.layers.flat() : [state.selected];
  const tasks = ids
    .map((id) => {
      const { name } = state.plan.tasks[id];
      return {
        name,
        color: TASK_COLORS[id % TASK_COLORS.length],
        finished: SETTLED.has(state.statuses[id]?.state),
        samples: state.metrics.tasks[name],
      };
    })
    .filter((t) => t.samples);
  drawUsage(pane, {
    history: state.metrics,
    tasks,
    markers: usageMarkers(),
    total: state.selected === 'all',
    onSelect: (name) => select(state.plan.tasks.find((t) => t.name === name).id),
  });
}

// ---------- selection, tabs & URL ----------

/** `nav`: 'push' adds a history entry, 'replace' updates the current one, null leaves the URL alone. */
function syncUrl(nav) {
  if (!nav) return;
  const task = state.selected === 'all' ? null : state.plan.tasks[state.selected].name;
  navigate(formatDashboard({ task, tab: state.tab }), { replace: nav === 'replace' });
}

function routeTask(route) {
  const t = route.task != null && state.plan.tasks.find((x) => x.name === route.task);
  return t ? t.id : 'all';
}

function onPopState() {
  const route = parseDashboard(location);
  select(routeTask(route), null);
  setTab(route.tab, null);
  syncUrl('replace');
}

function select(id, nav = 'push') {
  if (state.selected === id) return;
  state.selected = id;
  syncUrl(nav);
  state.follow = true;
  $('#follow').checked = true;
  renderSelection();
  renderHead();
  closeStreams();
  renderStreams();
  if (state.tab === 'details') renderDetails();
  if (state.tab === 'graph') renderGraph();
  if (state.tab === 'resources') renderResources();
  state.lines = [];
  $('#log').textContent = '';
  loadLogs();
}

function setTab(tab, nav = 'push') {
  if (state.tab === tab) return;
  state.tab = tab;
  syncUrl(nav);
  for (const b of document.querySelectorAll('[role="tab"]')) b.setAttribute('aria-selected', String(b.dataset.tab === tab));
  for (const name of ['logs', 'details', 'graph', 'resources']) $(`#tab-${name}`).hidden = name !== tab;
  $('#log-tools').style.visibility = tab === 'logs' ? 'visible' : 'hidden';
  closeStreams();
  if (tab === 'details') renderDetails();
  if (tab === 'graph') renderGraph();
  if (tab === 'resources') renderResources();
  if (tab === 'logs') renderLogs();
}

// ---------- live events ----------

let ws;
let retryTimer;
function connect() {
  clearTimeout(retryTimer);
  ws = new WebSocket(`${location.protocol === 'https:' ? 'wss' : 'ws'}://${location.host}/api/events`);
  ws.onopen = () => {
    setConn('live');
    offline.set(null);
  };
  ws.onclose = async () => {
    const locked = (await probe('/api/state')) === 'locked';
    setConn(locked ? 'locked' : 'down');
    const kind = locked ? 'locked' : state.run.stopped ? 'stopped' : 'lost';
    offline.set(kind, { now: kind === 'stopped' });
    // Keep trying after the run has stopped too, so a tab left open picks up the next run.
    retryTimer = setTimeout(connect, state.run.stopped ? 5000 : 1500);
  };
  ws.onmessage = (m) => onEvent(JSON.parse(m.data));
}

const offline = offlineOverlay(
  {
    lost: ['Lost connection to procgraph', 'procgraph may have quit or crashed. Trying to reconnect…'],
    stopped: ['procgraph has stopped', 'This run has ended. The page still shows its logs and history. Start procgraph again and this page switches to the new run.'],
    locked: ['procgraph was restarted', 'A new run is using this port. Open the link it printed in the terminal (it ends in ?token=…) and this page switches to it.'],
  },
  () => {
    if (ws.readyState === WebSocket.CLOSED) connect();
  },
);

function onEvent(ev) {
  if (state.reloading && ev.type !== 'run') return;
  switch (ev.type) {
    case 'snapshot':
      // A different run: its plan, logs and history aren't ours. The URL keeps the route.
      if (ev.run.started_at !== state.run.started_at) return location.reload();
      state.statuses = ev.statuses;
      state.run = ev.run;
      for (let i = 0; i < state.statuses.length; i++) renderRow(i);
      renderCounts();
      renderHead();
      renderBanner();
      if (ev.resync || state.everConnected) {
        loadLogs();
        loadMetrics().catch(console.error);
      }
      state.everConnected = true;
      break;
    case 'task':
      state.statuses[ev.id] = ev.status;
      renderRow(ev.id);
      renderCounts();
      if (ev.id === state.selected) renderHead();
      if (state.tab === 'graph') renderGraph();
      if (state.tab === 'details' && ev.id === state.selected) renderDetails();
      break;
    case 'log':
      onLog(ev.line);
      break;
    case 'run':
      state.run = ev.status;
      renderBanner();
      renderHead();
      break;
    case 'plan':
      reloadPlan(ev.summary).catch(console.error);
      break;
    case 'metrics':
      pushSample(ev);
      if (state.selected !== 'all') renderHead();
      if (state.tab === 'resources') renderResources();
      break;
  }
}

/** The config was reloaded: fetch the new plan and keep the same task selected (by name). */
async function reloadPlan(summary) {
  state.reloading = true;
  const name = state.selected === 'all' ? null : state.plan.tasks[state.selected]?.name;
  try {
    const data = await api('/api/state');
    state.plan = data.plan;
    state.statuses = data.statuses;
    state.run = data.run;
  } finally {
    state.reloading = false;
  }
  const t = name && state.plan.tasks.find((x) => x.name === name);
  state.selected = t ? t.id : 'all';
  syncUrl('replace');
  renderHeader();
  renderTasks();
  renderHead();
  renderBanner();
  closeStreams();
  renderStreams();
  if (state.tab === 'details') renderDetails();
  if (state.tab === 'graph') renderGraph();
  if (state.tab === 'resources') renderResources();
  state.lines = [];
  $('#log').textContent = '';
  await loadLogs();
  toast(`Config reloaded · ${summary.added.length} added, ${summary.removed.length} removed, ${summary.changed.length} changed`);
}

let toastTimer;
function toast(text) {
  const t = $('#toast');
  t.textContent = text;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { t.hidden = true; }, 4000);
}

function tick() {
  for (let i = 0; i < state.statuses.length; i++) {
    const s = state.statuses[i].state;
    if (s === 'running' || s === 'ready') renderRow(i);
  }
  if (state.selected !== 'all') renderHead();
}

// ---------- sidebar width ----------

function setSideWidth(px, save) {
  const max = Math.max(SIDE_MIN, Math.min(800, window.innerWidth - 320));
  const w = Math.round(Math.min(max, Math.max(SIDE_MIN, px)));
  document.documentElement.style.setProperty('--side-w', `${w}px`);
  $('#resizer').setAttribute('aria-valuenow', String(w));
  if (save) {
    try { localStorage.setItem(SIDE_KEY, String(w)); } catch {}
  }
  return w;
}

function wireResizer() {
  const handle = $('#resizer');
  handle.setAttribute('aria-valuemin', String(SIDE_MIN));
  let saved = SIDE_DEFAULT;
  try { saved = Number(localStorage.getItem(SIDE_KEY)) || SIDE_DEFAULT; } catch {}
  let width = setSideWidth(saved, false);
  handle.addEventListener('pointerdown', (e) => {
    if (e.button !== 0) return;
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    document.body.classList.add('resizing');
    const left = $('.sidebar').getBoundingClientRect().left;
    const move = (ev) => { width = setSideWidth(ev.clientX - left, false); };
    const up = () => {
      handle.removeEventListener('pointermove', move);
      handle.removeEventListener('pointerup', up);
      handle.removeEventListener('pointercancel', up);
      document.body.classList.remove('resizing');
      width = setSideWidth(width, true);
    };
    handle.addEventListener('pointermove', move);
    handle.addEventListener('pointerup', up);
    handle.addEventListener('pointercancel', up);
  });
  handle.addEventListener('dblclick', () => { width = setSideWidth(SIDE_DEFAULT, true); });
  handle.addEventListener('keydown', (e) => {
    const step = e.shiftKey ? 64 : 16;
    if (e.key === 'ArrowLeft') width = setSideWidth(width - step, true);
    else if (e.key === 'ArrowRight') width = setSideWidth(width + step, true);
    else if (e.key === 'Home') width = setSideWidth(SIDE_DEFAULT, true);
    else return;
    e.preventDefault();
  });
  // Clamp to the window without forgetting the chosen width.
  window.addEventListener('resize', () => setSideWidth(width, false));
}

// ---------- wiring ----------

function wire() {
  wireResizer();
  $('#all-row').addEventListener('click', () => select('all'));
  $('#filter').addEventListener('input', (e) => { state.filter = e.target.value; renderTasks(); });
  for (const b of document.querySelectorAll('[role="tab"]')) b.addEventListener('click', () => setTab(b.dataset.tab));
  $('#actions').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-action]');
    if (b && state.selected !== 'all') act(state.selected, b.dataset.action);
  });
  $('#stop-all').addEventListener('click', () => {
    if (confirm('Stop every process and exit procgraph?')) api('/api/shutdown', { method: 'POST' }).catch(console.error);
  });
  let searchTimer;
  $('#search').addEventListener('input', (e) => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => { state.search = e.target.value.trim().toLowerCase(); renderLogs(); }, 120);
  });
  $('#io').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-io]');
    if (b) setIo(b.dataset.io);
  });
  $('#streams-btn').addEventListener('click', () => {
    if ($('#streams-pop').hidden) openStreams();
    else closeStreams();
  });
  $('#streams').addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || $('#streams-pop').hidden) return;
    closeStreams();
    $('#streams-btn').focus();
    e.stopPropagation();
  });
  document.addEventListener('pointerdown', (e) => {
    if (!$('#streams').contains(e.target)) closeStreams();
  });
  $('#follow').addEventListener('change', (e) => { state.follow = e.target.checked; if (state.follow) scrollToBottom(); });
  $('#clear').addEventListener('click', () => {
    if (state.selected !== 'all') act(state.selected, 'clear-logs');
    state.lines = [];
    renderLogs();
  });
  const pane = $('#tab-logs');
  pane.addEventListener('scroll', () => {
    const atBottom = pane.scrollHeight - pane.scrollTop - pane.clientHeight < 24;
    if (atBottom !== state.follow) {
      state.follow = atBottom;
      $('#follow').checked = atBottom;
    }
  });
  document.addEventListener('keydown', (e) => {
    if (offline.open) return;
    if (e.target.matches('input') || e.metaKey || e.ctrlKey || e.altKey) {
      if (e.key === 'Escape') e.target.blur();
      return;
    }
    const order = state.plan.layers.flat();
    const idx = state.selected === 'all' ? -1 : order.indexOf(state.selected);
    // Stepping replaces the history entry so holding j/k doesn't bury the previous page.
    if (e.key === 'j' || e.key === 'ArrowDown') { select(order[Math.min(order.length - 1, idx + 1)], 'replace'); e.preventDefault(); }
    else if (e.key === 'k' || e.key === 'ArrowUp') { select(idx <= 0 ? 'all' : order[idx - 1], 'replace'); e.preventDefault(); }
    else if (e.key === '/') { setTab('logs'); $('#search').focus(); e.preventDefault(); }
    else if (e.key === 'r' && state.selected !== 'all') act(state.selected, 'restart');
    else if (e.key === 'a') select('all');
    else if (e.key === '1') setTab('logs');
    else if (e.key === '2') setTab('details');
    else if (e.key === '3') setTab('graph');
    else if (e.key === '4') setTab('resources');
  });
  window.addEventListener('resize', () => { if (state.tab === 'resources') renderResources(); });
  window.addEventListener('popstate', onPopState);
}

async function init() {
  wire();
  loadHidden();
  loadIo();
  renderIo();
  const data = await api('/api/state');
  state.plan = data.plan;
  state.statuses = data.statuses;
  state.run = data.run;
  const route = parseDashboard(location);
  state.selected = routeTask(route);
  renderHeader();
  renderTasks();
  renderHead();
  renderStreams();
  setTab(route.tab, null);
  syncUrl('replace');
  connect();
  loadMetrics().catch(console.error);
  await loadLogs();
  setInterval(tick, 1000);
}

init().catch((e) => {
  document.body.textContent = `Failed to load procgraph state: ${e.message}`;
});
