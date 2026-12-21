import { cacheColor, contextColor, readLiveT3State, refreshHudStatsPopover, resolveHudCacheDisplay } from "./context-live";
import {
  __set_lastIdleMessageId,
  __set_lastIdleTextLen,
  __set_latestStats,
  branchBtnText,
  cacheEl,
  cacheLblEl,
  contextControl,
  costEl,
  currentPopoverMode,
  currentPopoverProvider,
  currentPathHint,
  dirtyBadge,
  dotEl,
  lastRemotePayload,
  liveStreamTps,
  popover,
  RING_CIRC,
  ringArcEl,
  sessionSpeedState,
  speedEl,
  speedLabelEl,
  streamSampler,
  tokensEl,
  turnSpeedState,
} from "./dom-shell";
import { __fwd } from "./forward";
import { formatCompactTokens, formatUsd, hudLang, t } from "./i18n-format";
import { updateLayoutPosition } from "./layout";
import { computeQuotaAndContext } from "./quota-compute";
import { refreshExternalQuotas, refreshRemoteExternalQuotas } from "./quota-external";
import { renderQuotaRing, renderQuotaRingPopover } from "./quota-popover";
import { getAssistantStreamSnapshot, resolveHudSessionSpeed, resolveHudTurnSpeed } from "./speed-streamer";
import type { StatsSnapshot } from "./types";
import { renderStatsPopover } from "./update-popover";
import { hudInstanceId, isActiveHudInstance } from "./ws-rpc";

export let lastTopbarSig = "";
export let lastTaskRuntimeSig = "";

export function __set_lastTopbarSig(v: string): void {
  lastTopbarSig = v;
}

