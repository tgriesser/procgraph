// CPU / memory time-series charts for the dashboard's Resources tab.

const NS = 'http://www.w3.org/2000/svg';
const HEIGHT = 180;
const MIN_SPAN = 60_000;
const LABEL_MAX = 4;
/** Smallest CPU scale, so an idle task's jitter doesn't fill the chart. */
const CPU_FLOOR = 5;

function svg(tag, attrs = {}) {
  const node = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  return node;
}

function div(cls, text) {
  const node = document.createElement('div');
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
}

export function fmtCpu(v) {
  return `${v < 10 && v > 0 ? v.toFixed(1) : Math.round(v)}%`;
}

/** Picks the unit by the rounded value, so 1023.9M reads `1.0G`, not `1024M`. */
export function fmtBytes(b) {
  if (b === 0) return '0';
  const kb = b / 1024;
  const mb = kb / 1024;
  const gb = mb / 1024;
  if (gb >= 9.95) return `${Math.round(gb)}G`;
  if (mb >= 999.5) return `${gb.toFixed(1)}G`;
  if (kb >= 999.5) return `${Math.round(mb)}M`;
  return `${Math.round(kb)}K`;
}

function fmtAgo(ms) {
  if (ms === 0) return 'now';
  const s = Math.round(ms / 1000);
  return s < 60 ? `-${s}s` : `-${Math.round(s / 60)}m`;
}

/** A round step so that `peak` fits in about four gridlines. */
function niceStep(raw) {
  const pow = 10 ** Math.floor(Math.log10(raw));
  return [1, 2, 2.5, 5, 10].map((m) => m * pow).find((s) => s >= raw);
}

function yScale(peak, kind) {
  if (kind === 'cpu') {
    const top = Math.max(peak, CPU_FLOOR);
    const step = niceStep(top / 4);
    return { step, max: step * Math.ceil(top / step) };
  }
  const unit = peak >= 1 << 30 ? 1 << 30 : 1 << 20;
  const step = niceStep(Math.max(peak / unit, 1) / 4) * unit;
  return { step, max: step * Math.max(1, Math.ceil(peak / step)) };
}

/**
 * Draws one chart into `card`.
 * `series`: [{ name, color, values: (number|null)[], dashed? }] aligned with `times`.
 * `stacked`: draw each series as a band on top of the previous ones, so the top edge is the
 * total (`total` holds those sums for the tooltip).
 * `markers`: [{ t, label, fail? }] drawn as dotted vertical lines.
 */
