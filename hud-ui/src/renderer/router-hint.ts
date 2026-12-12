import { __fwd } from "./forward";
import type { TsrRouterLike } from "../drawer/types";

// --- Route hint (hash routing + TanStack in-memory + pathname fallback) ---
export let cachedRouter: TsrRouterLike | null = null;
export let unsubscribeRouter: (() => void) | null = null;

export function __set_cachedRouter(v: TsrRouterLike | null): void {
  cachedRouter = v;
}
export function __set_unsubscribeRouter(v: (() => void) | null): void {
  unsubscribeRouter = v;
}

export function getRouterPathname(router: TsrRouterLike | null | undefined): string | null {
  try {
    const p = router?.state?.location?.pathname;
    if (typeof p === "string" && p) return p;
  } catch {
    // ignore
  }
  return null;
}

export function findTanStackRouter(): TsrRouterLike | null {
  if (typeof popoutScope !== "undefined" && popoutScope) return popoutScope.router;
  try {
    if (window.__TSR_ROUTER__) {
      cachedRouter = window.__TSR_ROUTER__;
      return cachedRouter;
    }
  } catch {
    // ignore
  }
  if (cachedRouter) return cachedRouter;
  try {
    const rootEl = document.getElementById("root") as unknown as Record<string, unknown> | null;
    if (!rootEl) return null;
    const fk = Object.keys(rootEl).find(
      (k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"),
    );
    if (!fk) return null;
    const entry = rootEl[fk] as { stateNode?: { current?: unknown } } | undefined;
    const stack: unknown[] = [entry?.stateNode?.current || entry];
    const seen = new Set<unknown>();
    let visited = 0;
    while (stack.length && visited < 400) {
      const f = stack.pop() as Record<string, unknown> | null | undefined;
      if (!f || seen.has(f)) continue;
      seen.add(f);
      visited++;
      const p = f.memoizedProps as Record<string, unknown> | undefined;
      if (p && p.router && typeof p.router === "object") {
        cachedRouter = p.router as TsrRouterLike;
        return cachedRouter;
      }
      if (f.child && !(p?.popout as { threadRef?: unknown } | undefined)?.threadRef) stack.push(f.child);
      if (f.sibling) stack.push(f.sibling);
    }
  } catch {
    // ignore
  }
  return cachedRouter;
}

export function ensureRouterSubscription(): void {
  if (unsubscribeRouter) return;
  try {
    const r = findTanStackRouter();
    if (!r || typeof r.subscribe !== "function") return;
    let unsub: (() => void) | { unsubscribe?: () => void } | null = null;
    try {
      unsub = r.subscribe("onResolved", __fwd.onRouteMaybeChanged);
    } catch {
      try {
        unsub = r.subscribe(__fwd.onRouteMaybeChanged);
      } catch {
        // ignore
      }
    }
    if (typeof unsub === "function") unsubscribeRouter = unsub;
    else if (unsub && typeof unsub.unsubscribe === "function") {
      const fn = unsub.unsubscribe.bind(unsub);
      unsubscribeRouter = () => fn();
    }
  } catch {
    // ignore
  }
}

export function resolvePromotedDraftRoute(rawRoute: string): string {
  if (rawRoute === "__NEW__" || rawRoute === "__ROUTE_invalid__") return rawRoute;
  const norm = String(rawRoute || "").startsWith("/") ? String(rawRoute) : "/" + String(rawRoute || "");
  const match = norm.match(/^\/(?:_t3_env_\/([^/?#]+)\/)?draft(?:\/([^/?#]*))?(?:[/?#]|$)/i);
  if (!match) return rawRoute;
  let envFromPath: string | undefined = match[1];
  let draftId = match[2] || "";
  try {
    if (envFromPath) envFromPath = decodeURIComponent(envFromPath);
    draftId = decodeURIComponent(draftId);
  } catch {
    return "__ROUTE_invalid__";
  }
  if (!draftId) return "__NEW__";
  const hasControlChars = (id: string): boolean => {
    for (let i = 0; i < id.length; i++) {
      const code = id.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) return true;
    }
    return false;
  };
  const routeFor = (ref: unknown): string | null => {
    const rec = ref && typeof ref === "object" ? (ref as Record<string, unknown>) : null;
    const tid = rec?.threadId;
    const env = rec?.environmentId == null || rec.environmentId === "" ? envFromPath : rec.environmentId;
    const validId = (id: unknown): id is string =>
      typeof id === "string" && id.trim().length > 0 && !hasControlChars(id) && id !== "." && id !== "..";
    if (!validId(tid) || (env != null && env !== "" && !validId(env))) return null;
    return env ? `/_t3_env_/${encodeURIComponent(env)}/${encodeURIComponent(tid)}` : `/${encodeURIComponent(tid)}`;
  };
  const routeFromState = (raw: unknown): string | null => {
    const p = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : null;
    if (p?.draftId !== draftId || p.isServerThread !== true) return null;
    let active: unknown = p.activeThreadKey;
    const pThread = p.thread && typeof p.thread === "object" ? (p.thread as Record<string, unknown>) : null;
    if (typeof active === "string") {
      const explicitEnv = String(p.environmentId || pThread?.environmentId || envFromPath || "");
      let env = explicitEnv;
      let tid = active;
      const colon = active.indexOf(":");
      const slash = active.indexOf("/");
      if (explicitEnv && (active.startsWith(`${explicitEnv}:`) || active.startsWith(`${explicitEnv}/`))) {
        tid = active.slice(explicitEnv.length + 1);
      } else if (active.startsWith("thread:")) {
        tid = active;
      } else if (slash >= 0) {
        env = active.slice(0, slash);
        tid = active.slice(slash + 1);
      } else if (colon >= 0) {
        env = active.slice(0, colon) || env;
        tid = active.slice(colon + 1);
      }
      active = { environmentId: env, threadId: tid };
    }
    return routeFor(p) || routeFor(p.threadRef) || routeFor(active) || routeFor({ environmentId: p.environmentId, threadId: pThread?.id });
  };
  try {
    const parsed = JSON.parse(localStorage.getItem("t3code:composer-drafts:v1") || "null") as Record<string, unknown> | null;
    const state = (parsed?.state || parsed) as Record<string, unknown> | null;
    const promotedRedirects = state?.promotedDraftRedirects as Record<string, unknown> | undefined;
    const draftsMap = state?.drafts as Record<string, Record<string, unknown> | undefined> | undefined;
    const draftThreadsMap = state?.draftThreadsByThreadKey as Record<string, Record<string, unknown> | undefined> | undefined;
    const route =
      routeFor(promotedRedirects?.[draftId]) ||
      routeFor(draftsMap?.[draftId]?.promotedTo) ||
      routeFor(draftThreadsMap?.[draftId]?.promotedTo);
    if (route) return route;
  } catch {
    // ignore
  }
  try {
    const rootEl = __fwd.getHudReactRoot() as Record<string, unknown> | null;
    const key = rootEl && Object.keys(rootEl).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
    let entry = (key && rootEl ? rootEl[key] : null) as Record<string, unknown> | null;
    const ancestors = new Set<unknown>();
    while (entry?.return && !(entry.stateNode as Record<string, unknown> | undefined)?.current && ancestors.size < 400 && !ancestors.has(entry)) {
      ancestors.add(entry);
      entry = entry.return as Record<string, unknown> | null;
    }
    if (entry?.return && !(entry.stateNode as Record<string, unknown> | undefined)?.current) return "__NEW__";
    const committed = (entry?.stateNode as Record<string, unknown> | undefined)?.current || entry?.current || entry;
    const stack: unknown[] = committed ? [committed] : [];
    const seen = new Set<unknown>();
    while (stack.length && seen.size < 400) {
      const f = stack.pop() as Record<string, unknown> | null | undefined;
      if (!f || seen.has(f)) continue;
      seen.add(f);
      if ((f.memoizedProps as { popout?: { threadRef?: unknown } } | undefined)?.popout?.threadRef) {
        if (f.sibling) stack.push(f.sibling);
        continue;
      }
      const route = routeFromState(f.memoizedProps) || routeFromState(f.pendingProps);
      if (route) return route;
      let hook = f.memoizedState as Record<string, unknown> | null | undefined;
      const hooks = new Set<unknown>();
      while (hook && typeof hook === "object" && !hooks.has(hook) && hooks.size < 100) {
        hooks.add(hook);
        const hookRoute = routeFromState(hook) || routeFromState(hook.memoizedState);
        if (hookRoute) return hookRoute;
        hook = hook.next as Record<string, unknown> | null | undefined;
      }
      if (f.sibling) stack.push(f.sibling);
      if (f.child) stack.push(f.child);
    }
  } catch {
    // ignore
  }
  return "__NEW__";
}

export function getRouteHint(): string {
  try {
    const rp = getRouterPathname(findTanStackRouter());
    if (typeof rp === "string" && rp) return rp === "/" ? "__NEW__" : resolvePromotedDraftRoute(rp);
  } catch {
    // ignore
  }
  const hash = window.location.hash || "";
  if (hash.startsWith("#/") || hash.length > 1) {
    return resolvePromotedDraftRoute(hash.slice(1));
  }
  return resolvePromotedDraftRoute(window.location.pathname || "/");
}

export function toEpochMs(v: unknown): number | null {
  if (v == null || v === "") return null;
  if (typeof v === "number") return v;
  if (typeof v === "object" && typeof (v as { epochMilliseconds?: unknown }).epochMilliseconds === "number") {
    return (v as { epochMilliseconds: number }).epochMilliseconds;
  }
  if (typeof v === "string") {
    const m = v.match(/\(([^)]+)\)/);
    const parsed = Date.parse(m && m[1] ? m[1] : v);
    return Number.isFinite(parsed) ? parsed : null;
  }
  return null;
}

export function extractLastThreadIdFromHint(rawHint: unknown): string | null {
  const clean = String(rawHint || "").split(/[?#]/, 1)[0] || "";
  if (clean === "__NEW__" || clean === "__ROUTE_invalid__" || /^\/?(?:_t3_env_\/[^/]+\/)?draft(?:\/|$)/i.test(clean) || /^\/?new\/?$/i.test(clean)) return "__NEW__";
  if (!clean) return null;
  const parts = clean.split("/").filter(Boolean);
  const first = parts[0] || "";
  if (
    (first === "_t3_env_" && parts.length === 3) ||
    (parts.length === 2 && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(first))
  ) {
    try {
      return decodeURIComponent(parts.at(-1) || "");
    } catch {
      return "__ROUTE_invalid__";
    }
  }
  for (let i = parts.length - 1; i >= 0; i--) {
    const seg = parts[i];
    if (!seg) continue;
    if (seg.startsWith("thread:")) return seg;
    if (seg.toLowerCase().startsWith("thread%3a")) {
      try {
        return decodeURIComponent(seg);
      } catch {
        return seg;
      }
    }
    if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(seg)) return seg;
  }
  return null;
}