export function renderTopbarStats(stats: StatsSnapshot): void {
  if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
  __set_latestStats(stats);
  if (turnSpeedState.route !== String(currentPathHint || "")) {
    resolveHudTurnSpeed(turnSpeedState, { ok: false }, null, currentPathHint);
    __fwd.resetLiveStreamSampler(currentPathHint);
  }
  const nextProvider = String(stats?.provider || "");
  const samplerProvider = String(streamSampler?.provider || "");
  const providerChanged = Boolean(
    nextProvider &&
      ((turnSpeedState.baselineProvider && turnSpeedState.baselineProvider !== nextProvider) ||
        (samplerProvider && samplerProvider !== nextProvider)),
  );
  if (!(stats?.ok && stats.isRunning) || providerChanged) {
    if (providerChanged || turnSpeedState.active || liveStreamTps != null || streamSampler.samples.length > 0) {
      __fwd.clearActiveStreamSamples();
    }
    const idleSnapshot = getAssistantStreamSnapshot(document.querySelector("[data-chat-column]"));
    turnSpeedState.baselineMessageId = String(idleSnapshot?.messageId || "");
    turnSpeedState.baselineCaptured = true;
    turnSpeedState.baselineProvider = nextProvider;
    __set_lastIdleMessageId(String(idleSnapshot?.messageId || ""));
    __set_lastIdleTextLen(idleSnapshot?.text.length || 0);
  } else if (!turnSpeedState.baselineProvider && nextProvider) {
    turnSpeedState.baselineProvider = nextProvider;
  }
  const samplerMessageId = streamSampler?.messageId ? String(streamSampler.messageId) : "";
  const baselineMessageId = turnSpeedState.baselineMessageId ? String(turnSpeedState.baselineMessageId) : "";
  const baselineProvider = turnSpeedState.baselineProvider ? String(turnSpeedState.baselineProvider) : "";
  const statsProvider = nextProvider;
  const activeSamplerProvider = streamSampler?.provider ? String(streamSampler.provider) : "";
  const liveSampleConfirmedNewTurn = Boolean(
    turnSpeedState.baselineCaptured === true &&
      samplerMessageId !== "" &&
      samplerMessageId !== baselineMessageId &&
      streamSampler.liveTps != null &&
      streamSampler.messageId === samplerMessageId &&
      (!baselineProvider || !statsProvider || baselineProvider === statsProvider) &&
      (!activeSamplerProvider || !statsProvider || activeSamplerProvider === statsProvider),
  );
  const speedView = resolveHudTurnSpeed(turnSpeedState, stats, liveStreamTps, currentPathHint, {
    messageId: samplerMessageId,
    liveSampleConfirmedNewTurn,
  });
  if (speedView.routeChanged) {
    __fwd.resetLiveStreamSampler(currentPathHint);
  } else if (speedView.started && stats?.isRunning) {
    if (liveStreamTps != null && !liveSampleConfirmedNewTurn) {
      __fwd.clearActiveStreamSamples();
    } else if (liveStreamTps == null) {
      __fwd.clearActiveStreamSamples();
    }
  }
  const qInfo = computeQuotaAndContext(stats);
  const baseSessionSpeed = resolveHudSessionSpeed(sessionSpeedState, stats, currentPathHint);
  renderQuotaRing(qInfo.providerQuotas, qInfo.activeQuotaRingId, qInfo.runningQuotaRingIds);
  refreshExternalQuotas();
  refreshRemoteExternalQuotas();

  let nextDotClass: string;
  let nextSpeed: string;
  let nextCache: string;
  let nextCacheLabel = t("cache");
  let nextCacheTitle = "";
  let nextCacheColor = "var(--hud-fg)";
  let nextTokens: string;
  let nextCost: string;
  const ctxPctNum = qInfo.ctxPct != null ? Math.round(qInfo.ctxPct) : null;
  const nextCtxTxt = ctxPctNum != null ? `${ctxPctNum}%` : "--";
  const nextRingOffset = (RING_CIRC * (1 - Math.max(0, Math.min(100, qInfo.ctxPct || 0)) / 100)).toFixed(2);
  const nextRingColor = contextColor(qInfo.ctxPct);
  const nextBranch = t(window.innerWidth < 640 ? "graph" : "gitGraph");
  let hideDirty = false;
  const validTps = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value) && value > 0;
  const lastTurnTps =
    stats?.ok && stats.nonThreadRoute !== "new"
      ? validTps(stats.speed?.prevDecodeTps)
        ? stats.speed.prevDecodeTps
        : validTps(stats.speed?.lastDecodeTps)
          ? stats.speed.lastDecodeTps
          : null
      : null;
  const sessionSpeed = lastTurnTps != null ? { kind: "last" as const, value: lastTurnTps } : baseSessionSpeed;
  const speedLabel = sessionSpeed.kind === "last" ? "" : sessionSpeed.kind === "average" ? (hudLang === "zh" ? "均速 " : "Avg ") : "";
  nextSpeed = sessionSpeed.value == null ? "-- tok/s" : `${sessionSpeed.value.toFixed(1)} tok/s`;

  if (!stats || !stats.ok) {
    nextDotClass = "t3-hud-dot";
    nextCache = "--%";
    nextTokens = "0 tok";
    nextCost = "$0.00";
    hideDirty = true;
  } else {
    const activelyStreaming = Boolean(stats.isRunning || stats.taskRuntime?.isRunning) || speedView.kind === "estimated";
    nextDotClass = "t3-hud-dot " + (activelyStreaming ? "running" : "ready");
    const cacheView = resolveHudCacheDisplay(stats);
    nextCache = cacheView.rate != null ? `${Math.round(cacheView.rate * 100)}%` : "--%";
    if (cacheView.kind === "session") {
      nextCacheLabel = t("cacheSessionShort");
      nextCacheTitle = t("cacheSessionTitle");
    } else if (cacheView.kind === "unknown") {
      nextCacheTitle = t("cacheUnknownTitle");
    }
    nextCacheColor = cacheColor(cacheView.rate);
    nextTokens = `${formatCompactTokens(stats.tokens.total)} tok`;
    const totalUsd = stats.cost.withSubagentsUsd;
    nextCost = formatUsd(totalUsd);
  }

  const sig = `${nextDotClass}|${speedLabel}${nextSpeed}|${nextCacheLabel}|${nextCache}|${nextCacheTitle}|${nextCacheColor}|${nextTokens}|${nextCost}|${nextCtxTxt}|${nextRingOffset}|${nextRingColor}|${nextBranch}|${hideDirty}|${hudLang}`;
  if (sig !== lastTopbarSig) {
    lastTopbarSig = sig;
    dotEl.className = nextDotClass;
    speedEl.textContent = nextSpeed;
    speedLabelEl.textContent = sessionSpeed.value == null ? "" : speedLabel;
    speedEl.style.color = "var(--hud-fg)";
    cacheLblEl.textContent = nextCacheLabel;
    cacheEl.textContent = nextCache;
    cacheEl.style.color = nextCacheColor;
    cacheEl.title = nextCacheTitle;
    cacheEl.setAttribute("aria-label", nextCacheTitle || nextCache);
    tokensEl.textContent = nextTokens;
    costEl.textContent = nextCost;
    contextControl.setAttribute("aria-label", `${t("contextCapacity")}: ${nextCtxTxt}`);
    contextControl.title = `${t("contextCapacity")}: ${nextCtxTxt}`;
    ringArcEl.setAttribute("stroke-dashoffset", nextRingOffset);
    ringArcEl.style.stroke = nextRingColor;
    branchBtnText.textContent = nextBranch;
    if (hideDirty) dirtyBadge.style.display = "none";
  }

  if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
  const tr = stats?.taskRuntime && typeof stats.taskRuntime === "object" ? stats.taskRuntime : null;
  const rtEnvId = String(
    stats?.environmentId ||
      (typeof lastRemotePayload === "object" && lastRemotePayload?.environmentId) ||
      (typeof readLiveT3State === "function" ? readLiveT3State()?.environmentId : "") ||
      "",
  ).trim();
  const runtimeDetail: Record<string, unknown> = {
    threadId: stats?.threadId || null,
    ok: Boolean(stats?.ok),
    routeReset: Boolean(stats?.routeReset),
    nonThreadRoute: stats?.nonThreadRoute || null,
    taskRuntime: tr,
  };
  if (typeof hudInstanceId === "string" && hudInstanceId) runtimeDetail.instanceId = hudInstanceId;
  if (rtEnvId) runtimeDetail.environmentId = rtEnvId;
  const runtimeSig = JSON.stringify([
    runtimeDetail.threadId,
    runtimeDetail.ok,
    Boolean(stats?.routeReset),
    runtimeDetail.nonThreadRoute,
    runtimeDetail.environmentId || null,
    tr ? Boolean(tr.isRunning) : null,
    tr ? Number(tr.activeSubagentCount || 0) : null,
    tr ? (tr.startedAtMs ?? null) : null,
    tr ? (tr.completedAtMs ?? null) : null,
  ]);
  if (runtimeSig !== lastTaskRuntimeSig) {
    if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
    lastTaskRuntimeSig = runtimeSig;
    try {
      window.__t3HudLastTaskRuntime = runtimeDetail;
    } catch {
      // ignore
    }
    try {
      window.dispatchEvent(new CustomEvent("t3-hud-task-runtime", { detail: runtimeDetail }));
    } catch {
      // ignore
    }
  }

  updateLayoutPosition();
  if (popover.classList.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
    renderQuotaRingPopover(currentPopoverProvider);
  } else {
    refreshHudStatsPopover(popover, currentPopoverMode, document.activeElement, renderStatsPopover);
  }
}
