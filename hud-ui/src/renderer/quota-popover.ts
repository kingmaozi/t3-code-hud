import {
  __set_currentPopoverMode,
  __set_currentPopoverProvider,
  __set_popoverHideTimer,
  currentPopoverMode,
  gitLangBtn,
  latestStats,
  popover,
  popoverHideTimer,
  quotaRings,
  root,
  statsTrigger,
} from "./dom-shell";
import { escapeHtml, hudLang, langSwitchTarget, switchLang } from "./i18n-format";
import { computeQuotaAndContext } from "./quota-compute";
import { triggerManualAgyQuotaProbe } from "./quota-external";
import type { AgyManualError, QuotaRingProviderItem, QuotaWindowItem } from "./types";
import { onHudUpdateClick, renderContextRingPopover, renderStatsPopover } from "./update-popover";

export function renderQuotaRingCardHtml(provider: QuotaRingProviderItem | null | undefined): string {
  if (!provider) {
    return `<div class="t3-qcard-hdr"><span class="t3-qcard-title">${escapeHtml(hudLang === "zh" ? "引擎额度" : "Provider Quota")}</span></div><div style="color:var(--hud-muted);font-size:11px">${escapeHtml(hudLang === "zh" ? "暂无额度数据" : "No quota data yet")}</div>`;
  }
  const nowMs = Date.now();
  const isProbing = provider.probing === true;
  const cooldownUntil =
    typeof provider.cooldownUntil === "number" && Number.isFinite(provider.cooldownUntil) ? provider.cooldownUntil : null;
  const cooldownRemainingMs = cooldownUntil != null ? cooldownUntil - nowMs : 0;
  const isCoolingDown = !isProbing && cooldownRemainingMs > 0;
  const cooldownMins = isCoolingDown ? Math.max(1, Math.ceil(cooldownRemainingMs / 60_000)) : 0;
  const probeDisabled = isProbing || isCoolingDown;
  const renderManualErrorHtml = (err: AgyManualError | null | undefined): string => {
    if (!err || typeof err !== "object") return "";
    const code = typeof err.code === "string" && err.code.trim() ? err.code.trim() : "";
    const msg = typeof err.message === "string" && err.message.trim() ? err.message.trim() : "";
    if (!code && !msg) return "";
    const codeBadge = code ? `<span class="t3-qcard-manual-error-code">${escapeHtml(code)}</span>` : "";
    const msgSpan = msg ? `<span class="t3-qcard-manual-error-msg">${escapeHtml(msg)}</span>` : "";
    return `<div class="t3-qcard-manual-error" role="alert">${codeBadge}${msgSpan}</div>`;
  };
  const manualErrorHtml = renderManualErrorHtml(provider.manualError);

  if (provider.manualPlaceholder) {
    const badgeText = hudLang === "zh" ? "仅手动查询" : "Manual Only";
    const hintText =
      hudLang === "zh"
        ? "已关闭后台自动轮询，点击下方按钮手动调用一次官方 /usage 查询当前额度"
        : "Background polling is off. Click below to run one official /usage check for current quota.";
    const btnText = isProbing
      ? hudLang === "zh"
        ? "查询中…"
        : "Checking…"
      : isCoolingDown
        ? hudLang === "zh"
          ? `${cooldownMins} 分钟后可刷`
          : `Retry in ${cooldownMins}m`
        : hudLang === "zh"
          ? "手动查询额度"
          : "Check Quota";
    return `
        <div class="t3-qcard-hdr">
          <span class="t3-qcard-title">Antigravity</span>
          <span class="t3-qcard-badge">${escapeHtml(badgeText)}</span>
        </div>
        <div class="t3-qcard-manual-empty">
          <div class="t3-qcard-manual-hint">${escapeHtml(hintText)}</div>
          ${manualErrorHtml}
          <button class="t3-qcard-manual-btn is-primary" type="button" data-hud-agy-probe="1"${probeDisabled ? " disabled" : ""}>${escapeHtml(btnText)}</button>
        </div>
      `;
  }

  const isDualClaude = provider.logoKey === "antigravity-claude" || provider.driver === "antigravity-claude";
  const isAgyGemini = provider.instanceId === `${provider.providerInstanceId || "antigravity"}:gemini`;
  const title = isDualClaude
    ? "Antigravity · Claude / 3P"
    : isAgyGemini
      ? "Antigravity · Gemini"
      : provider.name || provider.instanceId || "Quota";
  const isWindowExhausted = (q: QuotaWindowItem | null | undefined): boolean =>
    Boolean(q && Number.isFinite(q.remainingPct) && Math.round(q.remainingPct) <= 0);
  const monthlyExhausted = isWindowExhausted(provider.monthly);
  const weeklyExhausted = isWindowExhausted(provider.weekly);
  const visibleWeekly = monthlyExhausted ? null : provider.weekly;
  const visibleFiveHour = monthlyExhausted || weeklyExhausted ? null : provider.fiveHour;

  const visibleRingCount = (provider.monthly ? 1 : 0) + (visibleWeekly ? 1 : 0) + (visibleFiveHour ? 1 : 0);
  const isTripleRing = visibleRingCount === 3;
  const badge = isTripleRing
    ? hudLang === "zh"
      ? "三环额度"
      : "Triple Ring"
    : isDualClaude
      ? hudLang === "zh"
        ? "双标独立池"
        : "Dual Pool"
      : isAgyGemini
        ? hudLang === "zh"
          ? "Gemini 独立池"
          : "Gemini Pool"
        : visibleRingCount === 2
          ? hudLang === "zh"
            ? "双环额度"
            : "Dual Ring"
          : hudLang === "zh"
            ? "额度"
            : "Quota";

  const monthlyLabelFor = (): string => (hudLang === "zh" ? "月额度（外圈）" : "Monthly (outer)");

  const outerLabelFor = (q: QuotaWindowItem): string => {
    const raw = String(q.label || "").trim();
    if (!raw || q.kind === "weekly" || /weekly|周/i.test(raw)) {
      return hudLang === "zh" ? "周额度（外圈）" : "Weekly (outer)";
    }
    return hudLang === "zh" ? `${raw}（外圈）` : `${raw} (outer)`;
  };

  const weeklyLabelFor = (q: QuotaWindowItem): string => {
    if (provider.monthly && visibleFiveHour) {
      return hudLang === "zh" ? "周额度（中圈）" : "Weekly (middle)";
    }
    if (provider.monthly) {
      return hudLang === "zh" ? "周额度（内圈）" : "Weekly (inner)";
    }
    return outerLabelFor(q);
  };

  const innerLabelFor = (q: QuotaWindowItem): string => {
    const hasOuter = Boolean(provider.monthly || visibleWeekly);
    const posZh = hasOuter ? "（内圈）" : "";
    const posEn = hasOuter ? " (inner)" : "";
    if (String(q.kind || "").toLowerCase() === "daily" || Number(q.windowDurationMins) === 1440) {
      return hudLang === "zh" ? `日额度${posZh}` : `Daily${posEn}`;
    }
    if (provider.driver === "muse" || (q.kind !== "fiveHour" && !/5\s*[-_ ]?\s*h|five\s*[-_ ]?\s*hour/i.test(String(q.label || "")))) {
      const mins = Number(q.windowDurationMins);
      if (Number.isFinite(mins) && mins > 0) {
        const hrs = mins % 60 === 0 ? `${mins / 60}` : (mins / 60).toFixed(1);
        return hudLang === "zh" ? `${hrs} 小时${posZh}` : `${hrs}h${posEn}`;
      }
      const raw = String(q.label || "").trim();
      if (raw) return hudLang === "zh" ? `${raw}${posZh}` : `${raw}${posEn}`;
    }
    return hudLang === "zh" ? `5 小时${posZh}` : `5-hour${posEn}`;
  };

  const formatManualAge = (ts: string | number | null | undefined): string => {
    let ms: number | null = null;
    if (typeof ts === "number" && Number.isFinite(ts)) ms = ts;
    else if (typeof ts === "string" && ts.trim()) {
      const parsed = Date.parse(ts);
      if (Number.isFinite(parsed)) ms = parsed;
    }
    if (ms == null) return "";
    const diffMs = Math.max(0, nowMs - ms);
    const mins = Math.floor(diffMs / 60_000);
    if (mins < 1) return hudLang === "zh" ? "刚刚" : "just now";
    if (mins < 60) return hudLang === "zh" ? `${mins} 分钟前` : `${mins}m ago`;
    const hrs = Math.floor(mins / 60);
    if (hrs < 24) return hudLang === "zh" ? `${hrs} 小时前` : `${hrs}h ago`;
    const days = Math.floor(hrs / 24);
    return hudLang === "zh" ? `${days} 天前` : `${days}d ago`;
  };

  const renderWin = (q: QuotaWindowItem, label: string): string => {
    const pct = Math.max(0, Math.min(100, Math.round(Number(q.remainingPct) || 0)));
    const tone = q.tone === "err" ? "err" : q.tone === "mid" ? "mid" : q.tone === "plenty" ? "plenty" : "ok";
    let leftMeta = "";
    if (q.justReset) {
      leftMeta = hudLang === "zh" ? "已重置" : "Just reset";
    } else if (q.burnShort) {
      const dur = String(q.burnShort).replace(/^~/, "");
      leftMeta =
        hudLang === "zh"
          ? tone === "err"
            ? `偏快 · 约 ${dur} 触顶`
            : `约 ${dur} 用完`
          : tone === "err"
            ? `Fast · ~${dur} to cap`
            : `~${dur} left`;
    }
    const rightMeta = q.reset ? (hudLang === "zh" ? `${q.reset} 重置` : `Resets in ${q.reset}`) : "";
    const metaRow =
      leftMeta || rightMeta ? `<div class="t3-qcard-meta"><span>${escapeHtml(leftMeta)}</span><span>${escapeHtml(rightMeta)}</span></div>` : "";
    const timePct = typeof q.remainingTimePct === "number" && Number.isFinite(q.remainingTimePct) ? Math.max(0, Math.min(100, Math.round(q.remainingTimePct))) : null;
    const paceTip = timePct != null ? (hudLang === "zh" ? `剩余时间 ${timePct}% · 进度条超过刻度线代表额度充裕` : `Time remaining ${timePct}% · bar past tick means quota is ahead`) : "";
    const paceTick = timePct != null ? `<span class="t3-qcard-pace-tick" style="left:${timePct}%" title="${escapeHtml(paceTip)}"></span>` : "";
    const trackTitle = timePct != null ? ` title="${escapeHtml(paceTip)}"` : "";
    return `
        <div class="t3-qcard-win">
          <div class="t3-qcard-row">
            <span class="t3-qcard-lbl">${escapeHtml(label)}</span>
            <span class="t3-qcard-pct ${tone}">${pct}%</span>
          </div>
          <div class="t3-qcard-track"${trackTitle}><div class="t3-qcard-fill ${tone}" style="width:${pct}%"></div>${paceTick}</div>
          ${metaRow}
        </div>
      `;
  };

  const sections: string[] = [];
  if (provider.monthly) {
    sections.push(renderWin(provider.monthly, monthlyLabelFor()));
  }
  if (visibleWeekly) {
    sections.push(renderWin(visibleWeekly, weeklyLabelFor(visibleWeekly)));
  }
  if (visibleFiveHour) {
    sections.push(renderWin(visibleFiveHour, innerLabelFor(visibleFiveHour)));
  }
  const manualFooter =
    provider.manualProbeEligible === true && sections.length
      ? (() => {
          const age = formatManualAge(provider.checkedAt);
          const statusText =
            hudLang === "zh"
              ? age
                ? `手动快照 · ${age} · 零后台轮询`
                : "手动快照 · 零后台轮询"
              : age
                ? `Manual snapshot · ${age} · No polling`
                : "Manual snapshot · No polling";
          const btnText = isProbing
            ? hudLang === "zh"
              ? "查询中…"
              : "Checking…"
            : isCoolingDown
              ? hudLang === "zh"
                ? `${cooldownMins} 分钟后可刷`
                : `Retry in ${cooldownMins}m`
              : hudLang === "zh"
                ? "手动刷新"
                : "Refresh";
          return `
            <div class="t3-qcard-manual-bar">
              <span class="t3-qcard-manual-status">${escapeHtml(statusText)}</span>
              <button class="t3-qcard-manual-btn" type="button" data-hud-agy-probe="1"${probeDisabled ? " disabled" : ""}>${escapeHtml(btnText)}</button>
            </div>
            ${manualErrorHtml}
          `;
        })()
      : "";
  return `
      <div class="t3-qcard-hdr">
        <span class="t3-qcard-title">${escapeHtml(title)}</span>
        <span class="t3-qcard-badge">${escapeHtml(badge)}</span>
      </div>
      ${sections.length ? sections.join("") : `<div style="color:var(--hud-muted);font-size:11px">${escapeHtml(hudLang === "zh" ? "暂无额度数据" : "No quota data yet")}</div>`}
      ${manualFooter}
    `;
}