function chart(card, { kind, times, intervalMs, series, hover, stacked, total, markers = [] }) {
  const fmt = kind === 'cpu' ? fmtCpu : fmtBytes;
  const labeled = series.length > 1 && series.length <= LABEL_MAX;
  const bands = stacked ? stack(series, times.length) : null;
  const width = Math.max(280, card.clientWidth);
  const m = { top: 10, right: labeled ? 96 : 14, bottom: 22, left: 46 };
  const w = width - m.left - m.right;
  const h = HEIGHT - m.top - m.bottom;

  const end = times[times.length - 1];
  const start = Math.min(times[0], end - MIN_SPAN);
  const x = (t) => m.left + ((t - start) / (end - start)) * w;
  let peak = 0;
  for (const s of series) for (const v of s.values) if (v !== null && v > peak) peak = v;
  if (bands) for (const v of bands[bands.length - 1].hi) peak = Math.max(peak, v);
  const { step, max } = yScale(peak, kind);
  const y = (v) => m.top + h - (v / max) * h;

  const root = svg('svg', { width, height: HEIGHT, viewBox: `0 0 ${width} ${HEIGHT}`, role: 'img' });
  root.setAttribute('aria-label', `${kind === 'cpu' ? 'CPU' : 'Memory'} over time`);

  for (let v = 0; v <= max + step / 2; v += step) {
    root.append(svg('line', { class: v === 0 ? 'axis' : 'grid', x1: m.left, x2: m.left + w, y1: y(v), y2: y(v) }));
    const label = svg('text', { class: 'tick', x: m.left - 8, y: y(v) + 4, 'text-anchor': 'end' });
    label.textContent = fmt(v);
    root.append(label);
  }
  const span = end - start;
  const tStep = [10, 30, 60, 120, 300].map((s) => s * 1000).find((s) => span / s <= 6) || 600_000;
  for (let ago = 0; ago <= span; ago += tStep) {
    const label = svg('text', { class: 'tick', x: x(end - ago), y: HEIGHT - 6, 'text-anchor': ago === 0 ? 'end' : 'middle' });
    label.textContent = fmtAgo(ago);
    root.append(label);
  }

  const gap = intervalMs * 2.5;
  const paths = new Map();
  const ends = [];
  if (bands) {
    for (const b of bands) {
      const g = svg('g', { class: 'band' });
      g.append(
        svg('path', { class: 'band-fill', d: bandPath(b, times, x, y, gap), fill: b.s.color }),
        svg('path', { class: 'band-edge', d: linePath(b.hi, times, x, y, gap), stroke: b.s.color }),
      );
      paths.set(b.s.name, g);
      root.append(g);
      const n = times.length - 1;
      if (labeled && y(b.lo[n]) - y(b.hi[n]) >= 10) ends.push({ s: b.s, y: y((b.lo[n] + b.hi[n]) / 2) });
    }
  }
  for (const s of bands ? [] : series) {
    let d = '';
    let prev = null;
    s.values.forEach((v, i) => {
      if (v === null) { prev = null; return; }
      const cmd = prev === null || times[i] - times[prev] > gap ? 'M' : 'L';
      d += `${cmd}${x(times[i]).toFixed(1)},${y(v).toFixed(1)}`;
      prev = i;
    });
    if (series.length === 1 && d) {
      const fill = svg('path', { class: 'area', d: areaPath(s.values, times, x, y, gap), fill: s.color });
      root.append(fill);
    }
    const path = svg('path', { class: `line${s.dashed ? ' dashed' : ''}`, d, stroke: s.color });
    paths.set(s.name, path);
    root.append(path);
    const last = s.values[s.values.length - 1];
    if (labeled && last !== null) ends.push({ s, y: y(last) });
  }
  // Direct labels at the right edge, nudged apart so they don't overlap.
  ends.sort((a, b) => a.y - b.y);
  for (let i = 1; i < ends.length; i++) ends[i].y = Math.max(ends[i].y, ends[i - 1].y + 13);
  for (const e of ends) {
    const label = svg('text', { class: 'end-label', x: m.left + w + 8, y: Math.min(e.y, m.top + h) + 4 });
    label.textContent = e.s.name;
    root.append(label);
  }

  let prev = null;
  for (const mk of markers.filter((mk) => mk.t >= start && mk.t <= end).sort((a, b) => a.t - b.t)) {
    const px = x(mk.t);
    const cls = mk.fail ? ' fail' : '';
    root.append(svg('line', { class: `marker${cls}`, x1: px, x2: px, y1: m.top, y2: m.top + h }));
    // Markers close together (a one-shot run is ready and finished at once) keep only the later label.
    if (prev && px - prev.px < 90) prev.text.remove();
    const right = px > m.left + w - 90;
    const text = svg('text', { class: `marker-label${cls}`, x: right ? px - 5 : px + 5, y: m.top + 10, 'text-anchor': right ? 'end' : 'start' });
    text.textContent = mk.label;
    root.append(text);
    prev = { px, text };
  }

  const cross = svg('line', { class: 'cross', y1: m.top, y2: m.top + h, visibility: 'hidden' });
  const dots = svg('g', { visibility: 'hidden' });
  root.append(cross, dots);
  const tip = div('tip');
  tip.hidden = true;

  const show = (clientX, clientY) => {
    const rect = root.getBoundingClientRect();
    const t = start + ((clientX - rect.left - m.left) / w) * (end - start);
    let i = 0;
    for (let j = 1; j < times.length; j++) if (Math.abs(times[j] - t) < Math.abs(times[i] - t)) i = j;
    const rows = series.filter((s) => s.values[i] !== null).sort((a, b) => b.values[i] - a.values[i]);
    if (!rows.length) { hide(); return; }
    const px = x(times[i]);
    cross.setAttribute('x1', px);
    cross.setAttribute('x2', px);
    cross.setAttribute('visibility', 'visible');
    dots.textContent = '';
    let under = null;
    if (bands) {
      const v = ((m.top + h - (clientY - rect.top)) / h) * max;
      under = bands.find((b) => b.hi[i] > b.lo[i] && v >= b.lo[i] && v < b.hi[i])?.s ?? null;
    } else {
      for (const s of rows) dots.append(svg('circle', { class: 'dot', cx: px, cy: y(s.values[i]), r: 4, fill: s.color }));
    }
    dots.setAttribute('visibility', 'visible');
    tip.textContent = '';
    tip.append(div('tip-time', new Date(times[i]).toTimeString().slice(0, 8)));
    const shown = rows.slice(0, 10);
    if (under && !shown.includes(under)) shown.push(under);
    const tipRow = (name, color, value, cls) => {
      const row = div(`tip-row${cls ? ` ${cls}` : ''}`);
      const sw = div('sw');
      sw.style.background = color;
      row.append(sw, div('tip-name', name), div('tip-val', fmt(value)));
      tip.append(row);
    };
    if (bands && total && total[i] !== null && series.length > 1) tipRow('Total', 'var(--text)', total[i], 'tip-total');
    for (const s of shown) tipRow(s.name, s.color, s.values[i], s === under ? 'on' : '');
    if (rows.length > shown.length) tip.append(div('tip-more', `+${rows.length - shown.length} more`));
    tip.hidden = false;
    const left = px + 12 + tip.offsetWidth > width ? px - 12 - tip.offsetWidth : px + 12;
    tip.style.left = `${left}px`;
    hover.x = clientX;
    hover.y = clientY;
  };
  const hide = () => {
    cross.setAttribute('visibility', 'hidden');
    dots.setAttribute('visibility', 'hidden');
    tip.hidden = true;
  };
  const hit = svg('rect', { class: 'hit', x: m.left, y: m.top, width: w, height: h });
  hit.addEventListener('pointermove', (e) => show(e.clientX, e.clientY));
  hit.addEventListener('pointerleave', () => { hover.x = null; hide(); });
  root.append(hit);

  const plot = div('plot');
  plot.append(root, tip);
  return { plot, paths, show: () => hover.x !== null && show(hover.x, hover.y) };
}

