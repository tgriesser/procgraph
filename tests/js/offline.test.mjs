import { test, mock } from 'node:test';
import assert from 'node:assert/strict';

// Just enough DOM for offline.js: elements that hold children, attributes and listeners, and a
// <dialog> with showModal/close.
class Node {
  constructor(tag) {
    Object.assign(this, { tag, children: [], dataset: {}, attrs: {}, listeners: {}, open: false });
  }
  append(...c) { this.children.push(...c); }
  setAttribute(k, v) { this.attrs[k] = v; }
  addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); }
  fire(type) {
    const ev = { defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
    for (const fn of this.listeners[type] ?? []) fn(ev);
  }
  showModal() { this.open = true; }
  close() { this.open = false; }
}
globalThis.document = { createElement: (tag) => new Node(tag), body: new Node('body') };

const { offlineOverlay, probe } = await import('../../src/ui/web/assets/offline.js');

const MESSAGES = {
  lost: ['Lost', 'gone'],
  stopped: ['Stopped', 'ended'],
  moved: () => ['Moved', `now ${where}`, 'Open it'],
};
let where = 'a.yaml';

function setup() {
  const actions = [];
  const overlay = offlineOverlay(MESSAGES, (kind) => actions.push(kind));
  const dlg = document.body.children.at(-1);
  const [title, text, menu] = dlg.children;
  const [keep, action] = menu.children;
  return { overlay, dlg, title, text, keep, action, actions };
}

test('waits out a blip, and shows at once when asked', () => {
  mock.timers.enable({ apis: ['setTimeout'] });
  try {
    const { overlay, dlg, title } = setup();
    overlay.set('lost');
    assert.equal(dlg.open, false);
    overlay.set(null);
    mock.timers.tick(2000);
    assert.equal(dlg.open, false, 'reconnected within the grace period');

    overlay.set('lost');
    mock.timers.tick(1000);
    assert.equal(dlg.open, true);
    assert.equal(title.textContent, 'Lost');

    overlay.set(null);
    assert.equal(dlg.open, false);
    overlay.set('stopped', { now: true });
    assert.equal(dlg.open, true);
    assert.equal(dlg.dataset.kind, 'stopped');
  } finally {
    mock.timers.reset();
  }
});

test('dismissing holds until the kind changes, and resets on reconnect', () => {
  const { overlay, dlg, keep } = setup();
  overlay.set('stopped', { now: true });
  keep.fire('click');
  assert.equal(dlg.open, false);
  overlay.set('stopped', { now: true });
  assert.equal(dlg.open, false, 'same kind stays dismissed');
  overlay.set('lost', { now: true });
  assert.equal(dlg.open, true, 'a new kind shows again');

  // Escape (the dialog's cancel event) dismisses too, without the browser closing it for us.
  let prevented = false;
  dlg.listeners.cancel[0]({ preventDefault: () => (prevented = true) });
  assert.ok(prevented);
  assert.equal(dlg.open, false);

  overlay.set(null);
  overlay.set('lost', { now: true });
  assert.equal(dlg.open, true, 'a fresh outage shows even if the last one was dismissed');
});

test('messages can be computed, with their own button', () => {
  const { overlay, text, action, actions } = setup();
  where = 'b.yaml';
  overlay.set('moved', { now: true });
  assert.equal(text.textContent, 'now b.yaml');
  assert.equal(action.textContent, 'Open it');
  action.fire('click');
  assert.deepEqual(actions, ['moved']);
  overlay.set('lost', { now: true });
  assert.equal(action.textContent, 'Reconnect now');
});

test('probe tells a rejected token from an unreachable server', async () => {
  const reply = (r) => mock.method(globalThis, 'fetch', async () => r);
  reply({ status: 200 });
  assert.equal(await probe('/api/config'), 'ok');
  reply({ status: 401 });
  assert.equal(await probe('/api/config'), 'locked');
  mock.method(globalThis, 'fetch', async () => { throw new TypeError('Failed to fetch'); });
  assert.equal(await probe('/api/config'), 'lost');
  mock.restoreAll();
});
