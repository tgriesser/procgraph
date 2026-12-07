import { ConfigDoc, envValue } from '/config-doc.js';
import { drawGraph } from '/graph.js';
import { yamlTokens } from '/highlight.js';
import { offlineOverlay, probe } from '/offline.js';
import { formatEditor, navigate, parseEditor } from '/router.js';
import {
  DURATION,
  GLOBAL_FIELDS,
  PROFILE_FIELDS,
  SETTINGS_FIELDS,
  TARGET_FIELDS,
  TASK_FIELDS,
  WHEN_CONDITIONS,
} from '/schema.js';

const $ = (sel) => document.querySelector(sel);
const LINE = 20;

const state = {
  file: null,
  /** The path procgraph is editing now, when it isn't the one this page loaded. */
  movedTo: null,
  doc: null,
  /** The text as last loaded from or written to disk. */
  saved: '',
  version: '',
  view: 'form',
  sel: { section: 'tasks', key: null },
  filter: '',
  check: null,
  checkSeq: 0,
  target: '',
  profile: '',
};

// ---------- small helpers ----------

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === 'class') node.className = v;
    else if (k === 'value') node.value = v;
    else if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null && v !== false) node.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) if (c !== null && c !== undefined && c !== false) node.append(c);
  return node;
}

/** Renders `code` spans in help text without using innerHTML. */
function md(text) {
  return String(text)
    .split('`')
    .map((part, i) => (i % 2 ? el('code', {}, part) : part));
}

const toList = (v) => (v == null ? [] : Array.isArray(v) ? v.map(String) : [String(v)]);
const entries = (o) => (o && typeof o === 'object' && !Array.isArray(o) ? Object.entries(o) : []);
const dirty = () => state.doc.text !== state.saved;

async function api(path, opts = {}) {
  const res = await fetch(path, { headers: { 'content-type': 'application/json' }, ...opts });
  const body = await res.json().catch(() => ({}));
  if (res.status === 401) throw Object.assign(new Error('procgraph was restarted; open the link it printed in the terminal, then try again'), { status: 401, body });
  if (!res.ok) throw Object.assign(new Error(body.error ?? `${res.status} ${res.statusText}`), { status: res.status, body });
  return body;
}

let toastTimer;
function toast(text, error = false) {
  const t = $('#toast');
  t.textContent = text;
  t.style.borderColor = error ? 'var(--fail)' : '';
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), error ? 7000 : 3500);
}

/** A modal with buttons; resolves to the chosen button's value ('' when dismissed). */
function ask(title, body, buttons) {
  const d = $('#dialog');
  $('#dialog-title').textContent = title;
  $('#dialog-body').replaceChildren(...[body].flat());
  $('#dialog-buttons').replaceChildren(
    ...buttons.map(([value, label, cls]) => el('button', { class: `btn ${cls ?? ''}`, value }, label)),
  );
  d.returnValue = '';
  d.showModal();
  return new Promise((resolve) => d.addEventListener('close', () => resolve(d.returnValue), { once: true }));
}

/** Runs a document edit, reporting failures, then refreshes everything that depends on the text. */
function apply(fn, { form = false } = {}) {
  try {
    fn(state.doc);
  } catch (e) {
    toast(e.message, true);
    form = true;
  }
  changed({ form });
}

function changed({ form = false } = {}) {
  renderHeader();
  renderNav();
  if (state.view === 'yaml') syncSource();
  else if (form) renderForm();
  scheduleCheck();
}

// ---------- names ----------

function matrixNames(key, task) {
  let combos = [{}];
  for (const [v, vals] of entries(task.matrix)) {
    combos = combos.flatMap((c) => toList(vals).map((x) => ({ ...c, [v]: x })));
    if (combos.length > 200) break;
  }
  return combos.map((c) =>
    task.name
      ? String(task.name).replace(/\$\{(\w+)\}|\$(\w+)/g, (_, a, b) => c[a ?? b] ?? '')
      : [key, ...Object.values(c)].join(':'),
  );
}

function taskNames() {
  const out = [];
  for (const [k, t] of entries(state.doc.data().tasks)) {
    out.push(k);
    if (t?.matrix) out.push(...matrixNames(k, t));
  }
  return out;
}

function refNames(kind) {
  const names = taskNames();
  return kind === 'targetable' ? [...names, ...Object.keys(state.doc.data().targets ?? {})] : names;
}

// ---------- problems ----------

function problems() {
  if (state.doc.syntaxErrors.length) return state.doc.syntaxErrors;
  return state.check?.errors ?? [];
}

const FIELD_HINTS = [
  [/\.depends_on|depends on itself/, 'depends_on'],
  [/retry\.before|retry/, 'retry'],
  [/ready_on/, 'ready_on'],
  [/fail_on/, 'fail_on'],
  [/watch glob|in watch/, 'watch'],
  [/env file/, 'env_file'],
  [/matrix/, 'matrix'],
  [/`name`|\.name/, 'name'],
  [/\bcwd\b/, 'cwd'],
  [/when|file_exists|env_set|env_unset/, 'when'],
  [/\benv\b/, 'env'],
  [/missing field `cmd`|\bcmd\b/, 'cmd'],
];

