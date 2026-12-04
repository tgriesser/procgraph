/**
 * URL <-> view state for the dashboard and the config editor. Parsing is lenient (legacy
 * `#name` hashes, unknown paths); callers render what `parse*` returns and then `navigate`
 * with `replace` to the `format*` of it, so every URL settles on one canonical form.
 */

export const TABS = ['logs', 'details', 'graph', 'resources'];
export const SECTIONS = ['settings', 'tasks', 'targets', 'profiles'];

function segments(pathname) {
  try {
    return pathname.split('/').filter(Boolean).map(decodeURIComponent);
  } catch {
    return null;
  }
}

function hashParts(hash) {
  try {
    return decodeURIComponent(hash.slice(1)).split('/');
  } catch {
    return [];
  }
}

const join = (...parts) => `/${parts.filter((p) => p != null).map(encodeURIComponent).join('/')}`;

/** `{ task: name | null, tab }`: `/`, `/<tab>`, `/tasks/<name>`, `/tasks/<name>/<tab>`. */
export function parseDashboard({ pathname, hash = '' }) {
  const seg = segments(pathname) ?? [];
  const tab = (t) => (TABS.includes(t) ? t : 'logs');
  if (seg[0] === 'tasks' && seg[1]) return { task: seg[1], tab: tab(seg[2]) };
  if (seg.length === 0 && hash.length > 1) return { task: hashParts(hash)[0] || null, tab: 'logs' };
  return { task: null, tab: tab(seg[0]) };
}

export function formatDashboard({ task, tab }) {
  const t = tab === 'logs' ? null : tab;
  return task == null ? join(t) : join('tasks', task, t);
}

/** `{ section, key, view }`: `/edit`, `/edit/<section>`, `/edit/<section>/<key>`, `?view=yaml`. */
export function parseEditor({ pathname, search = '', hash = '' }) {
  const seg = segments(pathname) ?? [];
  let [section, key] = seg.slice(1);
  if (!section && hash.length > 1) [section, key] = hashParts(hash);
  const view = new URLSearchParams(search).get('view') === 'yaml' ? 'yaml' : 'form';
  if (!SECTIONS.includes(section)) return { section: null, key: null, view };
  return { section, key: section === 'settings' ? null : key || null, view };
}

export function formatEditor({ section, key, view }) {
  return join('edit', section, section === 'settings' ? null : key) + (view === 'yaml' ? '?view=yaml' : '');
}

/** Records `url` in the session history; a no-op when it's already the current URL. */
export function navigate(url, { replace = false } = {}) {
  if (url === location.pathname + location.search + location.hash) return;
  history[replace ? 'replaceState' : 'pushState'](null, '', url);
}
