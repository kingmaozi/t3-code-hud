import { __set_customDrawerPos, drawer } from "./dom-shell";
import { __fwd } from "./forward";
import { extractLastThreadIdFromHint, findTanStackRouter, getRouteHint, getRouterPathname } from "./router-hint";
import { extractEnvironmentIdFromRouteHint } from "./subagent-pane-dom";
import { getHudReactRoot } from "./window-scope";
import type { LiveT3State, LiveUsageState, ProjectionContextUsage, StatsSnapshot } from "./types";

// Draggable floating drawer support
export let cleanupDragListeners: (() => void) | null = null;
(() => {
  const handle = document.getElementById("t3-git-drag-handle");
  if (!handle) return;
  let startX = 0;
  let startY = 0;
  let origLeft = 0;
  let origTop = 0;

  function onPointerMove(e: PointerEvent): void {
    const rect = drawer.getBoundingClientRect();
    const nextLeft = Math.max(8, Math.min(window.innerWidth - rect.width - 8, origLeft + (e.clientX - startX)));
    const nextTop = Math.max(8, Math.min(window.innerHeight - rect.height - 8, origTop + (e.clientY - startY)));
    __set_customDrawerPos({ left: nextLeft, top: nextTop });
    drawer.style.left = `${nextLeft}px`;
    drawer.style.top = `${nextTop}px`;
    drawer.style.right = "auto";
  }

  function stopDrag(): void {
    window.removeEventListener("pointermove", onPointerMove);
    window.removeEventListener("pointerup", stopDrag);
    window.removeEventListener("pointercancel", stopDrag);
    cleanupDragListeners = null;
  }

  handle.addEventListener("pointerdown", (e: PointerEvent) => {
    const target = e.target as Element | null;
    if (e.button !== 0 || target?.closest("button, input")) return;
    __fwd.hideGitStatPopover();
    const rect = drawer.getBoundingClientRect();
    startX = e.clientX;
    startY = e.clientY;
    origLeft = rect.left;
    origTop = rect.top;
    stopDrag();
    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", stopDrag);
    window.addEventListener("pointercancel", stopDrag);
    cleanupDragListeners = stopDrag;
    e.preventDefault();
  });
})();

