import { callBackend } from "./backend-rpc";
import { cleanupDragListeners, readLiveT3State } from "./context-live";
import {
  __set_branchDiffReqSeq,
  __set_currentPathHint,
  __set_drawerOpen,
  __set_externalQuotaPendingRetries,
  __set_lastIdleMessageId,
  __set_lastIdleTextLen,
  __set_lastRemotePayload,
  __set_latestGraph,
  __set_latestStats,
  __set_liveStreamTps,
  __set_streamSampler,
  branchDiffBarEl,
  branchDiffReqSeq,
  currentPathHint,
  drawer,
  drawerOpen,
  gitBtn,
  gitListEl,
  hudLocalQuotaEnvironmentId,
  lastIdleMessageId,
  lastIdleTextLen,
  lastLoadedGraphThreadId,
  latestGraph,
  latestStats,
  liveStreamTps,
  root,
  streamSampler,
  styleEl,
  syncHudTheme,
  turnSpeedState,
} from "./dom-shell";
import { refreshGitGraph } from "./git-detail";
import { clearCommitPaneDom, clearGitDrawerDom, gitTableHeader, hideGitStatPopover } from "./git-graph";
import { __set_hudLang, escapeHtml, resolveLang, syncConfigLang, t } from "./i18n-format";
import {
  __set_observedSubComposer,
  findComposerShell,
  isChatComposerVisibleAndUncovered,
  layoutResizeObserver,
  setComposerTopSpacing,
  updateLayoutPosition,
} from "./layout";
import { buildProjectionPayload, fetchRemoteThreadProjection, getHudRemoteProject, readFiberThreadProjection } from "./projection";
import { buildLocalProjectionFallback } from "./projection-fallback";
import { clearExternalQuotaPendingTimer, invalidateAgyManualProbe, isConfirmedLocalQuotaEnv, refreshExternalQuotas } from "./quota-external";
import {
  __set_cachedRouter,
  __set_unsubscribeRouter,
  ensureRouterSubscription,
  extractLastThreadIdFromHint,
  getRouteHint,
  unsubscribeRouter,
} from "./router-hint";
import {
  advanceHudStreamSampler,
  canSampleHudStream,
  createHudStreamSampler,
  getAssistantStreamSnapshot,
  isCurrentStatsSnapshot,
  resolveHudTurnSpeed,
} from "./speed-streamer";
import { __set_lastTopbarSig, renderTopbarStats } from "./stats-render";
import { startHudSseClient, type HudSseClient } from "./sse-events";
import {
  extractEnvironmentIdFromRouteHint,
  findSubagentComposerShell,
  subPaneInFlight,
  subPanePlanOpen,
  subPanePollTimer,
  subPaneThreadId,
} from "./subagent-pane-dom";
import {
  cleanupSubagentPane,
  clearSubagentTimers,
  resetSubagentPaneState,
  scheduleSubagentPoll,
  setSubagentPlanOpen,
} from "./subagent-pane-render";
import type { LiveT3State, ProjectionPayload, StatsSnapshot } from "./types";
import { applyLangToDom, onExternalHudUpdateState } from "./update-popover";
import { __set_disposed, disposed, disposeWsRpc, hudInstanceId, isActiveHudInstance, previousDrawers } from "./ws-rpc";
import { watchThreadPortals } from "./window-scope";

interface RefreshStatsMeta {
  _observeSelection?: (live: LiveT3State | null) => string;
  _selectionSeq?: number;
  _lastSelectionSig?: string;
  _activeSelectionSig?: string;
  _activeSelectionSeq?: number;
  _mismatchKey?: string;
}

let statsInFlight = false;
let statsRequestSeq = 0;

