import { callBackend } from "./backend-rpc";
import {
  subBar,
  subCacheEl,
  subCacheLblEl,
  subCostEl,
  subDotEl,
  subPlanBoard,
  subPlanDock,
  subPlanHandle,
  subSpeedEl,
  subTokensEl,
} from "./dom-shell";
import { __fwd } from "./forward";
import { escapeHtml, formatCompactTokens, formatUsd, hudLang, t } from "./i18n-format";
import { collectHudLayoutObstacles, hudFreeIntervals, placeHudElement, visibleHudRect } from "./layout";
import { buildProjectionPayload, fetchRemoteThreadProjection } from "./projection";
import { buildLocalProjectionFallback } from "./projection-fallback";
import { getRouteHint } from "./router-hint";
import {
  __set_subPaneActiveShell,
  __set_subPaneActiveSurface,
  __set_subPaneBoard,
  __set_subPaneInFlight,
  __set_subPaneLastBarSig,
  __set_subPaneLastPlanBoardSig,
  __set_subPaneLastPlanPillSig,
  __set_subPanePlanHideTimer,
  __set_subPanePlanHovering,
  __set_subPanePlanOpen,
  __set_subPanePlanPinned,
  __set_subPanePollTimer,
  __set_subPaneReqSeq,
  __set_subPaneStats,
  __set_subPaneThreadId,
  findSubagentComposerShell,
  findSubagentComposerSurface,
  getConfirmedRemoteMainEnvId,
  getMainThreadIdForSubagentGuard,
  isConfirmedLocalMainSession,
  normalizeSubagentBoard,
  readSidePaneSubagentProjection,
  resolveSubagentThreadId,
  sameSubagentThreadId,
  SUB_PLAN_LIST_CHECKS_ICON,
  subPaneActiveShell,
  subPaneActiveSurface,
  subPaneBoard,
  subPaneInFlight,
  subPaneLastBarSig,
  subPaneLastPlanBoardSig,
  subPaneLastPlanPillSig,
  subPanePlanHideTimer,
  subPanePlanHovering,
  subPanePlanOpen,
  subPanePlanPinned,
  subPanePollTimer,
  subPaneReqSeq,
  subPaneStats,
  subPaneThreadId,
} from "./subagent-pane-dom";
import type { HudBoxLayout, NormalizedSubagentBoard, StatsSnapshot } from "./types";
import { disposed, isActiveHudInstance } from "./ws-rpc";

let subPaneRemoteEnv = "";

export function computeSubagentBarLayout(
  subShell: Element | null | undefined,
  subSurface: Element | null | undefined,
): HudBoxLayout | null {
  if (!subShell || !subSurface) return null;
  let sRect: DOMRect | null = null;
  try {
    sRect = subSurface.getBoundingClientRect?.() || null;
  } catch {
    // ignore
  }
  if (!sRect || !(sRect.width >= 180 && sRect.height >= 28)) return null;
  const footer = subShell.querySelector?.('[data-chat-composer-footer="true"]') || null;
  const model = subShell.querySelector?.("[data-chat-provider-model-picker]") || null;
  const attach =
    (footer || subShell).querySelector?.("svg.lucide-paperclip")?.closest?.("button") ||
    subShell.querySelector?.('button[aria-label="Attach files"]') ||
    null;
  const modelRect = visibleHudRect(model);
  const attachRect = visibleHudRect(attach);
  const footerRect = visibleHudRect(footer);
  const rowRect = modelRect || attachRect || footerRect || {
    left: sRect.left,
    right: sRect.right,
    top: sRect.bottom - 34,
    bottom: sRect.bottom,
    width: sRect.width,
    height: 34,
  };
  const footerObstacles = collectHudLayoutObstacles(
    footer || subShell,
    'button, [role="button"], [data-resting-block], [data-resting-controls-separator], [data-resting-controls-overflow]',
    rowRect,
    [attach, model],
  );
  const leftBound = attachRect && attachRect.right < sRect.right - 40 ? attachRect.right + 5 : sRect.left + 8;
  const rightBound = modelRect && modelRect.left > leftBound ? modelRect.left - 6 : sRect.right - 8;
  if (rightBound - leftBound < 42) return null;
  const gaps = hudFreeIntervals(leftBound, rightBound, footerObstacles)
    .filter((gap) => gap.right - gap.left >= 42)
    .sort((a, b) => b.right - b.left - (a.right - a.left));
  if (!gaps.length) return null;
  const gap = gaps[0]!;
  const top = modelRect
    ? modelRect.top + (modelRect.height - 27) / 2
    : attachRect
      ? attachRect.top + (attachRect.height - 27) / 2
      : sRect.bottom - 27 - 6;
  return { left: gap.left, top, width: gap.right - gap.left };
}

