import {
  hudLocalQuotaEnvironmentId,
  lastRemotePayload,
  latestStats,
  root,
} from "./dom-shell";
import { __fwd } from "./forward";
import { findComposerShell } from "./layout";
import { extractLastThreadIdFromHint, getRouteHint } from "./router-hint";
import type { HudBoardSnapshot, NormalizedSubagentBoard, StatsSnapshot } from "./types";

/*! @marker // --- Subagent split-pane HUD (speed/cache/tok/cost + independent plan) --- */
export const SUB_PLAN_LIST_CHECKS_ICON =
  '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m3 7 2 2 4-4"/><path d="m3 17 2 2 4-4"/><path d="M13 6h8"/><path d="M13 12h8"/><path d="M13 18h8"/></svg>';
export let subPaneThreadId: string | null = null;
export let subPaneReqSeq = 0;
export let subPanePollTimer: ReturnType<typeof setTimeout> | null = null;
export let subPaneInFlight = false;
export let subPaneStats: StatsSnapshot | null = null;
export let subPaneBoard: NormalizedSubagentBoard | null = null;
export let subPanePlanOpen = false;
export let subPanePlanPinned = false;
export let subPanePlanHovering = false;
export let subPanePlanHideTimer: ReturnType<typeof setTimeout> | null = null;
export let subPaneLastBarSig = "";
export let subPaneLastPlanPillSig = "";
export let subPaneLastPlanBoardSig = "";
export let subPaneActiveShell: Element | null = null;
export let subPaneActiveSurface: Element | null = null;

export function __set_subPaneThreadId(v: string | null): void { subPaneThreadId = v; }
export function __set_subPaneReqSeq(v: number): void { subPaneReqSeq = v; }
export function __set_subPanePollTimer(v: ReturnType<typeof setTimeout> | null): void { subPanePollTimer = v; }
export function __set_subPaneInFlight(v: boolean): void { subPaneInFlight = v; }
export function __set_subPaneStats(v: StatsSnapshot | null): void { subPaneStats = v; }
export function __set_subPaneBoard(v: NormalizedSubagentBoard | null): void { subPaneBoard = v; }
export function __set_subPanePlanOpen(v: boolean): void { subPanePlanOpen = v; }
export function __set_subPanePlanPinned(v: boolean): void { subPanePlanPinned = v; }
export function __set_subPanePlanHovering(v: boolean): void { subPanePlanHovering = v; }
export function __set_subPanePlanHideTimer(v: ReturnType<typeof setTimeout> | null): void { subPanePlanHideTimer = v; }
export function __set_subPaneLastBarSig(v: string): void { subPaneLastBarSig = v; }
export function __set_subPaneLastPlanPillSig(v: string): void { subPaneLastPlanPillSig = v; }
export function __set_subPaneLastPlanBoardSig(v: string): void { subPaneLastPlanBoardSig = v; }
export function __set_subPaneActiveShell(v: Element | null): void { subPaneActiveShell = v; }
export function __set_subPaneActiveSurface(v: Element | null): void { subPaneActiveSurface = v; }

export function sameSubagentThreadId(a: unknown, b: unknown): boolean {
  const x = String(a ?? "").trim();
  const y = String(b ?? "").trim();
  if (!x || !y) return false;
  if (x === y) return true;
  const decodeAll = (v: string): string => {
    let cur = v;
    for (let i = 0; i < 4; i++) {
      try {
        const next = decodeURIComponent(cur);
        if (next === cur) break;
        cur = next;
      } catch {
        break;
      }
    }
    return cur;
  };
  return decodeAll(x) === decodeAll(y);
}