export async function refreshStats(routeChanged = false): Promise<void> {
  if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
  if (onRouteMaybeChanged()) return;
  const self = refreshStats as unknown as RefreshStatsMeta;
  const readLive = (): LiveT3State | null => (typeof readLiveT3State === "function" ? readLiveT3State() : null);
  const observeSelection = (live: LiveT3State | null): string => {
    const p = String(live?.selectedProvider || "");
    const m = String(live?.selectedModel || "");
    const sig = p || m ? `${p}:${m}` : "";
    if (self._selectionSeq == null) self._selectionSeq = 0;
    if (self._lastSelectionSig == null) self._lastSelectionSig = sig;
    else if (sig !== self._lastSelectionSig) {
      self._selectionSeq++;
      self._lastSelectionSig = sig;
    }
    return sig;
  };
  self._observeSelection = observeSelection;
  const entrySelectionSig = observeSelection(readLive());
  if (statsInFlight && !routeChanged) {
    if (self._activeSelectionSeq !== self._selectionSeq || self._activeSelectionSig !== entrySelectionSig) {
      pendingFastRefresh = true;
    }
    return;
  }
  statsInFlight = true;
  const requestId = ++statsRequestSeq;
  const hint = getRouteHint();
  const requestedProvider = String(readLive()?.selectedProvider || "");
  const requestedSelectionSig = observeSelection(readLive());
  const requestedSelectionSeq = self._selectionSeq;
  self._activeSelectionSig = requestedSelectionSig;
  self._activeSelectionSeq = requestedSelectionSeq;
  if (routeChanged) {
    resetLiveStreamSampler(hint);
    resolveHudTurnSpeed(turnSpeedState, { ok: false }, null, hint);
    __set_latestStats(null);
    __set_lastRemotePayload(null);
    __set_lastTopbarSig("");
    if (typeof hideGitStatPopover === "function") hideGitStatPopover();
    if (typeof clearCommitPaneDom === "function") clearCommitPaneDom();
    if (typeof resetSubagentPaneState === "function") resetSubagentPaneState(true);
    if (typeof branchDiffReqSeq === "number") __set_branchDiffReqSeq(branchDiffReqSeq + 1);
    if (typeof latestGraph !== "undefined") __set_latestGraph(null);
    if (typeof branchDiffBarEl !== "undefined" && branchDiffBarEl) {
      branchDiffBarEl.classList.add("hidden");
      branchDiffBarEl.innerHTML = "";
    }
    renderTopbarStats({ ok: false, routeReset: true });
  }
  try {
    let stats: StatsSnapshot | null = null;
    const routeEnv = typeof extractEnvironmentIdFromRouteHint === "function" ? extractEnvironmentIdFromRouteHint(hint) : "";
    try {
      stats = routeEnv && hudLocalQuotaEnvironmentId && !isConfirmedLocalQuotaEnv(routeEnv)
        ? { ok: false, isRemote: true }
        : await callBackend<StatsSnapshot>("getThreadStats", hint);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err || "rpc_failed");
      stats = { ok: false, error: msg };
    }
    if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
    if (!isCurrentStatsSnapshot(requestId, statsRequestSeq, hint, getRouteHint())) return;
    let remotePayloadCandidate: ProjectionPayload | null = null;
    if (!stats?.ok && !stats?.nonThreadRoute) {
      try {
        const target = routeEnv && !/^\/?_t3_env_\//.test(hint)
          ? "/_t3_env_/" + hint.replace(/^\//, "") : hint;
        const candidate = readFiberThreadProjection(target);
        let proj = routeEnv && candidate?.environmentId !== routeEnv ? null : candidate;
        const remote = routeEnv && (hudLocalQuotaEnvironmentId ? !isConfirmedLocalQuotaEnv(routeEnv) : stats?.isRemote === true);
        if (remote && (!proj || (!proj.turns.length && !proj.contextUsage)) && typeof window.__t3HudRemoteRpc === "function") {
          const threadId = extractLastThreadIdFromHint(target);
          const raw = threadId && await fetchRemoteThreadProjection(routeEnv, threadId);
          if (!isActiveHudInstance() || !isCurrentStatsSnapshot(requestId, statsRequestSeq, hint, getRouteHint())) return;
          if (raw) {
            const full = buildProjectionPayload(raw, routeEnv);
            full.gitCwd = proj?.gitCwd || full.gitCwd;
            full.repoPath = proj?.repoPath || full.repoPath;
            proj = full;
          }
        }
        remotePayloadCandidate = proj;
        if (proj) {
          if (proj.isServerThread === false || (!proj.isRunning && !(proj.contextUsage && proj.contextUsage.usedTokens > 0) && Array.isArray(proj.turns) && proj.turns.length === 0)) {
            stats = { ok: false, nonThreadRoute: "new", isDraftThread: true };
          } else {
            let priced: StatsSnapshot | null = null;
            try {
              priced = await callBackend<StatsSnapshot>("priceRemoteProjection", proj);
            } catch {
              priced = null;
            }
            if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
            if (priced && priced.ok) {
              const needsRuntime = !priced.taskRuntime || (priced.taskRuntime.startedAtMs == null && priced.taskRuntime.elapsedMs == null);
              const needsDescendants = !Array.isArray(priced.descendantChildThreadIds);
              const fb = needsRuntime || needsDescendants ? buildLocalProjectionFallback(proj) : null;
              stats = fb?.ok
                ? {
                    ...priced,
                    taskRuntime: needsRuntime ? fb.taskRuntime : priced.taskRuntime,
                    descendantChildThreadIds: needsDescendants ? fb.descendantChildThreadIds : priced.descendantChildThreadIds,
                    subagents: Array.isArray(priced.subagents) && priced.subagents.length ? priced.subagents : fb.subagents,
                  }
                : priced;
            } else {
              stats = buildLocalProjectionFallback(proj);
            }
          }
        }
      } catch {
        // Keep original stats on fiber read failure
      }
    }
    if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
    if (!isCurrentStatsSnapshot(requestId, statsRequestSeq, hint, getRouteHint())) return;
    const liveAfter = readLive();
    const afterSelectionSig = observeSelection(liveAfter);
    const currentSelectedProvider = String(liveAfter?.selectedProvider || "");
    if (
      self._selectionSeq !== requestedSelectionSeq ||
      (afterSelectionSig && requestedSelectionSig !== afterSelectionSig) ||
      (currentSelectedProvider && requestedProvider !== currentSelectedProvider)
    ) {
      pendingFastRefresh = true;
      return;
    }
    const hudProvidersCompat = (a: string, b: string): boolean => {
      const la = String(a || "").trim().toLowerCase();
      const lb = String(b || "").trim().toLowerCase();
      if (!la || !lb) return false;
      if (la === lb) return true;
      return (la === "acpregistry" && lb.startsWith("acpregistry_")) || (lb === "acpregistry" && la.startsWith("acpregistry_"));
    };
    if (currentSelectedProvider && stats?.ok && stats?.provider && !hudProvidersCompat(stats.provider, currentSelectedProvider)) {
      const mismatchKey = `${hint}:${currentSelectedProvider}`;
      if (self._mismatchKey !== mismatchKey) {
        self._mismatchKey = mismatchKey;
        pendingFastRefresh = true;
        return;
      }
      const selModel = liveAfter?.selectedModel || null;
      const estMax =
        currentSelectedProvider === "antigravity"
          ? /opus|sonnet|haiku|claude/i.test(String(selModel || ""))
            ? 1000000
            : 1048576
          : currentSelectedProvider === "muse"
            ? 1007997
            : null;
      stats = {
        ...stats,
        provider: currentSelectedProvider,
        model: selModel,
        isRunning: false,
        activeTurnIds: [],
        speed: { ...stats.speed, lastDecodeTps: null, prevDecodeTps: null, currentTurnEstimateTps: null, durationSec: null },
        cache: { ...stats.cache, turnRate: null, lastTurnRate: null, prevTurnRate: null, lastCallRate: null, displayRate: stats.cache?.sessionRate ?? null },
        tokens: { ...stats.tokens, contextUsed: null, contextCleared: false, contextUpdatedMs: null, contextMax: estMax, contextMaxSource: estMax != null ? "estimated" : null },
      };
    } else {
      self._mismatchKey = "";
    }
    if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
    __set_lastRemotePayload(remotePayloadCandidate);
    renderTopbarStats(stats || { ok: false });

    if (routeChanged || (stats?.ok && lastLoadedGraphThreadId && stats.threadId !== lastLoadedGraphThreadId)) {
      if (drawerOpen) {
        if (typeof hideGitStatPopover === "function") hideGitStatPopover();
        clearCommitPaneDom();
        __set_latestGraph(null);
        if (branchDiffBarEl) {
          branchDiffBarEl.classList.add("hidden");
          branchDiffBarEl.innerHTML = "";
        }
        void refreshGitGraph(true);
      } else if (latestGraph || gitListEl.childElementCount > 0 || (branchDiffBarEl && !branchDiffBarEl.classList.contains("hidden"))) {
        clearGitDrawerDom();
      }
    }
  } catch {
    // Ignore transient query errors
  } finally {
    if (requestId === statsRequestSeq) {
      statsInFlight = false;
      if (
        pendingFastRefresh &&
        (typeof isActiveHudInstance === "function" ? isActiveHudInstance() : !disposed) &&
        !document.hidden &&
        typeof scheduleTrailingFastRefresh === "function"
      ) {
        scheduleTrailingFastRefresh();
      }
    }
  }
}

