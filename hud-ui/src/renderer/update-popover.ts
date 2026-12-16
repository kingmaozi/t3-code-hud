import { cacheColor, contextColor, isValidHudCacheRate, resolveHudCacheDisplay } from "./context-live";
import {
  __set_hudUpdateState,
  cacheLblEl,
  currentPopoverMode,
  drawer,
  gitBtn,
  gitLangBtn,
  gitListEl,
  hudUpdateState,
  latestStats,
  liveStreamTps,
  popover,
  repoTitleEl,
  searchInput,
  statsTrigger,
  subCacheLblEl,
} from "./dom-shell";
import { escapeHtml, formatCompactTokens, formatUsd, hudLang, langSwitchLabel, t } from "./i18n-format";
import { computeQuotaAndContext, formatContextPair, renderQuotaRowsHtml } from "./quota-compute";
import {
  __set_subPaneLastBarSig,
  __set_subPaneLastPlanBoardSig,
  __set_subPaneLastPlanPillSig,
  subPaneActiveSurface,
  subPaneStats,
  subPaneThreadId,
} from "./subagent-pane-dom";
import { renderSubagentBar, renderSubagentPlanUi } from "./subagent-pane-render";
import type { HudUpdateRpcResult, HudUpdateState, StatsSnapshot } from "./types";
import { disposed } from "./ws-rpc";

export function updateLangSwitchButtons(): void {
  const lbl = langSwitchLabel();
  const titleZh = t("switchLanguage");
  [gitLangBtn].forEach((b) => {
    if (b) {
      b.textContent = lbl;
      b.title = titleZh;
      b.setAttribute("aria-label", titleZh);
    }
  });
  popover.querySelectorAll(".t3-lang-switch").forEach((b) => {
    b.textContent = lbl;
  });
}

export function applyLangToDom(): void {
  if (cacheLblEl) cacheLblEl.textContent = t("cache");
  if (subCacheLblEl) subCacheLblEl.textContent = t("cache");
  if (subPaneThreadId) {
    __set_subPaneLastBarSig("");
    __set_subPaneLastPlanPillSig("");
    __set_subPaneLastPlanBoardSig("");
    renderSubagentBar(subPaneStats);
    renderSubagentPlanUi(subPaneActiveSurface);
  }
  statsTrigger.title = t("hudStatsDetails");
  if (gitBtn) gitBtn.title = t("overlay");
  gitBtn.setAttribute("aria-label", t("gitGraph"));
  repoTitleEl.textContent = t("gitGraph");
  drawer.setAttribute("aria-label", t("gitGraph"));
  gitListEl.setAttribute("aria-label", t("gitGraph"));
  if (searchInput) {
    searchInput.placeholder = t("filterCommits");
    searchInput.setAttribute("aria-label", t("filterCommits"));
  }
  const refresh = document.getElementById("t3-git-refresh");
  const close = document.getElementById("t3-git-close");
  const cclose = document.getElementById("t3-commit-close");
  const pairs: ReadonlyArray<[HTMLElement | null, string]> = [
    [refresh, "refreshGraph"],
    [close, "close"],
    [cclose, "collapse"],
  ];
  for (const [button, key] of pairs) {
    if (button) {
      button.title = t(key);
      button.setAttribute("aria-label", t(key));
    }
  }
  updateLangSwitchButtons();
}