/**
 * Cumulative bands, largest average at the bottom (ties keep the given order). A task with no
 * process at a sample contributes 0 there, so its band closes up.
 */
function stack(series, n) {
  const avg = (s) => s.values.reduce((a, v) => a + (v ?? 0), 0) / n;
  const order = series.map((s, k) => ({ s, k, avg: avg(s) })).sort((a, b) => b.avg - a.avg || a.k - b.k);
  const base = new Array(n).fill(0);
  return order.map(({ s }) => {
    const lo = base.slice();
    for (let i = 0; i < n; i++) base[i] += s.values[i] ?? 0;
    return { s, lo, hi: base.slice() };
  });
}

/** Index runs with no sampling gap (e.g. the machine slept), drawn as separate shapes. */
function runs(times, gap) {
  const out = [];
  let cur = [0];
  for (let i = 1; i < times.length; i++) {
    if (times[i] - times[i - 1] > gap) { out.push(cur); cur = []; }
    cur.push(i);
  }
  out.push(cur);
  return out;
}

function linePath(values, times, x, y, gap) {
  return runs(times, gap)
    .map((r) => r.map((i, k) => `${k ? 'L' : 'M'}${x(times[i]).toFixed(1)},${y(values[i]).toFixed(1)}`).join(''))
    .join('');
}

function bandPath(b, times, x, y, gap) {
  return runs(times, gap)
    .map((r) => {
      const top = r.map((i, k) => `${k ? 'L' : 'M'}${x(times[i]).toFixed(1)},${y(b.hi[i]).toFixed(1)}`).join('');
      const bottom = r.slice().reverse().map((i) => `L${x(times[i]).toFixed(1)},${y(b.lo[i]).toFixed(1)}`).join('');
      return `${top}${bottom}Z`;
    })
    .join('');
}

function areaPath(values, times, x, y, gap) {
  let d = '';
  let run = [];
  const flush = () => {
    if (run.length) {
      d += `M${x(times[run[0]])},${y(0)}`;
      for (const i of run) d += `L${x(times[i]).toFixed(1)},${y(values[i]).toFixed(1)}`;
      d += `L${x(times[run[run.length - 1]])},${y(0)}Z`;
    }
    run = [];
  };
  values.forEach((v, i) => {
    if (v === null || (run.length && times[i] - times[run[run.length - 1]] > gap)) flush();
    if (v !== null) run.push(i);
  });
  flush();
  return d;
}

function stats(values) {
  const vs = values.filter((v) => v !== null);
  if (!vs.length) return null;
  return { now: values[values.length - 1], peak: Math.max(...vs), avg: vs.reduce((a, b) => a + b, 0) / vs.length };
}

/** Hover position survives the once-a-second redraws. */
const hovers = { cpu: { x: null, y: null }, rss: { x: null, y: null } };
let focused = null;

