// Inline ghost-text prompt suggestion overlay inside the main composer.
// Shows a single-line dimmed preview with a Tab hint, never mutates the
// composer until Tab is pressed, and guards DOM APIs for fake test DOMs.

import { plainDraftText } from "./chat-history";
import { scopeSignatureOf, type CompanionClient, type LoadedScope } from "./companion-client";
import { findMainComposerShell } from "./mascot-anchor";
import { collectComposerGuardState, evaluateFillGuards, inspectDocEmpty, safeFillComposer, type SafeFillResult } from "./tiptap-fill";

export interface GhostSuggestDeps {
  readonly document?: Document | null; readonly window?: Window | null;
  readonly safeFill?: (text: string) => SafeFillResult | { readonly filled: boolean; readonly reason?: string };
  readonly now?: () => number;
}
export interface GhostSuggestShowOpts {
  readonly sequence?: number;
  readonly scopeKey?: string;
  readonly guard?: () => boolean;
}
export interface GhostSuggestController {
  show(text: string, opts?: GhostSuggestShowOpts): boolean;
  showLive(draft: string, client: CompanionClient, isAutopilotEffective: () => boolean, opts?: { readonly automatic?: boolean }): boolean;
  revalidate(): void;
  clear(): void; reset(): void; dispose(): void; isVisible(): boolean; currentText(): string | null;
}

const GHOST_ID = "t3-hud-prompt-ghost";
const NATIVE_SUGGESTION_SELECTOR = '[data-prompt-suggestion],[data-slot="prompt-suggestion"],[data-testid="prompt-suggestion"]';
const PLACEHOLDER_SELECTOR = '[data-placeholder],[data-lexical-placeholder],[data-slot="composer-placeholder"]';
const INTERACTIVE_DESC_SELECTOR = 'button,input,textarea,select,a,[role="button"]';
const INTERACTIVE_TAGS: ReadonlySet<string> = new Set(["BUTTON", "INPUT", "TEXTAREA", "SELECT", "A"]);
const MAX_DISMISSED_SEQUENCES = 64;

type StyleRecord = Record<string, string>;
type EventTargetLike = {
  addEventListener: (type: string, listener: (ev: unknown) => void, capture?: boolean) => void;
  removeEventListener?: (type: string, listener: (ev: unknown) => void, capture?: boolean) => void;
};

function safeQuery(el: Element | null | undefined, selector: string): Element | null {
  try { return el?.querySelector?.(selector) ?? null; } catch { return null; }
}
function safeQueryAll(el: Element | null | undefined, selector: string): Element[] {
  try { const list = el?.querySelectorAll?.(selector); return list ? Array.from(list) : []; } catch { return []; }
}
function styleOf(el: unknown): StyleRecord | null {
  if (!el || typeof el !== "object" || !("style" in el)) return null;
  const st = (el as Record<string, unknown>)["style"];
  return st && typeof st === "object" ? (st as StyleRecord) : null;
}
function isEventTargetLike(value: unknown): value is EventTargetLike {
  return Boolean(value) && typeof value === "object" && typeof (value as Record<string, unknown>)["addEventListener"] === "function";
}
function finiteMetric(raw: string | null | undefined): number {
  const v = Number.parseFloat(raw || "0");
  return Number.isFinite(v) ? v : 0;
}
function evalGuard(guard: (() => boolean) | undefined): boolean {
  if (guard === undefined) return true;
  try { return guard() !== false; } catch { return false; }
}
function dismissKeyOf(scopeKey: string | undefined, sequence: number): string {
  return `${scopeKey ?? ""}:${sequence}`;
}
function blockedSync(s: string | undefined, automatic: boolean): boolean {
  return s === "waiting_user" || (automatic && s === "running");
}
function suggestionScope(client: CompanionClient): LoadedScope | null {
  const loaded = client.loadedScope();
  if (loaded) return loaded;
  const live = client.scopeNow();
  return live.ok ? { atEpoch: client.epoch(), remote: live.remote, sig: scopeSignatureOf(live.scope) } : null;
}