export function renderQuotaRingPopover(providerId: string | null): void {
  popover.style.width = "276px";
  const qInfo = computeQuotaAndContext(latestStats);
  const list = Array.isArray(qInfo.providerQuotas) ? qInfo.providerQuotas : [];
  const target =
    list.find((p) => p.instanceId === providerId) ||
    list.find((p) => p.providerInstanceId === providerId) ||
    (providerId === "antigravity:manual" ? list.find((p) => p.providerInstanceId === "antigravity" || p.driver === "antigravity") : null) ||
    null;
  if (providerId === "antigravity:manual" && target && target.instanceId !== providerId) {
    __set_currentPopoverProvider(target.instanceId);
  }
  popover.innerHTML = renderQuotaRingCardHtml(target);
}

export function showPopoverAbove(anchorEl: Element, mode: string, providerId: string | null = null): void {
  __set_currentPopoverMode(mode);
  __set_currentPopoverProvider(mode === "quota" ? providerId : null);
  if (mode === "context") popover.classList.add("is-context-compact");
  else popover.classList.remove("is-context-compact");
  if (popover.dataset) popover.dataset.mode = mode;
  if (mode === "context") renderContextRingPopover();
  else if (mode === "quota") renderQuotaRingPopover(providerId);
  else renderStatsPopover();
  const anchorRect = anchorEl.getBoundingClientRect();
  const centerX = anchorRect.left + anchorRect.width / 2;
  const popW = Math.min(parseFloat(popover.style.width), window.innerWidth - 24);
  const leftPos = Math.max(12, Math.min(window.innerWidth - popW - 12, Math.round(centerX - popW / 2)));
  popover.style.left = `${leftPos}px`;
  const viewportHeight = window.innerHeight;
  const minHeight = 120;
  const edge = Math.min(12, Math.max(0, Math.floor((viewportHeight - minHeight) / 2)));
  const aboveEdge = Math.min(viewportHeight - edge, Math.floor(anchorRect.top - 8));
  const belowEdge = Math.max(edge, Math.ceil(anchorRect.bottom + 6));
  const above = aboveEdge - edge;
  const below = viewportHeight - edge - belowEdge;
  const fitsAbove = above >= minHeight && (anchorRect.top > 260 || below < minHeight);
  const fitsBelow = below >= minHeight;
  const maxHeight = fitsAbove ? above : fitsBelow ? below : Math.max(1, viewportHeight - 2 * edge);
  popover.style.top = fitsAbove ? "auto" : `${fitsBelow ? belowEdge : edge}px`;
  popover.style.bottom = fitsAbove ? `${viewportHeight - aboveEdge}px` : "auto";
  popover.style.maxHeight = `${Math.max(minHeight, maxHeight)}px`;
  popover.style.height = maxHeight < minHeight ? `${maxHeight}px` : "";
  popover.classList.add("visible");
  window.dispatchEvent(new CustomEvent("t3-hud-popover-change", { detail: { visible: true, mode } }));
}