export function fitSubagentStatsBar(element: HTMLElement | null | undefined, layout: HudBoxLayout | null): HudBoxLayout | null {
  if (!element || !layout) return null;
  const available = layout.left + layout.width - Math.round(layout.left);
  if (available < 42) return null;
  const metrics = ["cost", "tokens", "cache"]
    .map((key) => element.querySelector?.(`[data-hud-metric="${key}"]`))
    .filter((m): m is Element => Boolean(m));
  const hideMetric = (metric: Element, hidden: boolean): void => {
    metric.classList.toggle("is-overflow-hidden", hidden);
    metric.previousElementSibling?.classList.toggle("is-overflow-hidden", hidden);
  };
  element.classList.remove("is-hidden", "is-tight", "is-mini");
  for (const metric of metrics) hideMetric(metric, false);
  const fits = (): boolean => {
    const w = element.getBoundingClientRect?.().width;
    return typeof w === "number" && Number.isFinite(w) && w <= available;
  };
  if (fits()) return layout;
  element.classList.add("is-tight");
  if (fits()) return layout;
  element.classList.add("is-mini");
  if (fits()) return layout;
  for (const metric of metrics) {
    hideMetric(metric, true);
    if (fits()) return layout;
  }
  return null;
}

export function renderSubagentBar(stats: StatsSnapshot | null): void {
  if (!subBar) return;
  const validTps = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v > 0;
  const isRunning = Boolean(stats?.ok && (stats.isRunning || stats.taskRuntime?.isRunning));
  const nextDotClass = !stats?.ok ? "t3-hud-dot" : isRunning ? "t3-hud-dot running" : "t3-hud-dot ready";

  const rawTps = stats?.ok
    ? validTps(stats.speed?.prevDecodeTps)
      ? stats.speed.prevDecodeTps
      : validTps(stats.speed?.lastDecodeTps)
        ? stats.speed.lastDecodeTps
        : validTps(stats.speed?.tokPerSec)
          ? stats.speed.tokPerSec
          : null
    : null;
  const nextSpeed = rawTps != null ? `${rawTps.toFixed(1)} tok/s` : "-- tok/s";

  let nextCacheLabel = t("cache");
  let nextCache = "--%";
  let nextTokens = "0 tok";
  let nextCost = "$0.00";
  if (stats?.ok) {
    const cacheView = __fwd.resolveHudCacheDisplay(stats);
    nextCache = cacheView.rate != null ? `${Math.round(cacheView.rate * 100)}%` : "--%";
    if (cacheView.kind === "session") nextCacheLabel = t("cacheSessionShort");
    const tokVal = stats.tokens?.mainTotal ?? stats.tokens?.total;
    nextTokens = tokVal != null && Number.isFinite(Number(tokVal)) ? `${formatCompactTokens(Number(tokVal))} tok` : "0 tok";
    const costVal = stats.cost?.sessionUsd ?? stats.cost?.withSubagentsUsd;
    nextCost = formatUsd(costVal);
  }

  const sig = `${nextDotClass}|${nextSpeed}|${nextCacheLabel}|${nextCache}|${nextTokens}|${nextCost}|${hudLang}`;
  if (sig !== subPaneLastBarSig) {
    __set_subPaneLastBarSig(sig);
    if (subDotEl) subDotEl.className = nextDotClass;
    if (subSpeedEl) subSpeedEl.textContent = nextSpeed;
    if (subCacheLblEl) subCacheLblEl.textContent = nextCacheLabel;
    if (subCacheEl) subCacheEl.textContent = nextCache;
    if (subTokensEl) subTokensEl.textContent = nextTokens;
    if (subCostEl) subCostEl.textContent = nextCost;
  }
}