export function installHudSelectionObservers(): () => void {
  const events = ["click", "keydown", "input", "change"] as const;
  const self = refreshStats as unknown as RefreshStatsMeta;
  const observe = (): void => {
    if (disposed) return;
    self._observeSelection?.(readLiveT3State());
  };
  const onSelectionEvent = (): void => {
    observe();
    if (typeof queueMicrotask === "function") queueMicrotask(observe);
  };
  for (const event of events) document.addEventListener(event, onSelectionEvent, true);
  return () => {
    for (const event of events) document.removeEventListener(event, onSelectionEvent, true);
  };
}

export function toggleDrawer(forceState?: boolean): void {
  const nextOpen = typeof forceState === "boolean" ? forceState : !drawerOpen;
  if (nextOpen && !isChatComposerVisibleAndUncovered(findComposerShell())) return;
  __set_drawerOpen(nextOpen);
  drawer.classList.toggle("closed", !drawerOpen);
  drawer.setAttribute("aria-hidden", String(!drawerOpen));
  gitBtn.classList.toggle("active", drawerOpen);
  gitBtn.setAttribute("aria-expanded", String(drawerOpen));
  updateLayoutPosition();
  if (drawerOpen) {
    if (!latestGraph) gitListEl.innerHTML = gitTableHeader() + `<div class="t3-empty-msg">${escapeHtml(t("loadingGraph"))}</div>`;
    void refreshGitGraph(true);
  } else {
    clearGitDrawerDom();
  }
}