export function createGhostSuggestController(deps: GhostSuggestDeps = {}): GhostSuggestController {
  const doc = deps.document !== undefined ? deps.document : (typeof document !== "undefined" ? document : null);
  const win = deps.window !== undefined ? deps.window : (typeof window !== "undefined" ? window : null);
  let disposed = false, visible = false, filling = false, pendingListenerAttached = false, fullText = "", savedHostPosition = "";
  let activeSequence: number | null = null, activeScopeKey: string | undefined, activeGuard: (() => boolean) | undefined;
  let ghostEl: HTMLElement | null = null, activeEditor: Element | null = null, savedHost: Element | null = null;
  let savedEditorPlaceholder: { el: Element; value: string } | null = null;
  let pendingShow: { text: string; opts: GhostSuggestShowOpts; pendingScopeKey?: string; guard?: () => boolean } | null = null;
  const savedPlaceholders: Array<{ el: Element; visibility: string }> = [];
  const dismissedSequences = new Set<string>();
  const listeners: Array<() => void> = [];

  const removeListeners = (): void => {
    for (const off of listeners.splice(0)) { try { off(); } catch { /* detached */ } }
  };
  const addGuardedListener = (target: unknown, type: string, handler: (ev: unknown) => void, capture = true): void => {
    if (!isEventTargetLike(target)) return;
    try {
      target.addEventListener(type, handler, capture);
      listeners.push(() => { if (typeof target.removeEventListener === "function") target.removeEventListener(type, handler, capture); });
    } catch { /* unsupported target */ }
  };
  const recordDismissed = (scopeKey: string | undefined, sequence: number): void => {
    const key = dismissKeyOf(scopeKey, sequence);
    dismissedSequences.delete(key);
    dismissedSequences.add(key);
    while (dismissedSequences.size > MAX_DISMISSED_SEQUENCES) {
      const oldest = dismissedSequences.values().next().value;
      if (oldest === undefined) break;
      dismissedSequences.delete(oldest);
    }
  };
  const dismissCurrent = (): void => {
    if (activeSequence !== null) recordDismissed(activeScopeKey, activeSequence);
  };

  const clear = (): void => {
    pendingShow = null;
    pendingListenerAttached = false;
    removeListeners();
    if (ghostEl) { try { ghostEl.remove(); } catch { /* detached */ } ghostEl = null; }
    if (savedHost) {
      const hostStyle = styleOf(savedHost);
      if (hostStyle) hostStyle["position"] = savedHostPosition;
      savedHost = null; savedHostPosition = "";
    }
    if (savedEditorPlaceholder) {
      try { savedEditorPlaceholder.el.setAttribute("placeholder", savedEditorPlaceholder.value); } catch { /* ignore */ }
      savedEditorPlaceholder = null;
    }
    for (const item of savedPlaceholders.splice(0)) {
      const st = styleOf(item.el);
      if (st) st["visibility"] = item.visibility;
    }
    activeEditor = null; activeSequence = null; activeScopeKey = undefined; activeGuard = undefined; fullText = ""; visible = false;
  };

  const isTargetInEditor = (ev: Record<string, unknown>): boolean => {
    if (!activeEditor) return false;
    const target = ev["target"] as Node | null | undefined;
    if (target && (target === activeEditor || (typeof activeEditor.contains === "function" && activeEditor.contains(target)))) return true;
    const active = (doc as { activeElement?: Node | null } | null)?.activeElement ?? null;
    return Boolean(active && (active === activeEditor || (typeof activeEditor.contains === "function" && activeEditor.contains(active))));
  };

  const makeKeydownHandler = (fromEditor: boolean) => (rawEv: unknown): void => {
    if (!visible || filling) return;
    const ev = (rawEv && typeof rawEv === "object" ? rawEv : {}) as Record<string, unknown>;
    const key = typeof ev["key"] === "string" ? ev["key"] : "";
    if (!key) return;
    const noMods = !ev["shiftKey"] && !ev["ctrlKey"] && !ev["altKey"] && !ev["metaKey"];
    if (key === "Tab" && noMods && !ev["isComposing"]) {
      if (!fromEditor && !isTargetInEditor(ev)) return;
      if (safeQuery(savedHost ?? activeEditor?.parentElement ?? activeEditor, NATIVE_SUGGESTION_SELECTOR)) {
        dismissCurrent(); clear(); return;
      }
      try { (ev["preventDefault"] as (() => void) | undefined)?.(); } catch { /* ignore */ }
      try { (ev["stopImmediatePropagation"] as (() => void) | undefined)?.(); } catch { /* ignore */ }
      if (!evalGuard(activeGuard)) { clear(); return; }
      const textToFill = fullText, editorEl = activeEditor;
      filling = true;
      try {
        if (deps.safeFill) deps.safeFill(textToFill);
        else safeFillComposer(textToFill, { document: doc, editorElement: editorEl });
      } finally { filling = false; }
      dismissCurrent(); clear(); return;
    }
    if (key === "Escape" || key === "Enter" || (key.length === 1 && !ev["ctrlKey"] && !ev["altKey"] && !ev["metaKey"])) {
      dismissCurrent(); clear();
    }
  };

  const onEditorMutate = (): void => { if (!visible || filling) return; dismissCurrent(); clear(); };
  const onVisibilityChange = (): void => {
    if (disposed || !doc || (doc as { hidden?: boolean }).hidden === true) return;
    if (!pendingShow) return;
    const next = pendingShow;
    pendingShow = null;
    if (!evalGuard(next.guard)) { clear(); return; }
    show(next.text, next.opts);
  };

  const show = (text: string, opts: GhostSuggestShowOpts = {}): boolean => {
    if (!evalGuard(opts.guard)) { clear(); return false; }
    const clean = plainDraftText(typeof text === "string" ? text : "");
    const singleLine = clean.replace(/\s+/g, " ").trim();
    const seq = typeof opts.sequence === "number" && Number.isFinite(opts.sequence) ? opts.sequence : null;
    const seqKey = seq !== null ? dismissKeyOf(opts.scopeKey, seq) : null;
    if (!disposed && doc && (doc as { hidden?: boolean }).hidden === true) {
      clear();
      if (!singleLine || (seqKey !== null && dismissedSequences.has(seqKey))) return false;
      pendingShow = { text: clean, opts: { ...opts }, pendingScopeKey: opts.scopeKey, guard: opts.guard };
      if (!pendingListenerAttached) {
        addGuardedListener(doc, "visibilitychange", onVisibilityChange, true);
        pendingListenerAttached = true;
      }
      return false;
    }
    clear();
    if (disposed || !doc) return false;
    if (!singleLine) return false;
    if (seqKey !== null && dismissedSequences.has(seqKey)) return false;

    const shell = findMainComposerShell(doc);
    if (!shell || safeQuery(shell, NATIVE_SUGGESTION_SELECTOR)) return false;
    const editor = safeQuery(shell, '[data-testid="composer-editor"]') ?? shell;
    if (!editor) return false;

    const collected = collectComposerGuardState({ document: doc, editorElement: editor });
    if (collected.editor) {
      const inspected = inspectDocEmpty(collected.editor.state.doc);
      if (!inspected.docEmpty || inspected.hasComposerAtom || !evaluateFillGuards(collected.guards).ok) return false;
    } else {
      const domEmpty = (editor.textContent ?? "").trim().length === 0;
      if (!evaluateFillGuards({ ...collected.guards, docEmpty: domEmpty }).ok) return false;
    }

    const host = editor.parentElement || editor;
    const span = doc.createElement("span");
    span.id = GHOST_ID;
    span.setAttribute("aria-hidden", "true");
    span.textContent = `${singleLine}   ⇥ Tab`;

    let cs: CSSStyleDeclaration | null = null;
    try { if (win && typeof win.getComputedStyle === "function") cs = win.getComputedStyle(editor); } catch { cs = null; }
    const padL = finiteMetric(cs?.paddingLeft);
    const padT = finiteMetric(cs?.paddingTop);

    let leftPx = Math.max(0, Math.round(padL)), topPx = Math.max(0, Math.round(padT));
    try {
      if (host !== editor && typeof editor.getBoundingClientRect === "function" && typeof host.getBoundingClientRect === "function") {
        const er = editor.getBoundingClientRect(), hr = host.getBoundingClientRect();
        const dl = er.left - hr.left + padL, dt = er.top - hr.top + padT;
        if (Number.isFinite(er.left) && Number.isFinite(hr.left) && Number.isFinite(dl)) leftPx = Math.max(0, Math.round(dl));
        if (Number.isFinite(er.top) && Number.isFinite(hr.top) && Number.isFinite(dt)) topPx = Math.max(0, Math.round(dt));
      }
    } catch { leftPx = Math.max(0, Math.round(padL)); topPx = Math.max(0, Math.round(padT)); }

    const st = styleOf(span);
    if (st) {
      st["position"] = "absolute"; st["left"] = `${leftPx}px`; st["top"] = `${topPx}px`;
      if (cs?.font) st["font"] = cs.font;
      if (cs?.lineHeight) st["lineHeight"] = cs.lineHeight;
      if (cs?.color) st["color"] = cs.color;
      st["opacity"] = "0.48"; st["pointerEvents"] = "none"; st["whiteSpace"] = "pre";
      st["overflow"] = "hidden"; st["textOverflow"] = "ellipsis"; st["maxWidth"] = "calc(100% - 16px)"; st["zIndex"] = "1";
    }

    let hostPos = "";
    try { if (win && typeof win.getComputedStyle === "function") hostPos = win.getComputedStyle(host)?.position ?? ""; } catch { hostPos = ""; }
    const hostStyle = styleOf(host);
    if (!hostPos) hostPos = hostStyle?.["position"] ?? "";
    if (!hostPos || hostPos === "static") {
      savedHost = host; savedHostPosition = hostStyle?.["position"] ?? "";
      if (hostStyle) hostStyle["position"] = "relative";
    }

    try {
      const ph = editor.getAttribute?.("placeholder");
      if (ph !== null && ph !== undefined) {
        savedEditorPlaceholder = { el: editor, value: ph };
        editor.removeAttribute?.("placeholder");
      }
    } catch { /* ignore */ }

    const hiddenEls = new Set<Element>();
    const hidePlaceholder = (el: Element): void => {
      if (hiddenEls.has(el)) return;
      const pst = styleOf(el);
      if (!pst) return;
      hiddenEls.add(el);
      savedPlaceholders.push({ el, visibility: pst["visibility"] ?? "" });
      pst["visibility"] = "hidden";
    };

    for (const el of safeQueryAll(host, PLACEHOLDER_SELECTOR)) {
      if (el !== editor) hidePlaceholder(el);
    }

    const grid = host.parentElement;
    if (grid && grid.children) {
      let ariaPh = "";
      try { ariaPh = (editor.getAttribute?.("aria-placeholder") ?? "").trim(); } catch { ariaPh = ""; }
      let siblings: Element[] = [];
      try { siblings = Array.from(grid.children); } catch { siblings = []; }
      for (const el of siblings) {
        try {
          if (!el || el === host || el === editor || el.id === "t3-comp-mascot-host") continue;
          if (typeof el.contains === "function" && el.contains(editor)) continue;
          const tag = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
          if (INTERACTIVE_TAGS.has(tag) || (typeof el.getAttribute === "function" && el.getAttribute("role") === "button")) continue;
          if (typeof el.querySelector === "function" && el.querySelector(INTERACTIVE_DESC_SELECTOR)) continue;
          const cls = typeof el.className === "string" ? el.className : "";
          const tokenSet = new Set(cls.split(/\s+/).filter(Boolean));
          const hasPeToken = tokenSet.has("pointer-events-none");
          let isPeNone = hasPeToken || styleOf(el)?.["pointerEvents"] === "none";
          if (!isPeNone && win && typeof win.getComputedStyle === "function") {
            try { isPeNone = win.getComputedStyle(el)?.pointerEvents === "none"; } catch { isPeNone = false; }
          }
          if (!isPeNone) continue;
          const txt = (el.textContent ?? "").trim();
          if (!txt) continue;
          const matchAria = Boolean(ariaPh) && txt === ariaPh;
          const matchGrid = hasPeToken && tokenSet.has("col-start-1");
          if (!matchAria && !matchGrid) continue;
          hidePlaceholder(el);
        } catch { /* skip broken sibling without half-hiding */ }
      }
    }

    host.appendChild(span);
    ghostEl = span; activeEditor = editor; activeSequence = seq; activeScopeKey = opts.scopeKey; activeGuard = opts.guard; fullText = clean; visible = true;

    addGuardedListener(win, "keydown", makeKeydownHandler(false), true);
    addGuardedListener(editor, "keydown", makeKeydownHandler(true), true);
    addGuardedListener(editor, "beforeinput", onEditorMutate, true);
    addGuardedListener(editor, "input", onEditorMutate, true);
    addGuardedListener(editor, "compositionstart", onEditorMutate, true);
    addGuardedListener(doc, "visibilitychange", onVisibilityChange, true);
    pendingListenerAttached = true;
    return true;
  };

  const showLive = (
    draft: string,
    client: CompanionClient,
    isAutopilotEffective: () => boolean,
    opts?: { readonly automatic?: boolean },
  ): boolean => {
    const target = suggestionScope(client);
    if (!target) { clear(); return false; }
    const isAuto = opts?.automatic === true;
    const atSeq = client.state.threadState?.sync?.sequence;
    const canShowLive = (): boolean => {
      try {
        if (client.epoch() !== target.atEpoch) return false;
        const live = client.scopeNow();
        if (!live.ok || live.remote !== target.remote || scopeSignatureOf(live.scope) !== target.sig) return false;
        const loaded = client.loadedScope();
        if (loaded && (loaded.atEpoch !== target.atEpoch || loaded.remote !== target.remote || loaded.sig !== target.sig)) return false;
        const thread = client.state.threadState;
        const curSeq = thread?.sync?.sequence;
        if (isAuto && atSeq !== undefined && curSeq !== undefined && curSeq !== atSeq) return false;
        return !isAutopilotEffective() && !thread?.muted && !blockedSync(thread?.sync?.state, isAuto)
          && client.state.lastFinal?.verdict !== "waiting_user"
          && client.state.lastFinal?.decision_kind !== "ask_decision";
      } catch { return false; }
    };
    return show(draft, { sequence: isAuto ? atSeq : undefined, scopeKey: target.sig, guard: canShowLive });
  };

  const revalidate = (): void => {
    const guard = visible ? activeGuard : (pendingShow ? (pendingShow.guard ?? pendingShow.opts.guard) : undefined);
    if ((visible || pendingShow) && !evalGuard(guard)) clear();
  };

  return {
    show, showLive, revalidate, clear,
    reset(): void { clear(); },
    dispose(): void { disposed = true; clear(); dismissedSequences.clear(); },
    isVisible: (): boolean => visible,
    currentText: (): string | null => (visible ? fullText : null),
  };
}