export function buildSubagentPlanBoardHtml(board: NormalizedSubagentBoard | null): string {
  if (!board) return "";
  const isEn = hudLang === "en";
  const steps = Array.isArray(board.steps) ? board.steps : [];
  const total = board.total || steps.length;
  const completed = board.completed || 0;
  const done = Boolean(board.done);
  let summaryHtml = "";
  if (total > 0) {
    if (done) {
      const doneText = isEn ? `Complete · ${total}/${total}` : `已完成 · ${total}/${total}`;
      summaryHtml = `<div class="t3-sub-plan-summary"><strong>${escapeHtml(doneText)}</strong></div>`;
    } else {
      const activeIdx = steps.findIndex((s) => s.status === "in-progress");
      const pendingIdx = steps.findIndex((s) => s.status !== "completed" && s.status !== "in-progress");
      const current = Math.min(total, Math.max(1, activeIdx >= 0 ? activeIdx + 1 : pendingIdx >= 0 ? pendingIdx + 1 : completed + 1));
      const stepLbl = isEn ? `Step ${current} of ${total}` : `第 ${current} / ${total} 步`;
      const compLbl = isEn ? `${completed} completed` : `已完成 ${completed} 项`;
      summaryHtml = `<div class="t3-sub-plan-summary"><strong>${escapeHtml(stepLbl)}</strong><span>${escapeHtml(compLbl)}</span></div>`;
    }
  }
  const bodyHtml =
    steps.length > 0
      ? `<ol class="t3-sub-plan-steps">${steps
          .map((s) => {
            const stClass = s.status === "completed" ? "completed" : s.status === "in-progress" ? "in-progress" : "pending";
            const glyph = stClass === "completed" ? "✓" : stClass === "in-progress" ? "•" : "";
            return `<li class="t3-sub-plan-step is-${stClass}"><span class="t3-sub-plan-step-icon" aria-hidden="true">${glyph}</span><span class="t3-sub-plan-step-text">${escapeHtml(s.text)}</span></li>`;
          })
          .join("")}</ol>`
      : `<div class="t3-sub-plan-doc">${escapeHtml(String(board.planMarkdown || "").slice(0, 1800))}</div>`;
  const regionLabel = isEn ? "Subagent plan progress" : "子智能体计划进度";
  return `<div class="t3-sub-plan-popover" role="region" aria-label="${escapeHtml(regionLabel)}">${summaryHtml}${bodyHtml}</div>`;
}

export function positionSubagentPlanBoard(): void {
  if (!subPlanBoard || !subPlanHandle || !subPaneBoard || !subPanePlanOpen) return;
  subPlanBoard.hidden = false;
  const vw = Number(window?.innerWidth) || 1024;
  const vh = Number(window?.innerHeight) || 768;
  const width = Math.min(360, Math.max(220, vw - 24));
  subPlanBoard.style.width = `${width}px`;
  const anchor = subPlanHandle.getBoundingClientRect?.() || { left: 0, top: 0, bottom: 0, width: 0 };
  const left = Math.round(Math.max(8, Math.min(vw - width - 8, anchor.left + anchor.width / 2 - width / 2)));
  const spaceAbove = Math.max(0, anchor.top - 16);
  const spaceBelow = Math.max(0, vh - anchor.bottom - 16);
  const flipDown = spaceAbove < 150 && spaceBelow > spaceAbove;
  const maxHeight = Math.max(100, Math.min(380, flipDown ? spaceBelow : spaceAbove));
  subPlanBoard.style.maxHeight = `${maxHeight}px`;
  const measuredH = subPlanBoard.getBoundingClientRect?.().height || subPlanBoard.scrollHeight || 200;
  const actualHeight = Math.min(maxHeight, Math.max(64, measuredH));
  const top = flipDown ? Math.round(anchor.bottom + 8) : Math.max(8, Math.round(anchor.top - actualHeight - 8));
  if (subPlanBoard.dataset) subPlanBoard.dataset.placement = flipDown ? "bottom" : "top";
  subPlanBoard.style.left = `${left}px`;
  subPlanBoard.style.top = `${top}px`;
  subPlanBoard.style.bottom = "auto";
}