gitBtn.addEventListener("click", () => toggleDrawer());
document.getElementById("t3-git-close")?.addEventListener("click", () => toggleDrawer(false));
document.getElementById("t3-git-refresh")?.addEventListener("click", () => void refreshGitGraph(true));

export function onKeyDown(e: KeyboardEvent): void {
  if (e.altKey && !e.metaKey && !e.ctrlKey && e.code === "KeyG") {
    e.preventDefault();
    toggleDrawer();
  } else if (e.key === "Escape") {
    if (subPanePlanOpen) setSubagentPlanOpen(false, false);
    if (drawerOpen) toggleDrawer(false);
  }
}
window.addEventListener("keydown", onKeyDown);

let sseClient: HudSseClient | null = null;
let sseTelemetryDirtyWhileHidden = false;

export function onHudVisibilityChange(): void {
  if (document.hidden) {
    invalidateAgyManualProbe();
    clearSubagentTimers();
  } else if (!disposed) {
    if (typeof sseClient !== "undefined" && sseClient) sseClient.onVisible();
    if (typeof sseTelemetryDirtyWhileHidden !== "undefined" && sseTelemetryDirtyWhileHidden) {
      sseTelemetryDirtyWhileHidden = false;
      void refreshStats(false);
    }
    if (subPaneThreadId && !subPaneInFlight && subPanePollTimer == null) {
      scheduleSubagentPoll();
    }
    if (subPaneThreadId || findSubagentComposerShell()) {
      scheduleLayoutSync();
    }
  }
}
document.addEventListener("visibilitychange", onHudVisibilityChange);

let layoutSyncTimer: ReturnType<typeof setTimeout> | null = null;
let layoutRafId = 0;

export function runLayoutSync(): void {
  layoutRafId = 0;
  if (disposed || document.hidden) return;
  updateLayoutPosition();
}

export function scheduleLayoutSync(): void {
  if (disposed || document.hidden || layoutSyncTimer || layoutRafId) return;
  layoutSyncTimer = setTimeout(() => {
    layoutSyncTimer = null;
    if (!disposed && !document.hidden && !layoutRafId) {
      layoutRafId = requestAnimationFrame(runLayoutSync);
    }
  }, 160);
}

let cachedChatCol: Element | null = null;
let streamDomDirty = true;
let domMutationRafId = 0;
let domMutationPending = false;

function getChatColumn(): Element | null {
  if (cachedChatCol && cachedChatCol.isConnected) return cachedChatCol;
  cachedChatCol = document.querySelector("[data-chat-column]");
  return cachedChatCol;
}

