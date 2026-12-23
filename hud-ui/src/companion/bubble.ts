// Low-attention in-place bubble controller. Manual completes stay visible;
// automatic completes stay silent. Every dynamic string passes ctx.esc.

import type { CompanionFinal, CompanionRoute } from "./types";
import { draftLabel, renderSingleSplitButtons } from "./chat-view";
import { plainDraftText } from "./chat-history";
import { syncBubblePlacementClasses } from "./mascot-anchor";
import { bubbleMenuToViewModel, renderBubbleDynamicMarkup, renderBubbleMarkup, renderBubbleMenuMarkup, renderBubbleTopMarkup, renderBubbleTrayMarkup, type BubbleEscHelpers, type BubbleMenuModel, type BubbleTone, type BubbleViewModel, type CompanionLayoutForm } from "./bubble-render";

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
    case "complete": return tr("这一轮达标了", "This turn is complete");
    case "missing_items": return tr("发现遗漏", "Gaps found");
    case "waiting_user": return tr("AI 在等你回答", "AI is waiting for your answer");
    case "insufficient_evidence": return tr("证据还不够，我先不乱猜", "Not enough evidence yet");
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
  const suggestedRaw = typeof final.suggested_reply === "string" ? final.suggested_reply : null;
  const cleanDraft = suggestedRaw?.trim() ? plainDraftText(suggestedRaw) : (final.primary_action?.draft_prompt ? plainDraftText(final.primary_action.draft_prompt) : null);
  const hasDraft = Boolean(cleanDraft);
  if (opts?.automatic === true && final.decision_kind === "ready_to_close") return null;
  if (final.verdict === "complete" && opts?.automatic === true && !hasDraft && !final.execution_intent) return null;
  const isRewrite = opts?.mode === "rewrite";
  const isPredict = opts?.mode === "predict_next" || (final.verdict === "complete" && opts?.automatic === true && hasDraft);
  const tone: BubbleTone = isRewrite && hasDraft ? "rewrite" : toneOf(final.verdict);
  const title = isPredict
    ? tr("💡 下一步建议", "💡 Suggested next step")
    : isRewrite && hasDraft
      ? tr("这一句说清楚了", "Said clearly now")
      : final.verdict === "missing_items"
        ? tr("发现遗漏", "Gaps found")
        : verdictTitle(final.verdict, tr);
  return {
    tone,
    title,
    body: final.text,
    routeLabel,
    draftPrompt: hasDraft ? cleanDraft : null,
    refs: final.refs.slice(0, 4),
    primaryLabel: hasDraft ? draftLabel(cleanDraft!) : "",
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
  show(vm: BubbleViewModel): void; showUnified(vm: BubbleViewModel): void; showMenu(model: BubbleMenuModel): void;
  hide(): void; clearInput(): void; isVisible(): boolean; dispose(): void;
}

function bubbleInputOf(host: HTMLElement): HTMLInputElement | null {
  try {
    return (host.querySelector?.('[data-bubble-input="true"]') as HTMLInputElement | null) ?? null;
  } catch {
    return null;
  }
}

interface BubbleShell {
  readonly root: HTMLElement; readonly handle: HTMLElement;
  readonly topbarSlot: HTMLElement; readonly topbarInner: HTMLElement; readonly singleTabsSlot: HTMLElement; readonly splitBody: HTMLElement; readonly pageSlot: HTMLElement;
  readonly paneChat: HTMLElement; readonly paneTray: HTMLElement;
  readonly dynamic: HTMLElement; readonly armorySlot: HTMLElement;
  readonly form: HTMLElement; readonly input: HTMLInputElement; readonly slashBtn: HTMLButtonElement;
  readonly askBtn: HTMLButtonElement;
}

function setHidden(el: HTMLElement, hidden: boolean): void {
  el.hidden = hidden;
  if (hidden) el.setAttribute?.("hidden", ""); else el.removeAttribute?.("hidden");
}