export function renderSubagentPlanUi(subSurface: Element | null): void {
  if (!subPlanDock || !subPlanHandle || !subPlanBoard) return;
  const board = subPaneBoard;
  if (!board || !subSurface) {
    subPlanDock.hidden = true;
    subPlanHandle.hidden = true;
    subPlanHandle.setAttribute?.("aria-expanded", "false");
    subPlanBoard.hidden = true;
    if (subPaneLastPlanBoardSig) {
      __set_subPaneLastPlanBoardSig("");
      subPlanBoard.innerHTML = "";
    }
    return;
  }
  const isEn = hudLang === "en";
  const statusText =
    board.total > 0 ? (board.done ? (isEn ? "Done" : "已完成") : isEn ? "Pending" : "待处理") : isEn ? "Plan" : "计划";
  const countHtml = board.total > 0 ? `<span class="t3-sub-plan-count">${board.completed}/${board.total}</span>` : "";
  const pillHtml = `<span class="t3-sub-plan-indicator" aria-hidden="true"><span class="t3-sub-plan-icon">${SUB_PLAN_LIST_CHECKS_ICON}</span><span class="t3-sub-plan-status">${escapeHtml(statusText)}</span>${countHtml}</span>`;
  const ariaLabel =
    board.total > 0
      ? isEn
        ? `Subagent plan: ${statusText} ${board.completed}/${board.total}`
        : `子智能体计划：${statusText} ${board.completed}/${board.total}`
      : isEn
        ? "View subagent plan"
        : "查看子智能体计划";
  const pillSig = `${pillHtml}\0${ariaLabel}`;
  if (pillSig !== subPaneLastPlanPillSig) {
    __set_subPaneLastPlanPillSig(pillSig);
    subPlanHandle.innerHTML = pillHtml;
    subPlanHandle.setAttribute?.("aria-label", ariaLabel);
    subPlanHandle.title = ariaLabel;
  }

  const sRect = subSurface.getBoundingClientRect?.();
  if (!sRect || !(sRect.width >= 180 && sRect.height >= 28)) {
    subPlanDock.hidden = true;
    subPlanHandle.hidden = true;
    subPlanBoard.hidden = true;
    return;
  }
  const vw = Number(window?.innerWidth) || 1024;
  const vh = Number(window?.innerHeight) || 768;
  const center = Math.round(Math.max(48, Math.min(vw - 48, sRect.left + sRect.width / 2)));
  const bottom = Math.round(vh - sRect.top + 8);
  subPlanDock.style.left = `${center}px`;
  subPlanDock.style.bottom = `${bottom}px`;
  subPlanDock.style.transform = "translateX(-50%)";
  subPlanDock.hidden = false;
  subPlanHandle.hidden = false;
  subPlanHandle.setAttribute?.("aria-expanded", String(Boolean(subPanePlanOpen)));

  if (subPanePlanOpen) {
    const boardHtml = buildSubagentPlanBoardHtml(board);
    if (boardHtml !== subPaneLastPlanBoardSig) {
      __set_subPaneLastPlanBoardSig(boardHtml);
      subPlanBoard.innerHTML = boardHtml;
    }
    positionSubagentPlanBoard();
  } else {
    subPlanBoard.hidden = true;
  }
}

export function clearSubagentTimers(): void {
  if (subPanePollTimer != null) {
    if (typeof clearTimeout === "function") clearTimeout(subPanePollTimer);
    __set_subPanePollTimer(null);
  }
  if (subPanePlanHideTimer != null) {
    if (typeof clearTimeout === "function") clearTimeout(subPanePlanHideTimer);
    __set_subPanePlanHideTimer(null);
  }
}

export function resetSubagentPaneState(hideDom = true): void {
  subPaneRemoteEnv = "";
  __set_subPaneReqSeq(subPaneReqSeq + 1);
  clearSubagentTimers();
  __set_subPaneInFlight(false);
  __set_subPaneThreadId(null);
  __set_subPaneStats(null);
  __set_subPaneBoard(null);
  __set_subPanePlanOpen(false);
  __set_subPanePlanPinned(false);
  __set_subPanePlanHovering(false);
  __set_subPaneLastBarSig("");
  __set_subPaneLastPlanPillSig("");
  __set_subPaneLastPlanBoardSig("");
  __set_subPaneActiveShell(null);
  __set_subPaneActiveSurface(null);
  if (hideDom) {
    if (subBar) subBar.classList.add("is-hidden");
    if (subPlanDock) subPlanDock.hidden = true;
    if (subPlanHandle) {
      subPlanHandle.hidden = true;
      subPlanHandle.setAttribute?.("aria-expanded", "false");
    }
    if (subPlanBoard) {
      subPlanBoard.hidden = true;
      subPlanBoard.innerHTML = "";
    }
  }
}