function removeStalePromptGhost(): void {
  if (typeof document.querySelectorAll !== "function") return;
  document.querySelectorAll("#t3-hud-prompt-ghost").forEach((el) => {
    const ph = el.parentElement?.querySelector<HTMLElement>(
      '[data-placeholder],[data-lexical-placeholder],[data-slot="composer-placeholder"]',
    );
    if (ph && ph.style.visibility === "hidden") ph.style.visibility = "";
    el.remove();
  });
}
if (!popoutScope) removeStalePromptGhost();

export function onRouteMaybeChanged(): boolean {
  const next = getRouteHint();
  if (next !== currentPathHint) {
    __set_currentPathHint(next);
    void refreshStats(true);
    scheduleLayoutSync();
    return true;
  }
  scheduleLayoutSync();
  return false;
}

const origPushState = history.pushState;
const hudPushState = function (this: History, ...args: Parameters<History["pushState"]>): void {
  origPushState.apply(this, args);
  if (!disposed) onRouteMaybeChanged();
};
const origReplaceState = history.replaceState;
const hudReplaceState = function (this: History, ...args: Parameters<History["replaceState"]>): void {
  origReplaceState.apply(this, args);
  if (!disposed) onRouteMaybeChanged();
};
history.pushState = hudPushState;
history.replaceState = hudReplaceState;
function restoreHistory(): void {
  if (history.pushState === hudPushState) history.pushState = origPushState;
  if (history.replaceState === hudReplaceState) history.replaceState = origReplaceState;
}
window.addEventListener("hashchange", onRouteMaybeChanged);
window.addEventListener("popstate", onRouteMaybeChanged);
window.addEventListener("storage", onRouteMaybeChanged);
window.addEventListener("resize", scheduleLayoutSync);
window.addEventListener("resize", hideGitStatPopover);
window.addEventListener("blur", hideGitStatPopover);

let lastPickerSig = "";
let lastPickerModelSig = "";
let lastQuotaInput: unknown[] | null = null;
const stopSelectionObservers = installHudSelectionObservers();
function runRouteWatch(): void {
  if (disposed || document.hidden) return;
  if (!unsubscribeRouter) ensureRouterSubscription();
  const next = getRouteHint();
  if (next !== currentPathHint) {
    __set_currentPathHint(next);
    void refreshStats(true);
    return;
  }
  const live = readLiveT3State();
  (refreshStats as unknown as RefreshStatsMeta)._observeSelection?.(live);
  const mSig = `${live.selectedProvider || ""}:${live.selectedModel || ""}`;
  const pSig = `${mSig}:${live.usage?.contextWindow?.usedTokens ?? ""}`;
  const quotaInput: unknown[] = [live.environmentId, live.usage?.providers, live.usage?.sources, live.usage?.usageLimitSources];
  const quotaChanged = !lastQuotaInput || quotaInput.some((value, index) => value !== lastQuotaInput![index]);
  lastQuotaInput = quotaInput;
  if (pSig !== lastPickerSig || quotaChanged) {
    const pickerChanged = mSig !== lastPickerModelSig;
    lastPickerSig = pSig;
    lastPickerModelSig = mSig;
    if (latestStats) {
      const pickerCompat = (a: string, b: string): boolean => {
        const la = String(a || "").trim().toLowerCase();
        const lb = String(b || "").trim().toLowerCase();
        if (!la || !lb) return false;
        if (la === lb) return true;
        return (la === "acpregistry" && lb.startsWith("acpregistry_")) || (lb === "acpregistry" && la.startsWith("acpregistry_"));
      };
      if (latestStats.ok && pickerChanged && live.selectedProvider && latestStats.provider && !pickerCompat(latestStats.provider, live.selectedProvider)) {
        __set_latestStats({
          ...latestStats,
          provider: String(live.selectedProvider),
          model: live.selectedModel || null,
          isRunning: false,
          speed: { ...latestStats.speed, lastDecodeTps: null, prevDecodeTps: null, currentTurnEstimateTps: null, durationSec: null },
          cache: { ...latestStats.cache, turnRate: null, lastTurnRate: null, prevTurnRate: null, lastCallRate: null, displayRate: latestStats.cache?.sessionRate ?? null },
          tokens: { ...latestStats.tokens, contextUsed: null, contextMax: null, contextMaxSource: null },
        });
      } else if (latestStats.ok && pickerChanged && live.selectedModel && (!live.selectedProvider || String(latestStats.provider || "") === String(live.selectedProvider))) {
        __set_latestStats({ ...latestStats, model: live.selectedModel });
      }
      if (latestStats) renderTopbarStats(latestStats);
    }
    if (pickerChanged) void refreshStats(false);
  }
}

