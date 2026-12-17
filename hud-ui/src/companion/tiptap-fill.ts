// P0-2 verified Tiptap/ProseMirror safe composer fill.
// Fills ONLY an empty composer, in a single paste-meta transaction.
// Never simulates Enter, never submits a turn.

import { findMainComposerShell } from "./mascot-anchor";

export interface PmNodeLike {
  readonly isAtom?: boolean;
  readonly isText?: boolean;
  readonly text?: string;
  readonly textContent?: string;
  readonly type?: { readonly name?: string } | string | null;
  readonly content?: { readonly forEach?: (fn: (child: PmNodeLike, offset: number) => void) => void } | null;
  readonly children?: readonly PmNodeLike[];
}

export interface PmTransactionLike {
  setMeta(key: string, value: unknown): PmTransactionLike;
}

export interface PmStateLike {
  readonly doc: PmNodeLike;
  readonly selection: { readonly from: number; readonly to: number };
  readonly tr: { insertText(text: string, from: number, to: number): PmTransactionLike };
}

export interface PmViewLike {
  readonly state: PmStateLike;
  readonly composing?: boolean;
  readonly editable?: boolean;
  readonly dom?: { readonly getAttribute?: (name: string) => string | null } | null;
  dispatch(tr: PmTransactionLike): void;
  focus?(): void;
}

export interface ResolvedEditor {
  readonly view: PmViewLike;
  readonly state: PmStateLike;
  readonly isEditable?: boolean;
}

export type FillBlockReason =
  | "editor_unavailable"
  | "non_empty_doc"
  | "composer_atom"
  | "composing"
  | "answering_question"
  | "has_attachments"
  | "has_queued_turn"
  | "editor_not_editable"
  | "empty_text"
  | "dispatch_failed";

export interface FillGuardInput {
  readonly docEmpty: boolean;
  readonly hasComposerAtom: boolean;
  readonly composing: boolean;
  readonly answeringQuestion: boolean;
  readonly hasAttachments: boolean;
  readonly hasQueuedTurn: boolean;
  readonly editable?: boolean;
}

export type FillGuardResult = { readonly ok: true } | { readonly ok: false; readonly reason: FillBlockReason };

export interface SafeFillResult {
  readonly filled: boolean;
  readonly reason?: FillBlockReason;
}

export interface SafeFillOptions {
  readonly document?: Document | null;
  readonly editorElement?: Element | null;
  readonly editor?: unknown;
  readonly answeringQuestion?: boolean;
  readonly hasAttachments?: boolean;
  readonly hasQueuedTurn?: boolean;
  readonly guardInput?: FillGuardInput;
}

function nodeTypeName(node: PmNodeLike): string {
  const t = node.type;
  if (typeof t === "string") return t;
  return t && typeof t.name === "string" ? t.name : "";
}

/** Walk a ProseMirror doc: collect concatenated text and flag atom/composer nodes. */
export function inspectDocEmpty(doc: PmNodeLike | null | undefined): {
  readonly docEmpty: boolean;
  readonly hasComposerAtom: boolean;
  readonly text: string;
} {
  let text = "";
  let hasComposerAtom = false;
  const visit = (node: PmNodeLike): void => {
    const name = nodeTypeName(node);
    if (name.startsWith("composer-")) {
      hasComposerAtom = true;
      return;
    }
    if (typeof node.text === "string") {
      text += node.text;
      return;
    }
    if (node.isText === true && typeof node.textContent === "string") {
      text += node.textContent;
      return;
    }
    if (node.isAtom === true && name !== "text") {
      hasComposerAtom = true;
      return;
    }
    const content = node.content;
    if (content && typeof content.forEach === "function") {
      content.forEach((child) => visit(child));
      return;
    }
    if (Array.isArray(node.children)) {
      for (const child of node.children) visit(child);
    }
  };
  if (doc) visit(doc);
  return { docEmpty: text.length === 0, hasComposerAtom, text };
}

/** The empty-state guards. Any failure means: do not overwrite the composer. */
export function evaluateFillGuards(input: FillGuardInput): FillGuardResult {
  if (input.hasComposerAtom) return { ok: false, reason: "composer_atom" };
  if (input.editable === false) return { ok: false, reason: "editor_not_editable" };
  if (input.answeringQuestion) return { ok: false, reason: "answering_question" };
  if (!input.docEmpty) return { ok: false, reason: "non_empty_doc" };
  if (input.composing) return { ok: false, reason: "composing" };
  if (input.hasAttachments) return { ok: false, reason: "has_attachments" };
  if (input.hasQueuedTurn) return { ok: false, reason: "has_queued_turn" };
  return { ok: true };
}

