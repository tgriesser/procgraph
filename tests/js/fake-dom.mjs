// Just enough DOM for the dashboard's chart modules: a tree of elements with attributes, classes,
// text and listeners, and a `document` that makes them. Install it before importing the module.

export class El {
  constructor(tag) {
    Object.assign(this, { tag, attrs: {}, children: [], parent: null, listeners: {}, style: {}, dataset: {} });
    Object.assign(this, { className: '', text: '', scrollTop: 0, clientWidth: 0, offsetWidth: 0 });
  }

  get classList() {
    const names = () => this.className.split(/\s+/).filter(Boolean);
    const set = (c, on) => {
      const rest = names().filter((n) => n !== c);
      this.className = (on ? [...rest, c] : rest).join(' ');
      return on;
    };
    return {
      contains: (c) => names().includes(c),
      add: (c) => set(c, true),
      remove: (c) => set(c, false),
      toggle: (c, on = !names().includes(c)) => set(c, on),
    };
  }

  setAttribute(k, v) {
    if (k === 'class') this.className = String(v);
    else this.attrs[k] = String(v);
  }

  getAttribute(k) {
    return k === 'class' ? this.className : (this.attrs[k] ?? null);
  }

  append(...nodes) {
    for (const n of nodes) {
      const node = typeof n === 'string' ? Object.assign(new El('#text'), { text: n }) : n;
      node.parent = this;
      this.children.push(node);
    }
  }

  remove() {
    if (!this.parent) return;
    this.parent.children = this.parent.children.filter((c) => c !== this);
    this.parent = null;
  }

  get textContent() {
    return this.text + this.children.map((c) => c.textContent).join('');
  }

  set textContent(v) {
    for (const c of this.children) c.parent = null;
    this.children = [];
    this.text = String(v);
  }

  addEventListener(type, fn) {
    (this.listeners[type] ??= []).push(fn);
  }

  fire(type, ev = {}) {
    for (const fn of this.listeners[type] ?? []) fn(ev);
  }

  *walk() {
    for (const c of this.children) {
      yield c;
      yield* c.walk();
    }
  }

  /** Supports `tag`, `.class`, `tag.class.other` and descendants of those. */
  querySelectorAll(sel) {
    const [first, ...rest] = sel.trim().split(/\s+/);
    const [tag, ...classes] = first.split('.');
    const found = [...this.walk()].filter((n) => (!tag || n.tag === tag) && classes.every((c) => n.classList.contains(c)));
    if (!rest.length) return found;
    return [...new Set(found.flatMap((n) => n.querySelectorAll(rest.join(' '))))];
  }

  querySelector(sel) {
    return this.querySelectorAll(sel)[0] ?? null;
  }

  getBoundingClientRect() {
    return { left: 0, top: 0 };
  }

  createTHead() {
    const head = new El('thead');
    this.append(head);
    return head;
  }
}

export function installDom() {
  globalThis.document = {
    createElement: (tag) => new El(tag),
    createElementNS: (_ns, tag) => new El(tag),
  };
  const store = new Map();
  globalThis.localStorage = {
    getItem: (k) => store.get(k) ?? null,
    setItem: (k, v) => store.set(k, String(v)),
  };
  return store;
}
