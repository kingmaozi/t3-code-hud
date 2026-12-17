// Inline ghost-text prompt suggestion overlay inside the main composer.
// Shows a single-line dimmed preview with a Tab hint, never mutates the
// composer until Tab is pressed, and guards DOM APIs for fake test DOMs.

import { findMainComposerShell } from "./mascot-anchor";
import { collectComposerGuardState, evaluateFillGuards, inspectDocEmpty, safeFillComposer, type SafeFillResult } from "./tiptap-fill";

export interface GhostSuggestDeps {
  readonly document?: Document | null; readonly window?: Window | null;
  readonly safeFill?: (text: string) => SafeFillResult | { readonly filled: boolean; readonly reason?: string };
  readonly now?: () => number;
}
export interface GhostSuggestShowOpts { readonly sequence?: number; }
export interface GhostSuggestController {
  show(text: string, opts?: GhostSuggestShowOpts): boolean;
  clear(): void; reset(): void; dispose(): void; isVisible(): boolean; currentText(): string | null;
}

const GHOST_ID = "t3-hud-prompt-ghost";
const NATIVE_SUGGESTION_SELECTOR = '[data-prompt-suggestion],[data-slot="prompt-suggestion"],[data-testid="prompt-suggestion"]';
const PLACEHOLDER_SELECTOR = '[data-placeholder],[data-lexical-placeholder],[data-slot="composer-placeholder"]';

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

export function createGhostSuggestController(deps: GhostSuggestDeps = {}): GhostSuggestController {
  const doc = deps.document !== undefined ? deps.document : (typeof document !== "undefined" ? document : null);
  const win = deps.window !== undefined ? deps.window : (typeof window !== "undefined" ? window : null);
  let disposed = false, visible = false, filling = false, pendingListenerAttached = false, fullText = "", savedHostPosition = "";
  let activeSequence: number | null = null, ghostEl: HTMLElement | null = null;
  let activeEditor: Element | null = null, savedHost: Element | null = null;
  let savedEditorPlaceholder: { el: Element; value: string } | null = null;
  let pendingShow: { text: string; opts: GhostSuggestShowOpts } | null = null;
  const savedPlaceholders: Array<{ el: Element; visibility: string }> = [];
  const dismissedSequences = new Set<number>();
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
  const dismissCurrent = (): void => { if (activeSequence !== null) dismissedSequences.add(activeSequence); };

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
    activeEditor = null; activeSequence = null; fullText = ""; visible = false;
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
    show(next.text, next.opts);
  };

  const show = (text: string, opts: GhostSuggestShowOpts = {}): boolean => {
    const raw = typeof text === "string" ? text : "";
    const singleLine = raw.replace(/\s+/g, " ").trim();
    const seq = typeof opts.sequence === "number" && Number.isFinite(opts.sequence) ? opts.sequence : null;
    if (!disposed && doc && (doc as { hidden?: boolean }).hidden === true) {
      if (!singleLine || (seq !== null && dismissedSequences.has(seq))) return false;
      pendingShow = { text: raw, opts: { ...opts } };
      if (!pendingListenerAttached) {
        addGuardedListener(doc, "visibilitychange", onVisibilityChange, true);
        pendingListenerAttached = true;
      }
      return false;
    }
    clear();
    if (disposed || !doc) return false;
    if (!singleLine) return false;
    if (seq !== null && dismissedSequences.has(seq)) return false;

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

    let leftPx = 0, topPx = 0;
    try {
      if (host !== editor && typeof editor.getBoundingClientRect === "function" && typeof host.getBoundingClientRect === "function") {
        const er = editor.getBoundingClientRect(), hr = host.getBoundingClientRect();
        if (Number.isFinite(er.left) && Number.isFinite(hr.left)) leftPx = Math.max(0, Math.round(er.left - hr.left));
        if (Number.isFinite(er.top) && Number.isFinite(hr.top)) topPx = Math.max(0, Math.round(er.top - hr.top));
      }
    } catch { leftPx = 0; topPx = 0; }

    let cs: CSSStyleDeclaration | null = null;
    try { if (win && typeof win.getComputedStyle === "function") cs = win.getComputedStyle(editor); } catch { cs = null; }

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

    for (const el of safeQueryAll(host, PLACEHOLDER_SELECTOR)) {
      if (el === editor) continue;
      const pst = styleOf(el);
      if (!pst) continue;
      savedPlaceholders.push({ el, visibility: pst["visibility"] ?? "" });
      pst["visibility"] = "hidden";
    }

    host.appendChild(span);
    ghostEl = span; activeEditor = editor; activeSequence = seq; fullText = raw.trim(); visible = true;

    addGuardedListener(win, "keydown", makeKeydownHandler(false), true);
    addGuardedListener(editor, "keydown", makeKeydownHandler(true), true);
    addGuardedListener(editor, "beforeinput", onEditorMutate, true);
    addGuardedListener(editor, "input", onEditorMutate, true);
    addGuardedListener(editor, "compositionstart", onEditorMutate, true);
    addGuardedListener(doc, "visibilitychange", onVisibilityChange, true);
    pendingListenerAttached = true;
    return true;
  };

  return {
    show, clear,
    reset(): void { clear(); dismissedSequences.clear(); },
    dispose(): void { disposed = true; clear(); dismissedSequences.clear(); },
    isVisible: (): boolean => visible,
    currentText: (): string | null => (visible ? fullText : null),
  };
}