export function hidePopoverDelayed(): void {
  clearTimeout(popoverHideTimer);
  __set_popoverHideTimer(
    setTimeout(() => {
      if (!popover.matches(":hover") && !popover.contains(document.activeElement)) {
        popover.classList.remove("visible");
        window.dispatchEvent(new CustomEvent("t3-hud-popover-change", { detail: { visible: false } }));
      }
    }, 140),
  );
}

root.querySelectorAll("[data-hud-hover]").forEach((el) => {
  const mode = el.getAttribute("data-hud-hover") || "stats";
  el.addEventListener("mouseenter", () => {
    clearTimeout(popoverHideTimer);
    showPopoverAbove(el, mode);
  });
  el.addEventListener("mouseleave", () => hidePopoverDelayed());
  el.addEventListener("focus", () => {
    clearTimeout(popoverHideTimer);
    showPopoverAbove(el, mode);
  });
  el.addEventListener("blur", () => hidePopoverDelayed());
});
quotaRings.addEventListener("mouseover", (event: MouseEvent) => {
  const button = (event.target as Element | null)?.closest?.(".t3-hud-quota-ring");
  if (!button || button.contains(event.relatedTarget as Node | null)) return;
  clearTimeout(popoverHideTimer);
  showPopoverAbove(button, "quota", button.getAttribute("data-hud-provider"));
});
quotaRings.addEventListener("mouseout", (event: MouseEvent) => {
  const button = (event.target as Element | null)?.closest?.(".t3-hud-quota-ring");
  if (button && !button.contains(event.relatedTarget as Node | null)) hidePopoverDelayed();
});
quotaRings.addEventListener("focusin", (event: FocusEvent) => {
  const button = (event.target as Element | null)?.closest?.(".t3-hud-quota-ring");
  if (!button) return;
  clearTimeout(popoverHideTimer);
  showPopoverAbove(button, "quota", button.getAttribute("data-hud-provider"));
});
quotaRings.addEventListener("focusout", (event: FocusEvent) => {
  const button = (event.target as Element | null)?.closest?.(".t3-hud-quota-ring");
  if (button && !button.contains(event.relatedTarget as Node | null)) hidePopoverDelayed();
});
quotaRings.addEventListener("click", (event: MouseEvent) => {
  const button = (event.target as Element | null)?.closest?.(".t3-hud-quota-ring");
  if (!button) return;
  clearTimeout(popoverHideTimer);
  showPopoverAbove(button, "quota", button.getAttribute("data-hud-provider"));
});
popover.addEventListener("mouseenter", () => clearTimeout(popoverHideTimer));
popover.addEventListener("mouseleave", () => hidePopoverDelayed());
popover.addEventListener("focusin", () => clearTimeout(popoverHideTimer));
popover.addEventListener("focusout", () => hidePopoverDelayed());
popover.addEventListener("click", (event: MouseEvent) => {
  const target = event.target as Element | null;
  if (
    target?.closest?.('[data-t3-hud-settings="open"]') &&
    currentPopoverMode === "stats" &&
    popover.classList.contains("visible")
  ) {
    event.stopPropagation();
    clearTimeout(popoverHideTimer);
    popover.classList.remove("visible");
    window.dispatchEvent(new CustomEvent("t3-hud-popover-change", { detail: { visible: false } }));
    window.dispatchEvent(new CustomEvent("t3-hub-open-settings", { detail: { tab: "general", toggle: true } }));
    return;
  }
  if (target?.closest?.(".t3-lang-switch")) {
    event.stopPropagation();
    void switchLang(langSwitchTarget());
    return;
  }
  const agyProbeBtn = target?.closest?.("[data-hud-agy-probe]");
  if (agyProbeBtn) {
    event.stopPropagation();
    triggerManualAgyQuotaProbe();
    return;
  }
  void onHudUpdateClick(event);
});
statsTrigger.addEventListener("click", () => {
  showPopoverAbove(statsTrigger, "stats");
  const control = (popover.querySelector('[data-t3-hud-update="check"]') || popover.querySelector(".t3-lang-switch")) as HTMLElement | null;
  control?.focus();
});

