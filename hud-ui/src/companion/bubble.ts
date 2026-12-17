// Low-attention in-place bubble controller. Manual completes stay visible;
// automatic completes stay silent. Every dynamic string passes ctx.esc.

import type { CompanionFinal, CompanionRoute } from "./types";
import { draftLabel } from "./bubble-ops";
import { bubbleMenuToViewModel, renderBubbleDynamicMarkup, renderBubbleMarkup, renderBubbleMenuMarkup, type BubbleEscHelpers, type BubbleMenuModel, type BubbleTone, type BubbleViewModel } from "./bubble-render";

export type { BubbleEscHelpers, BubbleMenuModel, BubbleTone, BubbleViewModel };
export { renderBubbleMarkup, renderBubbleMenuMarkup };

/** Friendly model label only — never surface raw routeKind jargon in the bubble head. */
export function friendlyModelLabel(modelId: string): string {
  const raw = String(modelId || "").trim().replace(/\[(?:1m|200k)\]$/i, "");
  const tail = raw.includes("/") ? (raw.split("/").pop() ?? raw) : raw;
  const pretty = tail.replace(/^muse[-_]/i, "").replace(/[-_]/g, " ").trim();
  if (!pretty) return "小助手";
  return pretty.charAt(0).toUpperCase() + pretty.slice(1);
}

export function routeLabelOf(route: CompanionRoute | null | undefined, modelId: string): string {
  void route;
  return friendlyModelLabel(modelId);
}

export function verdictTitle(verdict: CompanionFinal["verdict"], tr: BubbleEscHelpers["tr"]): string {
  switch (verdict) {
    case "complete":
      return tr("这一轮达标了", "This turn is complete");
    case "missing_items":
      return tr("发现遗漏", "Gaps found");
    case "waiting_user":
      return tr("AI 在等你回答", "AI is waiting for your answer");
    case "insufficient_evidence":
      return tr("证据还不够，我先不乱猜", "Not enough evidence yet");
  }
}

function toneOf(verdict: CompanionFinal["verdict"]): BubbleTone {
  switch (verdict) {
    case "complete": return "ok";
    case "missing_items": return "warn";
    case "waiting_user": return "ask";
    default: return "info";
  }
}

/**
 * Automatic completes stay silent (return null). Manual completes render an
 * ok card so the user actually sees the result. opts omitted = manual.
 */
export function buildBubbleFromFinal(
  final: CompanionFinal,
  routeLabel: string,
  tr: BubbleEscHelpers["tr"],
  opts?: { readonly automatic?: boolean; readonly mode?: string },
): BubbleViewModel | null {
  const draft = final.primary_action?.draft_prompt ?? null;
  const hasDraft = Boolean(draft && draft.trim());
  if (final.verdict === "complete" && opts?.automatic === true && !hasDraft) return null;
  const isRewrite = opts?.mode === "rewrite";
  const isPredict = opts?.mode === "predict_next" || (final.verdict === "complete" && opts?.automatic === true);
  const tone: BubbleTone = isRewrite && hasDraft ? "rewrite" : toneOf(final.verdict);
  const title = isPredict
    ? tr(`💡 预测下一步 · ${routeLabel}`, `💡 Predict next · ${routeLabel}`)
    : isRewrite && hasDraft
      ? tr("这一句说清楚了", "Said clearly now")
      : final.verdict === "missing_items"
        ? tr(`发现遗漏 · ${routeLabel}`, `Gaps found · ${routeLabel}`)
        : verdictTitle(final.verdict, tr);
  return {
    tone,
    title,
    body: final.text,
    routeLabel,
    draftPrompt: hasDraft ? draft : null,
    refs: final.refs.slice(0, 4),
    primaryLabel: hasDraft
      ? isPredict
        ? draftLabel(draft!)
        : tr("一键填入：让它补齐并自测", "Fill in: ask it to complete and self-test")
      : "",
    secondaryLabel: tr("先不管，这样就行", "Leave it — this is fine"),
    statusText: null,
    evidenceText: null,
    showDraftPreview: false,
    ...(isPredict ? { tagTone: "is-predict" } : {}),
  };
}

