// Node contract tests only. The plugin entry never imports these DOM doubles.
function matchSimple(el: MiniEl, selector: string) {
  for (const part of selector.split(",").map((s) => s.trim()).filter(Boolean)) {
    if (part.startsWith(".")) {
      if (el.classList.contains(part.slice(1))) return true;
      continue;
    }
    const attr = part.match(/^\[([a-zA-Z0-9_-]+)(?:="([^"]*)")?\]$/);
    if (attr) {
      const name = attr[1]!, val = attr[2];
      const actual = name.startsWith("data-")
        ? el.dataset?.[name.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())]
        : el.getAttribute?.(name);
      if (actual === undefined || actual === null) continue;
      if (val === undefined || String(actual) === val) return true;
      continue;
    }
    if (el.tagName === part.toUpperCase()) return true;
  }
  return false;
}

type Listener = (event: unknown) => void;
export class MiniEl {
  tagName: string;
  ownerDocument: MiniDoc | null;
  children: MiniEl[] = [];
  parentElement: MiniEl | null = null;
  dataset: Record<string, string> = {};
  _id = "";
  _attrs = new Map<string, string>();
  _classes = new Set<string>();
  _listeners = new Map<string, Set<Listener>>();
  _innerHTML = "";
  _text = "";
  hidden = false;
  value = "";
  name = "";
  type = "";
  checked = false;
  disabled = false;
  isConnected = true;
  editor?: object;
  style = { setProperty: () => {}, getPropertyValue: () => "" };
  _rect = { width: 100, height: 40, top: 100, right: 900, bottom: 140, left: 200, x: 200, y: 100 };
  classList;
  constructor(tag: string, doc: MiniDoc | null) {
    this.tagName = String(tag || "div").toUpperCase();
    this.ownerDocument = doc;
    this.classList = {
      add: (...cs: string[]) => cs.forEach((c) => this._classes.add(c)),
      remove: (...cs: string[]) => cs.forEach((c) => this._classes.delete(c)),
      contains: (c: string) => this._classes.has(c),
      toggle: (c: string, force?: boolean) => {
        const on = force === undefined ? !this._classes.has(c) : Boolean(force);
        if (on) this._classes.add(c); else this._classes.delete(c);
        return on;
      },
    };
  }
  get id() { return this._id || ""; }
  set id(v) { this._id = String(v || ""); if (this._id) this._attrs.set("id", this._id); }
  get className() { return [...this._classes].join(" "); }
  set className(v) {
    this._classes = new Set(String(v || "").split(/\s+/).filter(Boolean));
  }
  get textContent(): string { return this._text + this.children.map((c) => c.textContent).join(""); }
  set textContent(v) { this._text = String(v ?? ""); this.children = []; }
  get innerHTML() {
    if (this._innerHTML) return this._innerHTML;
    if (this.children.length) return this.children.map((c) => c._toHtml()).join("");
    return "";
  }
  set innerHTML(html) {
    for (const child of this.children) child.parentElement = null;
    this._innerHTML = String(html ?? "");
    this.children = [];
    this._text = "";
    // Synthesize buttons/inputs/selects/textarea so tests can find/click them.
    for (const m of this._innerHTML.matchAll(/<(button|input|select|textarea)\b([^>]*)>([^<]*)<\/\1>|<(input)\b([^>]*)\/?>/g)) {
      const tag = (m[1] || m[4] || "").toLowerCase();
      const attrs = m[2] || m[5] || "";
      const child = new MiniEl(tag, this.ownerDocument);
      child.parentElement = this;
      for (const am of attrs.matchAll(/([a-zA-Z][a-zA-Z0-9-]*)="([^"]*)"/g)) {
        const k = am[1]!, v = am[2]!;
        child.setAttribute(k, v);
        if (k === "value") child.value = v.replace(/&quot;/g, '"').replace(/&amp;/g, "&");
        if (k === "name") child.name = v;
        if (k === "type") child.type = v;
      }
      if (tag === "textarea") child.value = (m[3] || "").replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");
      if (/\bchecked\b/.test(attrs)) child.checked = true;
      if (/\bdisabled\b/.test(attrs)) child.disabled = true;
      this.children.push(child);
    }
  }
  _toHtml(): string {
    const tag = this.tagName.toLowerCase();
    const escAttr = (s: string) => s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
    let attrs = "";
    if (this.className && !this._attrs.has("class")) attrs += ` class="${escAttr(this.className)}"`;
    for (const [k, v] of this._attrs) {
      if (k === "disabled") attrs += " disabled";
      else attrs += ` ${k}="${escAttr(v)}"`;
    }
    if (this.disabled && !this._attrs.has("disabled")) attrs += " disabled";
    if (this.checked && !this._attrs.has("checked")) attrs += " checked";
    if (tag === "input" && this.value && !this._attrs.has("value")) attrs += ` value="${escAttr(this.value)}"`;
    if (tag === "input") return `<input${attrs}>`;
    const body = this._innerHTML || (this.children.length ? this.children.map((c) => c._toHtml()).join("") : this._text);
    return `<${tag}${attrs}>${body}</${tag}>`;
  }
  setAttribute(k: string, v: string) {
    v = String(v);
    this._attrs.set(k, v);
    if (k === "id") this._id = v;
    if (k === "class") this.className = v;
    if (k.startsWith("data-")) {
      const key = k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
      this.dataset[key] = v;
    }
    if (k === "value") this.value = v;
    if (k === "name") this.name = v;
    if (k === "type") this.type = v;
    if (k === "disabled") this.disabled = true;
  }
  getAttribute(k: string) {
    if (k === "id") return this._id || null;
    if (k === "class") return this.className || null;
    if (k.startsWith("data-")) {
      const key = k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
      return this.dataset[key] ?? null;
    }
    return this._attrs.get(k) ?? null;
  }
  removeAttribute(k: string) {
    this._attrs.delete(k);
    if (k === "disabled") this.disabled = false;
  }
  appendChild(child: MiniEl) {
    if (child.parentElement) child.remove();
    child.parentElement = this;
    this.children.push(child);
    return child;
  }
  prepend(child: MiniEl) {
    if (child.parentElement) child.remove();
    child.parentElement = this;
    this.children.unshift(child);
    return child;
  }
  remove() {
    if (this.parentElement) {
      this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
      this.parentElement = null;
    }
    this.isConnected = false;
  }
  addEventListener(ev: string, cb: Listener) {
    if (!this._listeners.has(ev)) this._listeners.set(ev, new Set());
    this._listeners.get(ev)!.add(cb);
  }
  removeEventListener(ev: string, cb: Listener) { this._listeners.get(ev)?.delete(cb); }
  dispatch(ev: string, event: unknown) {
    for (const cb of this._listeners.get(ev) || []) cb(event);
  }
  focus() { if (this.ownerDocument) this.ownerDocument.activeElement = this; }
  getBoundingClientRect() { return this._rect; }
  closest(selector: string) {
    if (matchSimple(this, selector)) return this;
    let cur = this.parentElement;
    while (cur) {
      if (matchSimple(cur, selector)) return cur;
      cur = cur.parentElement;
    }
    return null;
  }
  contains(node: MiniEl | null) {
    let cur = node;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentElement;
    }
    return false;
  }
  querySelectorAll(selector: string) {
    const out: MiniEl[] = [];
    const walk = (el: MiniEl) => {
      for (const c of el.children) {
        if (matchSimple(c, selector)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    // innerHTML-synthesized children already live in this.children.
    return out;
  }
  querySelector(selector: string) { return this.querySelectorAll(selector)[0] || null; }
}

class MiniDoc {
  activeElement: MiniEl | null = null;
  documentElement = new MiniEl("html", this);
  head = new MiniEl("head", this);
  body = this.documentElement.appendChild(new MiniEl("body", this));
  createElement(tag: string) { return new MiniEl(tag, this); }
  querySelector(sel: string) { return this.documentElement.querySelector(sel); }
  querySelectorAll(sel: string) { return this.documentElement.querySelectorAll(sel); }
  getElementById(id: string) {
    const walk = (el: MiniEl): MiniEl | undefined => {
      if (el.id === id) return el;
      for (const c of el.children) {
        const match = walk(c);
        if (match) return match;
      }
      return undefined;
    };
    return walk(this.documentElement) || walk(this.head) || null;
  }
}
export function makeDocument() { return new MiniDoc(); }
export function makeDoc(text: string, atom: boolean) {
  const paraChildren: object[] = [];
  if (atom) paraChildren.push({ isAtom: true, type: { name: "composer-mention" }, content: { forEach() {} } });
  if (text) paraChildren.push({ isText: true, text, type: { name: "text" } });
  const para = { isAtom: false, type: { name: "paragraph" }, content: { forEach(fn: (child: object, index: number) => void) { paraChildren.forEach((c, i) => fn(c, i)); } } };
  return { isAtom: false, type: { name: "doc" }, content: { forEach(fn: (child: object, index: number) => void) { fn(para, 0); } } };
}

export function makeFakeEditor({ text = "", atom = false, composing = false } = {}) {
  const calls: { dispatch: object[]; focus: number; insertText: object[] } = {dispatch: [], focus: 0, insertText: []};
  const editorEl = new MiniEl("div", null);
  const tr = {
    _text: "", _from: 0, _to: 0, metas: {} as Record<string, unknown>,
    insertText(t: string, from: number, to: number) { this._text = t; this._from = from; this._to = to; calls.insertText.push({ text: t, from, to }); return this; },
    setMeta(k: string, v: unknown) { this.metas[k] = v; return this; },
  };
  const state = { doc: makeDoc(text, atom), selection: { from: 1, to: 1 }, tr };
  const view = {
    state, composing, dom: editorEl,
    dispatch(t: typeof tr) { calls.dispatch.push({ text: t._text, from: t._from, to: t._to, metas: { ...t.metas } }); },
    focus() { calls.focus += 1; },
  };
  const editor = { view, state };
  return { editor, editorEl, calls, view };
}