/** Where a problem belongs in the forms: `{ section, key, field, line }`. */
function locate(p) {
  if (p.line) {
    const path = state.doc.pathAt(p.line, p.column ?? 1);
    if (path.length >= 2 && ['tasks', 'targets', 'profiles'].includes(path[0])) {
      return { section: path[0], key: String(path[1]), field: path[2], line: p.line };
    }
    if (path[0] === 'settings' || path[0] === 'env' || path[0] === 'env_file') {
      return { section: 'settings', key: null, field: path[0] === 'settings' ? path[1] : path[0], line: p.line };
    }
    return { line: p.line };
  }
  const m = p.message ?? '';
  if (p.task) {
    const field = FIELD_HINTS.find(([re]) => re.test(m))?.[1];
    return { section: 'tasks', key: p.task, field, line: state.doc.lineOf(['tasks', p.task, field].filter(Boolean)) };
  }
  const target = /target `([^`]+)`/.exec(m) ?? /target `([^`]+)`/.exec(p.scope ?? '');
  if (target) return { section: 'targets', key: target[1], line: state.doc.lineOf(['targets', target[1]]) };
  const profile = /profile `([^`]+)`/.exec(m) ?? /profile `([^`]+)`/.exec(p.scope ?? '');
  if (profile) return { section: 'profiles', key: profile[1], line: state.doc.lineOf(['profiles', profile[1]]) };
  return {};
}

function problemsFor(section, key) {
  return problems().filter((p) => {
    const l = locate(p);
    return l.section === section && (l.key ?? null) === (key ?? null);
  });
}

function reveal(p) {
  const loc = locate(p);
  if (!state.doc.editable || !loc.section) {
    setView('yaml');
    if (loc.line) selectLine(loc.line);
    return;
  }
  if (state.view === 'yaml' && loc.line) return selectLine(loc.line);
  select(loc.section, loc.key, loc.field);
}

// ---------- header ----------

function renderHeader() {
  const f = state.file;
  const parts = f.path.split('/');
  $('#file-path').textContent = parts.length > 4 ? `…/${parts.slice(-3).join('/')}` : f.path;
  $('#file-path').title = f.path;
  $('#new-file').hidden = f.exists;
  $('#dirty').hidden = !dirty();
  $('#revert').disabled = !dirty() || !f.exists;
  $('#save').disabled = !dirty() && f.exists;
  $('#apply').hidden = !f.live;
  $('#dashboard').hidden = !f.live;
  document.title = `${dirty() ? '• ' : ''}${f.path.split('/').pop()} · procgraph`;
  renderValidity();
}

function renderValidity() {
  const v = $('#validity');
  const syntax = state.doc.syntaxErrors.length;
  const current = state.check && state.check.text === state.doc.text;
  let s, text;
  if (syntax) [s, text] = ['bad', `✗ YAML error`];
  else if (!current) [s, text] = ['pending', 'checking…'];
  else if (state.check.ok) [s, text] = ['ok', `✓ valid · ${state.check.tasks} task${state.check.tasks === 1 ? '' : 's'}`];
  else [s, text] = ['bad', `✗ ${state.check.errors.length} problem${state.check.errors.length === 1 ? '' : 's'}`];
  v.dataset.state = s;
  v.textContent = text;
  $('#apply').disabled = syntax > 0 || (current && !state.check.ok);
}

// ---------- navigation ----------

function renderNav() {
  const nav = $('#nav');
  nav.textContent = '';
  const data = state.doc.data();
  const q = state.filter.toLowerCase();
  const counts = new Map();
  for (const p of problems()) {
    const l = locate(p);
    if (!l.section) continue;
    const id = `${l.section}/${l.key ?? ''}`;
    counts.set(id, (counts.get(id) ?? 0) + 1);
  }
  const row = (section, key, label, extra = []) => {
    const current = state.sel.section === section && (state.sel.key ?? null) === (key ?? null);
    const n = counts.get(`${section}/${key ?? ''}`);
    return el(
      'button',
      {
        class: `row${key ? '' : ' plain'}`,
        type: 'button',
        'aria-current': current ? 'true' : 'false',
        onclick: () => select(section, key),
      },
      ...extra,
      el('span', { class: 'name' }, label),
      n ? el('span', { class: 'err', title: `${n} problem${n === 1 ? '' : 's'}` }, String(n)) : null,
    );
  };
  nav.append(row('settings', null, 'Settings & env'));
  const sections = [
    ['profiles', 'Profiles', 'New profile'],
    ['tasks', 'Tasks', 'New task'],
    ['targets', 'Targets', 'New target'],
  ];
  for (const [section, label, add] of sections) {
    nav.append(
      el(
        'div',
        { class: 'nav-section' },
        el('span', {}, label),
        el('button', { class: 'btn ghost', type: 'button', title: add, disabled: !state.doc.editable, onclick: () => addItem(section) }, '+ New'),
      ),
    );
    for (const [key, value] of entries(data[section])) {
      if (q && !key.toLowerCase().includes(q)) continue;
      const extra = [];
      if (section === 'tasks') {
        extra.push(el('span', { class: `kind ${value?.kind === 'service' ? 'service' : ''}`, title: value?.kind ?? 'oneshot' }));
      }
      const r = row(section, key, key, extra);
      if (section === 'tasks' && value?.matrix) {
        r.insertBefore(el('span', { class: 'tag', title: matrixNames(key, value).join(', ') }, `×${matrixNames(key, value).length}`), r.lastChild?.classList?.contains('err') ? r.lastChild : null);
      }
      nav.append(r);
    }
    if (!entries(data[section]).length) nav.append(el('div', { class: 'hint', style: 'padding: 2px 8px' }, 'none'));
  }
}

/** `nav`: 'push' adds a history entry, 'replace' updates the current one, null leaves the URL alone. */
function syncUrl(nav) {
  if (nav) navigate(formatEditor({ ...state.sel, view: state.view }), { replace: nav === 'replace' });
}

function applyRoute(route) {
  const { section, key } = route;
  state.sel = section
    ? { section, key: key !== null && state.doc.keys([section]).includes(key) ? key : null }
    : { section: 'tasks', key: state.doc.keys(['tasks'])[0] ?? null };
  setView(state.doc.editable ? route.view : 'yaml', null);
}

function onPopState() {
  applyRoute(parseEditor(location));
  renderNav();
  syncUrl('replace');
}

function select(section, key = null, field = null, nav = 'push') {
  state.sel = { section, key };
  renderNav();
  if (state.view !== 'form') setView('form', null);
  else renderForm();
  syncUrl(nav);
  if (field) {
    const f = document.querySelector(`.field[data-key="${CSS.escape(field)}"]`);
    if (f) {
      f.scrollIntoView({ block: 'center', behavior: 'smooth' });
      f.classList.add('flash');
      f.querySelector('input, textarea, select')?.focus({ preventScroll: true });
    }
  } else {
    $('#form').scrollTop = 0;
  }
}

function addItem(section) {
  const doc = state.doc;
  let key;
  apply(
    (d) => {
      if (section === 'tasks') {
        key = d.uniqueKey(['tasks'], 'new-task');
        d.add(['tasks'], key, { cmd: 'echo "hello from ' + key + '"' });
      } else if (section === 'targets') {
        key = d.uniqueKey(['targets'], 'new-target');
        d.add(['targets'], key, d.keys(['tasks']).slice(0, 1));
      } else {
        key = d.uniqueKey(['profiles'], 'new-profile');
        d.add(['profiles'], key, { env: { EXAMPLE: 'value' } });
      }
    },
    { form: false },
  );
  if (doc.keys([section]).includes(key)) {
    select(section, key);
    const name = $('.item-name');
    name?.focus();
    name?.select();
  }
}

// ---------- forms ----------

function renderForm() {
  const pane = $('#form');
  pane.textContent = '';
  const doc = state.doc;
  if (!doc.editable) {
    const err = doc.syntaxErrors[0];
    pane.append(
      el(
        'div',
        { class: 'notice' },
        el('strong', {}, 'The YAML has a syntax error, so the form can’t show it.'),
        el('p', {}, err ? `${err.message}${err.line ? ` (line ${err.line})` : ''}` : 'The document must be a mapping of settings, tasks and targets.'),
        el('button', { class: 'btn', type: 'button', onclick: () => { setView('yaml'); if (err?.line) selectLine(err.line); } }, 'Fix it in YAML'),
      ),
    );
    return;
  }
  const { section, key } = state.sel;
  const form = el('div', { class: 'form' });
  pane.append(form);
  if (section === 'settings') return renderSettings(form);
  const data = doc.data()[section] ?? {};
  if (key === null || !(key in data)) return renderSectionIntro(form, section);
  renderItem(form, section, key);
  renderFieldErrors();
}

function renderSectionIntro(form, section) {
  const copy = {
    tasks: ['Tasks', 'Each task is a command. `depends_on` orders them; tasks without a dependency between them run in parallel. Services stay running and are ready when their output matches `ready_on`.'],
    targets: ['Targets', 'A target names the tasks to run with `procgraph run <target>`; their dependencies come along automatically. `default` runs when no target is given.'],
    profiles: ['Profiles', 'A profile is a named set of environment variables, chosen with `--profile` or by a target. Tasks can run only under some profiles with `when: { profile }`.'],
  }[section];
  form.append(
    el(
      'div',
      { class: 'empty-state' },
      el('h1', {}, copy[0]),
      el('p', {}, ...md(copy[1])),
      el('button', { class: 'btn', type: 'button', onclick: () => addItem(section) }, `+ New ${section.slice(0, -1)}`),
    ),
  );
}

function renderItem(form, section, key) {
  const doc = state.doc;
  const raw = doc.get([section, key]);
  const kicker = { tasks: 'Task', targets: 'Target', profiles: 'Profile' }[section];
  const name = el('input', { class: 'item-name', value: key, spellcheck: 'false', 'aria-label': `${kicker} name` });
  const rename = () => {
    const to = name.value.trim();
    if (!to || to === key) {
      name.value = key;
      return;
    }
    const refs = { tasks: doc.taskRefs(key), targets: doc.targetRefs(key), profiles: doc.profileRefs(key) }[section];
    apply((d) => ({ tasks: d.renameTask, targets: d.renameTarget, profiles: d.renameProfile })[section].call(d, key, to));
    if (doc.keys([section]).includes(to)) {
      if (refs.length) toast(`Renamed; updated ${refs.length} reference${refs.length === 1 ? '' : 's'}`);
      select(section, to, null, 'replace');
    } else {
      name.value = key;
    }
  };
  name.addEventListener('change', rename);
  name.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') name.blur();
    if (e.key === 'Escape') { name.value = key; name.blur(); }
  });

  const remove = async () => {
    const refs = { tasks: doc.taskRefs(key), targets: doc.targetRefs(key), profiles: doc.profileRefs(key) }[section];
    const body = [el('p', {}, `Delete ${kicker.toLowerCase()} `, el('code', {}, key), '?')];
    if (refs.length) {
      body.push(el('p', {}, 'These references to it will be removed too:'), el('ul', {}, ...refs.map((r) => el('li', {}, `${r.label}: ${r.value}`))));
    }
    if ((await ask(`Delete ${key}`, body, [['', 'Cancel'], ['delete', 'Delete', 'danger']])) !== 'delete') return;
    apply((d) => ({ tasks: d.deleteTask, targets: d.deleteTarget, profiles: d.deleteProfile })[section].call(d, key));
    select(section, null, null, 'replace');
  };
  const duplicate = () => {
    const to = doc.uniqueKey([section], `${key}-copy`);
    apply((d) => d.duplicate([section], key, to));
    select(section, to);
  };

  form.append(
    el('div', { class: 'item-head' }, el('span', { class: 'kicker' }, kicker)),
    el(
      'div',
      { class: 'item-head' },
      name,
      el(
        'div',
        { class: 'actions-row' },
        el('button', { class: 'btn small', type: 'button', onclick: duplicate }, 'Duplicate'),
        el('button', { class: 'btn small danger-ghost', type: 'button', onclick: remove }, 'Delete'),
      ),
    ),
  );

  if (section === 'tasks') {
    const sub = [];
    if (raw?.matrix) sub.push('Expands to ', el('code', {}, matrixNames(key, raw).join(', ')), '. ');
    const used = doc.taskRefs(key).length;
    sub.push(used ? `Referenced ${used} time${used === 1 ? '' : 's'}.` : 'Not referenced by other tasks or targets.');
    form.append(el('p', { class: 'item-sub' }, ...sub));
    const ctx = itemCtx(['tasks', key], raw ?? {});
    for (const def of TASK_FIELDS) if (!def.show || def.show(raw)) form.append(field(def, ctx));
  } else if (section === 'targets') {
    const listForm = Array.isArray(raw) || raw == null;
    const data = listForm ? { tasks: raw ?? [] } : raw;
    form.append(el('p', { class: 'item-sub' }, ...md(`Run with \`procgraph run ${key}\`.`)));
    const ctx = itemCtx(['targets', key], data);
    ctx.put = (rel, value, opts = {}) => {
      if (Array.isArray(doc.get(['targets', key])) || doc.get(['targets', key]) == null) {
        if (rel.length === 1 && rel[0] === 'tasks') return doc.set(['targets', key], value ?? [], { keepEmpty: true });
        doc.set(['targets', key], { tasks: toList(doc.get(['targets', key])) }, { block: true });
      }
      doc.set(['targets', key, ...rel], value, opts);
    };
    for (const def of TARGET_FIELDS) form.append(field(def, ctx));
  } else {
    const ctx = itemCtx(['profiles', key], raw ?? {});
    for (const def of PROFILE_FIELDS) form.append(field(def, ctx));
  }
}