export function isSubagentNodeVisible(el: Element | null | undefined): boolean {
  if (!el) return false;
  let cur: HTMLElement | null = el as HTMLElement;
  for (let depth = 0; cur && depth < 32; depth++, cur = cur.parentElement) {
    try {
      if (cur.hidden || cur.inert || cur.hasAttribute?.("inert") || cur.getAttribute?.("aria-hidden") === "true") {
        return false;
      }
      if (typeof getComputedStyle === "function") {
        const css = getComputedStyle(cur);
        if (css.display === "none" || css.visibility === "hidden" || css.visibility === "collapse" || Number(css.opacity) === 0) {
          return false;
        }
      }
    } catch {
      // ignore
    }
    if (cur === document.body) break;
  }
  return true;
}

export function findSubagentComposerSurface(shell: Element | null | undefined): Element | null {
  if (!shell) return null;
  const editor = shell.querySelector?.('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]') || null;
  for (let node: Element | null | undefined = editor?.parentElement; node && (node === shell || shell.contains?.(node)); node = node.parentElement) {
    try {
      const css = typeof getComputedStyle === "function" ? getComputedStyle(node) : ({} as CSSStyleDeclaration);
      const rect = node.getBoundingClientRect?.();
      const background = css.backgroundColor && !/^(transparent|rgba\(0,\s*0,\s*0,\s*0\))$/.test(css.backgroundColor);
      const border = parseFloat(css.borderTopWidth) > 0 && css.borderTopStyle !== "none";
      if (rect && parseFloat(css.borderRadius || css.borderTopLeftRadius) >= 6 && (background || border) && rect.width >= 180 && rect.height >= 28) {
        return node;
      }
    } catch {
      // ignore
    }
    if (node === shell) break;
  }
  return shell;
}

export function isSubagentSurfaceCovered(shell: Element | null | undefined, surface: Element | null | undefined, sRect: DOMRect | null | undefined): boolean {
  if (!shell || !sRect) return true;
  try {
    const dialogs = document.querySelectorAll?.('[role="dialog"], [role="alertdialog"], [data-slot="dialog-popup"], [data-slot="sheet-popup"], [data-slot="drawer-popup"]') || [];
    for (const d of dialogs) {
      try {
        if (d.hasAttribute?.("data-closed")) continue;
        if (!isSubagentNodeVisible(d)) continue;
        const r = d.getBoundingClientRect?.();
        if (!(r && r.width > 100 && r.height > 80)) continue;
        const slot = d.getAttribute?.("data-slot") || "";
        const modal =
          d.getAttribute?.("aria-modal") === "true" ||
          d.getAttribute?.("role") === "alertdialog" ||
          ["dialog-popup", "sheet-popup"].includes(slot);
        const overlaps = r.left < sRect.right && r.right > sRect.left && r.top < sRect.bottom && r.bottom > sRect.top;
        if (modal || overlaps) return true;
      } catch {
        // ignore
      }
    }
  } catch {
    // ignore
  }
  try {
    if (typeof document.elementFromPoint === "function") {
      const hit = document.elementFromPoint(sRect.left + sRect.width / 2, Math.max(4, sRect.top + 10));
      if (
        hit &&
        hit !== shell &&
        !shell.contains?.(hit) &&
        (!surface || (hit !== surface && !surface.contains?.(hit))) &&
        (!root || (hit !== root && !root.contains?.(hit)))
      ) {
        return true;
      }
    }
  } catch {
    // ignore
  }
  return false;
}

export const SUBPANE_EXPLICIT_MARKER_SEL = "[data-subagent-pane], [data-subagent-thread-id]";
export const SUBPANE_EXCLUDED_CONTAINER_SEL =
  'aside, nav, [data-sidebar], [data-slot="sidebar"], [role="dialog"], [aria-modal="true"], [data-slot="dialog"], [data-slot="sheet"]';

export function crossesSubagentBoundary(el: Element | null | undefined, resolvedMainCol: Element | null): boolean {
  if (!el || typeof el !== "object") return false;
  if (el === document.body || el === document.documentElement) return true;
  if (resolvedMainCol && (el === resolvedMainCol || el.contains?.(resolvedMainCol))) return true;
  return false;
}