gitLangBtn?.addEventListener("click", () => void switchLang(langSwitchTarget()));

// Provider artwork follows the icons shipped with T3 Code.
export const HUD_PROVIDER_LOGOS: Record<string, string> = {"codex":"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"100 100 411 411\" fill=\"currentColor\"><path fill-rule=\"evenodd\" clip-rule=\"evenodd\" d=\"M252.794 108.802C289.191 99.0484 326.265 110.305 351.148 135.135C385.113 126.072 422.85 134.862 449.492 161.505C476.136 188.149 484.925 225.888 475.862 259.85V259.854C500.696 284.735 511.95 321.81 502.198 358.207C492.447 394.602 464.161 421.084 430.215 430.217C421.083 464.162 394.603 492.448 358.206 502.199C321.812 511.951 284.734 500.693 259.852 475.864C225.887 484.927 188.15 476.137 161.507 449.495C134.864 422.851 126.073 385.111 135.136 351.149C110.304 326.266 99.0496 289.192 108.801 252.795C118.552 216.4 146.84 189.918 180.784 180.785C189.917 146.841 216.396 118.553 252.794 108.802ZM374.292 407.145C374.292 411.271 372.092 415.086 368.517 417.148L283.723 466.102C302.487 480.585 327.555 486.459 352.217 479.852C386.997 470.532 410.068 439.312 410.555 405.006V317.717C410.555 315.08 409.125 312.621 406.843 311.303L374.292 292.509V407.145ZM251.868 415.897C248.296 417.959 243.893 417.959 240.317 415.897L155.526 366.942C152.366 390.436 159.811 415.08 177.866 433.136H177.863C203.325 458.594 241.896 462.962 271.85 446.232L347.449 402.586C349.735 401.268 351.148 398.8 351.148 396.163V358.579L251.868 415.897ZM368.602 220.628C366.319 219.309 363.474 219.318 361.191 220.637L328.641 239.431L427.921 296.749C431.496 298.811 433.697 302.627 433.697 306.752V404.661C455.622 395.654 473.244 376.881 479.851 352.218C489.169 317.442 473.668 281.85 444.201 264.274L368.602 220.628ZM177.303 206.34C155.377 215.348 137.756 234.122 131.148 258.783C121.832 293.561 137.331 329.153 166.799 346.727L242.398 390.373C244.68 391.692 247.525 391.684 249.807 390.366L282.357 371.572L183.078 314.253C179.504 312.189 177.303 308.375 177.303 304.251V206.34ZM259.849 279.145V331.858L305.5 358.213L351.15 331.858V279.145L305.5 252.789L259.849 279.145ZM327.276 144.9C308.512 130.418 283.445 124.543 258.782 131.15C224.002 140.471 200.931 171.691 200.445 205.995V293.286C200.445 295.923 201.875 298.381 204.158 299.7L236.707 318.493V203.856C236.707 199.731 238.909 195.916 242.483 193.853L327.276 144.9ZM433.137 177.867C407.675 152.407 369.103 148.038 339.149 164.769L263.55 208.415C261.265 209.734 259.852 212.202 259.852 214.838V252.423L359.132 195.105C362.703 193.041 367.108 193.041 370.682 195.105L455.473 244.06C458.635 220.567 451.189 195.922 433.135 177.867H433.137Z\"/></svg>","openai":"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"100 100 411 411\" fill=\"currentColor\"><path fill-rule=\"evenodd\" clip-rule=\"evenodd\" d=\"M252.794 108.802C289.191 99.0484 326.265 110.305 351.148 135.135C385.113 126.072 422.85 134.862 449.492 161.505C476.136 188.149 484.925 225.888 475.862 259.85V259.854C500.696 284.735 511.95 321.81 502.198 358.207C492.447 394.602 464.161 421.084 430.215 430.217C421.083 464.162 394.603 492.448 358.206 502.199C321.812 511.951 284.734 500.693 259.852 475.864C225.887 484.927 188.15 476.137 161.507 449.495C134.864 422.851 126.073 385.111 135.136 351.149C110.304 326.266 99.0496 289.192 108.801 252.795C118.552 216.4 146.84 189.918 180.784 180.785C189.917 146.841 216.396 118.553 252.794 108.802ZM374.292 407.145C374.292 411.271 372.092 415.086 368.517 417.148L283.723 466.102C302.487 480.585 327.555 486.459 352.217 479.852C386.997 470.532 410.068 439.312 410.555 405.006V317.717C410.555 315.08 409.125 312.621 406.843 311.303L374.292 292.509V407.145ZM251.868 415.897C248.296 417.959 243.893 417.959 240.317 415.897L155.526 366.942C152.366 390.436 159.811 415.08 177.866 433.136H177.863C203.325 458.594 241.896 462.962 271.85 446.232L347.449 402.586C349.735 401.268 351.148 398.8 351.148 396.163V358.579L251.868 415.897ZM368.602 220.628C366.319 219.309 363.474 219.318 361.191 220.637L328.641 239.431L427.921 296.749C431.496 298.811 433.697 302.627 433.697 306.752V404.661C455.622 395.654 473.244 376.881 479.851 352.218C489.169 317.442 473.668 281.85 444.201 264.274L368.602 220.628ZM177.303 206.34C155.377 215.348 137.756 234.122 131.148 258.783C121.832 293.561 137.331 329.153 166.799 346.727L242.398 390.373C244.68 391.692 247.525 391.684 249.807 390.366L282.357 371.572L183.078 314.253C179.504 312.189 177.303 308.375 177.303 304.251V206.34ZM259.849 279.145V331.858L305.5 358.213L351.15 331.858V279.145L305.5 252.789L259.849 279.145ZM327.276 144.9C308.512 130.418 283.445 124.543 258.782 131.15C224.002 140.471 200.931 171.691 200.445 205.995V293.286C200.445 295.923 201.875 298.381 204.158 299.7L236.707 318.493V203.856C236.707 199.731 238.909 195.916 242.483 193.853L327.276 144.9ZM433.137 177.867C407.675 152.407 369.103 148.038 339.149 164.769L263.55 208.415C261.265 209.734 259.852 212.202 259.852 214.838V252.423L359.132 195.105C362.703 193.041 367.108 193.041 370.682 195.105L455.473 244.06C458.635 220.567 451.189 195.922 433.135 177.867H433.137Z\"/></svg>","muse":"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 287.56 191\" fill=\"none\"><defs><linearGradient id=\"muse-a\" x1=\"61\" y1=\"117\" x2=\"259\" y2=\"127\" gradientUnits=\"userSpaceOnUse\"><stop offset=\"0\" stop-color=\"#0064e1\"/><stop offset=\".4\" stop-color=\"#0064e1\"/><stop offset=\".83\" stop-color=\"#0073ee\"/><stop offset=\"1\" stop-color=\"#0082fb\"/></linearGradient><linearGradient id=\"muse-b\" x1=\"45\" y1=\"139\" x2=\"45\" y2=\"66\" gradientUnits=\"userSpaceOnUse\"><stop offset=\"0\" stop-color=\"#0082fb\"/><stop offset=\"1\" stop-color=\"#0064e0\"/></linearGradient></defs><path fill=\"#0081fb\" d=\"m31.06,125.96c0,10.98 2.41,19.41 5.56,24.51 4.13,6.68 10.29,9.51 16.57,9.51 8.1,0 15.51-2.01 29.79-21.76 11.44-15.83 24.92-38.05 33.99-51.98l15.36-23.6c10.67-16.39 23.02-34.61 37.18-46.96 11.56-10.08 24.03-15.68 36.58-15.68 21.07,0 41.14,12.21 56.5,35.11 16.81,25.08 24.97,56.67 24.97,89.27 0,19.38-3.82,33.62-10.32,44.87-6.28,10.88-18.52,21.75-39.11,21.75l0-31.02c17.63,0 22.03-16.2 22.03-34.74 0-26.42-6.16-55.74-19.73-76.69-9.63-14.86-22.11-23.94-35.84-23.94-14.85,0-26.8,11.2-40.23,31.17-7.14,10.61-14.47,23.54-22.7,38.13l-9.06,16.05c-18.2,32.27-22.81,39.62-31.91,51.75-15.95,21.24-29.57,29.29-47.5,29.29-21.27,0-34.72-9.21-43.05-23.09-6.8-11.31-10.14-26.15-10.14-43.06z\"/><path fill=\"url(#muse-a)\" d=\"m24.49,37.3c14.24-21.95 34.79-37.3 58.36-37.3 13.65,0 27.22,4.04 41.39,15.61 15.5,12.65 32.02,33.48 52.63,67.81l7.39,12.32c17.84,29.72 27.99,45.01 33.93,52.22 7.64,9.26 12.99,12.02 19.94,12.02 17.63,0 22.03-16.2 22.03-34.74l27.4-.86c0,19.38-3.82,33.62-10.32,44.87-6.28,10.88-18.52,21.75-39.11,21.75-12.8,0-24.14-2.78-36.68-14.61-9.64-9.08-20.91-25.21-29.58-39.71l-25.79-43.08c-12.94-21.62-24.81-37.74-31.68-45.04-7.39-7.85-16.89-17.33-32.05-17.33-12.27,0-22.69,8.61-31.41,21.78z\"/><path fill=\"url(#muse-b)\" d=\"m82.35,31.23c-12.27,0-22.69,8.61-31.41,21.78-12.33,18.61-19.88,46.33-19.88,72.95 0,10.98 2.41,19.41 5.56,24.51l-26.48,17.44c-6.8-11.31-10.14-26.15-10.14-43.06 0-30.75 8.44-62.8 24.49-87.55 14.24-21.95 34.79-37.3 58.36-37.3z\"/></svg>","antigravity":"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 32 32\"><image href=\"data:image/png;base64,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\" width=\"32\" height=\"32\"/></svg>"};

