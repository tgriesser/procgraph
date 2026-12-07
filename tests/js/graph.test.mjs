import { test } from 'node:test';
import assert from 'node:assert/strict';
import { El, installDom } from './fake-dom.mjs';

installDom();
const { drawGraph } = await import('../../src/ui/web/assets/graph.js');

const task = (id, name, deps, extra = {}) => ({ id, name, deps, kind: 'oneshot', watch: null, skip: null, autostart: true, ...extra });
const PLAN = {
  tasks: [
    task(0, 'app', []),
    task(1, 'database', [], { kind: 'service', watch: { paths: ['src'] } }),
    task(2, 'migrate', [1], { skip: 'CI is not set' }),
    task(3, 'lint', [0], { autostart: false }),
  ],
  layers: [[0, 1], [2, 3]],
};

const nodes = (svg) => new Map(svg.querySelectorAll('g.node').map((g) => [Number(g.getAttribute('data-id')), g]));
const at = (g) => g.getAttribute('transform').match(/[\d.]+/g).map(Number);
const sub = (g) => g.querySelector('text.sub').textContent;
const bar = (g) => g.querySelector('rect.bar').className;

test('lays tasks out in layers, ordered to follow their dependencies', () => {
  const svg = new El('svg');
  drawGraph(svg, PLAN);
  assert.ok(svg.classList.contains('dag'));
  // Boxes fit the longest name ("database"), and there's one column per layer.
  const w = 8 * 7.4 + 44;
  const width = 16 + 2 * (w + 70) - 70;
  assert.equal(svg.getAttribute('width'), String(width));
  assert.equal(svg.getAttribute('height'), String(34 + 2 * 58));
  assert.equal(svg.getAttribute('viewBox'), `0 0 ${width} ${34 + 2 * 58}`);
  assert.deepEqual(svg.querySelectorAll('text.layer').map((t) => t.textContent), ['Layer 0', 'Layer 1']);

  const g = nodes(svg);
  assert.deepEqual(at(g.get(0)), [8, 34]);
  assert.deepEqual(at(g.get(1)), [8, 92]);
  // lint's dependency is above migrate's, so lint moves up to cut the crossing.
  assert.equal(at(g.get(3))[1], 34);
  assert.equal(at(g.get(2))[1], 92);
  assert.equal(at(g.get(2))[0], at(g.get(3))[0]);
  assert.equal(svg.querySelectorAll('path.edge').length, 2);
  assert.equal(svg.querySelectorAll('path.hot').length, 0);
});

test('describes each task when there are no states', () => {
  const svg = new El('svg');
  drawGraph(svg, PLAN);
  const g = nodes(svg);
  assert.deepEqual([0, 1, 2, 3].map((id) => sub(g.get(id))), [
    'oneshot',
    'service · watch',
    'oneshot · skipped',
    'oneshot · on demand',
  ]);
  assert.deepEqual([0, 1, 2, 3].map((id) => bar(g.get(id))), ['bar st-oneshot', 'bar st-service', 'bar st-skipped', 'bar st-oneshot']);
  assert.equal(g.get(0).querySelector('text').textContent, 'app');
});

test('shows states, the selection, and reports clicks', () => {
  const svg = new El('svg');
  const clicked = [];
  const states = ['ready', 'running', null, 'idle'];
  const opts = { state: (id) => states[id], label: (s) => s.toUpperCase(), selected: 1, onSelect: (id) => clicked.push(id) };
  drawGraph(svg, PLAN, opts);
  const g = nodes(svg);
  assert.equal(sub(g.get(0)), 'READY');
  assert.equal(sub(g.get(1)), 'RUNNING · service · watch');
  assert.equal(sub(g.get(2)), 'oneshot · skipped');
  assert.equal(bar(g.get(1)), 'bar st-running');
  assert.equal(g.get(1).className, 'node sel');
  assert.equal(g.get(0).className, 'node');
  assert.equal(svg.querySelectorAll('path.hot').length, 1, "the edge into the selection's dependent");

  g.get(3).fire('click');
  assert.deepEqual(clicked, [3]);

  // Redrawing replaces the previous drawing; without onSelect nodes aren't clickable.
  const count = svg.children.length;
  drawGraph(svg, PLAN);
  assert.equal(svg.children.length, count);
  assert.deepEqual(nodes(svg).get(3).listeners, {});
});
