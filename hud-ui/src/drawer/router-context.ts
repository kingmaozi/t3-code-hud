import { storageGet } from "./helpers";
import type { DrawerContextData, DrawerRuntime, TsrRouterLike } from "./types";

export interface ScopeAnchor {
  e: string;
  eT: string;
  p: string;
  pT: string;
  r: string;
  rT: string;
  w: string;
  wT: string;
}

export interface RouterContextDeps {
  lastRoute: string;
  lastBoardRoute: string;
  cachedRouter: TsrRouterLike | null;
  unsubscribeRouter: (() => void) | null;
  routerProbeAt: number;
  scopeAnchor: ScopeAnchor | null;
  contextVersion: number;
  requestVersion: number;
  occlusionBoardRect: DOMRect | null;
  readonly clearTaskRuntime: (reposition?: boolean) => void;
  readonly renderLiveBoard: () => void;
  readonly renderChrome: () => void;
  readonly resetArtifactDockScope: () => void;
  readonly renderTab: () => void;
  readonly pollBoard: () => Promise<boolean>;
  readonly positionConversationTools: () => void;
  readonly loadTab: (force?: boolean) => Promise<void>;
  readonly emitPluginEvent: (eventName: string, detail: unknown) => void;
  readonly boardMismatch: () => boolean;
}

export interface RouterContextModule {
  findRouter: () => TsrRouterLike | null;
  ensureRouterSubscription: () => void;
  resolvePromotedDraftRoute: (rawPath: string) => string | null;
  rawRouteHint: () => string;
  routeHint: () => string;
  routeKey: () => string;
  parseScopeParts: () => {
    stripQ: (s: unknown) => string;
    pEnv: string;
    pProj: string;
    pWs: string;
    e: string;
    p: string;
    r: string;
    w: string;
  };
  contextIdentityToken: () => string;
  resetScopeAnchor: () => void;
  boardScopeRoute: () => string;
  currentThreadId: () => string;
  syncThread: (force?: boolean) => boolean;
  resetProjectData: () => void;
  checkRoute: () => void;
  refreshContext: (force?: boolean) => Promise<void>;
  projectContextReady: () => boolean;
  projectWriteReady: (scope?: string) => boolean;
}