export function setSubagentPlanOpen(open: boolean, pinned = false): void {
  const nextOpen = Boolean(open) && Boolean(subPaneBoard);
  __set_subPanePlanOpen(nextOpen);
  __set_subPanePlanPinned(nextOpen && Boolean(pinned));
  if (!nextOpen) __set_subPanePlanHovering(false);
  renderSubagentPlanUi(subPaneActiveSurface);
}

export function scheduleSubagentPlanClose(): void {
  if (subPanePlanHideTimer != null && typeof clearTimeout === "function") {
    clearTimeout(subPanePlanHideTimer);
  }
  if (typeof setTimeout !== "function") return;
  __set_subPanePlanHideTimer(
    setTimeout(() => {
      __set_subPanePlanHideTimer(null);
      if (!subPanePlanPinned && !subPanePlanHovering) {
        setSubagentPlanOpen(false, false);
      }
    }, 120),
  );
}

function isCurrentPaneEnvironment(): boolean {
  return subPaneRemoteEnv ? getConfirmedRemoteMainEnvId() === subPaneRemoteEnv : isConfirmedLocalMainSession();
}

export function scheduleSubagentPoll(): void {
  if (subPanePollTimer != null && typeof clearTimeout === "function") {
    clearTimeout(subPanePollTimer);
    __set_subPanePollTimer(null);
  }
  if (disposed || document?.hidden || (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) || !subPaneThreadId || !isCurrentPaneEnvironment()) {
    return;
  }
  if (typeof setTimeout !== "function") return;
  const expectedTid = subPaneThreadId;
  const isRunning = Boolean(subPaneStats?.ok && (subPaneStats.isRunning || subPaneStats.taskRuntime?.isRunning));
  const delay = isRunning ? 1500 : 4000;
  __set_subPanePollTimer(
    setTimeout(() => {
      __set_subPanePollTimer(null);
      if (disposed || document?.hidden || (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) || subPaneThreadId !== expectedTid) {
        return;
      }
      if (!isCurrentPaneEnvironment()) {
        resetSubagentPaneState(true);
        return;
      }
      const mainTid = getMainThreadIdForSubagentGuard();
      const liveShell = findSubagentComposerShell(null, null, mainTid);
      if (!liveShell) {
        resetSubagentPaneState(true);
        return;
      }
      const liveTid = resolveSubagentThreadId(liveShell, mainTid);
      if (!liveTid) {
        resetSubagentPaneState(true);
        return;
      }
      if (!sameSubagentThreadId(liveTid, expectedTid)) {
        syncSubagentPane();
        return;
      }
      __set_subPaneActiveShell(liveShell);
      __set_subPaneActiveSurface(findSubagentComposerSurface(liveShell));
      void fetchSubagentPaneData(expectedTid);
    }, delay),
  );
}

type PlanRecord = Record<string, unknown>;

function remoteSubagentBoard(projection: PlanRecord, child: string): PlanRecord | null {
  if ((projection.thread as PlanRecord | undefined)?.id !== child) return null;
  let best: PlanRecord | null = null;
  let newest = -1, order = -1;
  const consider = (item: PlanRecord, value: PlanRecord): void => {
    const time = Date.parse(String(item.updatedAt || item.completedAt || item.startedAt || "")) || 0;
    const ordinal = Number(item.ordinal) || 0;
    if (time < newest || (time === newest && ordinal < order)) return;
    if (!value.cleared && !normalizeSubagentBoard(value, child)) return;
    newest = time;
    order = ordinal;
    best = value;
  };
  for (const plan of Array.isArray(projection.plans) ? projection.plans : []) {
    if (plan?.threadId !== child || String(plan.status).toLowerCase() === "superseded" ||
        !["todo_list", "proposed_plan"].includes(plan.kind || plan.type)) continue;
    consider(plan, { threadId: child, steps: plan.steps, planMarkdown: plan.markdown || plan.planMarkdown });
  }
  for (const outer of Array.isArray(projection.turnItems) ? projection.turnItems : []) {
    const item = outer?.item || outer;
    if (!item || !["mcp_tool_call", "dynamic_tool", "dynamic_tool_call", "tool_call"].includes(item.type || item.kind) ||
        outer.parentItemId || outer.parent_item_id || item.parentItemId || item.parent_item_id ||
        !/^(completed|succeeded|success|done)$/i.test(item.status) || item.isError || item.error ||
        item.output?.isError || item.output?.error || item.output?.ok === false) continue;
    const name = String(item.toolName || item.tool || item.name || "");
    const match = /^(?:mcp__(.+)__|([\w.-]+)\.)?plan_update$/.exec(name);
    if (!match) continue;
    const namespaces = [match[1], match[2], item.serverName, item.server,
      /^mcp:([\w.-]+)$/.exec(item.toolSource?.key || "")?.[1]].filter(Boolean);
    if (namespaces.some(ns => !/^(?:t3[_-](?:hub|code)|briking[_-]t3[_-]hub)$/i.test(ns)) ||
        new Set(namespaces.map(ns => String(ns).toLowerCase())).size > 1) continue;
    const args = item.input ?? item.arguments;
    if (!args || typeof args !== "object") continue;
    const owners = [outer.threadId, outer.thread?.id, item.threadId, item.thread?.id, args.threadId];
    if (!owners.includes(child) || owners.some(id => id != null && id !== child)) continue;
    consider({ ...outer, ...item }, { threadId: child, steps: args.steps, cleared: args.clear === true });
  }
  return best;
}

