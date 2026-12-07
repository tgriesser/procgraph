// The modal a page shows while it can't reach procgraph, like DevTools' "connection closed".

const GRACE_MS = 1000;

/** Whether the server answers `path`: 'ok', 'locked' (it rejects our token) or 'lost'. */
export async function probe(path) {
  try {
    const res = await fetch(path, { method: 'HEAD' });
    return res.status === 401 ? 'locked' : 'ok';
  } catch {
    return 'lost';
  }
}

/**
 * `messages` maps each kind to `[title, text, button?]`, or to a function returning that when
 * the text changes. The button (default "Reconnect now") calls `onAction(kind)`. `set(kind)`
 * shows the overlay and `set(null)` hides it; "Keep viewing" or Escape dismisses it until the
 * kind changes.
 */
export function offlineOverlay(messages, onAction) {
  const el = (tag, attrs, text) => Object.assign(document.createElement(tag), attrs, text && { textContent: text });
  const title = el('h2', { id: 'offline-title' });
  const text = el('p', { id: 'offline-text' });
  const keep = el('button', { className: 'btn ghost', type: 'button', title: 'Close this and keep using the page as it is' }, 'Keep viewing');
  const action = el('button', { className: 'btn primary', type: 'button' });
  const dlg = el('dialog', { id: 'offline' });
  dlg.setAttribute('aria-labelledby', title.id);
  dlg.setAttribute('aria-describedby', text.id);
  const menu = el('menu');
  menu.append(keep, action);
  dlg.append(title, text, menu);
  document.body.append(dlg);

  let kind = null;
  let dismissed = null;
  let timer = 0;

  const render = () => {
    timer = 0;
    if (!kind || kind === dismissed) return;
    const m = messages[kind];
    const [t, body, button = 'Reconnect now'] = typeof m === 'function' ? m() : m;
    dlg.dataset.kind = kind;
    title.textContent = t;
    text.textContent = body;
    action.textContent = button;
    if (!dlg.open) dlg.showModal();
  };
  const dismiss = () => {
    dismissed = kind;
    dlg.close();
  };
  keep.addEventListener('click', dismiss);
  action.addEventListener('click', () => onAction(kind));
  // Escape closes a modal dialog by itself; count that as dismissing it.
  dlg.addEventListener('cancel', (e) => {
    e.preventDefault();
    dismiss();
  });

  return {
    get open() {
      return dlg.open;
    },
    /** `now` skips the grace period that keeps a brief blip (e.g. waking from sleep) from flashing it. */
    set(next, { now = false } = {}) {
      kind = next;
      if (!kind) {
        clearTimeout(timer);
        timer = 0;
        dismissed = null;
        if (dlg.open) dlg.close();
      } else if (dlg.open || now) render();
      else if (!timer) timer = setTimeout(render, GRACE_MS);
    },
  };
}