const MODE_KEY = 'procgraph.usage.mode';
let mode = 'stacked';
try {
  if (localStorage.getItem(MODE_KEY) === 'lines') mode = 'lines';
} catch {}

const COLUMNS = [
  { key: 'name', label: 'Task', value: (r) => r.t.name },
  { key: 'cpu', label: 'CPU', value: (r) => r.cpu?.now, fmt: fmtCpu },
  { key: 'cpuPeak', label: 'Peak CPU', value: (r) => r.cpu?.peak, fmt: fmtCpu },
  { key: 'rss', label: 'Memory', value: (r) => r.rss?.now, fmt: fmtBytes },
  { key: 'rssPeak', label: 'Peak memory', value: (r) => r.rss?.peak, fmt: fmtBytes },
];
const SORT_KEY = 'procgraph.usage.sort';
const HIDE_KEY = 'procgraph.usage.hideFinished';
let sort = { col: 'rss', dir: 'desc' };
let hideFinished = false;
try {
  const saved = JSON.parse(localStorage.getItem(SORT_KEY));
  if (COLUMNS.some((c) => c.key === saved?.col) && ['asc', 'desc'].includes(saved.dir)) sort = saved;
  hideFinished = localStorage.getItem(HIDE_KEY) === '1';
} catch {}

/** Orders legend rows by the chosen column, keeping missing values last in either direction. */
function compareRows(a, b) {
  const col = COLUMNS.find((c) => c.key === sort.col);
  const va = col.value(a) ?? null;
  const vb = col.value(b) ?? null;
  if (va === null || vb === null) return va === vb ? a.t.name.localeCompare(b.t.name) : va === null ? 1 : -1;
  const d = typeof va === 'string' ? va.localeCompare(vb) : va - vb;
  return (sort.dir === 'asc' ? d : -d) || a.t.name.localeCompare(b.t.name);
}

/**
 * Renders the Resources pane.
 * `tasks`: [{ name, color, finished, samples: ({cpu, rss}|null)[] }] aligned with `history.times`.
 * `total`: whether to add a Total line and a legend (the all-tasks view).
 * `markers`: [{ t, label, fail? }] moments to mark on both charts.
 */
export function drawUsage(pane, opts) {
  const top = pane.scrollTop;
  const tableTop = pane.querySelector('.usage-table')?.scrollTop ?? 0;
  render(pane, opts);
  pane.scrollTop = top;
  const table = pane.querySelector('.usage-table');
  if (table) table.scrollTop = tableTop;
}

