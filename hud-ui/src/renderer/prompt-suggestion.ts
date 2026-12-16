import { findComposerShell } from "./layout";
import { readFiberThreadProjection } from "./projection";
import { getRouteHint, toEpochMs } from "./router-hint";

type Row = Record<string, unknown>;
type Entry = { role: "user" | "assistant"; text: string };
type Step = { text: string; status: string };
interface Turn {
  threadId: string;
  runId: string;
  key: string;
  status: string;
  completed: number | null;
  projection: Row;
}

function rows(value: unknown): Row[] {
  return Array.isArray(value) ? value : [];
}

export function promptTurn(p: Row, state: Row, route: string): Turn | null {
  const thread = p.thread as Row | undefined;
  const lineage = thread?.lineage as Row | undefined;
  const isMain = thread?.parentThreadId === null || (
    thread?.parentThreadId === undefined && lineage?.parentThreadId === null && !lineage?.relationshipToParent
  );
  const selection = thread?.modelSelection as Row | undefined;
  const provider = selection?.provider || selection?.instanceId || thread?.providerInstanceId || thread?.provider;
  if (!thread || !isMain || typeof thread.id !== "string" || !thread.id || provider !== "antigravity") return null;
  const last = rows(p.runs).at(-1);
  const run = (p.latestRun || thread.latestRun || state.latestRun || last) as Row | undefined;
  const runId = run?.id || run?.runId;
  if (!run || typeof runId !== "string" || !runId || (run.threadId && run.threadId !== thread.id)) return null;
  const native = (state.promptSuggestion ?? p.promptSuggestion ?? thread.promptSuggestion) as Row | undefined;
  if (native?.runId === runId && typeof native.text === "string" && native.text.trim()) return null;
  const driver = run.driver || run.provider || (run.nativeTurnRef as Row | undefined)?.driver || run.providerInstanceId;
  if (driver && driver !== "antigravity") return null;
  if (last && last !== run && ["preparing", "queued", "running", "starting", "in_progress", "waiting"].includes(String(last.status)) && last.id !== runId) return null;
  return {
    threadId: thread.id, runId, key: JSON.stringify([state.environmentId ?? thread.environmentId ?? route.split(/[?#]/, 1)[0], thread.id, runId]),
    status: String(run.status), completed: toEpochMs(run.completedAt ?? run.completedMs), projection: p,
  };
}

function activeTurn(): Turn | null {
  const route = getRouteHint();
  let result: Turn | null = null;
  if (route) readFiberThreadProjection(route, (p, state) => { result = promptTurn(p, state, route); });
  return result;
}

function domMessages(threadId: string) {
  const chat = document.querySelector("[data-chat-column]");
  if (!chat) return null;
  const excluded = '[id^="t3-hud-"],#t3-sidecar-hub-root,[data-side-chat-pane],[data-tool-call],[data-timeline-row-kind="tool"],details:not([open]),[hidden],[aria-hidden="true"]';
  const elements = chat.querySelectorAll<HTMLElement>('[data-message-role="user"],[data-message-role="assistant"]');
  return recentMessages(elements.length, (index, userOnly) => {
    const el = elements[index]!;
    if (userOnly && el.dataset.messageRole !== "user") return null;
    if (el.closest(excluded) || !el.getClientRects().length) return null;
    const copy = el.cloneNode(true) as HTMLElement;
    copy.querySelectorAll(excluded + ",button,script,style").forEach(node => node.remove());
    copy.querySelectorAll("pre").forEach(node => { if ((node.textContent || "").length > 400) node.textContent = "[code omitted]"; });
    return readMessage({ role: el.dataset.messageRole, text: copy.textContent, createdBy: el.dataset.createdBy, threadId: el.dataset.threadId }, threadId);
  });
}

function clip(text: string, limit: number): string {
  if (text.length <= limit) return text;
  const keep = limit - 5;
  const head = Math.floor(keep * 0.45);
  // Don't leave unpaired UTF-16 surrogates at either cut in the RPC payload.
  return text.slice(0, head).replace(/[\uD800-\uDBFF]$/, "") + "\n...\n" +
    text.slice(head - keep).replace(/^[\uDC00-\uDFFF]/, "");
}

function readMessage(outer: Row | undefined, threadId: string): Entry | null {
  if (!outer || (outer.threadId && outer.threadId !== threadId)) return null;
  const m = (outer.item || outer) as Row;
  const pay = m.payload as Row | undefined;
  const kind = m.kind || m.type;
  const role = m.role || pay?.role || (kind === "user_message" ? "user" : kind === "assistant_message" ? "assistant" : "");
  if ((role !== "user" && role !== "assistant") || (m.threadId && m.threadId !== threadId) ||
      (pay?.threadId && pay.threadId !== threadId) || outer.delegatedCompletion || m.delegatedCompletion || pay?.delegatedCompletion ||
      (role === "user" && [outer.createdBy, m.createdBy, pay?.createdBy].includes("agent"))) return null;
  const raw = m.text ?? pay?.text ?? m.content;
  if (typeof raw !== "string" || !raw.trim() || /^(?:Delegated task\b|\[T3 Code: the agent in T3 thread\b)/i.test(raw.trimStart())) return null;
  const text = raw.replace(/(```|~~~)([\s\S]*?)\1/g, (all, _fence, code: string) => code.length > 400 ? "[code omitted]" : all).trim();
  return { role, text };
}

function recentMessages(length: number, read: (index: number, userOnly: boolean) => Entry | null) {
  const messages: Entry[] = [];
  let users = 0;
  let start = length;
  while (start > 0 && users < 5) {
    // Only keep the conclusion of consecutive assistant progress messages.
    const userOnly = messages[0]?.role === "assistant";
    const entry = read(--start, userOnly);
    if (!entry || (userOnly && entry.role !== "user")) continue;
    if (entry.role === "user") users++;
    messages.unshift(entry);
  }
  const user = [...messages].reverse().find(m => m.role === "user");
  if (!user) return null;
  let first = messages.find(m => m.role === "user")!;
  for (let i = 0; i < start; i++) {
    const entry = read(i, true);
    if (entry?.role === "user") {
      first = entry;
      break;
    }
  }
  return { messages, user, originalRequest: clip(first.text, 450) };
}

export function promptContext(p: Row, threadId: string) {
  const thread = p.thread as Row;
  let history = null;
  for (const candidate of [p.messages, thread.messages, p.turnItems, p.items]) {
    const source = rows(candidate);
    history = recentMessages(source.length, i => readMessage(source[i], threadId));
    if (history) break;
  }
  history ??= domMessages(threadId);
  if (!history) return null;
  const { messages, user, originalRequest } = history;
  const threadTitle = typeof thread.title === "string" ? clip(thread.title.trim(), 80) : "";
  const branch = typeof thread.branch === "string" ? clip(thread.branch.trim(), 60) : "";
  const plan = rows(p.plans).slice().reverse().find(x => x && (!x.threadId || x.threadId === threadId) && x.status !== "superseded");
  const steps = rows(plan?.steps ?? p.planSteps ?? (p.plan as Row | undefined)?.steps);
  const activeSteps = steps.length ? steps : window.__t3SidecarHub?.promptPlan?.(threadId) || [];
  const planSteps: Step[] = activeSteps.filter(s => s && typeof s.text === "string" && /^(pending|in[-_]progress|running)$/.test(String(s.status)))
    .slice(0, 5).map(s => ({ text: clip(String(s.text), 90), status: String(s.status) }));
  const language = /[\u3400-\u9fff]/.test(user.text) ? "zh" : "en";
  const assistant = [...messages].reverse().find(m => m.role === "assistant");
  user.text = clip(user.text, 800);
  if (assistant) assistant.text = clip(assistant.text, 1400);
  let budget = 5200 - originalRequest.length - threadTitle.length - branch.length - user.text.length -
    (assistant?.text.length ?? 0) - planSteps.reduce((n, s) => n + s.text.length, 0);
  const earlier = messages.filter(m => m !== user && m !== assistant).sort((a, b) => a.text.length - b.text.length);
  for (const [i, msg] of earlier.entries()) {
    msg.text = clip(msg.text, Math.min(350, Math.floor(budget / (earlier.length - i))));
    budget -= msg.text.length;
  }
  return { messages, originalRequest, threadTitle, branch, planSteps, language };
}

function emptyEditor(): HTMLElement | null {
  const shell = findComposerShell();
  const editor = Array.from(shell?.querySelectorAll<HTMLElement>('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]') || [])
    .find(el => el.isConnected && el.getClientRects().length && !el.closest('[data-side-chat-pane],[hidden],[inert],[aria-hidden="true"]'));
  if (!editor || editor.matches(":disabled,[readonly]")) return null;
  const draft = editor.tagName === "TEXTAREA" ? (editor as HTMLTextAreaElement).value : editor.textContent;
  if (draft || editor.querySelector('img,[contenteditable="false"]') ||
      shell?.querySelector('[data-prompt-suggestion],[data-slot="prompt-suggestion"],[data-testid="prompt-suggestion"]')) return null;
  return editor;
}

function ghost(editor: HTMLElement, text: string): () => void {
  const hint = document.createElement("span");
  hint.id = "t3-hud-prompt-ghost";
  hint.setAttribute("aria-hidden", "true");
  hint.textContent = text + "   ⇥ Tab";
  const css = getComputedStyle(editor);
  const rect = editor.getBoundingClientRect();
  const host = editor.parentElement!;
  const pos = host.style.position;
  const parent = host.getBoundingClientRect();
  Object.assign(hint.style, {
    position: "absolute", pointerEvents: "none", zIndex: "1", overflow: "hidden", whiteSpace: "pre", textOverflow: "ellipsis",
    font: css.font, lineHeight: css.lineHeight, color: css.color, opacity: "0.48",
    top: rect.top - parent.top + parseFloat(css.paddingTop) + "px", left: rect.left - parent.left + parseFloat(css.paddingLeft) + "px",
    maxWidth: "calc(100% - 16px)",
  });
  const placeholder = editor.getAttribute("placeholder");
  const sibling = host.querySelector<HTMLElement>('[data-placeholder],[data-lexical-placeholder],[data-slot="composer-placeholder"]');
  const visibility = sibling?.style.visibility;
  const needsPosition = getComputedStyle(host).position === "static";
  host.appendChild(hint);
  if (needsPosition) host.style.position = "relative";
  if (placeholder) editor.removeAttribute("placeholder");
  if (sibling && !sibling.contains(editor) && !editor.contains(sibling)) sibling.style.visibility = "hidden";
  return () => {
    hint.remove();
    if (placeholder && !editor.hasAttribute("placeholder")) editor.setAttribute("placeholder", placeholder);
    if (sibling && visibility != null) sibling.style.visibility = visibility;
    host.style.position = pos;
  };
}

function insertPrompt(editor: HTMLElement, text: string): boolean {
  try {
    if (editor.tagName === "TEXTAREA") {
      (editor as HTMLTextAreaElement).setRangeText(text, 0, 0, "end");
    } else {
      const selection = document.getSelection();
      if (!selection || !editor.contains(selection.anchorNode) || !editor.contains(selection.focusNode)) return false;
      if (document.execCommand("insertText", false, text)) return true;
      // A beforeinput handler may have moved the caret or replaced the composer.
      if (!editor.isContentEditable || emptyEditor() !== editor || selection.rangeCount !== 1) return false;
      const range = selection.getRangeAt(0);
      if (!editor.contains(range.startContainer) || !editor.contains(range.endContainer)) return false;
      const node = document.createTextNode(text);
      range.insertNode(node);
      range.setStartAfter(node);
      range.collapse(true);
      selection.removeAllRanges();
      selection.addRange(range);
    }
    editor.dispatchEvent(new InputEvent("input", { bubbles: true, inputType: "insertText", data: text }));
    return true;
  } catch {
    return false;
  }
}

export function installPromptSuggestions() {
  const ws = window.__t3HudWsRpcState;
  const settled = new Set<string>();
  const cached = new Map<string, string>();
  const dismissed = new Set<string>();
  const failures = new Map<string, number>();
  let delivered = "";
  let running = "";
  let current: { turn: Pick<Turn, "threadId" | "runId" | "key">; editor: HTMLElement; text: string } | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let removeGhost: (() => void) | undefined;
  let enabled: boolean | undefined;
  let generation = 0;
  let configEpoch = 0;
  let closed = false;
  let inserting = false;

  function remember(key: string, text?: string): void {
    settled.add(key);
    if (settled.size > 256) settled.delete(settled.values().next().value!);
    if (text) {
      cached.set(key, text);
      if (cached.size > 64) cached.delete(cached.keys().next().value!);
    }
  }

  function cancel(): void {
    generation++;
    clearTimeout(timer);
    current = null;
    removeGhost?.();
    removeGhost = undefined;
  }

  function valid(turn: Pick<Turn, "threadId" | "runId" | "key">, editor: HTMLElement): boolean {
    return enabled !== false && !document.hidden && current?.turn.key === turn.key && emptyEditor() === editor &&
      !ws?.hasNativePromptSuggestion(turn.threadId, turn.runId);
  }

  function deliver(job: { turn: Pick<Turn, "threadId" | "runId" | "key">; editor: HTMLElement; text: string }, text: string): void {
    if (!ws?.hasPromptSubscription(job.turn.threadId) || ws.injectPromptSuggestion(job.turn.threadId, job.turn.runId, text) !== true) {
      job.text = text;
      try {
        removeGhost = ghost(job.editor, text);
      } catch {
        // Also release cached jobs when the composer disappears during mount.
        cancel();
        return;
      }
    }
    delivered = job.turn.key;
  }

  function failed(key: string): void {
    const n = (failures.get(key) || 0) + 1;
    failures.set(key, n);
    if (failures.size > 256) failures.delete(failures.keys().next().value!);
    if (n >= 2) remember(key);
  }

  async function predict(ticket: number): Promise<void> {
    const epoch = configEpoch;
    const job = current;
    if (!job || generation !== ticket) return;
    try {
      if (enabled === undefined) {
        const data = await window.__t3HubRpc?.("promptSuggestion:config:get") as { ok?: boolean; config?: { enabled?: boolean } } | undefined;
        if (epoch !== configEpoch || ticket !== generation) return;
        if (!data?.ok || typeof data.config?.enabled !== "boolean") return failed(job.turn.key);
        enabled = data.config.enabled;
        if (!enabled) return;
      }
      const turn = activeTurn();
      if (!turn || turn.status !== "completed" || !valid(turn, job.editor)) return;
      const { threadId, runId } = turn;
      const context = promptContext(turn.projection, threadId);
      if (!context) { remember(turn.key); return; }
      const reply = await window.__t3HubRpc?.("promptSuggestion:predict", { threadId, runId, ...context }) as Row | undefined;
      if (epoch !== configEpoch || closed) return;
      if (!reply?.ok) return failed(turn.key);
      const text = typeof reply.suggestion === "string" ? reply.suggestion.trim() : "";
      if (enabled !== false && !dismissed.has(turn.key) && !ws?.hasNativePromptSuggestion(threadId, runId)) {
        remember(turn.key, text || undefined);
      }
      if (ticket !== generation || !text) return;
      const now = activeTurn();
      if (!now || now.status !== "completed" || !valid(now, job.editor)) return;
      deliver(job, text);
    } catch {
      // Suggestions are optional. Never log context, gateway responses or drafts.
      if (epoch === configEpoch && !closed) failed(job.turn.key);
    } finally {
      if (generation === ticket && !removeGhost) cancel();
    }
  }

  function check(provider?: string | null): void {
    if (enabled === false || (provider && provider !== "antigravity")) {
      running = "";
      delivered = "";
      if (current) cancel();
      return;
    }
    const turn = activeTurn();
    if (current && (!turn || turn.status !== "completed" || !valid(turn, current.editor))) cancel();
    if (!turn || delivered && delivered !== turn.key) delivered = "";
    const transitioned = turn && running === turn.key;
    running = turn && ["preparing", "queued", "running", "in_progress", "starting", "waiting"].includes(turn.status) ? turn.key : "";
    if (!turn || turn.status !== "completed" || current || delivered === turn.key) return;
    const editor = emptyEditor();
    if (!editor || ws?.hasNativePromptSuggestion(turn.threadId, turn.runId)) return;
    const saved = cached.get(turn.key);
    if (saved) {
      current = { turn: { threadId: turn.threadId, runId: turn.runId, key: turn.key }, editor, text: "" };
      deliver(current, saved);
      if (!removeGhost) current = null;
      return;
    }
    if (settled.has(turn.key)) return;
    const age = turn.completed == null ? Infinity : Date.now() - turn.completed;
    if (!transitioned && (age < 0 || age > 1800000)) return;
    current = { turn: { threadId: turn.threadId, runId: turn.runId, key: turn.key }, editor, text: "" };
    const ticket = ++generation;
    timer = setTimeout(() => void predict(ticket), 300);
  }

  const unsubscribe = ws?.onNativePromptSuggestion((thread, run) => {
    if (current?.turn.threadId === thread && current.turn.runId === run) cancel();
  });
  function configure(event: Event): void {
    configEpoch++;
    enabled = (event as CustomEvent).detail?.enabled !== false;
    cached.clear();
    settled.clear();
    dismissed.clear();
    failures.clear();
    delivered = "";
    cancel();
    if (enabled) check();
  }
  function onVisibility(): void {
    if (document.hidden) cancel();
  }
  function dismiss(key: string): void {
    dismissed.add(key);
    if (dismissed.size > 256) dismissed.delete(dismissed.values().next().value!);
    cached.delete(key);
    remember(key);
  }
  function edited(event: Event): void {
    if (!inserting && current?.editor.contains(event.target as Node)) {
      dismiss(current.turn.key);
      cancel();
    }
  }
  function keydown(event: KeyboardEvent): void {
    if (!current || !current.editor.contains(event.target as Node)) return;
    if (event.key === "Escape" || event.key === "Enter" || event.key.length === 1) {
      dismiss(current.turn.key);
      return cancel();
    }
    if (event.key !== "Tab" || !removeGhost || event.shiftKey || event.ctrlKey || event.altKey || event.metaKey || event.isComposing) return;
    const job = current;
    const { editor, text } = job;
    const turn = activeTurn();
    if (!turn || turn.status !== "completed" || !valid(turn, editor)) return cancel();
    event.preventDefault();
    event.stopImmediatePropagation();
    inserting = true;
    try {
      if (insertPrompt(editor, text) && current === job) {
        dismiss(job.turn.key);
        cancel();
      }
    } finally {
      inserting = false;
    }
  }
  window.addEventListener("t3-hub-prompt-suggestion-config", configure);
  window.addEventListener("keydown", keydown, true);
  document.addEventListener("visibilitychange", onVisibility);
  for (const name of ["beforeinput", "input", "compositionstart"]) window.addEventListener(name, edited, true);
  function checkGhost(): void {
    if (removeGhost && current && !valid(current.turn, current.editor)) cancel();
  }
  return { check, checkGhost, cancel, dispose() {
    closed = true;
    cancel();
    unsubscribe?.();
    window.removeEventListener("t3-hub-prompt-suggestion-config", configure);
    window.removeEventListener("keydown", keydown, true);
    document.removeEventListener("visibilitychange", onVisibility);
    for (const name of ["beforeinput", "input", "compositionstart"]) window.removeEventListener(name, edited, true);
  } };
}