function renderSettings(form) {
  form.append(
    el('div', { class: 'item-head' }, el('span', { class: 'kicker' }, 'Config')),
    el('h1', { class: 'item-name', style: 'border:0' }, 'Settings & env'),
    el('p', { class: 'item-sub' }, 'Applies to every task.'),
  );
  const doc = state.doc;
  const settings = itemCtx(['settings'], doc.get(['settings']) ?? {});
  for (const def of SETTINGS_FIELDS) form.append(field(def, settings));
  const top = itemCtx([], doc.data());
  for (const def of GLOBAL_FIELDS) form.append(field(def, top));
  renderFieldErrors();
}

/** How a form reads and writes one item: `put(['kind'], 'service')` edits `[...base, 'kind']`. */
function itemCtx(base, data) {
  return {
    base,
    data,
    put(rel, value, opts) {
      state.doc.set([...base, ...rel], value, opts);
    },
    get(rel) {
      return state.doc.get([...base, ...rel]);
    },
  };
}

function field(def, ctx) {
  const id = `f-${def.key}`;
  const control = widget(def, ctx, id);
  const wrap = el(
    'div',
    { class: 'field', 'data-key': def.key },
    el(def.type === 'code' || def.type === 'text' || def.type === 'duration' || def.type === 'number' ? 'label' : 'div', { for: id, class: 'label' }, def.label, def.required ? el('span', { class: 'req', title: 'required' }, '*') : null),
    control,
    def.help ? el('div', { class: 'help' }, ...md(def.help)) : null,
  );
  return wrap;
}