function render(pane, opts) {
  const { history, tasks, total, markers, onSelect } = opts;
  pane.textContent = '';
  pane.classList.remove('split');
  const { times } = history;
  const many = total && tasks.length > 1;
  if (many) {
    const toggle = div('seg');
    toggle.setAttribute('role', 'group');
    toggle.setAttribute('aria-label', 'Chart style');
    for (const [value, text] of [['stacked', 'Stacked'], ['lines', 'Lines']]) {
      const b = document.createElement('button');
      b.type = 'button';
      b.textContent = text;
      b.setAttribute('aria-pressed', String(mode === value));
      b.addEventListener('click', () => {
        mode = value;
        try { localStorage.setItem(MODE_KEY, value); } catch {}
        drawUsage(pane, opts);
      });
      toggle.append(b);
    }
    pane.append(toggle);
  }
  if (times.length < 2 || !tasks.length) {
    pane.append(div('usage-empty', times.length < 2 ? 'Collecting samples…' : 'No running processes to measure.'));
    return;
  }
  const stacked = many && mode === 'stacked';
  const sum = (key) => times.map((_, i) => {
    let any = false;
    let acc = 0;
    for (const t of tasks) if (t.samples[i]) { any = true; acc += t.samples[i][key]; }
    return any ? acc : null;
  });
  const series = (key) => tasks.map((t) => ({ name: t.name, color: t.color, values: t.samples.map((u) => (u ? u[key] : null)) }));
  const charts = [];
  for (const [key, title, fmt] of [['cpu', 'CPU', fmtCpu], ['rss', 'Memory (RSS)', fmtBytes]]) {
    const data = series(key);
    const totals = many ? sum(key) : null;
    if (many && !stacked) data.unshift({ name: 'Total', color: 'var(--text)', values: totals, dashed: true });
    const card = div('usage-card');
    pane.append(card);
    const head = div('usage-head');
    head.append(div('usage-title', title));
    const st = stats(totals ?? data[0].values);
    if (st) {
      const what = total && tasks.length > 1 ? 'total ' : '';
      const of = key === 'cpu' && history.cores ? ` · max ${fmtCpu(history.cores * 100)} (${history.cores} cores)` : '';
      head.append(div('usage-stats', `${what}now ${st.now === null ? '—' : fmt(st.now)} · peak ${fmt(st.peak)} · avg ${fmt(st.avg)}${of}`));
    }
    card.append(head);
    const c = chart(card, { kind: key, times, intervalMs: history.interval_ms, series: data, hover: hovers[key], stacked, total: totals, markers });
    card.append(c.plot);
    charts.push(c);
    c.show();
  }
  if (!total) {
    pane.append(div('usage-note', 'CPU is a percentage of one core (100% = one core fully busy), summed over the task and every process it started.'));
    return;
  }

  const rows = tasks
    .map((t) => ({ t, cpu: stats(t.samples.map((u) => u && u.cpu)), rss: stats(t.samples.map((u) => u && u.rss)) }))
    .sort(compareRows);
  const shown = hideFinished ? rows.filter((r) => !r.t.finished) : rows;
  const redraw = () => drawUsage(pane, opts);

  const tools = div('usage-tools');
  const hide = document.createElement('label');
  hide.className = 'toggle';
  const box = document.createElement('input');
  box.type = 'checkbox';
  box.checked = hideFinished;
  box.addEventListener('change', () => {
    hideFinished = box.checked;
    try { localStorage.setItem(HIDE_KEY, hideFinished ? '1' : ''); } catch {}
    redraw();
  });
  hide.append(box, 'Hide finished tasks');
  tools.append(hide);
  const finished = rows.length - rows.filter((r) => !r.t.finished).length;
  if (finished) tools.append(div('usage-count', hideFinished ? `${finished} hidden` : `${finished} finished`));
  pane.append(tools);

  const legend = document.createElement('table');
  legend.className = 'usage-legend';
  const head = document.createElement('tr');
  for (const col of COLUMNS) {
    const th = document.createElement('th');
    const active = sort.col === col.key;
    if (active) th.setAttribute('aria-sort', sort.dir === 'asc' ? 'ascending' : 'descending');
    const b = document.createElement('button');
    b.type = 'button';
    b.className = active ? 'sort active' : 'sort';
    b.textContent = col.label;
    if (active) b.append(document.createElement('span'));
    b.addEventListener('click', () => {
      sort = active
        ? { col: col.key, dir: sort.dir === 'asc' ? 'desc' : 'asc' }
        : { col: col.key, dir: col.key === 'name' ? 'asc' : 'desc' };
      try { localStorage.setItem(SORT_KEY, JSON.stringify(sort)); } catch {}
      redraw();
    });
    th.append(b);
    head.append(th);
  }
  legend.createTHead().append(head);
  const body = document.createElement('tbody');
  const setFocus = (name) => {
    focused = name;
    for (const c of charts) for (const [n, p] of c.paths) p.classList.toggle('dim', name !== null && n !== name && n !== 'Total');
  };
  for (const r of shown) {
    const { t } = r;
    const tr = document.createElement('tr');
    if (t.finished) tr.className = 'finished';
    const name = document.createElement('td');
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'link';
    const sw = div('sw');
    sw.style.background = t.color;
    btn.append(sw, t.name);
    btn.addEventListener('click', () => onSelect(t.name));
    name.append(btn);
    tr.append(name);
    for (const col of COLUMNS.slice(1)) {
      const td = document.createElement('td');
      const v = col.value(r);
      td.textContent = v === null || v === undefined ? '—' : col.fmt(v);
      tr.append(td);
    }
    tr.addEventListener('pointerenter', () => setFocus(t.name));
    tr.addEventListener('pointerleave', () => setFocus(null));
    body.append(tr);
  }
  if (!shown.length) {
    const tr = document.createElement('tr');
    const td = document.createElement('td');
    td.colSpan = COLUMNS.length;
    td.className = 'usage-none';
    td.textContent = 'No running tasks.';
    tr.append(td);
    body.append(tr);
  }
  legend.append(body);
  const scroller = div('usage-table');
  scroller.append(legend);
  pane.append(scroller);
  // Fixed charts above a table that scrolls on its own, so hovering rows keeps their bands in view.
  pane.classList.add('split');
  if (focused && tasks.some((t) => t.name === focused)) setFocus(focused);
  pane.append(div('usage-note', `CPU is a percentage of one core (100% = one core fully busy), summed over each task and every process it started. Hover a row to pick out its ${stacked ? 'bands' : 'lines'}.`));
}