export function isHudOwnNode(node: Node | null | undefined): boolean {
  if (!node) return false;
  const el = node.nodeType === 1 ? node : node.parentElement;
  if (!el) return false;
  return root.contains(el);
}

function flushDomMutationFrame(): void {
  domMutationRafId = 0;
  if (disposed || document.hidden) {
    domMutationPending = false;
    return;
  }
  const relevant = domMutationPending;
  domMutationPending = false;
  if (relevant || statsInFlight) (refreshStats as unknown as RefreshStatsMeta)._observeSelection?.(readLiveT3State());
  if (!relevant) return;
  const next = getRouteHint();
  if (next !== currentPathHint) {
    __set_currentPathHint(next);
    void refreshStats(true);
  }
  scheduleLayoutSync();
}

const domObserver = new MutationObserver((records) => {
  if (disposed || document.hidden) return;
  const relevant = records.some(({ target }) => !isHudOwnNode(target));
  if (!relevant && !statsInFlight) return;
  if (relevant) {
    streamDomDirty = true;
    domMutationPending = true;
  }
  if (!domMutationRafId) domMutationRafId = requestAnimationFrame(flushDomMutationFrame);
});
domObserver.observe(document.body, {
  childList: true,
  subtree: true,
});

let streamRouteSnap = currentPathHint;
let lastFastRefreshAt = 0;
let pendingFastRefresh = false;
let trailingFastRefreshTimer: ReturnType<typeof setTimeout> | null = null;

export function clearActiveStreamSamples(): void {
  __set_streamSampler(createHudStreamSampler());
  __set_liveStreamTps(null);
}

export function resetLiveStreamSampler(route = currentPathHint): void {
  if (route === streamRouteSnap) return;
  clearActiveStreamSamples();
  streamRouteSnap = route;
  __set_lastIdleMessageId("");
  __set_lastIdleTextLen(0);
  lastFastRefreshAt = 0;
}

export function scheduleTrailingFastRefresh(): void {
  if (typeof setTimeout !== "function") {
    pendingFastRefresh = true;
    return;
  }
  if (statsInFlight) {
    pendingFastRefresh = true;
    return;
  }
  if (trailingFastRefreshTimer) return;
  const now = (): number =>
    typeof performance === "object" && performance !== null && typeof performance.now === "function" ? performance.now() : Date.now();
  const elapsed = now() - lastFastRefreshAt;
  const remaining = Math.max(0, 900 - elapsed);
  trailingFastRefreshTimer = setTimeout(() => {
    trailingFastRefreshTimer = null;
    if (disposed || document.hidden) {
      pendingFastRefresh = false;
      return;
    }
    if (!pendingFastRefresh) return;
    if (statsInFlight) {
      pendingFastRefresh = true;
      return;
    }
    pendingFastRefresh = false;
    lastFastRefreshAt = now();
    void refreshStats(false);
  }, remaining + 10);
}

export function estimateRenderedTokens(str: string): number {
  if (!str) return 0;
  let cjk = 0;
  const len = str.length;
  for (let i = 0; i < len; i++) {
    if (str.charCodeAt(i) > 0x2e80) cjk++;
  }
  return cjk * 0.72 + (len - cjk) * 0.27;
}