// Read the selected chat route, including non-UUID Connect aliases.
export function chatEnvironmentId(route: string): string {
  const path = route.split(/[?#]/, 1)[0] || "";
  const explicit = path.match(/^\/?_t3_env_\/([^/]+)\/[^/]+\/?$/i);
  const native = path.match(/^\/?([^/]+)\/[^/]+\/?$/);
  const part = explicit?.[1] || native?.[1];
  if (!part || /^(?:projects?|workspaces?)$/i.test(part) || (!explicit && /^(?:threads|_chat|draft|new|_t3_env_|settings|usage|pair)$/i.test(part))) return "";
  try { return decodeURIComponent(part); } catch { return ""; }
}

export function createRouterContext(rt: DrawerRuntime, deps: RouterContextDeps): RouterContextModule {
  const { state, cache, errors, tr, errorText, inlineError, toast, request, UUID_RE } = rt;

  function findRouter(): TsrRouterLike | null {
    if (popoutRouter) return popoutRouter;
    if (window.__TSR_ROUTER__) return window.__TSR_ROUTER__;
    if (deps.cachedRouter) return deps.cachedRouter;
    if (Date.now() - deps.routerProbeAt < 5000) return null;
    deps.routerProbeAt = Date.now();
    try {
      const host = document.getElementById("root") as unknown as Record<string, unknown> | null;
      const key = host && Object.keys(host).find((n) => n.startsWith("__reactContainer") || n.startsWith("__reactFiber"));
      const stack: unknown[] = key && host ? [host[key]] : [];
      const seen = new Set<unknown>();
      while (stack.length && seen.size < 400) {
        const f = stack.pop() as Record<string, unknown> | null | undefined;
        if (!f || seen.has(f)) continue;
        seen.add(f);
        const mp = f.memoizedProps as Record<string, unknown> | undefined;
        if (mp?.router) {
          deps.cachedRouter = mp.router as TsrRouterLike;
          return deps.cachedRouter;
        }
        if (f.child && !(mp?.popout as { threadRef?: unknown } | undefined)?.threadRef) stack.push(f.child);
        if (f.sibling) stack.push(f.sibling);
      }
    } catch {
      // ignore react fiber walk errors
    }
    return null;
  }

  function ensureRouterSubscription(): void {
    if (deps.unsubscribeRouter) return;
    try {
      const router = findRouter();
      if (typeof router?.subscribe !== "function") return;
      let unsub: unknown;
      try {
        unsub = router.subscribe("onResolved", checkRoute);
      } catch {
        unsub = router.subscribe(checkRoute);
      }
      if (typeof unsub === "function") deps.unsubscribeRouter = unsub as () => void;
      else if (unsub && typeof (unsub as { unsubscribe?: unknown }).unsubscribe === "function") {
        deps.unsubscribeRouter = () => (unsub as { unsubscribe: () => void }).unsubscribe();
      } else {
        deps.unsubscribeRouter = null;
      }
    } catch {
      // ignore
    }
  }

  function resolvePromotedDraftRoute(rawPath: string): string | null {
    const match = String(rawPath || "").match(/^\/?(?:_t3_env_\/([^/?#]+)\/)?draft\/([^/?#]+)(?:[/?#]|$)/i);
    if (!match) return null;
    let envFromPath = "";
    let draftId: string;
    try {
      envFromPath = match[1] ? decodeURIComponent(match[1]) : "";
      draftId = decodeURIComponent(match[2] || "");
    } catch {
      return null;
    }
    const routeFor = (ref: unknown): string | null => {
      const r = ref && typeof ref === "object" ? (ref as Record<string, unknown>) : null;
      const tid = typeof r?.threadId === "string" ? r.threadId.trim() : "";
      if (!tid) return null;
      const env = (typeof r?.environmentId === "string" ? r.environmentId.trim() : "") || envFromPath;
      return `${env ? `/_t3_env_/${encodeURIComponent(env)}` : ""}/${encodeURIComponent(tid)}`;
    };
    try {
      const parsed = JSON.parse(storageGet("t3code:composer-drafts:v1") || "null") as Record<string, unknown> | null;
      const store = (parsed?.state || parsed) as Record<string, Record<string, Record<string, unknown>>> | null;
      const promoted =
        routeFor(store?.promotedDraftRedirects?.[draftId]) ||
        routeFor(store?.drafts?.[draftId]?.promotedTo) ||
        routeFor(store?.draftThreadsByThreadKey?.[draftId]?.promotedTo);
      if (promoted) return promoted;
    } catch {
      // ignore malformed draft storage
    }
    try {
      const host = document.getElementById("root") as unknown as Record<string, unknown> | null;
      const key = host && Object.keys(host).find((n) => n.startsWith("__reactContainer") || n.startsWith("__reactFiber"));
      let entry = (key && host ? host[key] : null) as Record<string, unknown> | null;
      const ancestors = new Set<unknown>();
      while (entry?.return && !(entry.stateNode as Record<string, unknown> | undefined)?.current && ancestors.size < 400 && !ancestors.has(entry)) {
        ancestors.add(entry);
        entry = entry.return as Record<string, unknown> | null;
      }
      if (entry?.return && !(entry.stateNode as Record<string, unknown> | undefined)?.current) return null;
      const committed = (entry?.stateNode as Record<string, unknown> | undefined)?.current || entry?.current || entry;
      const stack: unknown[] = committed ? [committed] : [];
      const seen = new Set<unknown>();
      const hooks = new Set<unknown>();
      while (stack.length && seen.size < 400) {
        const fiber = stack.pop() as Record<string, unknown> | null | undefined;
        if (!fiber || typeof fiber !== "object" || seen.has(fiber)) continue;
        seen.add(fiber);
        if ((fiber.memoizedProps as { popout?: { threadRef?: unknown } } | undefined)?.popout?.threadRef) {
          if (fiber.sibling) stack.push(fiber.sibling);
          continue;
        }
        const candidates: unknown[] = [fiber.memoizedProps, fiber.pendingProps, fiber.memoizedState];
        for (let h = fiber.memoizedState as Record<string, unknown> | null | undefined; h && typeof h === "object" && hooks.size < 400 && !hooks.has(h); h = h.next as Record<string, unknown> | null | undefined) {
          hooks.add(h);
          candidates.push(h.memoizedState);
        }
        for (const rawProps of candidates) {
          const props = rawProps && typeof rawProps === "object" ? (rawProps as Record<string, unknown>) : null;
          if (props?.draftId === draftId && props.isServerThread === true) {
            const pThread = props.thread as Record<string, unknown> | undefined;
            let promoted =
              routeFor(props) ||
              routeFor(props.threadRef) ||
              routeFor(props.activeThreadKey) ||
              routeFor({ environmentId: props.environmentId || pThread?.environmentId, threadId: pThread?.id });
            if (!promoted && typeof props.activeThreadKey === "string") {
              const ak = props.activeThreadKey.trim();
              const exEnv = String(props.environmentId || pThread?.environmentId || envFromPath || "").trim();
              const sl = ak.indexOf("/");
              const sep = ak.indexOf(":");
              const ref = ak.startsWith("thread:")
                ? { environmentId: exEnv, threadId: ak }
                : exEnv && (ak.startsWith(`${exEnv}:`) || ak.startsWith(`${exEnv}/`))
                  ? { environmentId: exEnv, threadId: ak.slice(exEnv.length + 1) }
                  : sl > 0
                    ? { environmentId: ak.slice(0, sl), threadId: ak.slice(sl + 1) }
                    : sep >= 0
                      ? { environmentId: ak.slice(0, sep), threadId: ak.slice(sep + 1) }
                      : { environmentId: exEnv, threadId: ak };
              promoted = routeFor(ref);
            }
            if (promoted) return promoted;
          }
        }
        if (fiber.sibling) stack.push(fiber.sibling);
        if (fiber.child) stack.push(fiber.child);
      }
    } catch {
      // ignore
    }
    return null;
  }

  function rawRouteHint(): string {
    const p = findRouter()?.state?.location?.pathname;
    return p === "/" ? "__NEW__" : p || location.hash?.slice(1) || location.pathname || "/";
  }

  function routeHint(): string {
    const raw = rawRouteHint();
    return resolvePromotedDraftRoute(raw) || raw;
  }

  function routeKey(): string {
    return `${location.href || ""}|${location.search || ""}|${findRouter()?.state?.location?.searchStr || ""}|${routeHint()}`;
  }

  function decQ(s: unknown): string {
    try {
      return decodeURIComponent(String(s || "").replace(/\+/g, " "));
    } catch {
      return String(s || "");
    }
  }

  function parseScopeParts() {
    const stripQ = (s: unknown): string => String(s || "").replace(/\?[^#]*/g, "");
    let pEnv = "";
    let pProj = "";
    let pWs = "";
    for (const raw of [location.hash?.slice(1), location.pathname, routeHint()]) {
      const p = stripQ(raw);
      if (!p) continue;
      let m = !pProj ? p.match(/^\/?(?:_t3_env_\/)?projects?\/([^/?#]+)/i) : null;
      if (m?.[1]) pProj = decQ(m[1]);
      m = !pWs ? p.match(/^\/?(?:_t3_env_\/)?workspaces?\/([^/?#]+)/i) : null;
      if (m?.[1]) pWs = decQ(m[1]);
      m = !pEnv && !/^\/?(?:_t3_env_\/)?(?:projects?|workspaces?)\//i.test(p) ? p.match(new RegExp(`^\\/?(?:_t3_env_\\/)?(${UUID_RE})(?:\\/[^/?#]+)?\\/?$`, "i")) : null;
      if (m?.[1]) pEnv = m[1].toLowerCase();
    }
    const vals: Record<"e" | "p" | "r" | "w", string[]> = { e: [], p: [], r: [], w: [] };
    const map: Record<string, "e" | "p" | "r" | "w"> = {
      env: "e",
      environment: "e",
      environmentId: "e",
      project: "p",
      projectId: "p",
      projectRoot: "r",
      workspaceRoot: "r",
      workspace: "w",
      workspaceId: "w",
    };
    const sources: Array<string | undefined> = [
      location.search,
      ...[location.href, location.hash, location.pathname, routeHint()].map((s) => (String(s || "").match(/\?([^#]*)/) || [])[1]),
      findRouter()?.state?.location?.searchStr,
    ];
    for (const src of sources) {
      if (!src || typeof src !== "string") continue;
      for (const seg of (src.startsWith("?") ? src.slice(1) : src).split("&")) {
        if (!seg) continue;
        const eq = seg.indexOf("=");
        const b = map[decQ(eq < 0 ? seg : seg.slice(0, eq))];
        if (!b) continue;
        let v = decQ(eq < 0 ? "" : seg.slice(eq + 1));
        if (b === "r") v = v.replace(/\/+$/, "");
        if (b === "e" && new RegExp(`^${UUID_RE}$`, "i").test(v)) v = v.toLowerCase();
        if (!vals[b].includes(v)) vals[b].push(v);
      }
    }
    return { stripQ, pEnv, pProj, pWs, e: vals.e.join(","), p: vals.p.join(","), r: vals.r.join(","), w: vals.w.join(",") };
  }

  function contextIdentityToken(): string {
    const sp = parseScopeParts();
    return `${routeKey()}|${sp.e}|${sp.p}|${sp.r}|${sp.w}`;
  }

  function resetScopeAnchor(sp = parseScopeParts()): void {
    deps.scopeAnchor = {
      e: sp.e || sp.pEnv,
      eT: sp.e && sp.e !== sp.pEnv ? `e=${sp.e}` : "",
      p: sp.p || sp.pProj,
      pT: sp.p && sp.p !== sp.pProj ? `p=${sp.p}` : "",
      r: sp.r,
      rT: sp.r ? `r=${sp.r}` : "",
      w: sp.w || sp.pWs,
      wT: sp.w && sp.w !== sp.pWs ? `w=${sp.w}` : "",
    };
  }

  function boardScopeRoute(): string {
    const sp = parseScopeParts();
    if (!deps.scopeAnchor) resetScopeAnchor(sp);
    const anchor = deps.scopeAnchor as ScopeAnchor;
    const noHashQ = (s: unknown): string => String(s || "").replace(/[?#].*$/, "");
    const q: string[] = [];
    const cEnv = String(state.context?.environmentId || state.context?.environment?.id || "");
    const knownEnv = new RegExp(`^${UUID_RE}$`, "i").test(cEnv) ? cEnv.toLowerCase() : cEnv;
    const tok = (k: string, v: string, pV: string, aV: string, aT: string, known = ""): string =>
      !v || (known && v === known) ? "" : pV && v === pV ? "" : aV && v === aV ? aT : `${k}=${v}`;
    for (const t of [
      tok("e", sp.e, sp.pEnv, anchor.e, anchor.eT, knownEnv),
      tok("p", sp.p, sp.pProj, anchor.p, anchor.pT),
      tok("r", sp.r, "", anchor.r, anchor.rT, String(state.projectRoot || "").replace(/\/+$/, "")),
      tok("w", sp.w, sp.pWs, anchor.w, anchor.wT),
    ]) {
      if (t) q.push(t);
    }
    const base = `${noHashQ(location.href)}|${sp.stripQ(location.pathname)}|${sp.stripQ(location.hash?.slice(1))}|${sp.stripQ(routeHint())}|${q.join("&")}`;
    const tid = currentThreadId();
    return tid && tid !== "__NEW__" ? `t:${tid}|${base}` : `d:${base}`;
  }

  function currentThreadId(): string {
    const routePaths = [rawRouteHint(), location.pathname].filter(Boolean);
    if (routePaths.includes("__NEW__")) return "__NEW__";
    for (const path of routePaths) {
      const promoted = resolvePromotedDraftRoute(path);
      if (promoted) {
        try {
          return decodeURIComponent(promoted.slice(promoted.lastIndexOf("/") + 1));
        } catch {
          return "__ROUTE_invalid__";
        }
      }
      if (
        /(?:^|\/)(?:draft|new)(?:\/|[?#]|$)/i.test(path) ||
        new RegExp(`^\\/?(?:_t3_env_\\/)?(?:projects?|workspaces?)\\/${UUID_RE}\\/?(?:[?#]|$)`, "i").test(path) ||
        new RegExp(`^\\/?${UUID_RE}\\/?(?:[?#]|$)`, "i").test(path)
      ) {
        return "__NEW__";
      }
      if (/^\/?_t3_env_(?:\/|[?#]|$)/i.test(path)) {
        if (/\/\//.test(path.replace(/[?#].*$/, ""))) return "__ROUTE_invalid__";
        const pair = path.match(/^\/?_t3_env_\/([^/?#]+)\/([^/?#]+)(?:[/?#]|$)/i);
        if (!pair) return "__ROUTE_invalid__";
        try {
          const envId = decodeURIComponent(pair[1] || "");
          const tid = decodeURIComponent(pair[2] || "");
          if (!/^(?:projects?|workspaces?)$/i.test(envId)) return tid;
        } catch {
          return "__ROUTE_invalid__";
        }
      }
      const match = path.match(/(?:^|\/)(?:threads|_chat)\/([^/?#]+)/i);
      if (match?.[1]) {
        const d = decQ(match[1]);
        return d.toLowerCase() === "new" ? "__NEW__" : d;
      }
      const native = chatEnvironmentId(path) && path.match(/^\/?[^/?#]+\/([^/?#]+)\/?(?:[?#]|$)/);
      if (native && native[1]) {
        try {
          return decodeURIComponent(native[1]);
        } catch {
          return "__NEW__";
        }
      }
    }
    for (const path of routePaths) {
      const m = path.match(new RegExp(`(?:^|\\/)(${UUID_RE})(?:[/?#]|$)`, "i"));
      if (m?.[1]) return m[1];
    }
    return state.context?.threadId || state.context?.thread?.id || "__NEW__";
  }

  function syncThread(force = false): boolean {
    const threadId = currentThreadId();
    if (!force && threadId === state.threadId) return false;
    state.planOpen = false;
    state.planPinned = false;
    state.planHovering = false;
    state.planActivationPointerType = "";
    rt.cachedTitleAnchor = null;
    rt.cachedNativePillRow = null;
    deps.clearTaskRuntime(false);
    if (rt.planHandle) rt.planHandle.hidden = true;
    if (rt.planDock) rt.planDock.hidden = true;
    if (rt.liveBoard) {
      rt.liveBoard.hidden = true;
      rt.liveBoard.innerHTML = "";
    }
    state.threadId = threadId;
    rt.boardScopeVersion++;
    deps.occlusionBoardRect = null;
    cache.board = null;
    delete errors.board;
    rt.boardVersion++;
    rt.boardLoading = false;
    rt.boardSignature = "";
    rt.planPillSig = "";
    rt.planPopoverSig = "";
    deps.resetArtifactDockScope();
    deps.renderLiveBoard();
    return true;
  }

  function resetProjectData(): void {
    rt.boardScopeVersion++;
    deps.requestVersion++;
    cache.board = null;
    delete errors.board;
    rt.boardVersion++;
    rt.boardLoading = false;
    rt.boardSignature = "";
    rt.planPillSig = "";
    rt.planPopoverSig = "";
    if (rt.liveBoard) rt.liveBoard.innerHTML = "";
    deps.resetArtifactDockScope();
    deps.renderLiveBoard();
    deps.emitPluginEvent("project-reset", { projectRoot: state.projectRoot });
  }

  function checkRoute(): void {
    const route = routeKey();
    const changed = route !== deps.lastRoute;
    const scopeChanged = boardScopeRoute() !== deps.lastBoardRoute;
    if (scopeChanged) resetScopeAnchor();
    const scopeRoute = boardScopeRoute();
    if (changed) {
      deps.lastRoute = route;
      rt.cachedTitleAnchor = null;
      rt.cachedNativePillRow = null;
    }
    deps.lastBoardRoute = scopeRoute;
    if (scopeChanged || (changed && currentThreadId() === "__NEW__")) {
      deps.clearTaskRuntime(false);
      deps.contextVersion++;
      rt.contextLoading = true;
      state.connected = false;
      state.context = null;
      state.threadId = null;
      state.projectRoot = null;
      state.contextError = "";
      resetProjectData();
    }
    const threadChanged = syncThread(scopeChanged);
    if (changed) {
      deps.emitPluginEvent("route", { route, scopeChanged });
      void refreshContext(false);
    }
    if (threadChanged && !changed) void deps.pollBoard();
  }

  async function refreshContext(force = false): Promise<void> {
    const requestedRoute = routeHint();
    const requestedIdentity = contextIdentityToken();
    if (rt.disposed) return;
    const unpromotedDraft = requestedRoute === "__NEW__" || /^\/?(?:_t3_env_\/[^/?#]+\/)?draft(?:\/|[?#]|$)/i.test(requestedRoute);
    if (deps.lastBoardRoute && boardScopeRoute() !== deps.lastBoardRoute) {
      resetScopeAnchor();
      deps.lastRoute = routeKey();
      deps.lastBoardRoute = boardScopeRoute();
      rt.boardScopeVersion++;
      state.context = null;
      syncThread(true);
    }
    const version = ++deps.contextVersion;
    const before = state.projectRoot;
    const startRoute = boardScopeRoute();
    const isCurrent = (): boolean => {
      const rc = routeHint() !== requestedRoute || contextIdentityToken() !== requestedIdentity;
      if (rt.disposed || version !== deps.contextVersion || rc) {
        if (!rt.disposed && rc) checkRoute();
        return false;
      }
      return true;
    };
    try {
      if (unpromotedDraft) throw new Error(tr("草稿尚未创建会话，请先发送消息", "Send a message to create a conversation for this draft"));
      const environmentId = chatEnvironmentId(requestedRoute);
      const threadId = currentThreadId();
      const context = await request<DrawerContextData>("hub:getContext", {
        threadHint: `t3code://app/#${requestedRoute.startsWith("/") ? "" : "/"}${requestedRoute}`,
        ...(environmentId ? { environmentId, threadId } : {}),
        routeHint: requestedRoute,
      });
      if (!isCurrent()) return;
      const sameScope = boardScopeRoute() === startRoute;
      state.context = context;
      state.projectRoot = context.projectRoot || context.project?.root || context.project?.path || null;
      if (deps.scopeAnchor && sameScope) {
        const cEnv = String(context.environmentId || context.environment?.id || "");
        const normEnv = new RegExp(`^${UUID_RE}$`, "i").test(cEnv) ? cEnv.toLowerCase() : cEnv;
        if (!deps.scopeAnchor.e && cEnv) deps.scopeAnchor.e = normEnv;
        if (!deps.scopeAnchor.p && (context.projectId || context.project?.id)) deps.scopeAnchor.p = String(context.projectId || context.project?.id);
        if (!deps.scopeAnchor.r && state.projectRoot) deps.scopeAnchor.r = String(state.projectRoot).replace(/\/+$/, "");
        if (!deps.scopeAnchor.w && (context.workspaceId || context.workspace?.id)) deps.scopeAnchor.w = String(context.workspaceId || context.workspace?.id);
        if (deps.scopeAnchor.e === normEnv) deps.scopeAnchor.eT = "";
        if (deps.scopeAnchor.r === String(state.projectRoot || "").replace(/\/+$/, "")) deps.scopeAnchor.rT = "";
        deps.lastRoute = routeKey();
        deps.lastBoardRoute = boardScopeRoute();
      }
      state.connected = true;
      state.contextError = "";
    } catch (e) {
      if (!isCurrent()) return;
      state.contextError = errorText(e);
      state.context = null;
      state.projectRoot = null;
      if (unpromotedDraft) state.threadId = null;
      state.connected = false;
    }
    if (!isCurrent()) return;
    rt.contextLoading = false;
    syncThread();
    if (before !== state.projectRoot) resetProjectData();
    deps.emitPluginEvent("context", { context: state.context, connected: state.connected, projectRoot: state.projectRoot });
    deps.renderChrome();
    void deps.pollBoard();
    deps.positionConversationTools();
    if (state.open && rt.content) {
      if (!state.connected) rt.content.innerHTML = inlineError(state.contextError);
      else {
        deps.renderTab();
        await deps.loadTab(force);
      }
    }
  }

  function projectContextReady(): boolean {
    return Boolean(state.connected && !rt.contextLoading && state.projectRoot && state.context?.threadId && state.context?.projectRoot === state.projectRoot && routeKey() === deps.lastRoute && !deps.boardMismatch());
  }

  function projectWriteReady(scope = "project"): boolean {
    if (scope !== "project" || projectContextReady()) return true;
    toast(tr("请先确认当前项目，等待连接完成后重试", "Wait for the current project to connect and retry"), true);
    return false;
  }

  return {
    findRouter,
    ensureRouterSubscription,
    resolvePromotedDraftRoute,
    rawRouteHint,
    routeHint,
    routeKey,
    parseScopeParts,
    contextIdentityToken,
    resetScopeAnchor,
    boardScopeRoute,
    currentThreadId,
    syncThread,
    resetProjectData,
    checkRoute,
    refreshContext,
    projectContextReady,
    projectWriteReady,
  };
}