interface OutsideEventTarget {
  addEventListener?(type: string, listener: (event: Event) => void): void;
  removeEventListener?(type: string, listener: (event: Event) => void): void;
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
  let lastDocked = false;
  let lastLayoutForm: CompanionLayoutForm | null | undefined = undefined;
  let shell: BubbleShell | null = null;
  let dragCleanup: (() => void) | null = null;
  let outsideCleanup: (() => void) | null = null;
  let lastTurnsCount = 0, lastTopbarHtml: string | null = null, lastSingleTabsHtml: string | null = null, lastDynamicHtml: string | null = null, lastTrayHtml: string | null = null, lastPageHtml: string | null = null, lastArmoryHtml = "";

  const endDrag = (): void => {
    const fn = dragCleanup;
    dragCleanup = null;
    fn?.();
  };

  const ensureShell = (vm: BubbleViewModel): BubbleShell | null => {
    if (shell && shell.root.parentElement === host) return shell;
    const doc = host.ownerDocument;
    if (!doc || typeof doc.createElement !== "function") return null;
    endDrag();
    host.innerHTML = "";
    const makeEl = (tag: string, cls: string, attrs?: Record<string, string>): HTMLElement => {
      const el = doc.createElement(tag);
      el.className = cls;
      if (attrs) for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
      return el;
    };
    const root = makeEl("div", "t3-comp-bubble is-floating is-wide", { role: "dialog", "aria-label": vm.title });
    const handle = makeEl("div", "t3-comp-resize-handle", { "data-bubble-resize": "true" });
    handle.addEventListener?.("pointerdown", (event: Event) => {
      if (disposed) return;
      endDrag();
      const pe = event as PointerEvent;
      const startX = typeof pe.clientX === "number" ? pe.clientX : 0;
      const startW = root.getBoundingClientRect?.()?.width || 416;
      try {
        handle.setPointerCapture?.(pe.pointerId);
      } catch {}
      const onMove = (me: Event): void => {
        const cx = typeof (me as PointerEvent).clientX === "number" ? (me as PointerEvent).clientX : startX;
        const viewW = root.ownerDocument?.defaultView?.innerWidth || 0;
        const maxW = root.classList?.contains?.("is-right-dock") && viewW > 0
          ? Math.max(340, Math.min(1040, viewW - 24))
          : (startW > 640 ? 1040 : 640);
        const w = Math.max(340, Math.min(maxW, Math.round(startW + (startX - cx))));
        try {
          if (root.style) root.style.width = `${w}px`;
        } catch {}
        syncBubblePlacementClasses(root, host.parentElement);
      };
      const onEnd = (): void => { endDrag(); };
      handle.addEventListener?.("pointermove", onMove);
      handle.addEventListener?.("pointerup", onEnd);
      handle.addEventListener?.("pointercancel", onEnd);
      handle.addEventListener?.("lostpointercapture", onEnd);
      dragCleanup = () => {
        handle.removeEventListener?.("pointermove", onMove);
        handle.removeEventListener?.("pointerup", onEnd);
        handle.removeEventListener?.("pointercancel", onEnd);
        handle.removeEventListener?.("lostpointercapture", onEnd);
        try {
          handle.releasePointerCapture?.(pe.pointerId);
        } catch {}
      };
    });
    const topbarSlot = makeEl("div", "t3-comp-topbar-slot");
    const topbarInner = makeEl("div", "t3-comp-topbar-inner");
    const singleTabsSlot = makeEl("div", "t3-comp-single-tabs", { role: "group", "aria-label": opts.tr("单栏视图切换", "Single-column view") });
    topbarSlot.appendChild(topbarInner); topbarSlot.appendChild(singleTabsSlot);
    const splitBody = makeEl("div", "t3-comp-split-body");
    const pageSlot = makeEl("div", "t3-comp-page-slot");
    const paneChat = makeEl("div", "t3-comp-pane-chat", { role: "region", "aria-label": opts.tr("侧边私聊", "Side-chat") });
    const paneTray = makeEl("div", "t3-comp-pane-tray", { role: "region", "aria-label": opts.tr("建议与草稿", "Advice and drafts") });
    const dynamic = makeEl("div", "t3-comp-bubble-dynamic");
    const armorySlot = makeEl("div", "t3-comp-armory-slot");
    const form = makeEl("div", "t3-comp-composer");
    const input = makeEl("input", "t3-comp-bubble-input", { type: "text", "data-bubble-input": "true", placeholder: opts.tr("随时侧聊探讨，不会发给主会话…", "Chat privately here — never sent to main chat…") }) as HTMLInputElement;
    input.value = vm.askDraft ?? "";
    const makeBtn = (cls: string, action: string, label: string, aria: string): HTMLButtonElement => {
      const b = makeEl("button", cls, { type: "button", "data-bubble-action": action, "aria-label": aria }) as HTMLButtonElement;
      b.textContent = label;
      return b;
    };
    const slashBtn = makeBtn("t3-comp-slash-btn", "open-armory", "/", opts.tr("/ 指令菜单", "/ Commands"));
    const askBtn = makeBtn("t3-comp-bubble-ask", "bubble-ask", "↑", opts.tr("发送", "Send"));
    form.appendChild(slashBtn); form.appendChild(input); form.appendChild(askBtn);
    paneChat.appendChild(dynamic); paneChat.appendChild(armorySlot); paneChat.appendChild(form);
    splitBody.appendChild(paneChat); splitBody.appendChild(paneTray); splitBody.appendChild(pageSlot);
    root.appendChild(handle); root.appendChild(topbarSlot); root.appendChild(splitBody);
    host.appendChild(root);
    shell = { root, handle, topbarSlot, topbarInner, singleTabsSlot, splitBody, pageSlot, paneChat, paneTray, dynamic, armorySlot, form, input, slashBtn, askBtn };
    lastTopbarHtml = null; lastSingleTabsHtml = null; lastDynamicHtml = null; lastTrayHtml = null; lastPageHtml = null; lastArmoryHtml = "";
    return shell;
  };