export function renderContextRingPopover(): void {
  const qInfo = computeQuotaAndContext(latestStats);
  const s = latestStats && latestStats.ok ? latestStats : null;
  const usedTxt = qInfo.ctxUsed != null ? formatContextPair(qInfo.ctxUsed, qInfo.ctxMax) : "0";
  const pctNum = qInfo.ctxPct != null ? qInfo.ctxPct : 0;
  const pctTxt = qInfo.ctxPct != null ? `${qInfo.ctxPct.toFixed(1)}%` : "0.0%";
  const sourceMap: Record<string, string> = {
    reported: "contextSourceReported",
    "local-catalog": "contextSourceLocalCatalog",
    estimated: "contextSourceEstimated",
    unknown: "contextSourceUnknown",
  };
  const contextSourceKey = sourceMap[qInfo.ctxMaxSource] || "contextSourceUnknown";
  const contextCapacityText =
    qInfo.ctxMax != null ? `${formatCompactTokens(qInfo.ctxMax)} · ${t(contextSourceKey)}` : `-- · ${t("contextSourceUnknown")}`;
  const avgCacheRate = s?.cache.withSubagentsSessionRate ?? s?.cache.sessionRate;
  const avgCacheValid = isValidHudCacheRate(avgCacheRate);
  const compactUsedTxt = usedTxt.replace(/\s*\/\s*/, "/");
  const avgCacheTxt = s && avgCacheValid ? `${(avgCacheRate * 100).toFixed(1)}%` : "--";
  const cacheLbl = hudLang === "en" ? "Avg Cache Hit" : "平均缓存命中率";
  const capTitle = `${t("contextMaxLabel")}: ${contextCapacityText}`;

  popover.style.width = "232px";
  popover.innerHTML = `
      <div class="t3-ctx-heading" title="${escapeHtml(capTitle)}">
        <span class="t3-ctx-title">${escapeHtml(t("contextCapacity"))}</span>
        <span class="t3-ctx-mono">${escapeHtml(compactUsedTxt)} (${escapeHtml(pctTxt)})</span>
      </div>
      <div class="t3-ctx-bar-track">
        <div class="t3-ctx-bar-fill" style="width:${Math.min(100, Math.max(0, pctNum)).toFixed(1)}%"></div>
      </div>
      <div class="t3-ctx-heading" title="${escapeHtml(t("avgCacheHitRate"))}">
        <span>${escapeHtml(cacheLbl)}</span>
        <span class="t3-ctx-mono is-strong">${escapeHtml(avgCacheTxt)}</span>
      </div>
    `;
}

export function resolveModelAvgSpeed(stats: StatsSnapshot | null | undefined, activeModelRaw?: string): number | null {
  if (!stats || !stats.speed) return null;
  const bm = stats.speed.byModel;
  const m = (activeModelRaw || stats.model || "").toLowerCase().trim().replace(/\s+/g, "-");
  if (bm && m) {
    if (bm[m] != null) return bm[m] ?? null;
    const hit = Object.keys(bm).find((k) => k === m || k.startsWith(m + "-") || m.startsWith(k + "-") || k.includes(m) || m.includes(k));
    if (hit) return bm[hit] ?? null;
  }
  return stats.speed.tokPerSec ?? stats.speed.lastDecodeTps ?? null;
}

export function syncHudUpdateFooter(): void {
  const check = popover.querySelector('[data-t3-hud-update="check"]') as HTMLElement | null;
  if (!check) return;
  const apply = popover.querySelector('[data-t3-hud-update="apply"]') as HTMLElement | null;
  const status = popover.querySelector("[data-t3-hud-update-status]") as HTMLElement | null;
  const releases = popover.querySelector("[data-t3-hud-update-release]") as HTMLElement | null;
  const { busy, availableVersion, installedVersion, stagedVersion, recoverable, message } = hudUpdateState;
  check.setAttribute("aria-disabled", String(Boolean(busy)));
  apply?.setAttribute("aria-disabled", String(Boolean(busy)));
  if (!availableVersion && document.activeElement === apply && popover.classList.contains("visible")) {
    check.focus({ preventScroll: true });
  }
  if (apply) {
    apply.hidden = !availableVersion;
    const applyLabel = recoverable ? "hudUpdateRecover" : "hudUpdateApply";
    apply.textContent = availableVersion ? t(applyLabel).replace("{version}", `v${availableVersion}`) : "";
  }
  if (status) {
    status.textContent = message ? t(message).replace("{version}", `v${stagedVersion || installedVersion || ""}`) : "";
  }
  if (releases) {
    releases.hidden = message !== "hudUpdateUnsupported";
  }
}

