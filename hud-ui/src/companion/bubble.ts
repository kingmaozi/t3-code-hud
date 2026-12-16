// Low-attention single-action bubble. Complete verdicts stay quiet.
// Every dynamic string passes through ctx.esc — no bare innerHTML injection.

import type { CompanionFinal, CompanionRoute } from "./types";

export type BubbleTone = "ok" | "warn" | "info";

export interface BubbleViewModel {
  readonly tone: BubbleTone;
  readonly title: string;
  readonly body: string;
  readonly routeLabel: string;
  readonly draftPrompt: string | null;
  readonly refs: readonly string[];
  readonly primaryLabel: string;
  readonly secondaryLabel: string;
  readonly statusText: string | null;
  readonly evidenceText: string | null;
  readonly showDraftPreview: boolean;
}

export interface BubbleMenuModel {
  readonly routeLabel: string;
  readonly skinLabel: string;
  readonly muted: boolean;
}

export interface BubbleEscHelpers {
  readonly tr: (zh: string, en: string) => string;
  readonly esc: (value: unknown) => string;
}

export function routeLabelOf(route: CompanionRoute | null | undefined, modelId: string): string {
  if (!route) return modelId;
  return modelId ? `${route.routeKind} · ${modelId}` : route.routeKind;
}

export function verdictTitle(verdict: CompanionFinal["verdict"], tr: BubbleEscHelpers["tr"]): string {
  switch (verdict) {
    case "complete":
      return tr("这一轮达标了", "This turn is complete");
    case "missing_items":
      return tr("还差一点，我帮你补齐", "Almost there — let me fill the gaps");
    case "waiting_user":
      return tr("AI 在等你回答", "AI is waiting for your answer");
    case "insufficient_evidence":
      return tr("证据还不够，我先不乱猜", "Not enough evidence yet");
  }
}

/** Complete stays silent. Other verdicts (and rewrites, which arrive as missing_items text) get one bubble. */
export function buildBubbleFromFinal(
  final: CompanionFinal,
  routeLabel: string,
  tr: BubbleEscHelpers["tr"],
): BubbleViewModel | null {
  if (final.verdict === "complete") return null;
  const draft = final.primary_action?.draft_prompt ?? null;
  const hasDraft = Boolean(draft && draft.trim());
  return {
    tone: final.verdict === "missing_items" ? "info" : "warn",
    title: verdictTitle(final.verdict, tr),
    body: final.text,
    routeLabel,
    draftPrompt: hasDraft ? draft : null,
    refs: final.refs.slice(0, 4),
    primaryLabel: hasDraft
      ? tr("一键填入：让它补齐并自测", "Fill in: ask it to complete and self-test")
      : tr("看看随身账本", "Open the ledger"),
    secondaryLabel: tr("先不管，这样就行", "Leave it — this is fine"),
    statusText: null,
    evidenceText: null,
    showDraftPreview: false,
  };
}

export function renderBubbleMarkup(vm: BubbleViewModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const tagClass = vm.tone === "warn" ? " is-warn" : vm.tone === "ok" ? " is-ok" : "";
  const refs = vm.refs.length
    ? `<div class="t3-comp-bubble-refs">${vm.refs
        .map((r) => `<button type="button" class="t3-comp-bubble-ref" data-bubble-action="evidence" data-ref-id="${esc(r)}">${esc(tr("看原话", "Evidence"))}</button>`)
        .join("")}</div>`
    : "";
  const draft = vm.draftPrompt && vm.showDraftPreview
    ? `<pre class="t3-comp-bubble-draft">${esc(vm.draftPrompt)}</pre>`
    : "";
  const evidence = vm.evidenceText
    ? `<pre class="t3-comp-bubble-draft">${esc(vm.evidenceText)}</pre>`
    : "";
  const status = vm.statusText ? `<p class="t3-comp-bubble-status">${esc(vm.statusText)}</p>` : "";
  return `<div class="t3-comp-bubble" role="dialog" aria-label="${esc(vm.title)}">` +
    `<div class="t3-comp-bubble-head"><span class="t3-comp-bubble-tag${tagClass}">${esc(vm.title)}</span>` +
    `<span class="t3-comp-bubble-route" title="${esc(vm.routeLabel)}">${esc(vm.routeLabel)}</span>` +
    `<button type="button" class="t3-comp-bubble-icon-btn" data-bubble-action="toggle-skin" aria-label="${esc(tr("切换形象", "Switch skin"))}" title="${esc(tr("切换形象", "Switch skin"))}">◐</button>` +
    `<button type="button" class="t3-comp-bubble-icon-btn" data-bubble-action="close" aria-label="${esc(tr("收起", "Close"))}">×</button></div>` +
    `<p class="t3-comp-bubble-body">${esc(vm.body)}</p>${refs}${draft}${evidence}${status}` +
    `<div class="t3-comp-bubble-actions">` +
    `<button type="button" class="t3-comp-bubble-primary" data-bubble-action="primary">${esc(vm.primaryLabel)}</button>` +
    `<button type="button" class="t3-comp-bubble-secondary" data-bubble-action="dismiss">${esc(vm.secondaryLabel)}</button></div></div>`;
}