function runStreamWatch(): void {
  if (disposed || document.hidden) return;
  const routeNow = getRouteHint();
  if (routeNow !== streamRouteSnap) {
    __set_currentPathHint(routeNow);
    resetLiveStreamSampler(routeNow);
    __set_latestStats(null);
    __set_lastTopbarSig("");
    renderTopbarStats({ ok: false });
    streamDomDirty = true;
    void refreshStats(true);
    return;
  }

  // Idle fast-exit: with no running turn, no pending DOM mutation and a
  // captured baseline there is nothing new to sample — never scan the
  // whole chat column every 260ms while idle.
  const running = Boolean(latestStats?.ok && latestStats.isRunning);
  if (!running && !streamDomDirty && turnSpeedState.baselineCaptured) return;
  streamDomDirty = false;
  const assistantSnapshot = getAssistantStreamSnapshot(getChatColumn());
  const now = performance.now();
  if (!(latestStats?.ok && latestStats.isRunning)) {
    const isNewMessage = String(assistantSnapshot?.messageId || "") !== lastIdleMessageId;
    const isGrowing = (assistantSnapshot?.text.length || 0) > lastIdleTextLen;
    if (turnSpeedState.active || liveStreamTps != null || streamSampler.samples.length) clearActiveStreamSamples();
    turnSpeedState.baselineMessageId = String(assistantSnapshot?.messageId || "");
    turnSpeedState.baselineCaptured = true;
    turnSpeedState.baselineProvider = String(latestStats?.provider || "");
    __set_lastIdleMessageId(String(assistantSnapshot?.messageId || ""));
    __set_lastIdleTextLen(assistantSnapshot?.text.length || 0);
    if (latestStats && assistantSnapshot && (isNewMessage || isGrowing)) {
      pendingFastRefresh = true;
      scheduleTrailingFastRefresh();
    }
  }
  if (latestStats?.isRunning === true && assistantSnapshot) {
    __set_lastIdleMessageId(assistantSnapshot.messageId);
    __set_lastIdleTextLen(Math.max(lastIdleTextLen, assistantSnapshot.text.length));
  }
  const isUnboundedUntrusted = Boolean(assistantSnapshot?.unboundedNoUser);
  const isBaselineMessage = Boolean(
    turnSpeedState.baselineCaptured &&
      turnSpeedState.baselineMessageId &&
      assistantSnapshot?.messageId === turnSpeedState.baselineMessageId,
  );
  const sample = advanceHudStreamSampler(
    streamSampler,
    assistantSnapshot,
    now,
    canSampleHudStream(latestStats, assistantSnapshot) && !isUnboundedUntrusted && !isBaselineMessage,
    estimateRenderedTokens,
  );
  if (streamSampler.samples.length > 0 && latestStats?.provider) {
    streamSampler.provider = String(latestStats.provider);
  }
  __set_liveStreamTps(sample.liveTps);
  if (sample.changed && latestStats) renderTopbarStats(latestStats);
  if (sample.stalled) void refreshStats(false);
}

// Single unified ticker: stream sampling every tick (260ms, idle-gated
// inside runStreamWatch) and route/picker/quota checks every other tick
// (~520ms, replacing the old separate 600ms routeWatchTimer).
let unifiedTickCount = 0;
const unifiedTicker = setInterval(() => {
  if (disposed || document.hidden) return;
  runStreamWatch();
  unifiedTickCount++;
  if (unifiedTickCount % 2 === 0) runRouteWatch();
}, 260);

let pollTimer: ReturnType<typeof setTimeout> | null = null;
async function pollLoop(): Promise<void> {
  if (disposed) return;
  if (!document.hidden) {
    await refreshStats(false);
  }
  if (disposed) return;
  const delay = latestStats?.isRunning || latestStats?.taskRuntime?.isRunning || liveStreamTps != null
    ? 850
    : sseClient?.isConnected()
      ? 15000
      : 3500;
  pollTimer = setTimeout(() => void pollLoop(), delay);
}