export function hasExplicitSubagentPaneAncestor(
  startNode: Element | null | undefined,
  resolvedMainCol: Element | null,
  sel = SUBPANE_EXPLICIT_MARKER_SEL,
): boolean {
  for (let node: Element | null | undefined = startNode, depth = 0; node && depth < 24; node = node.parentElement, depth++) {
    if (crossesSubagentBoundary(node, resolvedMainCol)) break;
    try {
      if (node.matches?.(sel)) return true;
    } catch {
      // ignore
    }
  }
  return false;
}

export function findSubagentComposerShell(
  mainShell: Element | null = null,
  mainCol: Element | null = null,
  mainThreadId: string | null = null,
): Element | null {
  const resolvedMainCol = mainCol ?? document.querySelector?.("[data-chat-column]") ?? null;
  const resolvedMainShell =
    mainShell ??
    (resolvedMainCol?.querySelector?.('[data-slot="composer-shell"], [data-composer]') ||
      (typeof findComposerShell === "function" ? findComposerShell() : null));
  const resolvedMainTid =
    typeof mainThreadId === "string" && mainThreadId.trim() ? mainThreadId.trim() : getMainThreadIdForSubagentGuard();
  const seen = new Set<Element>();
  const candidates: Element[] = [];
  for (const sel of ['[data-slot="composer-shell"]', "[data-composer]"]) {
    let list: Element[] = [];
    try {
      list = Array.from(document.querySelectorAll?.(sel) || []);
    } catch {
      // ignore
    }
    for (const el of list) {
      if (!el || seen.has(el)) continue;
      seen.add(el);
      candidates.push(el);
    }
  }
  const vh = Number(window?.innerHeight) || 0;
  for (const cand of candidates) {
    if (cand === resolvedMainShell) continue;
    if (resolvedMainCol && (cand === resolvedMainCol || resolvedMainCol.contains?.(cand))) continue;
    if (resolvedMainShell && (resolvedMainShell.contains?.(cand) || cand.contains?.(resolvedMainShell))) continue;
    if (cand.closest?.("#t3-hud-root, #t3-sidecar-hub-root")) continue;
    const hasExplicitPaneMarker = hasExplicitSubagentPaneAncestor(cand, resolvedMainCol, SUBPANE_EXPLICIT_MARKER_SEL);
    const sidePane = cand.closest?.('[data-side-chat-pane][data-testid="side-thread-pane"]');
    if (!hasExplicitPaneMarker && !sidePane && cand.closest?.(SUBPANE_EXCLUDED_CONTAINER_SEL)) continue;
    if (!isSubagentNodeVisible(cand)) continue;
    const surface = findSubagentComposerSurface(cand);
    let sRect: DOMRect | null = null;
    try {
      sRect = surface?.getBoundingClientRect?.() || null;
    } catch {
      // ignore
    }
    if (!sRect) continue;
    if (!(sRect.width >= 180 && sRect.height >= 28 && sRect.top > 40 && (vh <= 0 || sRect.bottom <= vh + 4))) continue;
    if (isSubagentSurfaceCovered(cand, surface, sRect)) continue;
    const verifiedChildTid = resolveSubagentThreadId(cand, resolvedMainTid, resolvedMainCol);
    if (!verifiedChildTid) continue;
    return cand;
  }
  return null;
}