async function fetchRemotePaneData(
  shell: Element, env: string, child: string, main: string, current: () => boolean,
): Promise<[StatsSnapshot | null, unknown]> {
  const fiber = readSidePaneSubagentProjection(shell, env, child);
  const fiberParent = (fiber?.thread as PlanRecord | undefined)?.parentThreadId;
  if (fiberParent && !sameSubagentThreadId(fiberParent, main)) return [null, null];
  let payload = fiber && buildProjectionPayload(fiber, env);
  let board = fiber && remoteSubagentBoard(fiber, child);
  const needsStats = !payload || (!payload.turns.length && !payload.contextUsage);
  if ((needsStats || !board) && typeof window.__t3HudRemoteRpc === "function") {
    const raw = await fetchRemoteThreadProjection(env, child);
    if (!current()) return [null, null];
    if (raw) {
      const parent = (raw.thread as PlanRecord).parentThreadId;
      if (parent && !sameSubagentThreadId(parent, main)) return [null, null];
      if (needsStats) payload = buildProjectionPayload(raw, env);
      board = remoteSubagentBoard(raw, child) || board;
    }
  }
  if (!payload || (!payload.turns.length && !payload.contextUsage && !payload.isRunning)) return [null, board];
  const priced = await callBackend<StatsSnapshot>("priceRemoteProjection", payload).catch(() => null);
  const matches = priced?.ok && (!priced.threadId || priced.threadId === child) && (!priced.environmentId || priced.environmentId === env);
  return [matches ? priced : buildLocalProjectionFallback(payload), board];
}

