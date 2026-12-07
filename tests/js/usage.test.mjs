import { test } from 'node:test';
import assert from 'node:assert/strict';
import { El, installDom } from './fake-dom.mjs';

const storage = installDom();
const { drawUsage, fmtBytes, fmtCpu } = await import('../../src/ui/web/assets/usage.js');

const MB = 1 << 20;
const GB = 1 << 30;
const texts = (root, sel) => root.querySelectorAll(sel).map((n) => n.textContent);
const history = (times) => ({ times, interval_ms: 1000, cores: 4 });
const samples = (cpu, rss) => cpu.map((c, i) => (c === null ? null : { cpu: c, rss: rss[i] * MB }));

test('fmtCpu keeps a decimal only for small non-zero values', () => {
  assert.equal(fmtCpu(0), '0%');
  assert.equal(fmtCpu(0.04), '0.0%');
  assert.equal(fmtCpu(0.25), '0.3%');
  assert.equal(fmtCpu(9.94), '9.9%');
  assert.equal(fmtCpu(10), '10%');
  assert.equal(fmtCpu(12.5), '13%');
  assert.equal(fmtCpu(1600), '1600%');
});

test('fmtBytes picks K, M or G', () => {
  assert.equal(fmtBytes(0), '0');
  assert.equal(fmtBytes(511), '0K');
  assert.equal(fmtBytes(512), '1K');
  assert.equal(fmtBytes(999 * 1024), '999K');
  assert.equal(fmtBytes(MB - 1024), '1M');
  assert.equal(fmtBytes(MB), '1M');
  assert.equal(fmtBytes(1.5 * MB), '2M');
  assert.equal(fmtBytes(900 * MB), '900M');
  assert.equal(fmtBytes(999 * MB), '999M');
  assert.equal(fmtBytes(GB - 1), '1.0G');
  assert.equal(fmtBytes(GB), '1.0G');
  assert.equal(fmtBytes(9.9 * GB), '9.9G');
  assert.equal(fmtBytes(10 * GB - 1), '10G');
  assert.equal(fmtBytes(1.25 * GB), '1.3G');
  assert.equal(fmtBytes(10 * GB), '10G');
  assert.equal(fmtBytes(1536 * GB), '1536G');
});

test('placeholders until there is something to chart', () => {
  const pane = new El('div');
  const one = [{ name: 'api', color: 'red', samples: samples([1], [1]) }];
  drawUsage(pane, { history: history([0]), tasks: one, total: false });
  assert.equal(pane.textContent, 'Collecting samples…');
  drawUsage(pane, { history: history([0, 1000]), tasks: [], total: true });
  assert.equal(pane.textContent, 'No running processes to measure.');
});

test('one task: a filled line per chart with its stats and axes', () => {
  const pane = new El('div');
  const api = { name: 'api', color: 'red', samples: samples([null, 50, 100, 12], [0, 100, 120, 140]) };
  drawUsage(pane, { history: history([0, 1000, 2000, 3000]), tasks: [api], total: false });

  assert.deepEqual(texts(pane, '.usage-title'), ['CPU', 'Memory (RSS)']);
  assert.deepEqual(texts(pane, '.usage-stats'), [
    'now 12% · peak 100% · avg 54% · max 400% (4 cores)',
    'now 140M · peak 140M · avg 120M',
  ]);
  const [cpu, mem] = pane.querySelectorAll('.usage-card');
  // The time axis always spans at least a minute.
  const times = ['now', '-10s', '-20s', '-30s', '-40s', '-50s', '-1m'];
  assert.deepEqual(texts(cpu, 'text.tick'), ['0%', '25%', '50%', '75%', '100%', ...times]);
  assert.deepEqual(texts(mem, 'text.tick'), ['0', '50M', '100M', '150M', ...times]);
  assert.equal(cpu.querySelectorAll('path.area').length, 1);
  assert.match(cpu.querySelector('path.line').getAttribute('d'), /^M[\d.,]+L[\d.,]+L[\d.,]+$/);
  assert.equal(pane.querySelector('.seg'), null);
  assert.equal(pane.querySelector('table'), null);
  assert.match(pane.querySelector('.usage-note').textContent, /summed over the task and/);
});