export function resolveSubagentThreadId(
  subShell: Element | null | undefined,
  mainThreadId: string | null | undefined,
  mainCol: Element | null = null,
): string | null {
  if (!subShell) return null;
  const resolvedMainCol = mainCol ?? document.querySelector?.("[data-chat-column]") ?? null;
  if (resolvedMainCol && (subShell === resolvedMainCol || resolvedMainCol.contains?.(subShell))) {
    return null;
  }
  const mainNorm = typeof mainThreadId === "string" ? mainThreadId.trim() : "";
  const hasAuthoritativeDescendants = Boolean(
    latestStats?.ok === true &&
      Array.isArray(latestStats.descendantChildThreadIds) &&
      (!mainNorm || !latestStats.threadId || sameSubagentThreadId(latestStats.threadId, mainNorm)),
  );
  const descendantIds = Array.isArray(latestStats?.descendantChildThreadIds) ? latestStats.descendantChildThreadIds : [];
  const isKnownDescendant = (id: string): boolean => descendantIds.some((d) => typeof d === "string" && sameSubagentThreadId(d, id));
  // T3 also puts ordinary side chats in this container.
  const sidePane = subShell.closest?.('[data-side-chat-pane][data-testid="side-thread-pane"]');
  const sideId = sidePane?.getAttribute?.("data-side-chat-pane");
  if (sidePane && (!sideId || !mainNorm || !latestStats?.threadId || !hasAuthoritativeDescendants || !isKnownDescendant(sideId))) return null;
  const inExplicitSubPane = hasExplicitSubagentPaneAncestor(subShell, resolvedMainCol, SUBPANE_EXPLICIT_MARKER_SEL);
  let bestId: string | null = null;
  let bestTier = 0;
  let parentMismatch = false;

  const hasControlChars = (s: string): boolean => {
    for (let i = 0; i < s.length; i++) {
      const code = s.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) return true;
    }
    return false;
  };

  const checkParentThreadId = (rawParent: unknown): boolean => {
    if (typeof rawParent !== "string") return false;
    const pv = rawParent.trim();
    if (!pv || pv === "__NEW__" || pv.startsWith("__ROUTE_")) return false;
    if (mainNorm && !sameSubagentThreadId(pv, mainNorm)) {
      parentMismatch = true;
      return true;
    }
    return false;
  };

  const consider = (raw: unknown, explicitSubKey: boolean): boolean => {
    if (typeof raw !== "string") return false;
    const val = raw.trim();
    if (!val || val === "__NEW__" || val.startsWith("__ROUTE_") || hasControlChars(val) || val === "." || val === "..") {
      return false;
    }
    if (mainNorm && sameSubagentThreadId(val, mainNorm)) return false;
    const lower = val.toLowerCase();
    const isDelegated =
      lower.startsWith("thread:delegated-task:") ||
      lower.startsWith("thread%3adelegated-task%3a") ||
      lower.startsWith("thread:subagent") ||
      lower.startsWith("thread%3asubagent") ||
      lower.startsWith("thread:child") ||
      lower.startsWith("thread%3achild");
    const knownDescendant = isKnownDescendant(val);
    if (hasAuthoritativeDescendants && !isDelegated && !knownDescendant) return false;
    const hasStrongEvidence = knownDescendant || isDelegated || Boolean(explicitSubKey) || inExplicitSubPane;
    if (!hasStrongEvidence) return false;
    const tier = knownDescendant && isDelegated ? 4 : isDelegated || knownDescendant ? 3 : explicitSubKey ? 2 : 1;
    if (tier > bestTier) {
      bestTier = tier;
      bestId = val;
    }
    return false;
  };

  const inspectProps = (raw: unknown): boolean => {
    const p = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : null;
    if (!p) return false;
    const subagent = p.subagent as Record<string, unknown> | undefined;
    const task = p.task as Record<string, unknown> | undefined;
    const delegatedTask = p.delegatedTask as Record<string, unknown> | undefined;
    const thread = p.thread as Record<string, unknown> | undefined;
    const threadRef = p.threadRef as Record<string, unknown> | undefined;
    const parentVals = [p.parentThreadId, subagent?.parentThreadId, task?.parentThreadId, delegatedTask?.parentThreadId, thread?.parentThreadId];
    for (const pv of parentVals) {
      if (checkParentThreadId(pv)) return true;
    }
    const explicitVals = [
      p.childThreadId,
      subagent?.childThreadId,
      task?.childThreadId,
      p.activeSubagentThreadId,
      p.subagentThreadId,
      delegatedTask?.childThreadId,
      subagent?.threadId,
      task?.threadId,
    ];
    for (const v of explicitVals) {
      consider(v, true);
    }
    const genericVals = [p.threadId, thread?.id, threadRef?.threadId];
    for (const v of genericVals) {
      consider(v, false);
    }
    return false;
  };

  const visitedFibers = new Set<unknown>();
  for (let node: Element | null | undefined = subShell, depth = 0; node && depth < 24; node = node.parentElement, depth++) {
    if (crossesSubagentBoundary(node, resolvedMainCol)) break;
    const hNode = node as HTMLElement;
    try {
      if (checkParentThreadId(hNode.getAttribute?.("data-parent-thread-id") ?? hNode.dataset?.parentThreadId)) return null;
      consider(hNode.getAttribute?.("data-subagent-thread-id") ?? hNode.dataset?.subagentThreadId, true);
      consider(hNode.getAttribute?.("data-thread-id") ?? hNode.dataset?.threadId, false);
    } catch {
      // ignore
    }
    try {
      const rec = node as unknown as Record<string, unknown>;
      const keys = Object.keys(rec);
      for (const k of keys) {
        if (k.startsWith("__reactProps")) {
          if (inspectProps(rec[k])) return null;
        } else if (k.startsWith("__reactFiber")) {
          let cur = rec[k] as Record<string, unknown> | null | undefined;
          for (let step = 0; cur && step < 80; step++, cur = cur.return as Record<string, unknown> | null | undefined) {
            if (visitedFibers.has(cur)) break;
            visitedFibers.add(cur);
            const sn = cur.stateNode as Element | null | undefined;
            if (sn && typeof sn === "object" && sn.nodeType === 1) {
              if (crossesSubagentBoundary(sn, resolvedMainCol)) break;
            }
            if (inspectProps(cur.memoizedProps)) return null;
          }
        }
      }
    } catch {
      // ignore
    }
  }

  return parentMismatch ? null : sideId || bestId;
}