export function hudUpdateResult(
  result: HudUpdateRpcResult | null | undefined,
  expectedVersion: string | null | undefined,
  recovering: boolean,
): HudUpdateState {
  if (result?.ok === true) {
    if (expectedVersion && result.status === "staged" && result.stagedVersion === expectedVersion) {
      return { message: "hudUpdateStaged", stagedVersion: expectedVersion };
    }
    if (expectedVersion && result.currentVersion === expectedVersion) {
      if (result.status === "updated") return { message: "hudUpdateDone", installedVersion: expectedVersion };
      if (result.status === "current") return { message: recovering ? "hudUpdateRecovered" : "hudUpdateCurrent" };
    }
    if (!expectedVersion) {
      if (result.status === "current") return { message: "hudUpdateCurrent" };
      if (result.status === "unsupported") return { message: "hudUpdateUnsupported" };
      const recoverable = result.status === "recoverable";
      if (
        (recoverable || result.status === "available") &&
        typeof result.availableVersion === "string" &&
        /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/.test(result.availableVersion)
      ) {
        return {
          message: recoverable ? "hudUpdateInterrupted" : "hudUpdateAvailable",
          availableVersion: result.availableVersion,
          recoverable,
        };
      }
    }
  }
  if (result?.ok === false) {
    switch (result.code) {
      case "UPDATE_BUSY":
        return { message: "hudUpdateBusy" };
      case "UPDATE_CHANGED":
        return { message: "hudUpdateChanged" };
      case "UPDATE_INVALID":
        return { message: "hudUpdateInvalid" };
      case "HUD_UNAVAILABLE":
      case "UPDATE_UNAVAILABLE":
        return { message: "hudUpdateUnavailable" };
      default:
        return { message: expectedVersion ? "hudUpdateFailed" : "hudUpdateCheckFailed" };
    }
  }
  return { message: expectedVersion ? "hudUpdateUnconfirmed" : "hudUpdateCheckFailed" };
}

export function emitHudUpdateState(detail: Record<string, unknown>): void {
  if (typeof window.dispatchEvent !== "function" || typeof CustomEvent !== "function") return;
  try {
    window.dispatchEvent(new CustomEvent("t3-hud-update-state", { detail: { source: "renderer", ...detail } }));
  } catch {
    // ignore
  }
}

export function onExternalHudUpdateState(event: Event): void {
  if (disposed) return;
  const detail = (event as CustomEvent<Record<string, unknown>>)?.detail;
  if (!detail || typeof detail !== "object" || detail.source === "renderer") return;
  if (detail.busy) {
    const recovering = detail.busyKind === "recover";
    const applying = detail.busyKind === "apply" || recovering;
    __set_hudUpdateState({
      busy: true,
      availableVersion: typeof detail.availableVersion === "string" ? detail.availableVersion || undefined : undefined,
      recoverable: recovering,
      message: applying ? (recovering ? "hudUpdateRecovering" : "hudUpdateApplying") : "hudUpdateChecking",
    });
    syncHudUpdateFooter();
    return;
  }
  const status = detail.status;
  const semverOk =
    typeof detail.availableVersion === "string" &&
    /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/.test(detail.availableVersion);
  if (status === "current") __set_hudUpdateState({ message: "hudUpdateCurrent" });
  else if (status === "unsupported") __set_hudUpdateState({ message: "hudUpdateUnsupported" });
  else if (status === "available" && semverOk) {
    __set_hudUpdateState({ message: "hudUpdateAvailable", availableVersion: detail.availableVersion as string, recoverable: false });
  } else if (status === "recoverable" && semverOk) {
    __set_hudUpdateState({ message: "hudUpdateInterrupted", availableVersion: detail.availableVersion as string, recoverable: true });
  } else if (status === "staged" && semverOk) {
    __set_hudUpdateState({ message: "hudUpdateStaged", stagedVersion: detail.availableVersion as string });
  } else if (status === "updated") {
    __set_hudUpdateState({ message: "hudUpdateDone", installedVersion: typeof detail.currentVersion === "string" ? detail.currentVersion : "" });
  } else if (status === "recovered") {
    __set_hudUpdateState({ message: "hudUpdateRecovered" });
  } else if (status === "error") {
    switch (detail.errorCode) {
      case "UPDATE_BUSY":
        __set_hudUpdateState({ message: "hudUpdateBusy" });
        break;
      case "UPDATE_CHANGED":
        __set_hudUpdateState({ message: "hudUpdateChanged" });
        break;
      case "UPDATE_INVALID":
        __set_hudUpdateState({ message: "hudUpdateInvalid" });
        break;
      case "HUD_UNAVAILABLE":
      case "UPDATE_UNAVAILABLE":
        __set_hudUpdateState({ message: "hudUpdateUnavailable" });
        break;
      default:
        __set_hudUpdateState({ message: detail.failedAction === "apply" ? "hudUpdateFailed" : "hudUpdateCheckFailed" });
        break;
    }
  } else {
    return;
  }
  syncHudUpdateFooter();
}