function asRecord(v: unknown): Record<string, unknown> | null {
  return v !== null && typeof v === "object" ? (v as Record<string, unknown>) : null;
}

function isPmStateLike(v: unknown): v is PmStateLike {
  const rec = asRecord(v);
  if (!rec) return false;
  if (!asRecord(rec["doc"])) return false;
  const selection = asRecord(rec["selection"]);
  if (!selection || typeof selection["from"] !== "number" || typeof selection["to"] !== "number") return false;
  const tr = asRecord(rec["tr"]);
  return Boolean(tr && typeof tr["insertText"] === "function");
}

function isPmViewLike(v: unknown): v is PmViewLike {
  const rec = asRecord(v);
  return Boolean(rec && typeof rec["dispatch"] === "function" && isPmStateLike(rec["state"]));
}

function normalizeEditor(candidate: unknown): ResolvedEditor | null {
  const rec = asRecord(candidate);
  if (!rec) return null;
  const view = isPmViewLike(rec["view"]) ? rec["view"] : null;
  const state = view ? view.state : isPmStateLike(rec["state"]) ? rec["state"] : null;
  if (!view || !state) return null;
  const isEditable = typeof rec["isEditable"] === "boolean" ? rec["isEditable"] : undefined;
  return isEditable !== undefined ? { view, state, isEditable } : { view, state };
}

/**
 * Resolve a Tiptap editor from a composer element: `el.editor`, an ancestor's
 * `.editor`, or ProseMirror `view.dom.editor` (the editor hung off the DOM).
 */
export function resolveTiptapEditor(el: Element | null | undefined): ResolvedEditor | null {
  if (!el || typeof el !== "object") return null;
  const seen = new Set<unknown>();
  const tryElement = (node: unknown): ResolvedEditor | null => {
    const rec = asRecord(node);
    if (!rec || seen.has(rec)) return null;
    seen.add(rec);
    const direct = normalizeEditor(rec["editor"]);
    if (direct) return direct;
    const view = asRecord(rec["view"]);
    const domEditor = view ? asRecord(view["dom"]) : null;
    if (domEditor) {
      const fromDom = normalizeEditor(domEditor["editor"]);
      if (fromDom) return fromDom;
      const self = normalizeEditor({ view: rec["view"], state: asRecord(view?.["state"]) });
      if (self) return self;
    }
    return null;
  };
  let cursor: unknown = el;
  for (let depth = 0; depth < 5 && cursor; depth++) {
    const hit = tryElement(cursor);
    if (hit) return hit;
    cursor = asRecord(cursor)?.["parentElement"] ?? null;
  }
  const query = (el as Element).querySelector?.bind(el);
  if (typeof query === "function") {
    try {
      const inner = query('[data-testid="composer-editor"]');
      if (inner && inner !== el) {
        const hit = tryElement(inner);
        if (hit) return hit;
      }
    } catch {
      // selector unsupported in this DOM — fail closed below
    }
  }
  return null;
}

function safeQuery(el: Element | null | undefined, selector: string): Element | null {
  try {
    return el?.querySelector?.(selector) ?? null;
  } catch {
    return null;
  }
}

function safeClosest(el: Element | null | undefined, selector: string): Element | null {
  try {
    return el?.closest?.(selector) ?? null;
  } catch {
    return null;
  }
}

export function composerHasAttachments(shell: Element | null | undefined): boolean {
  if (!shell) return false;
  return Boolean(
    safeQuery(shell, '[data-testid="composer-attachment"]') ||
    safeQuery(shell, '[data-slot="composer-attachment"]') ||
    safeQuery(shell, "[data-attachment]"),
  );
}

export function composerIsAnsweringQuestion(el: Element | null | undefined): boolean {
  if (!el) return false;
  try {
    if (el.getAttribute?.("data-answering-question") === "true") return true;
    if (el.getAttribute?.("data-answer-mode") === "true") return true;
  } catch { /* fall through to shell scan */ }
  const host = safeClosest(el, '[data-answering-question="true"]');
  if (host) return true;
  const shell = safeClosest(el, '[data-slot="composer-shell"]') ?? el;
  try {
    if (shell.querySelector?.('[data-testid*="question"]')) return true;
    if (shell.querySelector?.('[data-answering-question="true"]')) return true;
    if (shell.querySelector?.('[data-answer-mode="true"]')) return true;
    if (shell.querySelector?.('[data-testid="composer-answer-mode"]')) return true;
  } catch { /* selector unsupported — manual walk below */ }
  try {
    const all = shell.querySelectorAll?.("[data-testid]");
    if (all) {
      for (let i = 0; i < all.length; i += 1) {
        const node = all[i];
        const tid = node?.getAttribute?.("data-testid") ?? "";
        if (tid.toLowerCase().includes("question")) return true;
      }
    }
  } catch { /* ignore */ }
  return false;
}