/** Marks form fields that problems point at, without re-rendering (and losing focus). */
function renderFieldErrors() {
  for (const f of document.querySelectorAll('.field')) {
    f.classList.remove('has-error');
    f.querySelector('.msg')?.remove();
  }
  const { section, key } = state.sel;
  for (const p of problemsFor(section, key)) {
    const loc = locate(p);
    const f = loc.field && document.querySelector(`.field[data-key="${CSS.escape(loc.field)}"]`);
    if (!f) continue;
    f.classList.add('has-error');
    if (!f.querySelector('.msg')) f.append(el('div', { class: 'msg' }, p.message));
  }
}

function widget(def, ctx, id) {
  const value = ctx.data?.[def.key];
  const put = (v, opts) => apply(() => ctx.put([def.key], v, opts), { form: !!def.rerender });
  switch (def.type) {
    case 'text':
      return el('input', {
        id,
        class: `input${def.mono ? ' mono' : ''}`,
        value: value ?? '',
        placeholder: def.placeholder ?? '',
        spellcheck: 'false',
        oninput: (e) => put(e.target.value),
      });
    case 'code':
      return codeArea(id, value ?? '', put);
    case 'select':
      return selectValue(
        el(
          'select',
          { id, onchange: (e) => put(e.target.value || undefined) },
          el('option', { value: '' }, `${def.default} (default)`),
          ...def.options.filter((o) => o !== def.default).map((o) => el('option', { value: o }, o)),
          ...[value].filter((v) => v && !def.options.includes(v)).map((v) => el('option', { value: v }, `${v} (invalid)`)),
        ),
        value === def.default ? '' : (value ?? ''),
      );
    case 'bool':
      return selectValue(
        el(
          'select',
          { id, onchange: (e) => put(e.target.value === '' ? undefined : e.target.value === 'true') },
          el('option', { value: '' }, `${def.default ? 'on' : 'off'} (default)`),
          el('option', { value: 'true' }, 'on'),
          el('option', { value: 'false' }, 'off'),
        ),
        value === undefined ? '' : String(value),
      );
    case 'number':
      return el('input', {
        id,
        class: 'input',
        type: 'number',
        value: value ?? '',
        placeholder: def.placeholder ?? '',
        style: 'max-width: 160px',
        oninput: (e) => put(e.target.value === '' ? undefined : Number(e.target.value)),
      });
    case 'duration':
      return durationInput(id, value, def.placeholder, put);
    case 'list':
      return chips({ values: toList(value), placeholder: def.placeholder ?? 'add…', onChange: (v) => put(v, { oneOrMany: def.oneOrMany }) });
    case 'refs': {
      const known = new Set(refNames(def.refs));
      return chips({
        values: toList(value),
        suggestions: [...known],
        known,
        placeholder: 'add a task…',
        onChange: (v) => put(v, { oneOrMany: def.oneOrMany, keepEmpty: def.key === 'tasks' }),
      });
    }
    case 'profile': {
      const names = Object.keys(state.doc.data().profiles ?? {});
      return selectValue(
        el(
          'select',
          { id, onchange: (e) => put(e.target.value || undefined) },
          el('option', { value: '' }, 'none'),
          ...names.map((n) => el('option', { value: n }, n)),
          ...[value].filter((v) => v && !names.includes(v)).map((v) => el('option', { value: v }, `${v} (missing)`)),
        ),
        value ?? '',
      );
    }
    case 'env':
      return kvEditor([def.key], value, ctx);
    case 'watch':
      return watchEditor(ctx);
    case 'when':
      return whenEditor(ctx);
    case 'retry':
      return retryEditor(ctx);
    case 'probe':
      return probeEditor(ctx);
    case 'matrix':
      return matrixEditor(ctx);
  }
  return el('span', {}, `unsupported field type ${def.type}`);
}

function selectValue(select, value) {
  select.value = value;
  return select;
}