export const HUD_CLAUDE_LOGO =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><g transform="translate(12 12)" stroke="#d97757" stroke-width="2.1" stroke-linecap="round"><line x1="0" y1="-7.5" x2="0" y2="7.5"/><line x1="-7.5" y1="0" x2="7.5" y2="0"/><line x1="-5.3" y1="-5.3" x2="5.3" y2="5.3"/><line x1="-5.3" y1="5.3" x2="5.3" y2="-5.3"/></g></svg>';
export const HUD_AGY_CLAUDE_DUAL_LOGO =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><defs><linearGradient id="t3-agy-dual" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#ea4335"/><stop offset="48%" stop-color="#fbbc05"/><stop offset="100%" stop-color="#4285f4"/></linearGradient></defs><path d="M2.4 14.8C5.1 13.8 6.9 4.8 8.9 4.8s3.3 9 5.6 10" stroke="url(#t3-agy-dual)" stroke-width="2.5" stroke-linecap="round"/><circle cx="15.8" cy="14.8" r="5.8" fill="var(--hud-bg, #ffffff)"/><g transform="translate(15.8 14.8)" stroke="#d97757" stroke-width="1.7" stroke-linecap="round"><line x1="0" y1="-4.4" x2="0" y2="4.4"/><line x1="-4.4" y1="0" x2="4.4" y2="0"/><line x1="-3.1" y1="-3.1" x2="3.1" y2="3.1"/><line x1="-3.1" y1="3.1" x2="3.1" y2="-3.1"/></g></svg>';
export const HUD_OPENCODE_LOGO =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><path fill-rule="evenodd" clip-rule="evenodd" d="M4.5 2h15v20h-15V2zm3.8 3.8v12.4h7.4V5.8H8.3z" fill="currentColor"/><rect x="8.3" y="11.4" width="7.4" height="6.8" fill="currentColor" fill-opacity="0.3"/></svg>';
export const HUD_DEVIN_LOGO =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><polygon points="7.8,1.4 12.1,3.9 12.1,8.8 7.8,11.3 3.5,8.8 3.5,3.9"/><polygon points="7.8,12.7 12.1,15.2 12.1,20.1 7.8,22.6 3.5,20.1 3.5,15.2"/><polygon points="15.8,7.1 20.1,9.6 20.1,14.5 15.8,17.0 11.5,14.5 11.5,9.6"/></svg>';
HUD_PROVIDER_LOGOS.claude = HUD_CLAUDE_LOGO;
HUD_PROVIDER_LOGOS.claudeagent = HUD_CLAUDE_LOGO;
HUD_PROVIDER_LOGOS["antigravity-claude"] = HUD_AGY_CLAUDE_DUAL_LOGO;
HUD_PROVIDER_LOGOS.opencode = HUD_OPENCODE_LOGO;
HUD_PROVIDER_LOGOS["opencode-go"] = HUD_OPENCODE_LOGO;
HUD_PROVIDER_LOGOS.opencodego = HUD_OPENCODE_LOGO;
HUD_PROVIDER_LOGOS.devin = HUD_DEVIN_LOGO;
HUD_PROVIDER_LOGOS.acpregistry_devin = HUD_DEVIN_LOGO;