const stopThreadPortals = popoutScope ? null : watchThreadPortals(previousDrawers);
window.__t3HudCleanup = () => {
  __set_disposed(true);
  removeStalePromptGhost();
  disposeWsRpc();
  restoreHistory();
  const snapshots = stopThreadPortals?.();
  statsRequestSeq += 1;
  if (window.__t3HudActiveInstanceId === hudInstanceId) {
    window.__t3HudActiveInstanceId = null;
  }
  try {
    if (typeof unsubscribeRouter === "function") unsubscribeRouter();
  } catch {
    // ignore
  }
  __set_unsubscribeRouter(null);
  __set_cachedRouter(null);
  clearInterval(unifiedTicker);
  try { sseClient?.dispose(); } catch { /* ignore */ }
  sseClient = null;
  if (domMutationRafId) {
    cancelAnimationFrame(domMutationRafId);
    domMutationRafId = 0;
  }
  domMutationPending = false;
  streamDomDirty = false;
  cachedChatCol = null;
  clearExternalQuotaPendingTimer();
  __set_externalQuotaPendingRetries(0);
  invalidateAgyManualProbe();
  cleanupSubagentPane();
  __set_observedSubComposer(null);
  if (pollTimer && typeof clearTimeout === "function") clearTimeout(pollTimer);
  if (trailingFastRefreshTimer) {
    if (typeof clearTimeout === "function") clearTimeout(trailingFastRefreshTimer);
    trailingFastRefreshTimer = null;
  }
  pendingFastRefresh = false;
  if (layoutSyncTimer && typeof clearTimeout === "function") clearTimeout(layoutSyncTimer);
  if (layoutRafId) cancelAnimationFrame(layoutRafId);
  if (cleanupDragListeners) cleanupDragListeners();
  if (layoutResizeObserver) layoutResizeObserver.disconnect();
  domObserver.disconnect();
  stopSelectionObservers();
  setComposerTopSpacing(null);
  window.removeEventListener("keydown", onKeyDown);
  document.removeEventListener("visibilitychange", onHudVisibilityChange);
  window.removeEventListener("hashchange", onRouteMaybeChanged);
  window.removeEventListener("popstate", onRouteMaybeChanged);
  window.removeEventListener("storage", onRouteMaybeChanged);
  window.removeEventListener("resize", scheduleLayoutSync);
  window.removeEventListener("resize", hideGitStatPopover);
  window.removeEventListener("blur", hideGitStatPopover);
  window.removeEventListener("t3-hub-theme-change", syncHudTheme);
  window.removeEventListener("t3-hud-update-state", onExternalHudUpdateState);
  window.removeEventListener("storage", syncHudTheme);
  document.querySelectorAll(".t3-hud-details-section").forEach((el) => el.remove());
  document.querySelectorAll(".t3-hud-composer-spaced").forEach((el) => el.classList.remove("t3-hud-composer-spaced"));
  if (window.__t3HudRemoteProject === getHudRemoteProject) delete window.__t3HudRemoteProject;
  root.remove();
  styleEl.remove();
  window.__t3HudInitialized = false;
  return snapshots;
};

/*! @marker // Boot: load language config, resolve language, then start polling */
void (async () => {
  void (async () => {
    try {
      if (disposed || window.__t3SidecarHub) return;
      if (!window.__t3HubDrawerEmbedded && typeof window.__t3HubRpc === "function") {
        const res = (await window.__t3HubRpc("hub:getDrawerScript", {})) as { ok?: boolean; code?: string } | null;
        if (disposed || window.__t3SidecarHub || window.__t3HubDrawerEmbedded) return;
        if (res?.ok && typeof res.code === "string" && res.code) {
          const hadMountFn = typeof window.__t3MountSidecarHub === "function";
          const prevMountFn = window.__t3MountSidecarHub;
          window.__t3HubDrawerLoading = true;
          try {
            const hostInject =
              (window as Window & { __t3HubInjectDrawerScript?: (code: string) => unknown }).__t3HubInjectDrawerScript ??
              window.__t3HudBridge?.injectDrawerScript;
            if (typeof hostInject === "function") {
              await hostInject(res.code);
            } else {
              const scriptEl = document.createElement("script");
              scriptEl.textContent = res.code;
              (document.head || document.documentElement || document.body)?.appendChild(scriptEl);
              scriptEl.remove();
            }
          } finally {
            delete window.__t3HubDrawerLoading;
          }
          if (disposed || window.__t3SidecarHub) return;
          const mountReady =
            typeof window.__t3MountSidecarHub === "function" && (!hadMountFn || window.__t3MountSidecarHub !== prevMountFn);
          if (!mountReady) {
            console.warn("[T3 HUD] Sidecar Hub inline script did not execute (possibly blocked by CSP); mount skipped.");
            return;
          }
        }
      }
      if (disposed || window.__t3SidecarHub) return;
      if (!popoutScope && typeof window.__t3MountSidecarHub === "function") {
        window.__t3MountSidecarHub({ hubRpc: window.__t3HubRpc });
      }
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      if (!disposed) console.warn("[T3 HUD] Sidecar Hub could not be refreshed:", msg);
    }
  })();
  if (disposed) return;
  await syncConfigLang();
  if (disposed) return;
  __set_hudLang(resolveLang());
  applyLangToDom();
  ensureRouterSubscription();
  void refreshStats(true);
  if (!popoutScope && !sseClient) {
    try {
      sseClient = startHudSseClient({
        onTelemetryChanged: () => {
          if (document.hidden) {
            sseTelemetryDirtyWhileHidden = true;
            return;
          }
          void refreshStats(false);
        },
        onQuotaUpdated: () => refreshExternalQuotas(false, false, false, true),
      });
    } catch {
      sseClient = null;
    }
  }
  pollTimer = setTimeout(() => void pollLoop(), 1200);
})();