export function renderBubbleMenuMarkup(model: BubbleMenuModel, helpers: BubbleEscHelpers): string {
  const { tr, esc } = helpers;
  const item = (action: string, label: string, icon: string): string =>
    `<button type="button" data-bubble-action="${action}">${esc(icon)} ${esc(label)}</button>`;
  return `<div class="t3-comp-bubble" role="dialog" aria-label="${esc(tr("小助手快捷操作", "Companion shortcuts"))}">` +
    `<div class="t3-comp-bubble-head"><span class="t3-comp-bubble-tag">${esc(tr("小助手", "Companion"))}</span>` +
    `<span class="t3-comp-bubble-route" title="${esc(model.routeLabel)}">${esc(model.routeLabel)}</span>` +
    `<button type="button" class="t3-comp-bubble-icon-btn" data-bubble-action="toggle-skin" aria-label="${esc(tr("切换形象", "Switch skin"))}" title="${esc(model.skinLabel)}">◐</button>` +
    `<button type="button" class="t3-comp-bubble-icon-btn" data-bubble-action="close" aria-label="${esc(tr("收起", "Close"))}">×</button></div>` +
    `<div class="t3-comp-bubble-menu">` +
    item("menu-rewrite", tr("帮我说清楚", "Say it clearly for me"), "✎") +
    item("menu-analyze", tr("核对这一轮", "Check this turn"), "✓") +
    item("menu-ledger", tr("打开随身账本", "Open ledger"), "▤") +
    item("menu-mute", model.muted ? tr("取消静音本会话", "Unmute this thread") : tr("静音本会话", "Mute this thread"), "◌") +
    item("menu-settings", tr("打开设置", "Open settings"), "⚙") +
    `</div></div>`;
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
}

export interface BubbleController {
  show(vm: BubbleViewModel): void;
  showMenu(model: BubbleMenuModel): void;
  hide(): void;
  isVisible(): boolean;
  dispose(): void;
}

export function createBubbleController(opts: BubbleControllerOptions): BubbleController {
  const host = opts.host;
  let visible = false;
  let disposed = false;

  const onClick = (event: Event): void => {
    if (disposed) return;
    const target = event.target as Element | null;
    const btn = target?.closest?.("[data-bubble-action]") as HTMLElement | null;
    if (!btn) return;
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
    }
  };
  host.addEventListener("click", onClick);

  function hide(): void {
    visible = false;
    host.innerHTML = "";
  }

  return {
    show(vm: BubbleViewModel): void {
      if (disposed) return;
      visible = true;
      host.innerHTML = renderBubbleMarkup(vm, { tr: opts.tr, esc: opts.esc });
    },
    showMenu(model: BubbleMenuModel): void {
      if (disposed) return;
      visible = true;
      host.innerHTML = renderBubbleMenuMarkup(model, { tr: opts.tr, esc: opts.esc });
    },
    hide,
    isVisible(): boolean {
      return visible;
    },
    dispose(): void {
      if (disposed) return;
      disposed = true;
      host.removeEventListener("click", onClick);
      host.innerHTML = "";
      visible = false;
    },
  };
}