function codeArea(id, value, put) {
  const ta = el('textarea', { id, class: 'mono', spellcheck: 'false', rows: 2 });
  ta.value = value;
  const fit = () => {
    ta.rows = Math.min(24, Math.max(2, ta.value.split('\n').length));
  };
  ta.addEventListener('input', () => {
    fit();
    put(ta.value);
  });
  ta.addEventListener('keydown', (e) => {
    if (e.key === 'Tab' && !e.shiftKey && !e.metaKey && !e.ctrlKey) {
      e.preventDefault();
      ta.setRangeText('  ', ta.selectionStart, ta.selectionEnd, 'end');
      ta.dispatchEvent(new Event('input'));
    }
  });
  fit();
  return ta;
}

function durationInput(id, value, placeholder, put) {
  return el('input', {
    id,
    class: 'input mono',
    value: value ?? '',
    placeholder: placeholder ?? '5s',
    style: 'max-width: 160px',
    title: 'e.g. 500ms, 5s, 2m, 1h',
    oninput: (e) => {
      const v = e.target.value.trim();
      const ok = v === '' || DURATION.test(v);
      e.target.classList.toggle('invalid', !ok);
      if (ok) put(v === '' ? undefined : /^\d+$/.test(v) ? Number(v) : v);
    },
  });
}

/** Editable list of short values shown as chips; suggestions come from a datalist. */
function chips({ values, onChange, suggestions = [], known = null, placeholder = '' }) {
  const listId = `dl-${Math.random().toString(36).slice(2)}`;
  let vals = [...values];
  const box = el('div', { class: 'chips' });
  const input = el('input', { list: listId, placeholder, spellcheck: 'false', autocomplete: 'off' });
  const datalist = el('datalist', { id: listId }, ...suggestions.map((s) => el('option', { value: s })));
  const draw = () => {
    box.replaceChildren(
      ...vals.map((v, i) => {
        const unknown = known && !known.has(v) && !v.includes('$');
        return el(
          'span',
          { class: `chip-item${unknown ? ' unknown' : ''}`, title: unknown ? `Nothing is named “${v}”` : '' },
          v,
          el('button', { type: 'button', 'aria-label': `Remove ${v}`, onclick: () => commit(vals.filter((_, j) => j !== i), true) }, '×'),
        );
      }),
      input,
      datalist,
    );
  };
  const commit = (next, refocus) => {
    vals = next;
    onChange(vals);
    draw();
    if (refocus) input.focus();
  };
  const add = (refocus) => {
    const v = input.value.trim().replace(/,$/, '');
    input.value = '';
    if (v && !vals.includes(v)) commit([...vals, v], refocus);
  };
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' || e.key === ',') {
      e.preventDefault();
      add(true);
    } else if (e.key === 'Backspace' && !input.value && vals.length) {
      commit(vals.slice(0, -1), true);
    }
  });
  input.addEventListener('input', (e) => {
    if (e.inputType === 'insertReplacementText' || e.inputType === undefined) add(true);
  });
  input.addEventListener('blur', () => add(false));
  box.addEventListener('click', (e) => e.target === box && input.focus());
  draw();
  return box;
}

/** Key/value rows for an `env` map at `ctx.base + rel`. */
function kvEditor(rel, map, ctx) {
  const box = el('div', { class: 'kv' });
  const addRow = (k, v) => {
    let key = k;
    const kIn = el('input', { class: 'input', value: k ?? '', placeholder: 'NAME', spellcheck: 'false', 'aria-label': 'Variable name' });
    const vIn = el('input', { class: 'input', value: v == null ? '' : String(v), placeholder: 'value', spellcheck: 'false', 'aria-label': 'Value' });
    const del = el('button', { class: 'icon-btn', type: 'button', title: 'Remove', 'aria-label': 'Remove variable' }, '×');
    kIn.addEventListener('change', () => {
      const next = kIn.value.trim();
      if (!next || next === key) {
        kIn.value = key ?? '';
        return;
      }
      if (key == null) apply(() => ctx.put([...rel, next], envValue(vIn.value), { keepEmpty: true }));
      else apply(() => {
        if (state.doc.get([...ctx.base, ...rel]) === undefined) return;
        state.doc.renameKey([...ctx.base, ...rel], key, next);
      });
      if (state.doc.get([...ctx.base, ...rel, next]) !== undefined) key = next;
      else kIn.value = key ?? '';
    });
    vIn.addEventListener('input', () => {
      if (key != null) apply(() => ctx.put([...rel, key], envValue(vIn.value), { keepEmpty: true }));
    });
    del.addEventListener('click', () => {
      if (key != null) apply(() => state.doc.delete([...ctx.base, ...rel, key]));
      kIn.remove();
      vIn.remove();
      del.remove();
    });
    box.insertBefore(kIn, addBtn);
    box.insertBefore(vIn, addBtn);
    box.insertBefore(del, addBtn);
    return kIn;
  };
  const addBtn = el('button', { class: 'add-link', type: 'button', onclick: () => addRow(null, '').focus() }, '+ Add variable');
  box.append(addBtn);
  for (const [k, v] of entries(map)) addRow(k, v);
  return box;
}

function sub(label, control, extra = null) {
  return el('div', { class: 'sub-field' }, el('span', {}, label), control, extra ?? el('span'));
}

function watchEditor(ctx) {
  const shape = () => {
    const w = ctx.get(['watch']);
    const full = w != null && typeof w === 'object' && !Array.isArray(w);
    return { full, paths: toList(full ? w.paths : w), ignore: full ? toList(w.ignore) : [], debounce: full ? w.debounce : undefined };
  };
  const toFull = (s, patch) => {
    const m = { paths: s.paths.length === 1 ? s.paths[0] : s.paths, ...patch };
    if (!m.ignore?.length) delete m.ignore;
    if (m.debounce === undefined || m.debounce === '') delete m.debounce;
    ctx.put(['watch'], m, { block: true });
  };
  const s0 = shape();
  return el(
    'div',
    { class: 'group' },
    sub('Paths', chips({
      values: s0.paths,
      placeholder: 'src/**/*.ts',
      onChange: (paths) => apply(() => {
        const s = shape();
        if (s.full) ctx.put(['watch', 'paths'], paths, { oneOrMany: true });
        else ctx.put(['watch'], paths, { oneOrMany: true });
      }),
    })),
    sub('Ignore', chips({
      values: s0.ignore,
      placeholder: '**/*.test.ts',
      onChange: (ignore) => apply(() => {
        const s = shape();
        if (s.full) ctx.put(['watch', 'ignore'], ignore, { oneOrMany: true });
        else if (ignore.length) toFull(s, { ignore: ignore.length === 1 ? ignore[0] : ignore });
      }),
    })),
    sub('Debounce', durationInput(null, s0.debounce, '300ms', (d) => {
      const s = shape();
      if (s.full) ctx.put(['watch', 'debounce'], d);
      else if (d !== undefined) toFull(s, { debounce: d });
    })),
  );
}