export function hudQuotaRingMarkup(provider: QuotaRingProviderItem, running?: boolean): string {
  const key = String(provider.logoKey || provider.driver || provider.instanceId || "").toLowerCase();
  const logo = HUD_PROVIDER_LOGOS[key] || escapeHtml(String(provider.name || "?").slice(0, 1).toUpperCase());
  const dualClass = key === "antigravity-claude" ? " is-dual" : "";
  const runningAttr = running ? ' data-hud-quota-running="true"' : "";
  if (provider.manualPlaceholder) {
    const placeholderText = escapeHtml(
      hudLang === "zh" ? "AGY · 仅手动查询（点击手动刷新额度）" : "AGY · Manual check only (click to check)",
    );
    const track =
      '<circle class="quota-manual-track quota-outer-track" cx="16" cy="16" r="13.5" fill="none" stroke="color-mix(in srgb, var(--hud-fg) 22%, transparent)" stroke-width="2" stroke-dasharray="3 3"/>';
    return `<button class="t3-hud-quota-ring is-manual-placeholder" type="button" data-hud-provider="${escapeHtml(provider.instanceId)}"${runningAttr} title="${placeholderText}" aria-label="${placeholderText}"><svg viewBox="0 0 32 32" aria-hidden="true">${track}</svg><span class="t3-hud-provider-logo${dualClass}" aria-hidden="true">${logo}</span></button>`;
  }
  const roundedPctFor = (q: QuotaWindowItem): number => Math.max(0, Math.min(100, Math.round(Number(q.remainingPct) || 0)));
  const isWindowExhausted = (q: QuotaWindowItem | null | undefined): boolean =>
    Boolean(q && Number.isFinite(q.remainingPct) && roundedPctFor(q) <= 0);
  const monthlyExhausted = isWindowExhausted(provider.monthly);
  const weeklyExhausted = isWindowExhausted(provider.weekly);
  const visibleWeekly = monthlyExhausted ? null : provider.weekly;
  const visibleFiveHour = monthlyExhausted || weeklyExhausted ? null : provider.fiveHour;

  const monthlyLabel = hudLang === "zh" ? "月额度（外圈）" : "Monthly quota (outer)";
  const weeklyLabelFor = (q: QuotaWindowItem | null): string => {
    if (!q) return "";
    if (provider.monthly && visibleFiveHour) {
      return hudLang === "zh" ? "周额度（中圈）" : "Weekly quota (middle)";
    }
    if (provider.monthly) {
      return hudLang === "zh" ? "周额度（内圈）" : "Weekly quota (inner)";
    }
    const raw = String(q.label || "").trim();
    if (!raw || q.kind === "weekly" || /weekly|周/i.test(raw)) {
      return hudLang === "zh" ? "周额度（外圈）" : "Weekly quota (outer)";
    }
    return hudLang === "zh" ? `${raw}（外圈）` : `${raw} (outer)`;
  };
  const outerLabelFor = weeklyLabelFor;
  const innerLabelFor = (q: QuotaWindowItem | null): string => {
    if (!q) return "";
    const hasOuter = Boolean(provider.monthly || visibleWeekly);
    const posZh = hasOuter ? "（内圈）" : "";
    const posEn = hasOuter ? " (inner)" : "";
    if (String(q.kind || "").toLowerCase() === "daily" || Number(q.windowDurationMins) === 1440) {
      return hudLang === "zh" ? `日额度${posZh}` : `Daily quota${posEn}`;
    }
    if (provider.driver === "muse" || (q.kind !== "fiveHour" && !/5\s*[-_ ]?\s*h|five\s*[-_ ]?\s*hour/i.test(String(q.label || "")))) {
      const mins = Number(q.windowDurationMins);
      if (Number.isFinite(mins) && mins > 0) {
        const hrs = mins % 60 === 0 ? `${mins / 60}` : (mins / 60).toFixed(1);
        return hudLang === "zh" ? `${hrs} 小时额度${posZh}` : `${hrs}h quota${posEn}`;
      }
      const raw = String(q.label || "").trim();
      if (raw) return hudLang === "zh" ? `${raw}${posZh}` : `${raw}${posEn}`;
    }
    return hudLang === "zh" ? `5 小时额度${posZh}` : `5-hour quota${posEn}`;
  };
  const description = (quota: QuotaWindowItem | null | undefined, label: string): string | null =>
    quota ? `${label}: ${roundedPctFor(quota)}% ${hudLang === "zh" ? "剩余" : "remaining"}${quota.reset ? ` · ${quota.reset}` : ""}` : null;
  const parts = [
    provider.name,
    description(provider.monthly || null, monthlyLabel),
    description(visibleWeekly, outerLabelFor(visibleWeekly || null)),
    description(visibleFiveHour, innerLabelFor(visibleFiveHour || null)),
  ].filter(Boolean);
  const entries: Array<{ quota: QuotaWindowItem; kind: string }> = [];
  if (provider.monthly) entries.push({ quota: provider.monthly, kind: "month" });
  if (visibleWeekly) entries.push({ quota: visibleWeekly, kind: "week" });
  if (visibleFiveHour) entries.push({ quota: visibleFiveHour, kind: "five" });
  const isTriple = entries.length === 3;
  const center = isTriple ? 18 : 16;
  const strokeWidth = isTriple ? 1.8 : 2;
  const radii = isTriple ? [15.2, 12.1, 9.0] : entries.map((_, i) => (i === 0 ? 13.5 : 9.5));
  const arcFor = (entry: { quota: QuotaWindowItem; kind: string }, index: number): string => {
    const quota = entry.quota;
    if (!quota || !Number.isFinite(quota.remainingPct)) return "";
    const radius = radii[index] ?? 13.5;
    const isOuter = index === 0;
    const circumference = 2 * Math.PI * radius;
    const clampedPct = roundedPctFor(quota);
    const offset = circumference * (1 - clampedPct / 100);
    const color = quota.tone === "err" ? "#dc2626" : quota.tone === "mid" ? "#d97706" : quota.tone === "plenty" ? "#2563eb" : "#10a37f";
    const trackClass = isOuter ? "quota-track quota-outer-track" : "quota-track";
    const arcClass = isOuter
      ? `quota-arc quota-${entry.kind}-arc quota-outer-arc`
      : `quota-arc quota-${entry.kind}-arc`;
    const zeroAttrs = clampedPct <= 0 ? ' stroke-opacity="0" stroke-linecap="butt"' : ' stroke-linecap="round"';
    return `<circle class="${trackClass}" cx="${center}" cy="${center}" r="${radius}" fill="none" stroke="color-mix(in srgb, var(--hud-fg) 14%, transparent)" stroke-width="${strokeWidth}"/><circle class="${arcClass}" cx="${center}" cy="${center}" r="${radius}" fill="none" stroke="${color}" stroke-width="${strokeWidth}"${zeroAttrs} stroke-dasharray="${circumference.toFixed(2)}" stroke-dashoffset="${offset.toFixed(2)}"/>`;
  };
  const text = escapeHtml(parts.join(" · "));
  const viewBox = isTriple ? "0 0 36 36" : "0 0 32 32";
  const tripleClass = isTriple ? " is-triple" : "";
  return `<button class="t3-hud-quota-ring${tripleClass}" type="button" data-hud-provider="${escapeHtml(provider.instanceId)}"${runningAttr} title="${text}" aria-label="${text}"><svg viewBox="${viewBox}" aria-hidden="true">${entries.map(arcFor).join("")}</svg><span class="t3-hud-provider-logo${dualClass}" aria-hidden="true">${logo}</span></button>`;
}

