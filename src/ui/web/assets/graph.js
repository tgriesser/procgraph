// Layered dependency-graph rendering shared by the dashboard and the editor's preview.

const NS = 'http://www.w3.org/2000/svg';

function svg(tag, attrs = {}, ...children) {
  const node = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else node.setAttribute(k, v);
  }
  for (const c of children) node.append(c);
  return node;
}

function layout(plan) {
  const pos = new Map();
  const order = plan.layers.map((l) => l.slice());
  // One barycenter pass to reduce edge crossings.
  for (let n = 1; n < order.length; n++) {
    const prevIndex = new Map(order[n - 1].map((id, i) => [id, i]));
    const score = (id) => {
      const ds = plan.tasks[id].deps.filter((d) => prevIndex.has(d));
      return ds.length ? ds.reduce((a, d) => a + prevIndex.get(d), 0) / ds.length : Infinity;
    };
    order[n].sort((a, b) => score(a) - score(b));
  }
  const longest = Math.max(...plan.tasks.map((t) => t.name.length), 8);
  const w = Math.min(260, longest * 7.4 + 44);
  const h = 44;
  const gapX = 70;
  const gapY = 14;
  const top = 34;
  order.forEach((layer, n) => {
    layer.forEach((id, i) => pos.set(id, { x: 8 + n * (w + gapX), y: top + i * (h + gapY) }));
  });
  const width = 16 + order.length * (w + gapX) - gapX;
  const height = top + Math.max(0, ...order.map((l) => l.length)) * (h + gapY);
  return { pos, w, h, gapX, width, height, order };
}

/**
 * Draws `plan` into the `<svg>` element `target`.
 * - `state(id)`: a task state for the status bar and subtitle, or null to describe the task.
 * - `selected`: highlighted task id; `onSelect(id)` is called when a node is clicked.
 */
export function drawGraph(target, plan, { state = () => null, label = (s) => s, selected = null, onSelect } = {}) {
  target.textContent = '';
  target.classList.add('dag');
  const L = layout(plan);
  target.setAttribute('width', L.width);
  target.setAttribute('height', L.height);
  target.setAttribute('viewBox', `0 0 ${L.width} ${L.height}`);
  L.order.forEach((_, n) => {
    target.append(svg('text', { class: 'layer', x: 8 + n * (L.w + L.gapX), y: 16 }, `Layer ${n}`));
  });
  for (const t of plan.tasks) {
    const b = L.pos.get(t.id);
    for (const d of t.deps) {
      const a = L.pos.get(d);
      const x1 = a.x + L.w, y1 = a.y + L.h / 2, x2 = b.x, y2 = b.y + L.h / 2;
      const dx = Math.max(24, (x2 - x1) / 2);
      const hot = selected === t.id || selected === d;
      target.append(svg('path', { class: `edge${hot ? ' hot' : ''}`, d: `M${x1},${y1} C${x1 + dx},${y1} ${x2 - dx},${y2} ${x2},${y2}` }));
    }
  }
  for (const t of plan.tasks) {
    const p = L.pos.get(t.id);
    const st = state(t.id);
    const notes = [t.kind === 'service' ? 'service' : 'oneshot'];
    if (t.watch) notes.push('watch');
    if (t.skip) notes.push('skipped');
    else if (!t.autostart) notes.push('on demand');
    const sub = st ? `${label(st)}${t.kind === 'service' ? ' · service' : ''}${t.watch ? ' · watch' : ''}` : notes.join(' · ');
    const attrs = { class: `node${selected === t.id ? ' sel' : ''}`, transform: `translate(${p.x},${p.y})`, 'data-id': t.id };
    if (onSelect) attrs.onclick = () => onSelect(t.id);
    target.append(
      svg(
        'g',
        attrs,
        svg('rect', { class: 'box', width: L.w, height: L.h, rx: 8 }),
        svg('rect', { class: `bar st-${st ?? (t.skip ? 'skipped' : t.kind === 'service' ? 'service' : 'oneshot')}`, x: 0, y: 0, width: 4, height: L.h, rx: 2 }),
        svg('text', { x: 14, y: 19 }, t.name),
        svg('text', { class: 'sub', x: 14, y: 34 }, sub),
      ),
    );
  }
}