export interface BubbleControllerOptions {
  readonly host: HTMLElement;
  readonly tr: BubbleEscHelpers["tr"];
  readonly esc: BubbleEscHelpers["esc"];
  readonly onPrimary?: () => void;
  readonly onDismiss?: () => void;
  readonly onToggleSkin?: () => void;
  readonly onOpenEvidence?: (refId: string) => void;
  readonly onMenuAction?: (action: string) => void;
  readonly onBubbleAction?: (action: string, target: HTMLElement) => void;
  readonly onBubbleInput?: (target: HTMLElement) => void;
  readonly onBubbleChange?: (target: HTMLElement) => void;
  readonly onBubbleSubmitInput?: (target: HTMLElement) => void;
}

export interface BubbleController {
  show(vm: BubbleViewModel): void;
  showUnified(vm: BubbleViewModel): void;
  showMenu(model: BubbleMenuModel): void;
  hide(): void;
  clearInput(): void;
  isVisible(): boolean;
  dispose(): void;
}

function bubbleInputOf(host: HTMLElement): HTMLInputElement | null {
  try {
    return (host.querySelector?.('[data-bubble-input="true"]') as HTMLInputElement | null) ?? null;
  } catch {
    return null;
  }
}

interface BubbleShell {
  readonly root: HTMLElement;
  readonly dynamic: HTMLElement;
  readonly input: HTMLInputElement;
  readonly askBtn: HTMLButtonElement;
  readonly rewriteBtn: HTMLButtonElement;
  readonly handoffBtn: HTMLButtonElement;
  readonly drawerBtn: HTMLButtonElement;
}

function setBtnDisabled(btn: HTMLButtonElement, disabled: boolean): void {
  btn.disabled = disabled;
  if (disabled) btn.setAttribute("disabled", "");
  else btn.removeAttribute("disabled");
}