export async function onHudUpdateClick(event: Event): Promise<void> {
  const target = event.target as Element | null;
  const button = target?.closest?.("[data-t3-hud-update]");
  if (!button || currentPopoverMode !== "stats" || !popover.classList.contains("visible")) return;
  event.stopPropagation();
  if (hudUpdateState.busy) return;
  const apply = button.getAttribute("data-t3-hud-update") === "apply";
  const expectedVersion = apply ? hudUpdateState.availableVersion : null;
  if (apply && !expectedVersion) return;
  const recovering = Boolean(apply && hudUpdateState.recoverable);
  const applyMessage = recovering ? "hudUpdateRecovering" : "hudUpdateApplying";
  __set_hudUpdateState({
    busy: true,
    availableVersion: expectedVersion,
    recoverable: recovering,
    message: apply ? applyMessage : "hudUpdateChecking",
  });
  syncHudUpdateFooter();
  emitHudUpdateState({
    busy: true,
    busyKind: apply ? (recovering ? "recover" : "apply") : "check",
    availableVersion: expectedVersion || "",
    currentVersion: window.__t3HudReleaseVersion || "",
  });
  const action = apply ? "hub:update:apply" : "hub:update:check";
  let next: HudUpdateState;
  let rawResult: HudUpdateRpcResult | null = null;
  try {
    rawResult = (await window.__t3HubRpc?.(action, apply ? { expectedVersion } : {})) as HudUpdateRpcResult | null;
    next = hudUpdateResult(rawResult, expectedVersion, recovering);
  } catch {
    next = { message: apply ? "hudUpdateUnconfirmed" : "hudUpdateConnectionFailed" };
  }
  let broadcastStatus = "error";
  if (next.message === "hudUpdateCurrent") broadcastStatus = "current";
  else if (next.message === "hudUpdateUnsupported") broadcastStatus = "unsupported";
  else if (next.message === "hudUpdateAvailable") broadcastStatus = "available";
  else if (next.message === "hudUpdateInterrupted") broadcastStatus = "recoverable";
  else if (next.message === "hudUpdateDone") broadcastStatus = "updated";
  else if (next.message === "hudUpdateStaged") broadcastStatus = "staged";
  else if (next.message === "hudUpdateRecovered") broadcastStatus = "recovered";
  const confirmedCompletion = apply && (broadcastStatus === "updated" || broadcastStatus === "recovered" || broadcastStatus === "staged");
  if (disposed && !confirmedCompletion) return;
  if (!disposed) {
    __set_hudUpdateState(next);
    syncHudUpdateFooter();
  }
  emitHudUpdateState({
    busy: false,
    busyKind: "",
    status: broadcastStatus,
    currentVersion: rawResult?.currentVersion || next.installedVersion || window.__t3HudReleaseVersion || "",
    availableVersion:
      next.stagedVersion || next.availableVersion || (broadcastStatus === "unsupported" && typeof rawResult?.availableVersion === "string" ? rawResult.availableVersion : ""),
    releaseUrl: typeof rawResult?.releaseUrl === "string" ? rawResult.releaseUrl : "",
    errorCode: rawResult?.ok === false && typeof rawResult.code === "string" ? rawResult.code : "",
    failedAction: broadcastStatus === "error" ? (apply ? "apply" : "check") : "",
  });
}