function whenEditor(ctx) {
  const when = ctx.data?.when ?? {};
  const profiles = Object.keys(state.doc.data().profiles ?? {});
  return el(
    'div',
    { class: 'group' },
    ...WHEN_CONDITIONS.map((c) => {
      if (c.type === 'env') return sub(c.label, kvEditor(['when', 'env'], when.env, ctx));
      const known = c.type === 'profiles' ? new Set(profiles) : null;
      return sub(
        c.label,
        chips({
          values: toList(when[c.key]),
          suggestions: c.type === 'profiles' ? profiles : [],
          known,
          placeholder: c.type === 'profiles' ? 'profile…' : 'add…',
          onChange: (v) => apply(() => ctx.put(['when', c.key], v, { oneOrMany: true })),
        }),
      );
    }),
  );
}

const PROBES = [
  ['tcp', 'TCP port is open', '3306'],
  ['http', 'HTTP URL answers 2xx/3xx', 'http://localhost:3000/health'],
  ['cmd', 'Command exits 0', 'pg_isready'],
];

function probeEditor(ctx) {
  const cur = ctx.data?.ready_when ?? {};
  const kind = PROBES.find(([k]) => cur[k] != null)?.[0] ?? '';
  const picker = selectValue(
    el(
      'select',
      {
        onchange: (e) => {
          const k = e.target.value;
          const example = PROBES.find(([p]) => p === k)?.[2];
          apply(() => ctx.put(['ready_when'], k ? { [k]: example } : undefined), { form: true });
        },
      },
      el('option', { value: '' }, 'none'),
      ...PROBES.map(([k, label]) => el('option', { value: k }, label)),
    ),
    kind,
  );
  if (!kind) return picker;
  return el(
    'div',
    { class: 'group' },
    picker,
    el('input', {
      class: 'input mono',
      value: String(cur[kind]),
      spellcheck: 'false',
      'aria-label': 'Check',
      oninput: (e) => apply(() => ctx.put(['ready_when', kind], e.target.value)),
    }),
    sub('Every', durationInput(null, cur.interval, '500ms', (d) => apply(() => ctx.put(['ready_when', 'interval'], d)))),
  );
}

function retryEditor(ctx) {
  const retry = ctx.data?.retry;
  if (retry == null) {
    return el('div', {}, el('button', { class: 'add-link', type: 'button', onclick: () => apply(() => ctx.put(['retry'], { attempts: 1 }, { block: true }), { form: true }) }, '+ Retry on failure'));
  }
  const self = ctx.base[1];
  const names = taskNames().filter((n) => n !== self);
  const before = selectValue(
    el(
      'select',
      { onchange: (e) => apply(() => ctx.put(['retry', 'before'], e.target.value || undefined)) },
      el('option', { value: '' }, 'nothing'),
      ...names.map((n) => el('option', { value: n }, n)),
      ...[retry.before].filter((b) => b && !names.includes(b)).map((b) => el('option', { value: b }, `${b} (missing)`)),
    ),
    retry.before ?? '',
  );
  return el(
    'div',
    { class: 'group' },
    sub('Attempts', el('input', {
      class: 'input',
      type: 'number',
      min: '1',
      value: retry.attempts ?? 1,
      style: 'max-width: 100px',
      oninput: (e) => e.target.value && apply(() => ctx.put(['retry', 'attempts'], Number(e.target.value))),
    })),
    sub('First run', before),
    sub('Delay', durationInput(null, retry.delay, '500ms', (d) => apply(() => ctx.put(['retry', 'delay'], d)))),
    el('button', { class: 'add-link', type: 'button', style: 'color: var(--fail)', onclick: () => apply(() => state.doc.delete([...ctx.base, 'retry']), { form: true }) }, 'Remove retry'),
  );
}

function matrixEditor(ctx) {
  const matrix = ctx.data?.matrix;
  const add = () =>
    apply(() => {
      const path = [...ctx.base, 'matrix'];
      const name = state.doc.uniqueKey(path, 'var');
      ctx.put(['matrix', name], ['a', 'b']);
    }, { form: true });
  if (matrix == null) return el('div', {}, el('button', { class: 'add-link', type: 'button', onclick: add }, '+ Expand over a list of values'));
  const box = el('div', { class: 'group' });
  for (const [v, vals] of entries(matrix)) {
    const nameIn = el('input', { class: 'input mono', value: v, style: 'width: 120px', spellcheck: 'false', 'aria-label': 'Variable name' });
    nameIn.addEventListener('change', () => {
      const to = nameIn.value.trim();
      if (!to || to === v) return (nameIn.value = v);
      apply(() => state.doc.renameKey([...ctx.base, 'matrix'], v, to), { form: true });
    });
    box.append(
      el(
        'div',
        { class: 'sub-field' },
        nameIn,
        chips({ values: toList(vals), placeholder: 'value…', onChange: (next) => apply(() => ctx.put(['matrix', v], next, { keepEmpty: true })) }),
        el('button', { class: 'icon-btn', type: 'button', title: `Remove ${v}`, onclick: () => apply(() => state.doc.delete([...ctx.base, 'matrix', v]), { form: true }) }, '×'),
      ),
    );
  }
  box.append(el('button', { class: 'add-link', type: 'button', onclick: add }, '+ Add variable'));
  return box;
}

// ---------- YAML view ----------

function setView(view, nav = 'push') {
  state.view = view;
  syncUrl(nav);
  for (const b of document.querySelectorAll('[role="tab"]')) b.setAttribute('aria-selected', String(b.dataset.view === view));
  $('#form').hidden = view !== 'form';
  $('#yaml').hidden = view !== 'yaml';
  $('#view-hint').textContent = view === 'yaml' ? 'Edits here update the form. Comments and formatting are kept as typed.' : 'Comments and formatting in the file are preserved.';
  if (view === 'yaml') syncSource();
  else renderForm();
}