export function composerHasQueuedTurn(shell: Element | null | undefined): boolean {
  if (!shell) return false;
  return Boolean(
    safeQuery(shell, '[data-queued-turn="true"]') || safeQuery(shell, "[data-testid='composer-queued-turn']"),
  );
}

export interface CollectedGuardState {
  readonly editor: ResolvedEditor | null;
  readonly editorElement: Element | null;
  readonly guards: FillGuardInput;
}

function editorEditableOf(editor: ResolvedEditor | null, editorElement: Element | null): boolean | undefined {
  if (editor?.isEditable === false) return false;
  if (editor?.view.editable === false) return false;
  try {
    if (editorElement?.getAttribute?.("contenteditable") === "false") return false;
  } catch { /* ignore */ }
  try {
    if (editor?.view.dom?.getAttribute?.("contenteditable") === "false") return false;
  } catch { /* ignore */ }
  return undefined;
}

export function collectComposerGuardState(opts: SafeFillOptions): CollectedGuardState {
  const doc = opts.document ?? (typeof document !== "undefined" ? document : null);
  const editorElement = opts.editorElement ?? (doc ? findComposerEditorElement(doc) : null);
  const editor = opts.editor !== undefined ? normalizeEditor(opts.editor) : resolveTiptapEditor(editorElement);
  const shell = editorElement
    ? safeClosest(editorElement, '[data-slot="composer-shell"]') ?? editorElement
    : null;
  const inspected = editor ? inspectDocEmpty(editor.state.doc) : { docEmpty: false, hasComposerAtom: false, text: "" };
  // The composer marks an answer draft with a NUL-prefixed "answer" payload.
  const answerMarkerText = inspected.text.startsWith("\u0000answer");
  return {
    editor,
    editorElement,
    guards: {
      docEmpty: inspected.docEmpty,
      hasComposerAtom: inspected.hasComposerAtom,
      composing: editor?.view.composing === true,
      // Only an explicit true forces the guard; false/undefined defer to real DOM state.
      answeringQuestion: opts.answeringQuestion === true || answerMarkerText || composerIsAnsweringQuestion(editorElement),
      hasAttachments: opts.hasAttachments ?? composerHasAttachments(shell),
      hasQueuedTurn: opts.hasQueuedTurn ?? composerHasQueuedTurn(shell),
      editable: editorEditableOf(editor, editorElement),
    },
  };
}

function findComposerEditorElement(doc: Document): Element | null {
  try {
    // Lock onto the MAIN chat composer (side-chat/subagent/dialog shells excluded).
    const shell = findMainComposerShell(doc);
    if (!shell) return null;
    return safeQuery(shell, '[data-testid="composer-editor"]') ?? shell;
  } catch {
    return null;
  }
}

/**
 * Fill the composer with `text` iff every guard passes. Callers degrade to
 * copy-to-clipboard + draft preview on any blocked result.
 */
export function safeFillComposer(text: string, opts: SafeFillOptions = {}): SafeFillResult {
  if (!text || !text.trim()) return { filled: false, reason: "empty_text" };
  const collected = collectComposerGuardState(opts);
  const editor = collected.editor;
  if (!editor) return { filled: false, reason: "editor_unavailable" };
  const guards = opts.guardInput ?? collected.guards;
  const verdict = evaluateFillGuards(guards);
  if (!verdict.ok) return { filled: false, reason: verdict.reason };
  try {
    const { from, to } = editor.state.selection;
    if (!Number.isFinite(from) || !Number.isFinite(to)) return { filled: false, reason: "editor_unavailable" };
    let tr = editor.state.tr.insertText(text, from, to);
    const meta1 = tr.setMeta("composerClipboardEdit", "paste") as PmTransactionLike | undefined;
    if (meta1 && typeof meta1 === "object") tr = meta1;
    const meta2 = tr.setMeta("closeHistory", true) as PmTransactionLike | undefined;
    if (meta2 && typeof meta2 === "object") tr = meta2;
    editor.view.dispatch(tr);
    if (typeof editor.view.focus === "function") editor.view.focus();
    else (collected.editorElement as HTMLElement | null)?.focus?.();
    return { filled: true };
  } catch {
    return { filled: false, reason: "dispatch_failed" };
  }
}