export function renderStatsPopover(): void {
  popover.style.width = "324px";
  const version = window.__t3HudReleaseVersion;
  const hasVersion = typeof version === "string" && version.length > 0;
  const settingsSvg = `<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round" aria-hidden="true">
      <path d="M10 2h4l.7 3 1.8 1 3-.9 2 3.5-2.3 2.1v2.6l2.3 2.1-2 3.5-3-.9-1.8 1-.7 3h-4l-.7-3-1.8-1-3 .9-2-3.5 2.3-2.1v-2.6L2.5 8.6l2-3.5 3 .9 1.8-1 .7-3Z"/>
      <circle cx="12" cy="12" r="3"/>
    </svg>`;
  const versionHtml = `<div data-t3-hud-version>
          <div class="t3-pop-sec-hdr">
            <span class="t3-hud-version-label">
              <span>${escapeHtml(t("hudVersion"))}</span>
              <button class="t3-hud-settings-button" type="button" data-t3-hud-settings="open" title="${escapeHtml(t("hudSettingsTitle"))}">${settingsSvg}<span>${escapeHtml(t("hudSettings"))}</span></button>
            </span>
            <span class="t3-hud-version-actions">
              ${hasVersion ? `<span>v${escapeHtml(version)}</span><button class="t3-hud-update-button" type="button" data-t3-hud-update="check">${escapeHtml(t("hudUpdateCheck"))}</button>` : ""}
            </span>
          </div>
          ${hasVersion ? `<div class="t3-hud-update-info">
            <button class="t3-hud-update-button" type="button" data-t3-hud-update="apply" hidden></button>
            <span data-t3-hud-update-status role="status"></span>
            <a class="t3-hud-update-release" data-t3-hud-update-release href="https://github.com/kingmaozi/t3-code-hud/releases" target="_blank" rel="noopener noreferrer" hidden>${escapeHtml(t("hudUpdateReleases"))}</a>
          </div>` : ""}
        </div>`;
  const qInfo = computeQuotaAndContext(latestStats);
  const allQuotasHtml =
    qInfo.currentWindows.length || qInfo.otherWindows.length
      ? `
          ${
            qInfo.currentWindows.length
              ? `<div class="t3-pop-sec-hdr"><span>${escapeHtml(t("currentEngineQuota"))}</span><span>${escapeHtml(t("resetIn"))}</span></div>
                 ${renderQuotaRowsHtml(qInfo.currentWindows)}`
              : ""
          }
          ${
            qInfo.otherWindows.length
              ? `<div class="t3-pop-sec-hdr"><span>${escapeHtml(t("otherEngineQuota"))}</span><span>${escapeHtml(t("remaining"))}</span></div>
                 ${renderQuotaRowsHtml(qInfo.otherWindows)}`
              : ""
          }
        `
      : "";

  if (!latestStats || !latestStats.ok) {
    popover.innerHTML = `<div class="t3-pop-title"><span>${escapeHtml(t("newSessionTitle"))}</span><button class="t3-lang-switch" type="button">${escapeHtml(langSwitchLabel())}</button></div>
        <div style="color:var(--hud-muted)">${escapeHtml(t("newSessionDesc"))}</div>
        ${allQuotasHtml}
        ${versionHtml}`;
    syncHudUpdateFooter();
    return;
  }

  const s = latestStats;
  const shownModel = qInfo.activeModelRaw || s.model;
  const providerBadge = [qInfo.activeProviderRaw || s.provider, shownModel].filter(Boolean).join(" · ") || t("unknownModel");
  const ctxLine =
    qInfo.ctxUsed != null
      ? `${formatContextPair(qInfo.ctxUsed, qInfo.ctxMax)}${qInfo.ctxPct != null ? ` (${qInfo.ctxPct.toFixed(1)}%)` : ""}`
      : "--";

  const cacheText = (rate: number | null | undefined): string => (isValidHudCacheRate(rate) ? `${(rate * 100).toFixed(1)}%` : "--");
  const cacheView = resolveHudCacheDisplay(s);
  const turnCacheRateValid = isValidHudCacheRate(s.cache?.turnRate);
  const turnCache = turnCacheRateValid ? cacheText(s.cache.turnRate) : "--";
  const turnCacheNote = turnCacheRateValid
    ? ""
    : `<div style="margin-top:2px;font-size:10px;color:var(--hud-muted)">${escapeHtml(t(cacheView.kind === "session" ? "turnCacheUnavailableNote" : "cacheUnknownTitle"))}</div>`;
  const lastCallCache = cacheText(s.cache.lastCallRate);
  const mainSessionCache = cacheText(s.cache.mainSessionRate);
  const inclusiveSessionCache = cacheText(s.cache.withSubagentsSessionRate ?? s.cache.sessionRate);
  const avgSpeed = resolveModelAvgSpeed(s, qInfo.activeModelRaw);
  const speedColor = (value: number | null | undefined): string => (value != null && value >= 150 ? "var(--hud-cyan)" : "var(--hud-fg)");
  const formatSpeed = (value: number | null | undefined): string => (value != null ? `${value.toFixed(1)} tok/s` : "--");
  const liveSpeedValue =
    liveStreamTps != null
      ? liveStreamTps
      : Number.isFinite(Number(s.speed.currentTurnEstimateTps)) && Number(s.speed.currentTurnEstimateTps) > 0
        ? Number(s.speed.currentTurnEstimateTps)
        : null;
  const liveSpeedLine =
    liveSpeedValue != null
      ? `<div class="t3-pop-row"><span>${escapeHtml(t("streamSpeed"))}</span><span style="color:var(--hud-blue)">≈${formatSpeed(liveSpeedValue)}</span></div>`
      : "";
  const e2eLine =
    s.speed.e2eTokPerSec != null
      ? `<div class="t3-pop-row"><span>${escapeHtml(t("e2eSpeed"))}</span><span>${s.speed.e2eTokPerSec.toFixed(1)} tok/s</span></div>`
      : "";
  const subTokLine =
    s.cost.subagentCount > 0 && s.tokens.subagentTokens > 0
      ? `<div class="t3-pop-row"><span>${escapeHtml(t("mainSubPrefix"))} (${escapeHtml(s.cost.subagentCount)})</span><span>${formatCompactTokens(s.tokens.mainTotal)} / +${formatCompactTokens(s.tokens.subagentTokens)}</span></div>`
      : "";

  popover.innerHTML = `
      <div class="t3-pop-title">
        <span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${escapeHtml(s.title || t("untitled"))}</span>
        <span style="display:flex;align-items:center;gap:6px">
          <span style="color:var(--hud-muted);font-weight:400;font-size:10.5px;flex:none">${escapeHtml(s.turnCount)} ${escapeHtml(t("rounds"))}</span>
          <button class="t3-lang-switch" type="button">${escapeHtml(langSwitchLabel())}</button>
        </span>
      </div>
      <div class="t3-pop-row"><span>${escapeHtml(t("engineModel"))}</span><span>${escapeHtml(providerBadge)}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("avgDecodeSpeed"))}</span><span style="color:${speedColor(avgSpeed)}">${formatSpeed(avgSpeed)}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("lastTurnSpeed"))}</span><span style="color:${speedColor(s.speed.lastDecodeTps)}">${formatSpeed(s.speed.lastDecodeTps)}</span></div>
      ${liveSpeedLine}
      ${e2eLine}
      <div class="t3-pop-row"><span>${escapeHtml(t("turnCacheRate"))}</span><span style="color:${cacheColor(s.cache.turnRate)}">${turnCache}</span></div>
      ${turnCacheNote}
      <div class="t3-pop-row"><span>${escapeHtml(t("lastCallCacheRate"))}</span><span style="color:${cacheColor(s.cache.lastCallRate)}">${lastCallCache}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("mainSessionCacheRate"))}</span><span style="color:${cacheColor(s.cache.mainSessionRate)}">${mainSessionCache}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("inclusiveSessionCacheRate"))}</span><span style="color:${cacheColor(s.cache.withSubagentsSessionRate ?? s.cache.sessionRate)}">${inclusiveSessionCache}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("cacheSaved"))}</span><span style="color:var(--hud-emerald)">${formatUsd(s.cache.savedUsd)}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("contextRatio"))}</span><span style="color:${contextColor(qInfo.ctxPct)}">${ctxLine}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("totalTokensWithSub"))}</span><span style="font-weight:600">${formatCompactTokens(s.tokens.total)} tok</span></div>
      ${subTokLine}
      <div class="t3-pop-row"><span>${escapeHtml(t("inpCacheRead"))}</span><span>${formatCompactTokens(s.tokens.input)} / ${formatCompactTokens(s.cache.cachedTokens)}</span></div>
      <div class="t3-pop-row"><span>${escapeHtml(t("outReasoning"))}</span><span>${formatCompactTokens(s.tokens.output)} / ${formatCompactTokens(s.tokens.reasoning)}</span></div>
      <div class="t3-pop-row" style="border-top:1px solid var(--hud-border);margin-top:4px;padding-top:4px">
        <span>${escapeHtml(t("mainSessionCost"))}</span><span>${formatUsd(s.cost.sessionUsd)}${s.cost.estimated ? escapeHtml(t("est")) : ""}</span>
      </div>
      ${
        s.cost.subagentCount > 0
          ? `<div class="t3-pop-row"><span>${escapeHtml(t("subagents"))} (${escapeHtml(s.cost.subagentCount)})</span><span style="color:var(--hud-violet)">+${formatUsd(s.cost.subagentUsd)}</span></div>
             <div class="t3-pop-row"><span>${escapeHtml(t("totalCost"))}</span><span style="font-weight:700">${formatUsd(s.cost.withSubagentsUsd)}</span></div>`
          : ""
      }
      ${allQuotasHtml}
      ${versionHtml}
    `;
  syncHudUpdateFooter();
}