function syncSource() {
  const ta = $('#source');
  if (ta.value !== state.doc.text) ta.value = state.doc.text;
  renderHighlight();
  renderGutter();
}

function renderHighlight() {
  const runs = yamlTokens($('#source').value);
  $('#highlight').replaceChildren(...runs.map(([cls, text]) => (cls ? el('span', { class: `t-${cls}` }, text) : text)));
}

function renderGutter() {
  const ta = $('#source');
  const lines = ta.value.split('\n');
  const bad = new Set(problems().map((p) => p.line ?? locate(p).line).filter(Boolean));
  const gutter = $('#gutter');
  const frag = document.createDocumentFragment();
  lines.forEach((_, i) => {
    const n = i + 1;
    frag.append(bad.has(n) ? el('span', { class: 'bad' }, String(n)) : String(n), '\n');
  });
  gutter.replaceChildren(frag);
  $('#marks').replaceChildren(...[...bad].map((n) => el('div', { style: `top: ${(n - 1) * LINE}px` })));
  const longest = lines.reduce((m, l) => Math.max(m, l.length), 0);
  ta.style.height = `${lines.length * LINE + 50}px`;
  ta.style.width = `max(100%, ${longest + 6}ch)`;
}

function selectLine(n) {
  const ta = $('#source');
  const lines = ta.value.split('\n');
  const start = lines.slice(0, n - 1).reduce((a, l) => a + l.length + 1, 0);
  ta.focus({ preventScroll: true });
  ta.setSelectionRange(start, start + (lines[n - 1]?.length ?? 0));
  $('#yaml').scrollTop = Math.max(0, (n - 1) * LINE - 120);
}

let sourceTimer;
function onSourceInput() {
  renderHighlight();
  renderGutter();
  clearTimeout(sourceTimer);
  sourceTimer = setTimeout(() => {
    state.doc.load($('#source').value);
    renderHeader();
    renderNav();
    renderProblems();
    renderGutter();
    scheduleCheck();
  }, 150);
}

// ---------- validation, problems, preview ----------

let checkTimer;
function scheduleCheck(delay = 250) {
  clearTimeout(checkTimer);
  checkTimer = setTimeout(runCheck, delay);
  renderValidity();
}

async function runCheck() {
  const seq = ++state.checkSeq;
  const text = state.doc.text;
  let check;
  try {
    const res = await api('/api/config/validate', {
      method: 'POST',
      body: JSON.stringify({ text, target: state.target || null, profile: state.profile || null }),
    });
    check = { ...res, text };
  } catch (e) {
    check = { ok: false, errors: [{ message: `Couldn’t validate: ${e.message}` }], targets: [], profiles: [], text };
  }
  if (seq !== state.checkSeq) return;
  state.check = check;
  renderValidity();
  renderProblems();
  renderNav();
  renderPreviewControls();
  renderPreview();
  if (state.view === 'form') renderFieldErrors();
  else renderGutter();
}

function renderProblems() {
  const list = $('#problems');
  const ps = problems();
  $('#problem-count').textContent = ps.length ? String(ps.length) : '';
  if (!ps.length) {
    const current = state.check && state.check.text === state.doc.text;
    list.replaceChildren(el('li', { class: 'none' }, current ? 'No problems. Every target and profile resolves.' : 'Checking…'));
    return;
  }
  list.replaceChildren(
    ...ps.map((p) => {
      const loc = locate(p);
      const where = [
        p.scope,
        loc.key ? `${loc.section.slice(0, -1)} ${loc.key}` : null,
        loc.line ? `line ${loc.line}` : null,
      ].filter(Boolean);
      return el('li', { onclick: () => reveal(p), title: 'Show' }, p.message, where.length ? el('span', { class: 'where' }, where.join(' · ')) : null);
    }),
  );
}

function renderPreviewControls() {
  const c = state.check;
  if (!c) return;
  const t = $('#preview-target');
  const sel = state.file.selection;
  const defaultLabel = sel.length ? `run: ${sel.join(' ')}` : c.targets.includes('default') ? 'default' : 'all tasks';
  const tOpts = [['', defaultLabel], ...c.targets.filter((n) => !(n === 'default' && !sel.length)).map((n) => [n, n])];
  const pOpts = [['', state.file.profile ? `profile: ${state.file.profile}` : 'target’s profile'], ...c.profiles.map((n) => [n, n])];
  for (const [elx, opts, value] of [[t, tOpts, state.target], [$('#preview-profile'), pOpts, state.profile]]) {
    const sig = JSON.stringify(opts);
    if (elx.dataset.sig !== sig) {
      elx.replaceChildren(...opts.map(([v, l]) => el('option', { value: v }, l)));
      elx.dataset.sig = sig;
    }
    elx.value = opts.some(([v]) => v === value) ? value : '';
  }
}

function renderPreview() {
  const box = $('#preview');
  const plan = state.check?.plan;
  let svgEl = $('#preview-graph');
  if (!plan) {
    box.replaceChildren(el('div', { class: 'empty' }, state.doc.syntaxErrors.length ? 'Fix the YAML to see the graph.' : 'The graph appears once this selection resolves.'), svgEl);
    svgEl.style.display = 'none';
    return;
  }
  box.replaceChildren(svgEl);
  svgEl.style.display = '';
  const keyOf = (t) => t.group ?? t.name;
  const selected = state.sel.section === 'tasks' ? plan.tasks.find((t) => keyOf(t) === state.sel.key)?.id ?? null : null;
  drawGraph(svgEl, plan, { selected, onSelect: (id) => select('tasks', keyOf(plan.tasks[id])) });
}

// ---------- saving ----------