export function createBubbleController(opts: BubbleControllerOptions): BubbleController {
  const host = opts.host;
  let visible = false;
  let disposed = false;
  let shell: BubbleShell | null = null;

  const ensureShell = (vm: BubbleViewModel): BubbleShell | null => {
    if (shell && shell.root.parentElement === host) return shell;
    const doc = host.ownerDocument;
    if (!doc || typeof doc.createElement !== "function") return null;
    host.innerHTML = "";
    const root = doc.createElement("div");
    root.className = "t3-comp-bubble";
    root.setAttribute("role", "dialog");
    root.setAttribute("aria-label", vm.title);
    const dynamic = doc.createElement("div");
    dynamic.className = "t3-comp-bubble-dynamic";
    const form = doc.createElement("div");
    form.className = "t3-comp-ask-form";
    const input = doc.createElement("input") as HTMLInputElement;
    input.className = "t3-comp-bubble-input";
    input.type = "text";
    input.setAttribute("type", "text");
    input.setAttribute("data-bubble-input", "true");
    input.setAttribute("placeholder", opts.tr("直接问进度，或说句大白话让主 AI 听懂…", "Ask about progress, or say it plainly…"));
    input.value = vm.askDraft ?? "";
    const makeBtn = (cls: string, action: string, label: string): HTMLButtonElement => {
      const b = doc.createElement("button") as HTMLButtonElement;
      b.type = "button";
      b.setAttribute("type", "button");
      b.className = cls;
      b.setAttribute("data-bubble-action", action);
      b.textContent = label;
      return b;
    };
    const askBtn = makeBtn("t3-comp-bubble-ask", "bubble-ask", opts.tr("问小助手", "Ask"));
    const rewriteBtn = makeBtn("t3-comp-bubble-secondary", "bubble-rewrite", opts.tr("帮我说清楚", "Say it clearly"));
    const actions = doc.createElement("div");
    actions.className = "t3-comp-ask-actions";
    actions.appendChild(rewriteBtn); actions.appendChild(askBtn);
    const foot = doc.createElement("div");
    foot.className = "t3-comp-bubble-foot";
    const handoffBtn = makeBtn("t3-comp-bubble-link", "bubble-handoff", `📋 ${opts.tr("交接进度给新对话", "Hand off to a new chat")}`);
    const drawerBtn = makeBtn("t3-comp-bubble-link", "open-drawer", opts.tr("工作台", "Workspace"));
    foot.appendChild(handoffBtn); foot.appendChild(drawerBtn);
    form.appendChild(input); form.appendChild(actions);
    root.appendChild(dynamic); root.appendChild(form); root.appendChild(foot);
    host.appendChild(root);
    shell = { root, dynamic, input, askBtn, rewriteBtn, handoffBtn, drawerBtn };
    return shell;
  };

  const onClick = (event: Event): void => {
    if (disposed) return;
    const target = event.target as Element | null;
    const btn = target?.closest?.("[data-bubble-action]") as HTMLElement | null;
    if (!btn) return;
    if ((btn as HTMLButtonElement).disabled === true || btn.getAttribute?.("disabled") !== null) return;
    const action = btn.getAttribute?.("data-bubble-action") ?? "";
    if (action === "close" || action === "dismiss") {
      hide();
      opts.onDismiss?.();
    } else if (action === "primary") {
      opts.onPrimary?.();
    } else if (action === "toggle-skin") {
      opts.onToggleSkin?.();
    } else if (action === "evidence") {
      const refId = btn.getAttribute?.("data-ref-id") ?? "";
      if (refId) opts.onOpenEvidence?.(refId);
    } else if (action.startsWith("menu-")) {
      opts.onMenuAction?.(action);
    } else if (action) {
      opts.onBubbleAction?.(action, btn);
    }
  };

  const onInput = (event: Event): void => {
    if (disposed) return;
    const target = event.target as HTMLElement | null;
    if (target?.getAttribute?.("data-bubble-input") === "true") opts.onBubbleInput?.(target);
  };

  const onChange = (event: Event): void => {
    if (disposed) return;
    const target = event.target as HTMLElement | null;
    const setting = target?.dataset?.["bubbleSetting"] ?? target?.getAttribute?.("data-bubble-setting") ?? "";
    if (setting) opts.onBubbleChange?.(target as HTMLElement);
  };

  const onKeydown = (event: Event): void => {
    if (disposed) return;
    const target = event.target as (HTMLElement & { readonly isComposing?: boolean }) | null;
    if (target?.getAttribute?.("data-bubble-input") !== "true") return;
    const key = (event as KeyboardEvent).key ?? "";
    if (key !== "Enter") return;
    if ((event as KeyboardEvent).isComposing === true || target.isComposing === true) return;
    event.preventDefault?.();
    opts.onBubbleSubmitInput?.(target);
  };

  host.addEventListener("click", onClick);
  host.addEventListener("input", onInput);
  host.addEventListener("change", onChange);
  host.addEventListener("keydown", onKeydown);

  function hide(): void {
    visible = false;
    shell = null;
    host.innerHTML = "";
  }

  function clearInput(): void {
    if (shell) { shell.input.value = ""; return; }
    const inp = bubbleInputOf(host);
    if (inp) inp.value = "";
  }

  const show = (vm: BubbleViewModel): void => {
    if (disposed) return;
    visible = true;
    const s = ensureShell(vm);
    if (!s) {
      host.innerHTML = renderBubbleMarkup(vm, { tr: opts.tr, esc: opts.esc });
      return;
    }
    s.root.setAttribute("aria-label", vm.title);
    s.dynamic.innerHTML = renderBubbleDynamicMarkup(vm, { tr: opts.tr, esc: opts.esc });
    const busy = Boolean(vm.loadingText || vm.busy);
    setBtnDisabled(s.askBtn, busy);
    setBtnDisabled(s.rewriteBtn, busy);
    setBtnDisabled(s.handoffBtn, busy);
    const ph = opts.tr("直接问进度，或说句大白话让主 AI 听懂…", "Ask about progress, or say it plainly…");
    if (s.input.getAttribute("placeholder") !== ph) s.input.setAttribute("placeholder", ph);
    s.askBtn.textContent = opts.tr("问小助手", "Ask");
    s.rewriteBtn.textContent = opts.tr("帮我说清楚", "Say it clearly");
    s.handoffBtn.textContent = `📋 ${opts.tr("交接进度给新对话", "Hand off to a new chat")}`;
    s.drawerBtn.textContent = opts.tr("工作台", "Workspace");
  };

  return {
    show,
    showUnified: show,
    showMenu(model: BubbleMenuModel): void {
      show(bubbleMenuToViewModel(model, opts.tr));
    },
    hide,
    clearInput,
    isVisible(): boolean {
      return visible;
    },
    dispose(): void {
      if (disposed) return;
      disposed = true;
      host.removeEventListener("click", onClick);
      host.removeEventListener("input", onInput);
      host.removeEventListener("change", onChange);
      host.removeEventListener("keydown", onKeydown);
      shell = null;
      host.innerHTML = "";
      visible = false;
    },
  };
}