export function extractEnvironmentIdFromRouteHint(rawHint: unknown): string {
  const src = String(rawHint || "");
  const clean = (src.includes("#") ? src.slice(src.lastIndexOf("#") + 1) : src).split(/[?#]/, 1)[0] || "";
  if (!clean) return "";
  const envMatch = clean.match(/^\/?_t3_env_\/([^/?#]+)(?:[/?#]|$)/i);
  if (envMatch && envMatch[1]) {
    try {
      return decodeURIComponent(envMatch[1]).trim();
    } catch {
      return envMatch[1].trim();
    }
  }
  const native = clean.match(/^\/?([^/]+)\/[^/]+\/?$/);
  if (native?.[1] && !/^(?:threads|_chat|projects?|workspaces?|draft|new|_t3_env_|settings|usage|pair)$/i.test(native[1])) {
    try {
      return decodeURIComponent(native[1]).trim();
    } catch {
      return native[1].trim();
    }
  }
  return "";
}

export function isRemoteMainSession(): boolean {
  if (latestStats?.isRemote === true || latestStats?.telemetrySource === "remote-projection") return true;
  const localEnv = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId.trim().toLowerCase() : "";
  const remoteEnv = typeof lastRemotePayload?.environmentId === "string" ? lastRemotePayload.environmentId.trim().toLowerCase() : "";
  if (remoteEnv && (!localEnv || remoteEnv !== localEnv)) return true;
  try {
    const liveEnv = typeof __fwd.readLiveT3State === "function" ? String(__fwd.readLiveT3State()?.environmentId || "").trim().toLowerCase() : "";
    if (liveEnv && localEnv && liveEnv !== localEnv) return true;
  } catch {
    // ignore
  }
  return false;
}

export function isConfirmedLocalMainSession(): boolean {
  if (isRemoteMainSession()) return false;
  const localEnv = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId.trim().toLowerCase() : "";
  let routeEnv = "";
  try {
    routeEnv = typeof getRouteHint === "function" ? extractEnvironmentIdFromRouteHint(getRouteHint()).toLowerCase() : "";
  } catch {
    // ignore
  }
  let liveEnv = "";
  try {
    liveEnv = typeof __fwd.readLiveT3State === "function" ? String(__fwd.readLiveT3State()?.environmentId || "").trim().toLowerCase() : "";
  } catch {
    // ignore
  }
  const statsConfirmedLocal = Boolean(
    latestStats?.ok === true && latestStats.isRemote !== true && latestStats.telemetrySource !== "remote-projection",
  );
  const hasRemoteProjectionEvidence = Boolean(
    lastRemotePayload &&
      (!localEnv || !lastRemotePayload.environmentId || String(lastRemotePayload.environmentId).trim().toLowerCase() !== localEnv),
  );
  if (localEnv) {
    if (routeEnv && routeEnv !== localEnv) return false;
    if (liveEnv && liveEnv !== localEnv) return false;
    if (routeEnv || liveEnv) return true;
    return !hasRemoteProjectionEvidence;
  }
  if (routeEnv || liveEnv) {
    return statsConfirmedLocal && !hasRemoteProjectionEvidence;
  }
  return !hasRemoteProjectionEvidence;
}

export function getMainThreadIdForSubagentGuard(): string {
  const fromStats = typeof latestStats?.threadId === "string" ? latestStats.threadId.trim() : "";
  if (fromStats && fromStats !== "__NEW__" && !fromStats.startsWith("__ROUTE_")) return fromStats;
  try {
    const fromHint =
      typeof extractLastThreadIdFromHint === "function" && typeof getRouteHint === "function"
        ? extractLastThreadIdFromHint(getRouteHint())
        : null;
    if (typeof fromHint === "string" && fromHint && fromHint !== "__NEW__" && !fromHint.startsWith("__ROUTE_")) {
      return fromHint.trim();
    }
  } catch {
    // ignore
  }
  return "";
}

export function normalizeSubagentBoard(rawRes: unknown, expectedChildThreadId: string): NormalizedSubagentBoard | null {
  const env = rawRes && typeof rawRes === "object" ? (rawRes as Record<string, unknown>) : null;
  if (!env || env.ok === false || env.success === false) return null;
  let board = (env.data ?? env.result ?? env) as Partial<HudBoardSnapshot> & { board?: Partial<HudBoardSnapshot>; cleared?: boolean };
  if (board && typeof board === "object" && board.board && typeof board.board === "object") {
    board = board.board as Partial<HudBoardSnapshot> & { cleared?: boolean };
  }
  if (!board || typeof board !== "object" || board.cleared === true || board.planReadError) return null;
  const expected = String(expectedChildThreadId || "").trim();
  if (!expected) return null;
  if (board.threadId != null && String(board.threadId).trim() !== "" && !sameSubagentThreadId(board.threadId, expected)) {
    return null;
  }
  const rawSteps = Array.isArray(board.steps) ? board.steps : [];
  const steps: NormalizedSubagentBoard["steps"] = [];
  for (let i = 0; i < rawSteps.length; i++) {
    const item: unknown = rawSteps[i];
    const st: Record<string, unknown> | null = typeof item === "string" ? { text: item } : item && typeof item === "object" ? (item as Record<string, unknown>) : null;
    if (!st) continue;
    const text = String(st.text || st.title || st.content || st.step || "").trim();
    if (!text) continue;
    const rawStatus = String(st.status || st.state || (st.completed ? "completed" : "pending")).toLowerCase().trim().replace(/_/g, "-");
    const status: "completed" | "in-progress" | "pending" = /^(completed|done|success|succeeded)$/.test(rawStatus)
      ? "completed"
      : /^(in-progress|running|active|started)$/.test(rawStatus)
        ? "in-progress"
        : "pending";
    steps.push({ id: String(st.id ?? i), text, status });
  }
  const planMarkdown = typeof board.planMarkdown === "string" ? board.planMarkdown.trim() : "";
  if (steps.length === 0 && !planMarkdown) return null;
  const completed = steps.filter((s) => s.status === "completed").length;
  const total = steps.length;
  const done = total > 0 && completed >= total;
  return {
    threadId: String(board.threadId || expected),
    steps,
    planMarkdown,
    completed,
    total,
    done,
  };
}