export async function fetchSubagentPaneData(childThreadId: string): Promise<void> {
  if (disposed || document?.hidden || (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) || !childThreadId || !isCurrentPaneEnvironment()) {
    return;
  }
  if (subPanePollTimer != null && typeof clearTimeout === "function") {
    clearTimeout(subPanePollTimer);
    __set_subPanePollTimer(null);
  }
  const reqSeq = subPaneReqSeq + 1;
  __set_subPaneReqSeq(reqSeq);
  const reqRoute = typeof getRouteHint === "function" ? getRouteHint() : "";
  const reqMainTid = getMainThreadIdForSubagentGuard();
  __set_subPaneInFlight(true);
  try {
    const remoteEnv = subPaneRemoteEnv;
    const current = () => !disposed && !document.hidden && reqSeq === subPaneReqSeq && subPaneThreadId === childThreadId &&
      (typeof isActiveHudInstance !== "function" || isActiveHudInstance()) &&
      reqRoute === getRouteHint() && reqMainTid === getMainThreadIdForSubagentGuard() && isCurrentPaneEnvironment();
    if (remoteEnv && !subPaneActiveShell) return;
    const [statsRes, boardRes] = remoteEnv
      ? await fetchRemotePaneData(subPaneActiveShell!, remoteEnv, childThreadId, reqMainTid, current)
      : await Promise.all([
          Promise.resolve()
            .then(() => current() && isConfirmedLocalMainSession() ? callBackend<StatsSnapshot>("getThreadStats", childThreadId) : null)
            .catch(() => null),
          Promise.resolve()
            .then(() => current() && isConfirmedLocalMainSession()
              ? callBackend("getGitGraph", "__HUB_RPC__", "board:get", { threadId: childThreadId, strictThreadMatch: true }) : null)
            .catch(() => null),
        ]);
    if (disposed || document?.hidden || (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) || reqSeq !== subPaneReqSeq || subPaneThreadId !== childThreadId) {
      return;
    }
    if (!isCurrentPaneEnvironment()) {
      resetSubagentPaneState(true);
      return;
    }
    const curRoute = typeof getRouteHint === "function" ? getRouteHint() : "";
    const curMainTid = getMainThreadIdForSubagentGuard();
    if (curRoute !== reqRoute || curMainTid !== reqMainTid) {
      resetSubagentPaneState(true);
      return;
    }
    const liveShell = findSubagentComposerShell(null, null, reqMainTid);
    if (!liveShell) {
      resetSubagentPaneState(true);
      return;
    }
    const liveTid = resolveSubagentThreadId(liveShell, reqMainTid, null);
    if (!liveTid || !sameSubagentThreadId(liveTid, childThreadId)) {
      syncSubagentPane();
      return;
    }
    __set_subPaneActiveShell(liveShell);
    __set_subPaneActiveSurface(findSubagentComposerSurface(liveShell));
    __set_subPaneInFlight(false);
    if (statsRes && statsRes.ok === true && (!statsRes.threadId || sameSubagentThreadId(statsRes.threadId, childThreadId))) {
      __set_subPaneStats(statsRes);
    } else {
      __set_subPaneStats(null);
    }
    const nextBoard = normalizeSubagentBoard(boardRes, childThreadId);
    __set_subPaneBoard(nextBoard);
    if (!nextBoard) {
      __set_subPanePlanOpen(false);
      __set_subPanePlanPinned(false);
      __set_subPanePlanHovering(false);
    }
    renderSubagentBar(subPaneStats);
    if (subPaneActiveShell && subPaneActiveSurface) {
      const barLayout = computeSubagentBarLayout(subPaneActiveShell, subPaneActiveSurface);
      const fitted = fitSubagentStatsBar(subBar, barLayout);
      if (subBar) placeHudElement(subBar, fitted);
      renderSubagentPlanUi(subPaneActiveSurface);
    }
    scheduleSubagentPoll();
  } catch {
    if (!disposed && (typeof isActiveHudInstance !== "function" || isActiveHudInstance()) && reqSeq === subPaneReqSeq && subPaneThreadId === childThreadId) {
      __set_subPaneInFlight(false);
      if (isCurrentPaneEnvironment()) scheduleSubagentPoll();
      else resetSubagentPaneState(true);
    }
  } finally {
    if (reqSeq === subPaneReqSeq) __set_subPaneInFlight(false);
  }
}

export function syncSubagentPane(mainShell: Element | null = null, mainCol: Element | null = null): Element | null {
  const remoteEnv = getConfirmedRemoteMainEnvId();
  if (disposed || document?.hidden || (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) || (!remoteEnv && !isConfirmedLocalMainSession())) {
    if (subPaneThreadId !== null || (subBar && !subBar.classList.contains("is-hidden"))) {
      resetSubagentPaneState(true);
    }
    return null;
  }
  const mainTid = getMainThreadIdForSubagentGuard();
  const subShell = findSubagentComposerShell(mainShell, mainCol, mainTid);
  if (!subShell) {
    if (subPaneThreadId !== null || (subBar && !subBar.classList.contains("is-hidden"))) {
      resetSubagentPaneState(true);
    }
    return null;
  }
  const childThreadId = resolveSubagentThreadId(subShell, mainTid, mainCol);
  if (!childThreadId || (remoteEnv && typeof window.__t3HudRemoteRpc !== "function" &&
      !readSidePaneSubagentProjection(subShell, remoteEnv, childThreadId))) {
    resetSubagentPaneState(true);
    return null;
  }
  const subSurface = findSubagentComposerSurface(subShell);
  if (remoteEnv !== subPaneRemoteEnv || !sameSubagentThreadId(childThreadId, subPaneThreadId)) {
    resetSubagentPaneState(false);
    subPaneRemoteEnv = remoteEnv;
    __set_subPaneThreadId(childThreadId);
    __set_subPaneActiveShell(subShell);
    __set_subPaneActiveSurface(subSurface);
    renderSubagentBar(null);
    renderSubagentPlanUi(null);
    const initialBarLayout = computeSubagentBarLayout(subShell, subSurface);
    const fitted = fitSubagentStatsBar(subBar, initialBarLayout);
    if (subBar) placeHudElement(subBar, fitted);
    void fetchSubagentPaneData(childThreadId);
    return subShell;
  }
  __set_subPaneActiveShell(subShell);
  __set_subPaneActiveSurface(subSurface);
  renderSubagentBar(subPaneStats);
  const barLayout = computeSubagentBarLayout(subShell, subSurface);
  const fitted = fitSubagentStatsBar(subBar, barLayout);
  if (subBar) placeHudElement(subBar, fitted);
  renderSubagentPlanUi(subSurface);
  if (!subPaneInFlight && subPanePollTimer == null) {
    scheduleSubagentPoll();
  }
  return subShell;
}