  const onClick = (event: Event): void => {
    if (disposed) return;
    const target = event.target as Element | null;
    const btn = target?.closest?.("[data-bubble-action]") as HTMLElement | null;
    if (!btn) return;
    const action = btn.getAttribute?.("data-bubble-action") ?? "";
    if (action !== "strategy-mode-toggle" && (("disabled" in btn && btn.disabled === true) || btn.getAttribute?.("disabled") !== null)) return;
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
      if (action === "steward-add-rule") {
        try {
          const inp = host.querySelector?.('[data-steward-rule-input="true"]') as HTMLInputElement | null;
          if (inp && btn.dataset) btn.dataset["stewardRuleText"] = inp.value ?? "";
        } catch {}
      }
      opts.onBubbleAction?.(action, btn);
    }
  };

  const onInput = (event: Event): void => {
    if (disposed) return;
    const target = event.target as HTMLElement | null;
    if (!target) return;
    if (target.getAttribute?.("data-discussion-custom-input") === "true") { opts.onBubbleAction?.("discussion-custom-input", target); return; }
    if (target.getAttribute?.("data-studio-rule-input") === "true") { opts.onBubbleAction?.("studio-rule-input", target); return; }
    if (["data-bubble-input", "data-steward-rule-input", "data-memory-edit-input"].some(attr => target.getAttribute?.(attr) === "true")) opts.onBubbleInput?.(target);
  };

  const onChange = (event: Event): void => {
    if (disposed) return;
    const target = event.target as HTMLElement | null;
    const setting = target?.dataset?.["bubbleSetting"] ?? target?.getAttribute?.("data-bubble-setting") ?? target?.dataset?.["studioSetting"] ?? target?.getAttribute?.("data-studio-setting") ?? "";
    if (setting) opts.onBubbleChange?.(target as HTMLElement);
  };

  const onKeydown = (event: Event): void => {
    if (disposed) return;
    const target = event.target as (HTMLElement & { readonly isComposing?: boolean }) | null;
    const { key, isComposing } = event as KeyboardEvent;
    if (!target || isComposing || target.isComposing) return;
    if (key === "Escape") {
      const menuOpen = shell?.armorySlot.hidden === false || host.querySelector?.('[data-armory-menu="true"]');
      const textField = target.tagName === "TEXTAREA" || (target.tagName === "INPUT" && (target as HTMLInputElement).type !== "checkbox");
      if (!menuOpen && (lastDocked || (textField && (target as HTMLInputElement).value))) return;
      event.preventDefault?.(); event.stopPropagation?.();
      if (menuOpen) opts.onBubbleAction?.("armory-close", target);
      else { hide(); opts.onDismiss?.(); }
      return;
    }
    if (key === "ArrowLeft" || key === "ArrowRight" || key === "Home" || key === "End") {
      if (target.getAttribute?.("role") !== "tab") return;
      const tabs = Array.from(shell?.topbarSlot.querySelectorAll?.('[role="tab"]') ?? []) as HTMLElement[];
      const idx = tabs.indexOf(target);
      if (tabs.length < 2 || idx < 0) return;
      const nextIdx = key === "Home" ? 0 : key === "End" ? tabs.length - 1 : (idx + (key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
      const nextTab = tabs[nextIdx]!, act = nextTab.getAttribute?.("data-bubble-action") ?? "";
      event.preventDefault?.(); event.stopPropagation?.(); nextTab.focus?.();
      if (act) opts.onBubbleAction?.(act, nextTab);
      return;
    }
    if (key !== "Enter") return;
    if (target.getAttribute?.("data-steward-rule-input") === "true") {
      event.preventDefault?.(); opts.onBubbleAction?.("steward-add-rule", target);
    } else if (target.getAttribute?.("data-studio-rule-input") === "true") {
      event.preventDefault?.(); opts.onBubbleAction?.("wiki-boundary-add", target);
    } else if (target.getAttribute?.("data-discussion-custom-input") === "true") {
      event.preventDefault?.(); opts.onBubbleAction?.("discussion-submit", target);
    } else if (target.getAttribute?.("data-bubble-input") === "true") {
      event.preventDefault?.(); opts.onBubbleSubmitInput?.(target);
    }
  };

  host.addEventListener("click", onClick);
  host.addEventListener("input", onInput);
  host.addEventListener("change", onChange);
  host.addEventListener("keydown", onKeydown);

  const docForOutside = host.ownerDocument;
  const outsideTarget: OutsideEventTarget | null = docForOutside && typeof docForOutside.addEventListener === "function"
    ? docForOutside : (docForOutside?.body ?? null);
  const isOutsideExempt = (node: unknown): boolean => {
    const el = node as Element | null | undefined;
    if (!el || typeof el !== "object") return false;
    if (el.id === "t3-comp-mascot-host" || el.id === "t3-hub-plugin-title-slot" || el.id === "t3-comp-panorama-host") return true;
    if (el.classList?.contains?.("t3-comp-title-btn") || el.classList?.contains?.("t3-comp-pano-mask") || el.classList?.contains?.("t3-comp-pano-dialog")) return true;
    try {
      if (typeof el.closest === "function" && (el.closest(".t3-comp-title-btn") || el.closest("#t3-hub-plugin-title-slot") || el.closest("#t3-comp-panorama-host") || el.closest(".t3-comp-pano-mask") || el.closest(".t3-comp-pano-dialog"))) return true;
    } catch {}
    return false;
  };
  const onOutsideClick = (event: Event): void => {
    if (disposed || !visible || lastDocked) return;
    const t = event.target as Node | null;
    const doc = host.ownerDocument;
    const path = event.composedPath?.() ?? [];
    const mascot = doc.getElementById("t3-comp-mascot-host");
    const titleSlot = doc.getElementById("t3-hub-plugin-title-slot");
    if (path.includes(host) || (mascot && path.includes(mascot)) || (titleSlot && path.includes(titleSlot)) || path.some(isOutsideExempt)) return;
    if (isOutsideExempt(t) || isOutsideExempt(t?.parentElement)) return;
    try { if (t && (host.contains(t) || mascot?.contains(t) || titleSlot?.contains(t))) return; } catch { return; }
    const menuOpen = shell?.armorySlot.hidden === false || Boolean(host.querySelector?.('[data-armory-menu="true"]'));
    if (menuOpen) opts.onBubbleAction?.("armory-close", (t as HTMLElement | null) ?? host);
  };
  try {
    outsideTarget?.addEventListener?.("click", onOutsideClick);
    outsideCleanup = () => { try { outsideTarget?.removeEventListener?.("click", onOutsideClick); } catch {} };
  } catch { outsideCleanup = null; }

  function hide(): void {
    endDrag(); visible = false; lastDocked = false; lastLayoutForm = undefined; shell = null;
    lastTopbarHtml = null; lastSingleTabsHtml = null; lastDynamicHtml = null; lastTrayHtml = null; lastPageHtml = null; lastArmoryHtml = ""; lastTurnsCount = 0;
    host.innerHTML = "";
  }

  function clearInput(): void {
    if (shell) { shell.input.value = ""; return; }
    const inp = bubbleInputOf(host);
    if (inp) inp.value = "";
  }

  const show = (vm: BubbleViewModel): void => {
    if (disposed) return;
    const wasVisible = visible;
    visible = true;
    const docked = vm.docked === true;
    lastDocked = docked;
    const s = ensureShell(vm);
    if (!s) {
      lastDynamicHtml = null;
      host.innerHTML = renderBubbleMarkup(vm, { tr: opts.tr, esc: opts.esc });
      return;
    }
    const page = vm.activePage ?? (vm.memoryBookOpen ? "memory" : "chat");
    const isChat = page === "chat";
    s.root.classList?.toggle?.("is-sidechat", docked);
    s.root.classList?.toggle?.("is-floating", !docked);
    s.root.classList?.toggle?.("is-wide", true);
    s.root.classList?.toggle?.("is-compact", false);
    s.root.classList?.toggle?.("is-board-open", !isChat);
    const isAdviceView = vm.adviceView === true;
    s.root.classList?.toggle?.("is-single-advice", isAdviceView);
    s.root.classList?.toggle?.("is-single-chat", !isAdviceView);
    s.root.setAttribute("aria-label", vm.title);
    setHidden(s.splitBody, false);
    setHidden(s.paneChat, false);
    setHidden(s.form, false);
    setHidden(s.paneTray, !isChat);
    setHidden(s.pageSlot, isChat);
    let prevScrollTop = 0;
    try {
      const prevSc = s.dynamic.querySelector?.(".t3-comp-bubble-scroll") as HTMLElement | null;
      if (prevSc && typeof prevSc.scrollTop === "number") prevScrollTop = prevSc.scrollTop;
    } catch {}
    if (vm.layoutForm !== undefined && lastLayoutForm !== undefined && vm.layoutForm !== lastLayoutForm && s.root.style) s.root.style.width = "";
    if (vm.layoutForm !== undefined) lastLayoutForm = vm.layoutForm;
    syncBubblePlacementClasses(s.root, host.parentElement, vm.layoutForm === undefined ? undefined : vm.layoutForm);
    const traySolo = isChat && vm.adviceView === true && Boolean(s.root.classList?.contains?.("is-form-single") || s.root.classList?.contains?.("is-stacked"));
    const helpers = { tr: opts.tr, esc: opts.esc }, nextTrayHtml = isChat ? renderBubbleTrayMarkup(vm, helpers, traySolo) : "";
    const trayCards = Number(nextTrayHtml.includes('class="t3-comp-tray-card is-amber"')) + Number(nextTrayHtml.includes('class="t3-comp-tray-card is-blue"'));
    const effAdvice = isChat ? (trayCards > 0 ? Math.max(vm.adviceCount ?? 0, trayCards) : 0) : vm.adviceCount, viewVm = effAdvice === vm.adviceCount ? vm : { ...vm, adviceCount: effAdvice };
    const nextTopbarHtml = renderBubbleTopMarkup(viewVm, helpers);
    if (nextTopbarHtml !== lastTopbarHtml) { s.topbarInner.innerHTML = nextTopbarHtml; lastTopbarHtml = nextTopbarHtml; syncBubblePlacementClasses(s.root, host.parentElement, vm.layoutForm === undefined ? undefined : vm.layoutForm); }
    setHidden(s.singleTabsSlot, !isChat);
    const nextSingleTabsHtml = isChat ? renderSingleSplitButtons(viewVm, helpers) : "";
    if (nextSingleTabsHtml !== lastSingleTabsHtml) { s.singleTabsSlot.innerHTML = nextSingleTabsHtml; lastSingleTabsHtml = nextSingleTabsHtml; }
    const nextTurnsCount = vm.turns?.length ?? 0;
    const nextDynamicHtml = renderBubbleDynamicMarkup(viewVm, helpers, traySolo);
    if (nextDynamicHtml !== lastDynamicHtml) { s.dynamic.innerHTML = nextDynamicHtml; lastDynamicHtml = nextDynamicHtml; }
    const armoryHtml = vm.armoryHtml ?? "";
    if (armoryHtml !== lastArmoryHtml) { s.armorySlot.innerHTML = armoryHtml; lastArmoryHtml = armoryHtml; }
    s.armorySlot.hidden = !armoryHtml;
    s.slashBtn.setAttribute("aria-expanded", String(!s.armorySlot.hidden));
    if (isChat) {
      if (lastPageHtml !== null) { s.pageSlot.innerHTML = ""; lastPageHtml = null; }
      if (nextTrayHtml !== lastTrayHtml) {
        const active = host.ownerDocument.activeElement as HTMLInputElement | null;
        const customFocus = active && s.paneTray.contains(active) && active.getAttribute?.("data-discussion-custom-input") === "true";
        const start = active?.selectionStart, end = active?.selectionEnd;
        s.paneTray.innerHTML = nextTrayHtml; lastTrayHtml = nextTrayHtml;
        if (customFocus) {
          const next = s.paneTray.querySelector<HTMLInputElement>('[data-discussion-custom-input="true"]');
          next?.focus?.({ preventScroll: true });
          if (next && start != null) { if (typeof next.setSelectionRange === "function") next.setSelectionRange(start, end ?? start); else { next.selectionStart = start; next.selectionEnd = end ?? start; } }
        }
      }
      const isCalm = nextTrayHtml.includes('class="t3-comp-tray-calm"') && !nextTrayHtml.includes('class="t3-comp-tray-card ');
      const calmNow = vm.trayCalm ?? isCalm;
      s.root.classList?.toggle?.("is-tray-calm", calmNow && vm.trayExpanded !== true);
      s.root.classList?.toggle?.("is-tray-expanded", calmNow && vm.trayExpanded === true);
    } else {
      s.root.classList?.toggle?.("is-tray-calm", false);
      s.root.classList?.toggle?.("is-tray-expanded", false);
      const nextPageHtml = vm.studioPageHtml ?? "";
      if (nextPageHtml !== lastPageHtml) {
        const active = host.ownerDocument.activeElement as HTMLInputElement | null;
        const field = active && s.pageSlot.contains(active)
          ? ["data-studio-rule-input", "data-steward-rule-input", "data-memory-edit-input"].find(attr => active.getAttribute?.(attr) === "true") : null;
        const start = active?.selectionStart, end = active?.selectionEnd;
        s.pageSlot.innerHTML = nextPageHtml; lastPageHtml = nextPageHtml;
        if (field) {
          const next = s.pageSlot.querySelector<HTMLInputElement>(`[${field}="true"]`);
          next?.focus?.({ preventScroll: true });
          if (next && start != null) { if (typeof next.setSelectionRange === "function") next.setSelectionRange(start, end ?? start); else { next.selectionStart = start; next.selectionEnd = end ?? start; } }
        }
      }
    }
    const busy = Boolean(vm.loadingText || vm.busy);
    setBtnDisabled(s.slashBtn, false);
    setBtnDisabled(s.askBtn, busy);
    const ph = opts.tr("随时侧聊探讨，不会发给主会话…", "Chat privately here — never sent to main chat…");
    if (s.input.getAttribute("placeholder") !== ph) s.input.setAttribute("placeholder", ph);
    s.askBtn.textContent = "↑";
    try {
      const sc = s.dynamic.querySelector?.(".t3-comp-bubble-scroll") as HTMLElement | null;
      if (sc && typeof sc.scrollHeight === "number") {
        if (nextTurnsCount > lastTurnsCount) sc.scrollTop = sc.scrollHeight;
        else sc.scrollTop = Math.min(prevScrollTop, sc.scrollHeight);
      }
    } catch {}
    lastTurnsCount = nextTurnsCount;
    if (!wasVisible && isChat) { try { s.input.focus?.(); } catch {} }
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
      endDrag();
      outsideCleanup?.();
      outsideCleanup = null;
      host.removeEventListener("click", onClick);
      host.removeEventListener("input", onInput);
      host.removeEventListener("change", onChange);
      host.removeEventListener("keydown", onKeydown);
      shell = null; lastTopbarHtml = null; lastSingleTabsHtml = null; lastDynamicHtml = null; lastTrayHtml = null; lastPageHtml = null; lastArmoryHtml = "";
      lastDocked = false; lastLayoutForm = undefined; lastTurnsCount = 0;
      host.innerHTML = "";
      visible = false;
    },
  };
}