async function save({ applyRun = false, force = false, base = state.version } = {}) {
  if (state.movedTo) return toast(`Not saved: procgraph is now editing ${state.movedTo}`, true);
  const text = state.doc.text;
  let res;
  try {
    res = await api('/api/config', { method: 'PUT', body: JSON.stringify({ text, base_version: base, apply: applyRun, force }) });
  } catch (e) {
    if (e.status === 409) return conflict(e.body, applyRun);
    if (e.status === 422) {
      const errs = e.body.errors ?? [];
      const choice = await ask(
        'The config has problems',
        [el('ul', {}, ...errs.slice(0, 8).map((p) => el('li', {}, p.message))), el('p', {}, 'Save it anyway? It won’t be applied to the run until it’s valid.')],
        [['', 'Keep editing'], ['force', 'Save anyway']],
      );
      if (choice === 'force') return save({ force: true, base });
      return;
    }
    return toast(`Save failed: ${e.message}`, true);
  }
  state.saved = text;
  state.version = res.version;
  state.file.exists = true;
  renderHeader();
  if (res.applied) {
    const s = res.applied;
    toast(`Saved and applied · ${s.added.length} added, ${s.removed.length} removed, ${s.changed.length} restarted`);
  } else if (res.apply_error) {
    toast(`Saved, but applying failed: ${res.apply_error}`, true);
  } else {
    toast(force ? 'Saved (with problems)' : 'Saved');
  }
}

async function conflict(body, applyRun) {
  const choice = await ask(
    'The file changed on disk',
    el('p', {}, 'Someone (or something) changed the file since you opened it. Load their version, or overwrite it with yours?'),
    [['', 'Cancel'], ['load', 'Load from disk'], ['overwrite', 'Overwrite', 'danger']],
  );
  if (choice === 'overwrite') return save({ applyRun, base: body.version });
  if (choice === 'load') {
    state.saved = body.exists ? body.text : '';
    state.version = body.version;
    state.file.exists = body.exists;
    state.doc.load(body.text);
    renderAll();
  }
}

async function revert() {
  if ((await ask('Revert changes?', el('p', {}, 'Discard your edits and go back to the file as saved.'), [['', 'Cancel'], ['revert', 'Revert', 'danger']])) !== 'revert') return;
  state.doc.load(state.saved);
  renderAll();
}

// ---------- wiring ----------

function renderAll() {
  renderHeader();
  renderNav();
  renderProblems();
  if (state.view === 'yaml') syncSource();
  else renderForm();
  scheduleCheck(0);
}

function wire() {
  for (const b of document.querySelectorAll('[role="tab"]')) b.addEventListener('click', () => setView(b.dataset.view));
  $('#nav-filter').addEventListener('input', (e) => {
    state.filter = e.target.value;
    renderNav();
  });
  $('#save').addEventListener('click', () => save());
  $('#apply').addEventListener('click', () => save({ applyRun: true }));
  $('#revert').addEventListener('click', revert);
  $('#preview-target').addEventListener('change', (e) => {
    state.target = e.target.value;
    scheduleCheck(0);
  });
  $('#preview-profile').addEventListener('change', (e) => {
    state.profile = e.target.value;
    scheduleCheck(0);
  });
  const ta = $('#source');
  ta.addEventListener('input', onSourceInput);
  ta.addEventListener('keydown', (e) => {
    if (e.key !== 'Tab' || e.metaKey || e.ctrlKey) return;
    e.preventDefault();
    if (e.shiftKey) {
      const lineStart = ta.value.lastIndexOf('\n', ta.selectionStart - 1) + 1;
      const n = ta.value.slice(lineStart, lineStart + 2).match(/^ {0,2}/)[0].length;
      if (n) ta.setRangeText('', lineStart, lineStart + n, 'preserve');
    } else {
      ta.setRangeText('  ', ta.selectionStart, ta.selectionEnd, 'end');
    }
    onSourceInput();
  });
  document.addEventListener('keydown', (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
      e.preventDefault();
      if (offline.open) return;
      if (document.activeElement === ta) state.doc.load(ta.value);
      save({ applyRun: e.shiftKey && state.file.live });
    }
  });
  window.addEventListener('popstate', onPopState);
  window.addEventListener('beforeunload', (e) => {
    if (dirty()) {
      e.preventDefault();
      e.returnValue = '';
    }
  });
}

// ---------- connection ----------

// The editor has no live socket, so it checks in on a timer while the tab is visible.
const CHECK_MS = 3000;
const RETRY_MS = 1500;

const offline = offlineOverlay(
  {
    lost: ['Lost connection to procgraph', 'procgraph isn’t running anymore, so changes can’t be saved. Your edits are still here: start procgraph again and keep going. Trying to reconnect…'],
    locked: ['procgraph was restarted', 'Open the link it printed in the terminal (it ends in ?token=…). This page picks it up and keeps your edits.'],
    moved: () => [
      'procgraph is editing another file',
      `It’s now editing ${state.movedTo}. Saving here would write these edits into that file. Copy anything you want to keep, then open it.`,
      'Open that file',
    ],
  },
  (kind) => (kind === 'moved' ? location.reload() : checkConnection()),
);

let connTimer;
let wasDown = false;
async function checkConnection() {
  if (state.movedTo) return;
  clearTimeout(connTimer);
  let kind = await probe('/api/config');
  if (kind === 'ok') kind = wasDown ? await rejoin() : null;
  wasDown = kind !== null;
  offline.set(kind, { now: kind === 'moved' });
  // Another file is final: only a reload gets out of it.
  if (kind === 'moved' || document.hidden) return;
  clearTimeout(connTimer);
  connTimer = setTimeout(checkConnection, kind ? RETRY_MS : CHECK_MS);
}

/** Back in touch after an outage: the server may now be a different run, or another file. */
async function rejoin() {
  let f;
  try {
    f = await api('/api/config');
  } catch {
    return 'lost';
  }
  if (f.path !== state.file.path) {
    state.movedTo = f.path;
    if (!dirty()) location.reload();
    return 'moved';
  }
  Object.assign(state.file, { live: f.live, selection: f.selection, profile: f.profile });
  renderHeader();
  return null;
}

async function init() {
  wire();
  const f = await api('/api/config');
  state.file = f;
  state.saved = f.exists ? f.text : '';
  state.version = f.version;
  state.doc = new ConfigDoc(f.text);
  applyRoute(parseEditor(location));
  syncUrl('replace');
  renderAll();
  connTimer = setTimeout(checkConnection, CHECK_MS);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) checkConnection();
  });
}

init().catch((e) => {
  document.body.textContent = `Failed to load the config: ${e.message}`;
});