let unbindSubagentPlanEvents: (() => void) | null = null;
export function bindSubagentPlanEvents(): void {
  if (unbindSubagentPlanEvents) unbindSubagentPlanEvents();
  if (!subPlanHandle || !subPlanBoard) return;
  const onHandleEnter = (): void => {
    if (subPanePlanHideTimer != null && typeof clearTimeout === "function") {
      clearTimeout(subPanePlanHideTimer);
      __set_subPanePlanHideTimer(null);
    }
    __set_subPanePlanHovering(true);
    setSubagentPlanOpen(true, subPanePlanPinned);
  };
  const onHandleLeave = (e: MouseEvent): void => {
    const rel = e?.relatedTarget as Node | null;
    if (rel && (subPlanHandle.contains?.(rel) || subPlanBoard.contains?.(rel))) return;
    __set_subPanePlanHovering(false);
    scheduleSubagentPlanClose();
  };
  const onHandleClick = (e: MouseEvent): void => {
    e?.preventDefault?.();
    e?.stopPropagation?.();
    if (subPlanHandle.hidden || !subPaneBoard) return;
    if (subPanePlanPinned) {
      setSubagentPlanOpen(false, false);
    } else {
      setSubagentPlanOpen(true, true);
    }
  };
  const onBoardEnter = (): void => {
    if (subPanePlanHideTimer != null && typeof clearTimeout === "function") {
      clearTimeout(subPanePlanHideTimer);
      __set_subPanePlanHideTimer(null);
    }
    __set_subPanePlanHovering(true);
  };
  const onBoardLeave = (e: MouseEvent): void => {
    const rel = e?.relatedTarget as Node | null;
    if (rel && (subPlanHandle.contains?.(rel) || subPlanBoard.contains?.(rel))) return;
    __set_subPanePlanHovering(false);
    scheduleSubagentPlanClose();
  };
  const onDocPointerDown = (e: PointerEvent): void => {
    if (!subPanePlanOpen) return;
    const target = e.target as Node | null;
    if (target && (subPlanHandle.contains?.(target) || subPlanBoard.contains?.(target))) return;
    setSubagentPlanOpen(false, false);
  };
  subPlanHandle.addEventListener("mouseenter", onHandleEnter);
  subPlanHandle.addEventListener("mouseleave", onHandleLeave);
  subPlanHandle.addEventListener("click", onHandleClick);
  subPlanBoard.addEventListener("mouseenter", onBoardEnter);
  subPlanBoard.addEventListener("mouseleave", onBoardLeave);
  document.addEventListener("pointerdown", onDocPointerDown);
  unbindSubagentPlanEvents = () => {
    subPlanHandle.removeEventListener("mouseenter", onHandleEnter);
    subPlanHandle.removeEventListener("mouseleave", onHandleLeave);
    subPlanHandle.removeEventListener("click", onHandleClick);
    subPlanBoard.removeEventListener("mouseenter", onBoardEnter);
    subPlanBoard.removeEventListener("mouseleave", onBoardLeave);
    document.removeEventListener("pointerdown", onDocPointerDown);
    unbindSubagentPlanEvents = null;
  };
}
bindSubagentPlanEvents();

export function cleanupSubagentPane(): void {
  resetSubagentPaneState(true);
  if (typeof unbindSubagentPlanEvents === "function") unbindSubagentPlanEvents();
}
/*! @marker // --- End subagent split-pane HUD --- */