test('a sampling gap splits the line and its area', () => {
  const pane = new El('div');
  const api = { name: 'api', color: 'red', samples: samples([1, 2, 3, 4], [1, 1, 1, 1]) };
  drawUsage(pane, { history: history([0, 1000, 10_000, 11_000]), tasks: [api], total: false });
  const card = pane.querySelector('.usage-card');
  assert.equal(card.querySelector('path.line').getAttribute('d').match(/M/g).length, 2);
  assert.equal(card.querySelector('path.area').getAttribute('d').match(/Z/g).length, 2);
});

const TIMES = [0, 1000, 2000, 3000];
function allTasks(selected = []) {
  return {
    history: history(TIMES),
    tasks: [
      { name: 'api', color: 'red', samples: samples([10, 20, 30, 40], [300, 300, 300, 300]) },
      { name: 'seed', color: 'blue', finished: true, samples: samples([5, 5, null, null], [10, 10, 0, 0]) },
      { name: 'web', color: 'green', samples: samples([1, 1, 1, 1], [50, 50, 50, 50]) },
    ],
    total: true,
    markers: [
      { t: -55_000, label: 'Failed', fail: true },
      { t: 2900, label: 'Ready' },
      { t: 3000, label: 'All finished' },
      { t: -100_000, label: 'too early' },
    ],
    onSelect: (name) => selected.push(name),
  };
}
const rowNames = (pane) => pane.querySelector('tbody').children.map((tr) => tr.children[0].textContent);

test('all tasks: stacked bands with totals, markers and a legend', () => {
  const selected = [];
  const pane = new El('div');
  drawUsage(pane, allTasks(selected));

  const seg = pane.querySelectorAll('.seg button');
  assert.deepEqual(seg.map((b) => [b.textContent, b.getAttribute('aria-pressed')]), [['Stacked', 'true'], ['Lines', 'false']]);
  assert.equal(texts(pane, '.usage-stats')[0], 'total now 41% · peak 41% · avg 29% · max 400% (4 cores)');
  const cpu = pane.querySelector('.usage-card');
  assert.equal(cpu.querySelectorAll('g.band').length, 3);
  assert.equal(cpu.querySelectorAll('path.line').length, 0);
  // seed's band has closed up by the last sample, so it gets no label at the right edge.
  assert.ok(texts(cpu, '.end-label').includes('api'));
  assert.ok(!texts(cpu, '.end-label').includes('seed'));

  // Markers outside the window are dropped; of two close together only the later keeps a label.
  assert.equal(cpu.querySelectorAll('line.marker').length, 3);
  assert.equal(cpu.querySelectorAll('line.fail').length, 1);
  assert.deepEqual(texts(cpu, '.marker-label'), ['Failed', 'All finished']);

  assert.ok(pane.classList.contains('split'));
  assert.equal(pane.querySelector('.usage-count').textContent, '1 finished');
  assert.deepEqual(rowNames(pane), ['api', 'web', 'seed'], 'by current memory, missing values last');
  const seedRow = pane.querySelector('tbody').children[2];
  assert.equal(seedRow.className, 'finished');
  assert.deepEqual(seedRow.children.slice(1).map((td) => td.textContent), ['—', '5.0%', '—', '10M']);

  pane.querySelector('tbody').children[1].querySelector('button').fire('click');
  assert.deepEqual(selected, ['web']);
  assert.match(pane.querySelector('.usage-note').textContent, /pick out its bands/);
});

test('all tasks: hovering a row picks out its bands, and survives a redraw', () => {
  const pane = new El('div');
  const opts = allTasks();
  drawUsage(pane, opts);
  const dimmed = () => pane.querySelectorAll('g.band').filter((g) => g.classList.contains('dim')).length;
  pane.querySelector('tbody').children[0].fire('pointerenter');
  assert.equal(dimmed(), 4, 'the other two tasks, on both charts');
  drawUsage(pane, opts);
  assert.equal(dimmed(), 4);
  pane.querySelector('tbody').children[0].fire('pointerleave');
  assert.equal(dimmed(), 0);
});

