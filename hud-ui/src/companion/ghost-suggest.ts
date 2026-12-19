// Inline ghost-text prompt suggestion overlay inside the main composer (3-line clamped, Tab to fill).
import { plainDraftText } from "./chat-history";
import { scopeSignatureOf, type CompanionClient, type LoadedScope } from "./companion-client";
import { createGhostCandidateStore, type SuggestionCandidate, type SuggestionSource } from "./ghost-candidate";
import { findMainSendButton } from "./autopilot";
import { findMainComposerShell } from "./mascot-anchor";
import { collectComposerGuardState, evaluateFillGuards, inspectDocEmpty, safeFillComposer, type SafeFillResult } from "./tiptap-fill";
export interface GhostSuggestDeps {
  readonly document?: Document | null; readonly window?: Window | null;
  readonly safeFill?: (text: string) => SafeFillResult | { readonly filled: boolean; readonly reason?: string }; readonly now?: () => number;
  readonly onAutoDismiss?: (info: { readonly sequence: number; readonly scopeSignature: string }) => void;
}
export interface GhostSuggestShowOpts {
  readonly sequence?: number; readonly scopeKey?: string; readonly guard?: () => boolean;
  readonly readSync?: () => { sequence?: number; state?: string } | null;
  readonly source?: SuggestionSource; readonly exchangeId?: string | null; readonly sourceSequence?: number | null;
}
export interface GhostLiveOpts { readonly automatic?: boolean; readonly source?: SuggestionSource; readonly exchangeId?: string | null; readonly isTaskRunning?: () => boolean }
export interface GhostSuggestController {
  show(text: string, opts?: GhostSuggestShowOpts): boolean;
  showCandidate(candidate: SuggestionCandidate): boolean;
  showLive(draft: string, client: CompanionClient, isAutopilotEffective: () => boolean, opts?: GhostLiveOpts): boolean;
  suspend(): void; invalidate(): void; dismiss(): void;
  beginSending(): void; confirmSending(): void; failSending(): void;
  currentCandidate(): SuggestionCandidate | null; revalidate(): void;
  clear(): void; reset(): void; dispose(): void; isVisible(): boolean; currentText(): string | null; isComposerEmpty(): boolean; wasDismissed(sequence: number, scopeKey?: string): boolean;
}
const GHOST_ID = "t3-hud-prompt-ghost";
const NATIVE_SUGGESTION_SELECTOR = '[data-prompt-suggestion],[data-slot="prompt-suggestion"],[data-testid="prompt-suggestion"]';
const PLACEHOLDER_SELECTOR = '[data-placeholder],[data-lexical-placeholder],[data-slot="composer-placeholder"]';
const INTERACTIVE_DESC_SELECTOR = 'button,input,textarea,select,a,[role="button"]';
const INTERACTIVE_TAGS: ReadonlySet<string> = new Set(["BUTTON", "INPUT", "TEXTAREA", "SELECT", "A"]);
const MAX_DISMISSED_SEQUENCES = 64;
type StyleRecord = Record<string, string>;
type EventTargetLike = { addEventListener: (type: string, listener: (ev: unknown) => void, capture?: boolean) => void; removeEventListener?: (type: string, listener: (ev: unknown) => void, capture?: boolean) => void };
type MutationObserverLike = { observe: (target: Node, options?: MutationObserverInit) => void; disconnect: () => void };
type MutationObserverCtor = new (callback: () => void) => MutationObserverLike;
function isMutationObserverCtor(value: unknown): value is MutationObserverCtor { return typeof value === "function"; }
function resolveMutationObserverCtor(w: (Window & { readonly MutationObserver?: unknown }) | null): MutationObserverCtor | null {
  const fromWin = w && "MutationObserver" in w ? w.MutationObserver : undefined;
  if (isMutationObserverCtor(fromWin)) return fromWin;
  if (typeof MutationObserver === "function") return MutationObserver;
  return null;
}
function safeQuery(el: Element | null | undefined, selector: string): Element | null { try { return el?.querySelector?.(selector) ?? null; } catch { return null; } }
function safeQueryAll(el: Element | null | undefined, selector: string): Element[] { try { const list = el?.querySelectorAll?.(selector); return list ? Array.from(list) : []; } catch { return []; } }
function styleOf(el: unknown): StyleRecord | null {
  if (!el || typeof el !== "object" || !("style" in el)) return null;
  const st = (el as Record<string, unknown>)["style"];
  return st && typeof st === "object" ? (st as StyleRecord) : null;
}
function isEventTargetLike(value: unknown): value is EventTargetLike { return Boolean(value) && typeof value === "object" && typeof (value as Record<string, unknown>)["addEventListener"] === "function"; }
function finiteMetric(raw: string | null | undefined): number { const v = Number.parseFloat(raw || "0"); return Number.isFinite(v) ? v : 0; }
function evalGuard(guard: (() => boolean) | undefined): boolean { if (guard === undefined) return true; try { return guard() !== false; } catch { return false; } }
function dismissKeyOf(scopeKey: string | undefined, sequence: number): string { return `${scopeKey ?? ""}:${sequence}`; }
function blockedSync(s: string | undefined, automatic: boolean): boolean { return s === "waiting_user" || (automatic && s === "running"); }
function suggestionScope(client: CompanionClient): LoadedScope | null {
  const loaded = client.loadedScope(); if (loaded) return loaded;
  const live = client.scopeNow();
  return live.ok ? { atEpoch: client.epoch(), remote: live.remote, sig: scopeSignatureOf(live.scope) } : null;
}
function lastExchangeId(client: CompanionClient, fallbackSig: string): string {
  const turns = client.state.chatTurns;
  const last = Array.isArray(turns) && turns.length > 0 ? turns[turns.length - 1] : undefined;
  if (last?.id !== undefined && last.id !== null) return String(last.id);
  if (last?.createdAtMs !== undefined && last.createdAtMs !== null) return String(last.createdAtMs);
  return `${fallbackSig}:turns:${Array.isArray(turns) ? turns.length : 0}`;
}
export function createGhostSuggestController(deps: GhostSuggestDeps = {}): GhostSuggestController {
  const doc = deps.document !== undefined ? deps.document : (typeof document !== "undefined" ? document : null);
  const win = deps.window !== undefined ? deps.window : (typeof window !== "undefined" ? window : null);
  const store = createGhostCandidateStore();
  type ViewState = "none" | "visible" | "suspended" | "sending";
  let viewState: ViewState = "none", disposed = false, visible = false, filling = false, pendingListenerAttached = false, globalListenersAttached = false;
  let readSync: GhostSuggestShowOpts["readSync"], sendingSequence: number | undefined;
  let sendTimer: ReturnType<typeof setTimeout> | undefined;
  const stopSending = (): void => { clearTimeout(sendTimer); sendTimer = undefined; sendingSequence = undefined; };
  let fullText = "", savedHostPosition = "";
  let activeSequence: number | null = null, activeScopeKey: string | undefined, activeGuard: (() => boolean) | undefined;
  let ghostEl: HTMLElement | null = null, activeEditor: Element | null = null, boundEditor: Element | null = null, savedHost: Element | null = null;
  let editorObserver: MutationObserverLike | null = null;
  let mutateFrame: number | null = null;
  let savedEditorPlaceholder: { el: Element; value: string } | null = null;
  let pendingShow: { text: string; opts: GhostSuggestShowOpts; pendingScopeKey?: string; guard?: () => boolean } | null = null;
  const savedPlaceholders: Array<{ el: Element; visibility: string }> = [], dismissedSequences = new Set<string>(), listeners: Array<() => void> = [], editorDisposers: Array<() => void> = [];
  const cancelFrame = (): void => {
    if (mutateFrame === null) return;
    const id = mutateFrame; mutateFrame = null;
    try { if (win && typeof win.cancelAnimationFrame === "function") win.cancelAnimationFrame(id); } catch { /* ignore */ }
  };
  const removeListeners = (): void => { for (const off of listeners.splice(0)) { try { off(); } catch { /* detached */ } } globalListenersAttached = false; pendingListenerAttached = false; };
  const removeEditorListeners = (): void => {
    if (editorObserver) { try { editorObserver.disconnect(); } catch { /* detached */ } editorObserver = null; }
    for (const off of editorDisposers.splice(0)) { try { off(); } catch { /* detached */ } }
    boundEditor = null;
  };
  const addGuardedListener = (target: unknown, type: string, handler: (ev: unknown) => void, capture = true, bucket: Array<() => void> = listeners): void => {
    if (!isEventTargetLike(target)) return;
    try { target.addEventListener(type, handler, capture); bucket.push(() => { if (typeof target.removeEventListener === "function") target.removeEventListener(type, handler, capture); }); } catch { /* unsupported target */ }
  };
  const recordDismissedKey = (key: string): void => {
    dismissedSequences.delete(key); dismissedSequences.add(key);
    while (dismissedSequences.size > MAX_DISMISSED_SEQUENCES) {
      const oldest = dismissedSequences.values().next().value;
      if (oldest === undefined) break;
      dismissedSequences.delete(oldest);
    }
  };
  const teardownView = (): void => {
    if (ghostEl) { try { ghostEl.remove(); } catch { /* detached */ } ghostEl = null; }
    if (savedHost) { const hostStyle = styleOf(savedHost); if (hostStyle) hostStyle["position"] = savedHostPosition; savedHost = null; savedHostPosition = ""; }
    if (savedEditorPlaceholder) { try { savedEditorPlaceholder.el.setAttribute("placeholder", savedEditorPlaceholder.value); } catch { /* ignore */ } savedEditorPlaceholder = null; }
    for (const item of savedPlaceholders.splice(0)) { const st = styleOf(item.el); if (st) st["visibility"] = item.visibility; }
    visible = false;
  };
  const resetActiveFields = (): void => { activeEditor = null; activeSequence = null; activeScopeKey = undefined; activeGuard = undefined; fullText = ""; };
  const invalidate = (): void => { cancelFrame(); stopSending(); readSync = undefined; pendingShow = null; teardownView(); removeListeners(); removeEditorListeners(); store.invalidate(); resetActiveFields(); viewState = "none"; };
  const clear = (): void => { invalidate(); };
  const suspend = (): void => { if (!store.current()) { teardownView(); viewState = "none"; return; } teardownView(); store.suspend(); viewState = "suspended"; };
  const dismiss = (): void => {
    const cand = store.current();
    let autoInfo: { readonly sequence: number; readonly scopeSignature: string } | null = null;
    if (cand) {
      if (cand.source === "auto" && cand.sourceSequence !== null) {
        recordDismissedKey(dismissKeyOf(cand.scopeSignature, cand.sourceSequence));
        autoInfo = { sequence: cand.sourceSequence, scopeSignature: cand.scopeSignature };
      }
    } else if (activeSequence !== null) {
      recordDismissedKey(dismissKeyOf(activeScopeKey, activeSequence));
      autoInfo = { sequence: activeSequence, scopeSignature: activeScopeKey ?? "" };
    }
    invalidate();
    if (autoInfo) { try { deps.onAutoDismiss?.(autoInfo); } catch { /* ignore */ } }
  };
  const beginSending = (): void => {
    if (!store.current() || viewState === "sending") return;
    sendingSequence = readSync?.()?.sequence;
    teardownView(); store.suspend(); viewState = "sending";
    sendTimer = setTimeout(failSending, 1200);
  };
  const confirmSending = (): void => { if (viewState === "sending") invalidate(); };
  const progressed = (): boolean => {
    const sync = readSync?.();
    return sync?.state === "running" || (sendingSequence !== undefined && sync?.sequence !== sendingSequence);
  };
  const isTargetInEditor = (ev: Record<string, unknown>): boolean => {
    const editorRef = activeEditor ?? boundEditor; if (!editorRef) return false;
    const target = ev["target"] as Node | null | undefined;
    if (target) return target === editorRef || (typeof editorRef.contains === "function" && editorRef.contains(target));
    const active = (doc as { activeElement?: Node | null } | null)?.activeElement ?? null;
    return Boolean(active && (active === editorRef || (typeof editorRef.contains === "function" && editorRef.contains(active))));
  };
  const findEligibleEditor = (): Element | null => {
    if (disposed || !doc) return null;
    const shell = findMainComposerShell(doc);
    if (!shell || safeQuery(shell, NATIVE_SUGGESTION_SELECTOR)) return null;
    const editor = safeQuery(shell, '[data-testid="composer-editor"]') ?? shell;
    if (!editor) return null;
    const collected = collectComposerGuardState({ document: doc, editorElement: editor });
    if (collected.editor) {
      const inspected = inspectDocEmpty(collected.editor.state.doc);
      if (!inspected.docEmpty || inspected.hasComposerAtom || !evaluateFillGuards(collected.guards).ok) return null;
    } else {
      const domEmpty = (editor.textContent ?? "").trim().length === 0;
      if (!evaluateFillGuards({ ...collected.guards, docEmpty: domEmpty }).ok) return null;
    }
    return editor;
  };
  const cheapNonEmpty = (): boolean => {
    try {
      if (!doc) return false;
      let editor = boundEditor;
      if (!editor) {
        const shell = findMainComposerShell(doc);
        editor = shell ? (safeQuery(shell, '[data-testid="composer-editor"]') ?? shell) : null;
      }
      return editor ? (editor.textContent ?? "").trim().length > 0 : false;
    } catch { return false; }
  };
  const isEditorEmptyNow = (): boolean => {
    try {
      if (!doc) return false;
      const shell = findMainComposerShell(doc);
      const editor = boundEditor ?? (shell ? (safeQuery(shell, '[data-testid="composer-editor"]') ?? shell) : null);
      if (!editor) return false;
      const collected = collectComposerGuardState({ document: doc, editorElement: editor });
      if (collected.editor) { const inspected = inspectDocEmpty(collected.editor.state.doc); return inspected.docEmpty && !inspected.hasComposerAtom; }
      return (editor.textContent ?? "").trim().length === 0;
    } catch { return false; }
  };
  const makeKeydownHandler = (fromEditor: boolean) => (rawEv: unknown): void => {
    if (filling) return;
    const ev = (rawEv && typeof rawEv === "object" ? rawEv : {}) as Record<string, unknown>;
    const key = typeof ev["key"] === "string" ? ev["key"] : ""; if (!key) return;
    const noMods = !ev["shiftKey"] && !ev["ctrlKey"] && !ev["altKey"] && !ev["metaKey"], composing = Boolean(ev["isComposing"]);
    if (!fromEditor && !isTargetInEditor(ev)) return;
    if (key === "Tab" && noMods && !composing) {
      if (viewState !== "visible") return;
      if (findEligibleEditor() !== activeEditor) { revalidate(); return; }
      try { (ev["preventDefault"] as (() => void) | undefined)?.(); } catch { /* ignore */ }
      try { (ev["stopImmediatePropagation"] as (() => void) | undefined)?.(); } catch { /* ignore */ }
      if (!evalGuard(activeGuard)) { if (store.current()?.source === "auto") invalidate(); else suspend(); return; }
      const textToFill = store.current()?.text ?? fullText, editorEl = activeEditor;
      filling = true;
      try { if (deps.safeFill) deps.safeFill(textToFill); else safeFillComposer(textToFill, { document: doc, editorElement: editorEl }); } finally { filling = false; }
      suspend(); return;
    }
    if (key === "Escape" && !composing) { if (store.current() || visible) dismiss(); return; }
    if (key === "Enter" && noMods && !composing) { if (store.current() && !isEditorEmptyNow()) beginSending(); return; }
    if (key.length === 1 && !ev["ctrlKey"] && !ev["altKey"] && !ev["metaKey"]) { if (viewState === "visible") suspend(); }
  };
  const ensureEditorListeners = (editor: Element): void => {
    if (boundEditor === editor) return;
    removeEditorListeners(); boundEditor = editor;
    const shell = findMainComposerShell(doc);
    addGuardedListener(shell, "click", raw => {
      const button = findMainSendButton(doc);
      const target = (raw as Event).target as Node | null;
      if (button && target && button.contains(target)) beginSending();
    }, true, editorDisposers);
    addGuardedListener(editor, "keydown", makeKeydownHandler(true), true, editorDisposers);
    addGuardedListener(editor, "keyup", onEditorMutate, true, editorDisposers);
    addGuardedListener(editor, "beforeinput", onEditorMutate, true, editorDisposers);
    addGuardedListener(editor, "input", onEditorMutate, true, editorDisposers);
    addGuardedListener(editor, "cut", onEditorMutate, true, editorDisposers);
    addGuardedListener(editor, "paste", onEditorMutate, true, editorDisposers);
    addGuardedListener(editor, "compositionstart", onCompositionStart, true, editorDisposers);
    addGuardedListener(editor, "compositionend", onEditorMutate, true, editorDisposers);
    const ObserverCtor = resolveMutationObserverCtor(win);
    if (ObserverCtor) {
      try {
        const obs = new ObserverCtor(() => {
          if (filling || (viewState === "visible" && isEditorEmptyNow())) return;
          onEditorMutate();
        });
        obs.observe(editor, { childList: true, characterData: true, subtree: true });
        editorObserver = obs;
      } catch { editorObserver = null; }
    }
  };
  const rebindIfEditorReplaced = (): void => {
    if (!doc) return;
    const shell = findMainComposerShell(doc);
    const editor = shell ? (safeQuery(shell, '[data-testid="composer-editor"]') ?? shell) : null;
    if (editor === boundEditor || !store.current()) return;
    if (visible) suspend();
    activeEditor = null;
    removeEditorListeners();
    if (editor) ensureEditorListeners(editor);
  };
  const onCompositionStart = (): void => { if (filling) return; rebindIfEditorReplaced(); if (viewState === "sending" || !store.current()) return; suspend(); };
  const flushMutate = (): void => {
    if (filling) return;
    rebindIfEditorReplaced();
    if (viewState === "sending" || !store.current()) return;
    if (isEditorEmptyNow() && evalGuard(activeGuard)) { const cur = store.current(); if (cur) showCandidate(cur); } else { suspend(); }
  };
  const onEditorMutate = (): void => {
    if (filling) return;
    if (!visible && store.current() && cheapNonEmpty()) return;
    if (win && typeof win.requestAnimationFrame === "function") {
      if (mutateFrame !== null) return;
      mutateFrame = win.requestAnimationFrame(() => { mutateFrame = null; flushMutate(); });
    } else {
      flushMutate();
    }
  };
  const onVisibilityChange = (): void => {
    if (disposed || !doc || (doc as { hidden?: boolean }).hidden === true || !pendingShow) return;
    const next = pendingShow; pendingShow = null;
    if (!evalGuard(next.guard ?? next.opts.guard)) { invalidate(); return; }
    show(next.text, next.opts);
  };
  const attachGlobalListenersOnce = (): void => {
    if (globalListenersAttached) return;
    addGuardedListener(win, "keydown", makeKeydownHandler(false), true);
    if (!pendingListenerAttached) { addGuardedListener(doc, "visibilitychange", onVisibilityChange, true); pendingListenerAttached = true; }
    globalListenersAttached = true;
  };

  const renderView = (editor: Element, candidate: SuggestionCandidate, opts?: { readonly guard?: () => boolean; readonly sequence?: number | null; readonly scopeKey?: string }): boolean => {
    if (!doc) return false;
    teardownView();
    const host = editor.parentElement || editor, span = doc.createElement("span");
    span.id = GHOST_ID; span.className = "t3-comp-ghost"; span.setAttribute("aria-hidden", "true"); span.textContent = candidate.text;
    const badge = doc.createElement("span");
    badge.className = "t3-comp-ghost-tab-badge"; badge.textContent = "⇥ Tab";
    const badgeSt = styleOf(badge);
    if (badgeSt) { badgeSt["position"] = "absolute"; badgeSt["right"] = "0"; badgeSt["bottom"] = "0"; badgeSt["opacity"] = "0.7"; }
    span.appendChild(badge);
    let cs: CSSStyleDeclaration | null = null;
    try { if (win && typeof win.getComputedStyle === "function") cs = win.getComputedStyle(editor); } catch { cs = null; }
    const padL = finiteMetric(cs?.paddingLeft), padT = finiteMetric(cs?.paddingTop);
    let leftPx = Math.max(0, Math.round(padL)), topPx = Math.max(0, Math.round(padT));
    try {
      if (host !== editor && typeof editor.getBoundingClientRect === "function" && typeof host.getBoundingClientRect === "function") {
        const er = editor.getBoundingClientRect(), hr = host.getBoundingClientRect(), dl = er.left - hr.left + padL, dt = er.top - hr.top + padT;
        if (Number.isFinite(er.left) && Number.isFinite(hr.left) && Number.isFinite(dl)) leftPx = Math.max(0, Math.round(dl));
        if (Number.isFinite(er.top) && Number.isFinite(hr.top) && Number.isFinite(dt)) topPx = Math.max(0, Math.round(dt));
      }
    } catch { leftPx = Math.max(0, Math.round(padL)); topPx = Math.max(0, Math.round(padT)); }
    const st = styleOf(span);
    if (st) {
      st["position"] = "absolute"; st["left"] = `${leftPx}px`; st["top"] = `${topPx}px`;
      if (cs?.font) st["font"] = cs.font; if (cs?.lineHeight) st["lineHeight"] = cs.lineHeight; if (cs?.color) st["color"] = cs.color;
      st["opacity"] = "0.48"; st["pointerEvents"] = "none"; st["whiteSpace"] = "pre-wrap"; st["overflowWrap"] = "anywhere"; st["display"] = "-webkit-box";
      st["WebkitLineClamp"] = "3"; st["WebkitBoxOrient"] = "vertical"; st["overflow"] = "hidden"; st["maxWidth"] = "calc(100% - 16px)"; st["zIndex"] = "1";
    }
    let hostPos = "";
    try { if (win && typeof win.getComputedStyle === "function") hostPos = win.getComputedStyle(host)?.position ?? ""; } catch { hostPos = ""; }
    const hostStyle = styleOf(host);
    if (!hostPos) hostPos = hostStyle?.["position"] ?? "";
    if (!hostPos || hostPos === "static") { savedHost = host; savedHostPosition = hostStyle?.["position"] ?? ""; if (hostStyle) hostStyle["position"] = "relative"; }
    try {
      const ph = editor.getAttribute?.("placeholder");
      if (ph !== null && ph !== undefined) { savedEditorPlaceholder = { el: editor, value: ph }; editor.removeAttribute?.("placeholder"); }
    } catch { /* ignore */ }
    const hiddenEls = new Set<Element>();
    const hidePlaceholder = (el: Element): void => {
      if (hiddenEls.has(el)) return;
      const pst = styleOf(el); if (!pst) return;
      hiddenEls.add(el); savedPlaceholders.push({ el, visibility: pst["visibility"] ?? "" }); pst["visibility"] = "hidden";
    };
    for (const el of safeQueryAll(host, PLACEHOLDER_SELECTOR)) { if (el !== editor) hidePlaceholder(el); }
    const grid = host.parentElement;
    if (grid && grid.children) {
      let ariaPh = "", siblings: Element[] = [];
      try { ariaPh = (editor.getAttribute?.("aria-placeholder") ?? "").trim(); } catch { ariaPh = ""; }
      try { siblings = Array.from(grid.children); } catch { siblings = []; }
      for (const el of siblings) {
        try {
          if (!el || el === host || el === editor || el.id === "t3-comp-mascot-host") continue;
          if (typeof el.contains === "function" && el.contains(editor)) continue;
          const tag = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
          if (INTERACTIVE_TAGS.has(tag) || (typeof el.getAttribute === "function" && el.getAttribute("role") === "button")) continue;
          if (typeof el.querySelector === "function" && el.querySelector(INTERACTIVE_DESC_SELECTOR)) continue;
          const cls = typeof el.className === "string" ? el.className : "", tokenSet = new Set(cls.split(/\s+/).filter(Boolean)), hasPeToken = tokenSet.has("pointer-events-none");
          let isPeNone = hasPeToken || styleOf(el)?.["pointerEvents"] === "none";
          if (!isPeNone && win && typeof win.getComputedStyle === "function") { try { isPeNone = win.getComputedStyle(el)?.pointerEvents === "none"; } catch { isPeNone = false; } }
          if (!isPeNone) continue;
          const txt = (el.textContent ?? "").trim(); if (!txt) continue;
          const matchAria = Boolean(ariaPh) && txt === ariaPh, matchGrid = hasPeToken && tokenSet.has("col-start-1");
          if (!matchAria && !matchGrid) continue;
          hidePlaceholder(el);
        } catch { /* skip broken sibling without half-hiding */ }
      }
    }
    host.appendChild(span); ghostEl = span; activeEditor = editor;
    if (opts) { activeSequence = opts.sequence ?? null; activeScopeKey = opts.scopeKey; activeGuard = opts.guard; }
    fullText = candidate.text; visible = true; viewState = "visible"; store.resume();
    attachGlobalListenersOnce(); ensureEditorListeners(editor);
    return true;
  };
  const showCandidate = (candidate: SuggestionCandidate): boolean => {
    if (disposed || !doc || !candidate.text.trim()) return false;
    const isExternal = store.current()?.id !== candidate.id;
    if (candidate.source === "auto" && candidate.sourceSequence !== null && dismissedSequences.has(dismissKeyOf(candidate.scopeSignature, candidate.sourceSequence))) {
      if (isExternal) clear();
      return false;
    }
    if (isExternal) store.set({ text: candidate.text, scopeSignature: candidate.scopeSignature, sourceSequence: candidate.sourceSequence, exchangeId: candidate.exchangeId, source: candidate.source });
    const editor = findEligibleEditor(); if (!editor) return false;
    const cur = store.current() ?? candidate;
    return renderView(editor, cur, isExternal ? { sequence: cur.source === "auto" ? cur.sourceSequence : null, scopeKey: cur.scopeSignature } : undefined);
  };
  const failSending = (): void => {
    const cur = store.current();
    if (viewState !== "sending" || !cur) return;
    if (progressed()) { confirmSending(); return; }
    if (!evalGuard(activeGuard)) { invalidate(); return; }
    stopSending(); suspend(); showCandidate(cur);
  };
  const show = (text: string, opts: GhostSuggestShowOpts = {}): boolean => {
    if (!evalGuard(opts.guard)) { pendingShow = null; suspend(); return false; }
    const clean = plainDraftText(typeof text === "string" ? text : "");
    const seq = typeof opts.sequence === "number" && Number.isFinite(opts.sequence) ? opts.sequence : null;
    const srcSeq = typeof opts.sourceSequence === "number" && Number.isFinite(opts.sourceSequence) ? opts.sourceSequence : seq;
    const source: SuggestionSource = opts.source ?? (srcSeq !== null ? "auto" : "manual"), exchangeId = opts.exchangeId ? String(opts.exchangeId) : null;
    const dismissKey = source === "auto" && srcSeq !== null ? dismissKeyOf(opts.scopeKey, srcSeq) : null;
    if (!disposed && doc && (doc as { hidden?: boolean }).hidden === true) {
      clear();
      if (!clean.trim() || (dismissKey !== null && dismissedSequences.has(dismissKey))) return false;
      pendingShow = { text: clean, opts: { ...opts }, pendingScopeKey: opts.scopeKey, guard: opts.guard };
      if (!pendingListenerAttached) { addGuardedListener(doc, "visibilitychange", onVisibilityChange, true); pendingListenerAttached = true; }
      return false;
    }
    if (disposed || !doc || !clean.trim()) { clear(); return false; }
    if (dismissKey !== null && dismissedSequences.has(dismissKey)) { clear(); return false; }
    const editor = findEligibleEditor();
    stopSending(); readSync = opts.readSync;
    pendingShow = null;
    const candidate = store.set({ text: clean, scopeSignature: opts.scopeKey ?? "", sourceSequence: srcSeq, exchangeId, source });
    if (!editor) {
      activeGuard = opts.guard; activeScopeKey = opts.scopeKey; activeSequence = source === "auto" ? srcSeq : null;
      suspend(); rebindIfEditorReplaced(); attachGlobalListenersOnce(); return false;
    }
    return renderView(editor, candidate, { guard: opts.guard, sequence: source === "auto" ? srcSeq : null, scopeKey: opts.scopeKey });
  };
  const showLive = (draft: string, client: CompanionClient, isAutopilotEffective: () => boolean, opts?: GhostLiveOpts): boolean => {
    const target = suggestionScope(client); if (!target) { clear(); return false; }
    const isAuto = opts?.automatic === true, source: SuggestionSource = opts?.source ?? (isAuto ? "auto" : "manual");
    const atSeq = client.state.threadState?.sync?.sequence, exchangeId = source === "manual" ? (opts?.exchangeId ?? lastExchangeId(client, target.sig)) : null;
    const v3 = (): boolean => typeof client.isProtocolV3 === "function" && client.isProtocolV3();
    const initialTurn = client.state.chatTurns?.at(-1), atGen = client.state.threadState?.generation, atV3 = v3();
    let latestId = exchangeId;
    const canShowLive = (): boolean => {
      try {
        if (client.epoch() !== target.atEpoch) return false;
        const live = client.scopeNow();
        if (!live.ok || live.remote !== target.remote || scopeSignatureOf(live.scope) !== target.sig) return false;
        const loaded = client.loadedScope();
        if (loaded && (loaded.atEpoch !== target.atEpoch || loaded.remote !== target.remote || loaded.sig !== target.sig)) return false;
        if (source === "manual" && client.state.chatTurns?.length) {
          const nowId = lastExchangeId(client, target.sig);
          if (nowId !== latestId) {
            const tail = client.state.chatTurns.at(-1);
            // The first history refresh assigns the optimistic assistant turn its server id.
            if (latestId !== exchangeId || initialTurn?.id != null || tail?.id == null
                || tail.role !== "assistant" || tail.text !== initialTurn?.text || tail.draftPrompt !== initialTurn?.draftPrompt) return false;
            latestId = nowId;
          }
        }
        const thread = client.state.threadState, curSeq = thread?.sync?.sequence;
        if (source === "auto" && atSeq !== undefined && curSeq !== undefined && curSeq !== atSeq) return false;
        // Generation bump (chat:clear), protocol downgrade, backend L2 and a running task revoke the ghost.
        if ((atGen !== undefined && thread?.generation !== atGen) || (atV3 && !v3()) || thread?.supervisionLevel === "l2") return false;
        if (source === "auto" && opts?.isTaskRunning?.() === true) return false;
        return !isAutopilotEffective() && !thread?.muted && !blockedSync(thread?.sync?.state, source === "auto") && client.state.lastFinal?.verdict !== "waiting_user" && client.state.lastFinal?.decision_kind !== "ask_decision";
      } catch { return false; }
    };
    return show(draft, { sequence: source === "auto" ? atSeq : undefined, scopeKey: target.sig, guard: canShowLive, readSync: () => client.state.threadState?.sync ?? null, source, exchangeId, sourceSequence: atSeq ?? null });
  };
  const revalidate = (): void => {
    rebindIfEditorReplaced();
    if (pendingShow) { const pendingGuard = pendingShow.guard ?? pendingShow.opts.guard; if (!evalGuard(pendingGuard)) invalidate(); return; }
    if (viewState === "sending") { if (progressed()) confirmSending(); else if (!evalGuard(activeGuard)) invalidate(); return; }
    const cur = store.current(); if (!cur) return;
    if (!evalGuard(activeGuard)) { if (cur.source === "auto") invalidate(); else suspend(); return; }
    if (visible && findEligibleEditor() !== activeEditor) suspend();
    if (viewState === "suspended" && isEditorEmptyNow()) showCandidate(cur);
  };
  return {
    show, showCandidate, showLive, suspend, invalidate, dismiss, beginSending, confirmSending, failSending,
    currentCandidate: (): SuggestionCandidate | null => store.current(), revalidate, clear,
    reset(): void { clear(); }, dispose(): void { disposed = true; cancelFrame(); clear(); dismissedSequences.clear(); },
    isVisible: (): boolean => visible, currentText: (): string | null => (visible ? fullText : null),
    isComposerEmpty: (): boolean => (disposed || cheapNonEmpty() ? false : isEditorEmptyNow()),
    wasDismissed: (sequence: number, scopeKey?: string): boolean => dismissedSequences.has(dismissKeyOf(scopeKey, sequence)),
  };
}