let lastQuotaRingsSig = "";
export function renderQuotaRing(
  providers: QuotaRingProviderItem[],
  activeQuotaRingId?: string,
  runningProviderIds?: Iterable<string> | string | null,
): void {
  const runningSet = new Set<string>();
  if (typeof runningProviderIds === "string") {
    if (runningProviderIds) runningSet.add(runningProviderIds);
  } else if (runningProviderIds) {
    try {
      for (const id of runningProviderIds) {
        if (id != null && String(id)) runningSet.add(String(id));
      }
    } catch {
      // Non-iterable running ids degrade to idle.
    }
  }
  const signatureWindow = (w: QuotaWindowItem | null | undefined): Omit<QuotaWindowItem, "paceRatio" | "resetsAtMs"> | null => {
    if (!w) return null;
    const { paceRatio: _paceRatio, resetsAtMs: _resetsAtMs, ...rendered } = w;
    return rendered;
  };
  // Exclude unrendered fields (paceRatio, resetsAtMs) so continuous time drift never replaces
  // the header rings DOM; tone/remainingPct/remainingTimePct/reset stay tracked.
  const signatureProviders = providers.map((provider) => ({
    ...provider,
    monthly: signatureWindow(provider.monthly),
    weekly: signatureWindow(provider.weekly),
    fiveHour: signatureWindow(provider.fiveHour),
  }));
  const signature = JSON.stringify([hudLang, signatureProviders, [...runningSet].sort()]);
  if (signature !== lastQuotaRingsSig) {
    lastQuotaRingsSig = signature;
    const activeButton = document.activeElement?.closest?.(".t3-hud-quota-ring");
    const activeProvider = activeButton && quotaRings.contains(activeButton) ? activeButton.getAttribute("data-hud-provider") : null;
    quotaRings.innerHTML = providers
      .map((provider) => hudQuotaRingMarkup(provider, runningSet.has(provider.instanceId)))
      .join("");
    if (activeProvider != null) {
      const replacement = [...quotaRings.children].find((button) => button.getAttribute("data-hud-provider") === activeProvider) as HTMLElement | undefined;
      try {
        replacement?.focus({ preventScroll: true });
      } catch {
        replacement?.focus();
      }
    }
  }
  const primary = providers.find((provider) => provider.instanceId === activeQuotaRingId);
  const activeProvider = primary?.providerInstanceId || primary?.instanceId;
  [...quotaRings.children].forEach((button, index) => {
    const provider = providers[index];
    if (!provider) return;
    button.toggleAttribute("data-hud-quota-active", (provider.providerInstanceId || provider.instanceId) === activeProvider);
    button.toggleAttribute("data-hud-quota-primary", provider === primary);
    const isRunningRing = runningSet.has(provider.instanceId);
    if (isRunningRing) {
      if (typeof button.setAttribute === "function") button.setAttribute("data-hud-quota-running", "true");
      else if (typeof button.toggleAttribute === "function") button.toggleAttribute("data-hud-quota-running", true);
    } else {
      if (typeof button.removeAttribute === "function") button.removeAttribute("data-hud-quota-running");
      else if (typeof button.toggleAttribute === "function") button.toggleAttribute("data-hud-quota-running", false);
    }
  });
}