test('all tasks: the tooltip lists the total and each task at the hovered sample', () => {
  const pane = new El('div');
  const opts = allTasks();
  drawUsage(pane, opts);
  const card = () => pane.querySelector('.usage-card');
  const hit = card().querySelector('rect.hit');
  const right = Number(hit.getAttribute('x')) + Number(hit.getAttribute('width'));
  const bottom = Number(hit.getAttribute('y')) + Number(hit.getAttribute('height'));
  hit.fire('pointermove', { clientX: right, clientY: bottom - 1 });

  const tip = card().querySelector('.tip');
  assert.equal(tip.hidden, false);
  assert.deepEqual(texts(tip, '.tip-name'), ['Total', 'api', 'web']);
  assert.deepEqual(texts(tip, '.tip-val'), ['41%', '40%', '1.0%']);
  // The pointer is over the bottom band, the busiest task's.
  assert.deepEqual(texts(tip, '.tip-row.on'), ['api40%']);
  assert.equal(card().querySelector('line.cross').getAttribute('visibility'), 'visible');

  drawUsage(pane, opts);
  assert.equal(card().querySelector('.tip').hidden, false, 'the hover is redrawn with fresh data');
  card().querySelector('rect.hit').fire('pointerleave');
  assert.equal(card().querySelector('.tip').hidden, true);
  assert.equal(card().querySelector('line.cross').getAttribute('visibility'), 'hidden');
});

test('all tasks: sorting, hiding finished tasks and the chart style are remembered', () => {
  const pane = new El('div');
  drawUsage(pane, allTasks());
  const header = (label) => pane.querySelectorAll('button.sort').find((b) => b.textContent === label);

  header('Task').fire('click');
  assert.deepEqual(rowNames(pane), ['api', 'seed', 'web']);
  assert.equal(header('Task').parent.getAttribute('aria-sort'), 'ascending');
  header('Task').fire('click');
  assert.deepEqual(rowNames(pane), ['web', 'seed', 'api']);
  assert.equal(storage.get('procgraph.usage.sort'), '{"col":"name","dir":"desc"}');
  header('Peak CPU').fire('click');
  assert.deepEqual(rowNames(pane), ['api', 'seed', 'web']);
  header('Memory').fire('click');

  const box = pane.querySelector('input');
  box.checked = true;
  box.fire('change');
  assert.deepEqual(rowNames(pane), ['api', 'web']);
  assert.equal(pane.querySelector('.usage-count').textContent, '1 hidden');
  assert.equal(storage.get('procgraph.usage.hideFinished'), '1');

  const onlySeed = { ...allTasks(), tasks: allTasks().tasks.filter((t) => t.finished) };
  drawUsage(pane, onlySeed);
  assert.equal(pane.querySelector('.usage-none').textContent, 'No running tasks.');
  pane.querySelector('input').checked = false;
  pane.querySelector('input').fire('change');
  assert.deepEqual(rowNames(pane), ['seed']);

  drawUsage(pane, allTasks());
  pane.querySelectorAll('.seg button')[1].fire('click');
  assert.equal(storage.get('procgraph.usage.mode'), 'lines');
  const cpu = pane.querySelector('.usage-card');
  assert.equal(cpu.querySelectorAll('g.band').length, 0);
  assert.deepEqual(texts(cpu, '.end-label'), ['Total', 'api', 'web']);
  assert.equal(cpu.querySelectorAll('path.dashed').length, 1, 'a dashed Total line');
  assert.equal(cpu.querySelectorAll('path.line').length, 4);
  assert.match(pane.querySelector('.usage-note').textContent, /pick out its lines/);
  pane.querySelectorAll('.seg button')[0].fire('click');
  assert.equal(storage.get('procgraph.usage.mode'), 'stacked');
});

test('redraws keep the pane and table scrolled where they were', () => {
  const pane = new El('div');
  drawUsage(pane, allTasks());
  pane.scrollTop = 40;
  pane.querySelector('.usage-table').scrollTop = 12;
  drawUsage(pane, allTasks());
  assert.equal(pane.scrollTop, 40);
  assert.equal(pane.querySelector('.usage-table').scrollTop, 12);
});