// Live reader of T3's in-memory usageLimits, contextWindow, AND active composer model picker!
export function readLiveT3State(): LiveT3State {
  let usage: LiveUsageState | null = null;
  let contextWindow: ProjectionContextUsage | null = null;
  let selectedModel: string | null = null;
  let selectedProvider: string | null = null;
  let environmentId: string | null = null;
  try {
    const loc = typeof window !== "undefined" ? window.location : null;
    const raw =
      (typeof getRouterPathname === "function" ? getRouterPathname(findTanStackRouter()) : "") ||
      loc?.hash?.replace(/^#/, "") ||
      loc?.pathname ||
      "";
    const parts = (raw.split(/[?#]/, 1)[0] || "").split("/").filter(Boolean);
    const firstPart = parts[0] || "";
    const scoped = firstPart === "_t3_env_" && (parts.length === 3 || (parts.length === 4 && parts[2] === "draft"));
    if (firstPart === "_t3_env_" && !scoped) return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
    const native = parts.length === 2 && Boolean(extractEnvironmentIdFromRouteHint(raw.split(/[?#]/, 1)[0]));
    const routeEnv = scoped || native ? decodeURIComponent(parts[scoped ? 1 : 0] || "") : "";
    const routeParts = scoped ? parts.slice(2) : parts;
    const isDraft = routeParts[0]?.toLowerCase() === "draft";
    const draftId = isDraft && routeParts[1] ? decodeURIComponent(routeParts[1]) : "";
    const isLauncher = Boolean(raw) && (!parts.length || (/^new$/i.test(firstPart) && parts.length === 1));
    const threadId =
      isDraft || isLauncher
        ? ""
        : scoped || native
          ? decodeURIComponent(parts.at(-1) || "")
          : parts.length === 1 && typeof extractLastThreadIdFromHint === "function"
            ? extractLastThreadIdFromHint(raw) || ""
            : "";
    const explicitDraft = scoped && isDraft;
    let needsOwner = Boolean(routeEnv || isDraft || isLauncher || threadId);
    environmentId = routeEnv || (isDraft || isLauncher ? null : "");
    const header = document.querySelector?.("header[data-chat-header]");
    const rootEl = getHudReactRoot() as Record<string, unknown> | null;
    if (!rootEl) return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
    const fk = Object.keys(rootEl).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
    if (!fk) return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
    let entry = rootEl[fk] as Record<string, unknown> | null | undefined;
    const ancestors = new Set<unknown>();
    while (entry?.return && !(entry.stateNode as Record<string, unknown> | undefined)?.current && ancestors.size < 400 && !ancestors.has(entry)) {
      ancestors.add(entry);
      entry = entry.return as Record<string, unknown> | null | undefined;
    }
    if (entry?.return && !(entry.stateNode as Record<string, unknown> | undefined)?.current) {
      return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
    }
    const stack: unknown[] = [(entry?.stateNode as Record<string, unknown> | undefined)?.current || entry?.current || entry];
    const seen = new Set<unknown>();
    while (stack.length && seen.size < 20000) {
      const f = stack.pop() as Record<string, unknown> | null | undefined;
      if (!f || seen.has(f)) continue;
      seen.add(f);
      const p = f.memoizedProps as Record<string, unknown> | null | undefined;
      if (f.sibling) stack.push(f.sibling);
      if ((p?.popout as { threadRef?: unknown } | undefined)?.threadRef || p?.["data-side-chat-pane"] != null) continue;
      if (p) {
        const scopeMatches = threadId
          ? p.isServerThread === true && p.threadId === threadId
          : draftId
            ? p.draftId === draftId
            : explicitDraft || isLauncher
              ? p.isServerThread === false
              : !isDraft;
        const pAnchor = p.anchor as { current?: unknown } | undefined;
        const ownerMatches = (!routeEnv || p.environmentId === routeEnv) && scopeMatches && (!header || !pAnchor || pAnchor.current === header);
        // Children of a different chat often omit their own owner identifiers.
        const foreignScope = (routeEnv && p.environmentId && p.environmentId !== routeEnv) ||
          (p.threadId && (threadId || p.embedded) && p.threadId !== threadId) || (draftId && p.draftId && p.draftId !== draftId);
        if ((p.embedded || typeof p.isServerThread === "boolean") && foreignScope) continue;
        if (!usage && ownerMatches && typeof p.isServerThread === "boolean") {
          environmentId = routeEnv || (typeof p.environmentId === "string" ? p.environmentId : "");
          needsOwner = false;
        }
        const pUsage = p.usage as LiveUsageState | undefined;
        if (
          !usage &&
          ownerMatches &&
          pUsage &&
          !needsOwner &&
          (Array.isArray(pUsage.providers) || Array.isArray(pUsage.sources) || Array.isArray(pUsage.usageLimitSources))
        ) {
          usage = pUsage;
        }
        const matchesSelection = ownerMatches || (p.isServerThread === undefined && !foreignScope);
        const pCtxWin = p.contextWindow as ProjectionContextUsage | undefined;
        if (!contextWindow && matchesSelection && typeof pCtxWin?.usedTokens === "number") {
          contextWindow = pCtxWin;
        }
        const pModelSel = p.modelSelection as { model?: unknown; instanceId?: unknown; provider?: unknown } | undefined;
        if (!selectedModel && matchesSelection && typeof p.selectedModel === "string") {
          selectedModel = p.selectedModel;
          selectedProvider = (typeof p.selectedProvider === "string" ? p.selectedProvider : null) || selectedProvider;
        } else if (!selectedModel && matchesSelection && typeof pModelSel?.model === "string") {
          selectedModel = pModelSel.model;
          selectedProvider =
            (typeof pModelSel.instanceId === "string" ? pModelSel.instanceId : typeof pModelSel.provider === "string" ? pModelSel.provider : null) ||
            selectedProvider;
        }
      }
      if (usage && selectedModel && (contextWindow || usage.contextWindow)) break;
      if (f.child) stack.push(f.child);
    }
    if (needsOwner) {
      selectedModel = null;
      selectedProvider = null;
      contextWindow = null;
    }
    if (environmentId === null && draftId && typeof getRouteHint === "function") {
      const promotedEnv = /^\/_t3_env_\/([^/]+)\/[^/]+$/.exec(getRouteHint())?.[1];
      if (promotedEnv) environmentId = decodeURIComponent(promotedEnv);
    }
    selectedModel ||= typeof usage?.model === "string" ? usage.model : null;
    selectedProvider ||= typeof usage?.providerInstanceId === "string" ? usage.providerInstanceId : null;
  } catch {
    // ignore
  } finally {
    if (typeof __fwd.refreshStats === "function") {
      __fwd.refreshStats._observeSelection?.({ usage, contextWindow, selectedModel, selectedProvider, environmentId });
    }
  }
  return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
}

export function formatResetShort(isoStr: string | null | undefined): string {
  if (!isoStr) return "";
  const ms = Date.parse(isoStr) - Date.now();
  if (!Number.isFinite(ms) || ms <= 0) return "";
  const mins = Math.round(ms / 60000);
  if (mins < 60) return `${mins}m`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 48) {
    const remM = mins % 60;
    return remM > 0 && hrs < 12 ? `${hrs}h${remM}m` : `${hrs}h`;
  }
  return `${(ms / 86400000).toFixed(1)}d`;
}

export function contextTone(pct: number): "err" | "warn" | "mid" | "ok" {
  return pct >= 90 ? "err" : pct >= 75 ? "warn" : pct >= 50 ? "mid" : "ok";
}

// Context, cache, running state and Git stay monochrome. Only quota carries semantic color.
export function contextColor(_pct?: number | null): string {
  return "var(--hud-fg)";
}

export function isValidHudCacheRate(rate: unknown): rate is number {
  return typeof rate === "number" && Number.isFinite(rate) && rate >= 0 && rate <= 1;
}

export function resolveHudCacheDisplay(stats: StatsSnapshot | null | undefined): { kind: string; rate: number | null } {
  if (!stats?.ok || stats.nonThreadRoute === "new") return { kind: "unknown", rate: null };
  const prevTurnRate = stats.cache?.prevTurnRate;
  if (prevTurnRate != null) return isValidHudCacheRate(prevTurnRate) ? { kind: "prevTurn", rate: prevTurnRate } : { kind: "unknown", rate: null };
  const turnRate = stats.cache?.turnRate;
  if (turnRate != null) return isValidHudCacheRate(turnRate) ? { kind: "turn", rate: turnRate } : { kind: "unknown", rate: null };
  const sessionRate = stats.cache?.withSubagentsSessionRate ?? stats.cache?.sessionRate ?? stats.cache?.mainSessionRate;
  if (sessionRate != null) return isValidHudCacheRate(sessionRate) ? { kind: "session", rate: sessionRate } : { kind: "unknown", rate: null };
  return { kind: "unknown", rate: null };
}

export function refreshHudStatsPopover(
  popoverElement: HTMLElement | null | undefined,
  mode: string | null | undefined,
  activeElement: Element | null | undefined,
  renderStats: (() => void) | undefined,
): boolean {
  if (mode !== "stats" || !popoverElement?.classList?.contains("visible")) return false;
  if (typeof renderStats !== "function") return false;
  const selector = activeElement?.tagName === "A" ? "a" : "button";
  const controls: Element[] =
    activeElement && popoverElement.contains?.(activeElement)
      ? Array.from(popoverElement.querySelectorAll?.(selector) || [])
      : [];
  const focusIndex = activeElement ? controls.indexOf(activeElement) : -1;
  const scrollTop = popoverElement.scrollTop;
  renderStats();
  popoverElement.scrollTop = scrollTop;
  if (focusIndex >= 0) {
    const nextControl = popoverElement.querySelectorAll?.(selector)?.[focusIndex] as HTMLElement | undefined;
    try {
      nextControl?.focus?.({ preventScroll: true });
    } catch {
      try {
        nextControl?.focus?.();
      } catch {
        // ignore
      }
    }
  }
  return true;
}

export function cacheColor(_rate?: number | null): string {
  return "var(--hud-fg)";
}
