(function mountT3Hud(window, document, history, popoutScope) {
  "use strict";
  const requestAnimationFrame = window.requestAnimationFrame?.bind(window) || globalThis.requestAnimationFrame;
  const cancelAnimationFrame = window.cancelAnimationFrame?.bind(window) || globalThis.cancelAnimationFrame;
  let getComputedStyle = window.getComputedStyle?.bind(window) || globalThis.getComputedStyle;
"use strict";
(() => {
  // src/renderer/ws-rpc.ts
  var releaseWsRpc;
  function disposeWsRpc() {
    releaseWsRpc?.();
  }
  function releaseV7(proto, claim, migratedSockets) {
    const descriptor = Object.getOwnPropertyDescriptor(proto, "removeEventListener");
    const remove = proto.removeEventListener;
    const observeDetach = function(...args) {
      if (args[0] === "message" && args[2] === true) {
        migratedSockets.push(this);
        args[2] = { capture: true };
      }
      remove.apply(this, args);
    };
    try {
      proto.removeEventListener = observeDetach;
      claim()();
    } finally {
      if (proto.removeEventListener === observeDetach) {
        if (descriptor) Object.defineProperty(proto, "removeEventListener", descriptor);
        else Reflect.deleteProperty(proto, "removeEventListener");
      }
    }
  }
  (function installT3HudWsRpc() {
    if (typeof popoutScope !== "undefined" && popoutScope) return;
    const winRec = window;
    const outgoingState = window.__t3HudWsRpcState || winRec.__t3HudWsRpc;
    if (outgoingState?.version === 8 && outgoingState.claim) {
      releaseWsRpc = outgoingState.claim();
      return;
    }
    let NativeWS = typeof outgoingState?.origWebSocket === "function" ? outgoingState.origWebSocket : window.WebSocket;
    while (typeof NativeWS === "function" && Object.prototype.hasOwnProperty.call(NativeWS, "__t3HudTracked")) {
      NativeWS = NativeWS.__t3HudOriginal || Object.getPrototypeOf(NativeWS);
    }
    if (typeof NativeWS !== "function" || typeof NativeWS.prototype?.send !== "function") return;
    const migratedSockets = [];
    const migratedByEnv = [];
    if (outgoingState?.sockets && typeof outgoingState.sockets[Symbol.iterator] === "function") {
      try {
        for (const s of outgoingState.sockets) if (s) migratedSockets.push(s);
      } catch {
      }
    }
    if (outgoingState?.byEnvironment) {
      try {
        const byEnv = outgoingState.byEnvironment;
        const entries = typeof byEnv.entries === "function" ? byEnv.entries() : Object.entries(byEnv);
        for (const [k, v] of entries) if (k && v) migratedByEnv.push([k, v]);
      } catch {
      }
    }
    if (outgoingState?.version === 7 && outgoingState.claim) {
      releaseV7(NativeWS.prototype, outgoingState.claim, migratedSockets);
    }
    const retired = outgoingState?.version === 7 && (window.__t3HudWsRpcState || winRec.__t3HudWsRpc) === outgoingState;
    const previousState = retired ? void 0 : window.__t3HudWsRpcState;
    const previousRpc = retired ? void 0 : window.__t3HudRemoteRpc;
    const previousInstalled = retired ? void 0 : window.__t3HudWsRpcInstalled;
    const previousAlias = outgoingState?.version === 7 && winRec.__t3HudWsRpc === outgoingState ? void 0 : winRec.__t3HudWsRpc;
    const legacyState = previousState || previousAlias;
    const restoreCtor = retired ? NativeWS : window.WebSocket;
    let originalSend = typeof outgoingState?.origSend === "function" ? outgoingState.origSend : NativeWS.prototype.send;
    while (typeof originalSend === "function" && Object.prototype.hasOwnProperty.call(originalSend, "__t3HudTrackedSend")) {
      const nextSend = originalSend.__t3HudOriginalSend;
      if (typeof nextSend !== "function" || nextSend === originalSend) break;
      originalSend = nextSend;
    }
    let stopped = false;
    const sockets = new Set();
    const detach = new WeakMap();
    const byEnvironment = new Map();
    const pending = new Map();
    const socketWaiters = new Set();
    const frameParts = new WeakMap();
    const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
    let sequence = 0;
    let discovery = null;
    function unwrap(exit) {
      const value = exit?.value;
      return value?._tag === "Success" && "value" in value ? value.value : value;
    }
    function failureMessage(node, depth = 0) {
      if (!node || depth > 5) return "RPC failure";
      if (typeof node === "string") return node.slice(0, 400);
      const rec = node;
      if (typeof rec.message === "string") return rec.message.slice(0, 400);
      for (const key of ["error", "cause", "failure", "reasons", "errors"]) {
        const child = rec[key];
        if (child) return failureMessage(Array.isArray(child) ? child[0] : child, depth + 1);
      }
      return "RPC failure";
    }
    function receive(socket, text) {
      if (stopped || pending.size === 0) {
        frameParts.delete(socket);
        return;
      }
      const previous = frameParts.get(socket) || "";
      if (text.charCodeAt(0) === 30) {
        const combined = previous + text.slice(1);
        if (combined.length <= 16 * 1024 * 1024) frameParts.set(socket, combined);
        else frameParts.delete(socket);
        return;
      }
      if (previous) {
        text = previous + text;
        frameParts.delete(socket);
      }
      let frames;
      try {
        const parsed = JSON.parse(text);
        frames = Array.isArray(parsed) ? parsed : [parsed];
      } catch {
        return;
      }
      for (const frame of frames) {
        if (frame?._tag !== "Exit") continue;
        const id = String(frame.requestId);
        const entry = pending.get(id);
        if (!entry || entry.socket !== socket) continue;
        pending.delete(id);
        clearTimeout(entry.timer);
        const exitObj = frame.exit;
        if (exitObj?._tag === "Success") {
          const value = unwrap(exitObj);
          const envObj = value?.environment;
          const environmentId = typeof envObj?.environmentId === "string" ? envObj.environmentId : "";
          if (entry.tag === "server.getConfig" && uuid.test(environmentId)) byEnvironment.set(environmentId, socket);
          entry.resolve({ ok: true, value });
        } else {
          entry.resolve({ ok: false, error: failureMessage(frame.exit) });
        }
      }
    }
    function track(socket) {
      if (stopped || !socket || detach.has(socket)) return;
      sockets.add(socket);
      const notify = () => {
        if (socket.readyState === 1) for (const fn of socketWaiters) fn();
      };
      socket.addEventListener("open", notify, { once: true });
      const close = () => {
        socket.removeEventListener("open", notify);
        socket.removeEventListener("message", message, { capture: true });
        socket.removeEventListener("close", close);
        sockets.delete(socket);
        frameParts.delete(socket);
        for (const [id, value] of byEnvironment) if (value === socket) byEnvironment.delete(id);
        for (const [id, entry] of pending) {
          if (entry.socket === socket) {
            pending.delete(id);
            clearTimeout(entry.timer);
            entry.resolve({ ok: false, error: "socket closed" });
          }
        }
      };
      let incoming = null;
      const message = (event) => {
        const data = event?.data;
        if (typeof data === "string" && !incoming) {
          receive(socket, data);
          return;
        }
        const queued = (incoming || Promise.resolve()).then(async () => {
          if (typeof data === "string") receive(socket, data);
          else if (typeof ArrayBuffer !== "undefined" && data instanceof ArrayBuffer) {
            receive(socket, new TextDecoder().decode(data));
          } else if (data && typeof data.arrayBuffer === "function") {
            receive(socket, new TextDecoder().decode(await data.arrayBuffer()));
          }
        }).catch(() => {
        });
        incoming = queued;
        void queued.then(() => {
          if (incoming === queued) incoming = null;
        });
      };
      detach.set(socket, close);
      socket.addEventListener("close", close, { once: true });
      socket.addEventListener("message", message, true);
      notify();
    }
    const trackedSend = function(...args) {
      if (stopped) return originalSend.apply(this, args);
      track(this);
      return originalSend.apply(this, args);
    };
    trackedSend.__t3HudTrackedSend = true;
    trackedSend.__t3HudOriginalSend = originalSend;
    NativeWS.prototype.send = trackedSend;
    const BaseWS = NativeWS;
    class T3HudTrackedWebSocket extends BaseWS {
      constructor(url, protocols) {
        super(url, protocols);
        track(this);
      }
    }
    T3HudTrackedWebSocket.__t3HudTracked = true;
    T3HudTrackedWebSocket.__t3HudOriginal = BaseWS;
    const trackedCtor = T3HudTrackedWebSocket;
    window.WebSocket = trackedCtor;
    function request(socket, tag, payload, timeoutMs) {
      return new Promise((resolve) => {
        const id = String(1e12 + Math.floor(Math.random() * 8e12) + ++sequence);
        const timer = setTimeout(() => {
          pending.delete(id);
          resolve({ ok: false, error: "RPC timeout" });
        }, timeoutMs);
        pending.set(id, { socket, tag, resolve, timer });
        try {
          socket.send(JSON.stringify({ _tag: "Request", id, tag, payload, headers: [] }));
        } catch (error) {
          pending.delete(id);
          clearTimeout(timer);
          const msg = error instanceof Error ? error.message : String(error);
          resolve({ ok: false, error: msg });
        }
      });
    }
    const remoteRpc = async (environmentId, tag, payload, timeoutMs = 4500) => {
      if (stopped) return { ok: false, error: "HUD disposed" };
      const env = String(environmentId || "");
      if (!uuid.test(env)) return { ok: false, error: "environment id missing or invalid" };
      if (previousRpc && legacyState && !byEnvironment.has(env)) {
        let oldEnvironments = [];
        let oldOpenSockets = 0;
        try {
          const old = legacyState.snapshot();
          oldEnvironments = old.environments || [];
          oldOpenSockets = old.openSockets || 0;
        } catch {
        }
        if (oldEnvironments.includes(env) || oldOpenSockets && !sockets.size) {
          const delegated = await previousRpc(env, tag, payload, timeoutMs);
          if (!(delegated && delegated.ok === false && delegated.error === "HUD disposed")) return delegated;
        }
      }
      let socket = byEnvironment.get(env);
      if (socket?.readyState === 1) return request(socket, tag, payload, timeoutMs);
      if (![...sockets].some((value) => value.readyState === 1)) {
        await new Promise((resolve) => {
          const finish = () => {
            clearTimeout(timer);
            socketWaiters.delete(finish);
            resolve();
          };
          const timer = setTimeout(finish, Math.min(timeoutMs, 1800));
          socketWaiters.add(finish);
        });
      }
      const open = [...sockets].filter((value) => value.readyState === 1);
      if (!open.length) return { ok: false, error: "waiting for an active T3 Connect WebSocket" };
      if (!discovery) {
        discovery = Promise.all(open.map((value) => request(value, "server.getConfig", {}, timeoutMs))).finally(() => {
          discovery = null;
        });
      }
      await discovery;
      socket = byEnvironment.get(env);
      if (socket?.readyState === 1) return request(socket, tag, payload, timeoutMs);
      return { ok: false, error: "requested environment is not connected" };
    };
    let owner = 0;
    function claim() {
      const ticket = ++owner;
      return () => {
        if (ticket !== owner || stopped) return;
        stopped = true;
        for (const socket of Array.from(sockets)) detach.get(socket)?.();
        for (const finish of socketWaiters) finish();
        if (window.WebSocket === trackedCtor) window.WebSocket = restoreCtor;
        if (BaseWS.prototype.send === trackedSend) BaseWS.prototype.send = originalSend;
        if (window.__t3HudRemoteRpc === remoteRpc) {
          if (previousRpc) window.__t3HudRemoteRpc = previousRpc;
          else delete winRec.__t3HudRemoteRpc;
        }
        if (window.__t3HudWsRpcState === state) {
          if (previousState) window.__t3HudWsRpcState = previousState;
          else delete winRec.__t3HudWsRpcState;
          if (previousInstalled !== void 0) window.__t3HudWsRpcInstalled = previousInstalled;
          else delete winRec.__t3HudWsRpcInstalled;
        }
        if (winRec.__t3HudWsRpc === state) {
          if (previousAlias !== void 0) winRec.__t3HudWsRpc = previousAlias;
          else delete winRec.__t3HudWsRpc;
        }
      };
    }
    const state = {
      version: 8,
      claim,
      origWebSocket: BaseWS,
      origSend: originalSend,
      sockets,
      byEnvironment,
      snapshot: () => ({
        version: 8,
        openSockets: Math.max(legacyState?.snapshot?.().openSockets || 0, [...sockets].filter((value) => value.readyState === 1).length),
        environments: [...new Set([...legacyState?.snapshot?.().environments || [], ...byEnvironment.keys()])]
      })
    };
    window.__t3HudRemoteRpc = remoteRpc;
    window.__t3HudWsRpcInstalled = true;
    window.__t3HudWsRpcState = state;
    winRec.__t3HudWsRpc = state;
    releaseWsRpc = claim();
    for (const s of migratedSockets) {
      if (s.readyState !== 3) track(s);
    }
    for (const [envId, s] of migratedByEnv) {
      if (!uuid.test(envId) || s.readyState === 3) continue;
      track(s);
      byEnvironment.set(envId, s);
    }
  })();
  var previousDrawers;
  if (typeof window.__t3HudCleanup === "function") {
    try {
      const snapshots = window.__t3HudCleanup();
      if (snapshots instanceof WeakMap) previousDrawers = snapshots;
    } catch {
    }
  }
  if (!popoutScope && !document.getElementById("root")) return;
  var disposed = false;
  var hudInstanceId = `hud-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  window.__t3HudActiveInstanceId = hudInstanceId;
  var isActiveHudInstance = () => !disposed && (!window.__t3HudActiveInstanceId || window.__t3HudActiveInstanceId === hudInstanceId);
  window.__t3HudInitialized = true;

  // src/renderer/forward.ts

  // src/renderer/router-hint.ts
  var cachedRouter = null;
  var unsubscribeRouter = null;
  function getRouterPathname(router) {
    try {
      const p = router?.state?.location?.pathname;
      if (typeof p === "string" && p) return p;
    } catch {
    }
    return null;
  }
  function findTanStackRouter() {
    if (typeof popoutScope !== "undefined" && popoutScope) return popoutScope.router;
    try {
      if (window.__TSR_ROUTER__) {
        cachedRouter = window.__TSR_ROUTER__;
        return cachedRouter;
      }
    } catch {
    }
    if (cachedRouter) return cachedRouter;
    try {
      const rootEl = document.getElementById("root");
      if (!rootEl) return null;
      const fk = Object.keys(rootEl).find(
        (k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber")
      );
      if (!fk) return null;
      const entry = rootEl[fk];
      const stack = [entry?.stateNode?.current || entry];
      const seen = new Set();
      let visited = 0;
      while (stack.length && visited < 400) {
        const f = stack.pop();
        if (!f || seen.has(f)) continue;
        seen.add(f);
        visited++;
        const p = f.memoizedProps;
        if (p && p.router && typeof p.router === "object") {
          cachedRouter = p.router;
          return cachedRouter;
        }
        if (f.child && !p?.popout?.threadRef) stack.push(f.child);
        if (f.sibling) stack.push(f.sibling);
      }
    } catch {
    }
    return cachedRouter;
  }
  function ensureRouterSubscription() {
    if (unsubscribeRouter) return;
    try {
      const r = findTanStackRouter();
      if (!r || typeof r.subscribe !== "function") return;
      let unsub = null;
      try {
        unsub = r.subscribe("onResolved", onRouteMaybeChanged);
      } catch {
        try {
          unsub = r.subscribe(onRouteMaybeChanged);
        } catch {
        }
      }
      if (typeof unsub === "function") unsubscribeRouter = unsub;
      else if (unsub && typeof unsub.unsubscribe === "function") {
        const fn = unsub.unsubscribe.bind(unsub);
        unsubscribeRouter = () => fn();
      }
    } catch {
    }
  }
  function resolvePromotedDraftRoute(rawRoute) {
    if (rawRoute === "__NEW__" || rawRoute === "__ROUTE_invalid__") return rawRoute;
    const norm = String(rawRoute || "").startsWith("/") ? String(rawRoute) : "/" + String(rawRoute || "");
    const match = norm.match(/^\/(?:_t3_env_\/([^/?#]+)\/)?draft(?:\/([^/?#]*))?(?:[/?#]|$)/i);
    if (!match) return rawRoute;
    let envFromPath = match[1];
    let draftId = match[2] || "";
    try {
      if (envFromPath) envFromPath = decodeURIComponent(envFromPath);
      draftId = decodeURIComponent(draftId);
    } catch {
      return "__ROUTE_invalid__";
    }
    if (!draftId) return "__NEW__";
    const hasControlChars = (id) => {
      for (let i = 0; i < id.length; i++) {
        const code = id.charCodeAt(i);
        if (code <= 31 || code === 127) return true;
      }
      return false;
    };
    const routeFor = (ref) => {
      const rec = ref && typeof ref === "object" ? ref : null;
      const tid = rec?.threadId;
      const env = rec?.environmentId == null || rec.environmentId === "" ? envFromPath : rec.environmentId;
      const validId = (id) => typeof id === "string" && id.trim().length > 0 && !hasControlChars(id) && id !== "." && id !== "..";
      if (!validId(tid) || env != null && env !== "" && !validId(env)) return null;
      return env ? `/_t3_env_/${encodeURIComponent(env)}/${encodeURIComponent(tid)}` : `/${encodeURIComponent(tid)}`;
    };
    const routeFromState = (raw) => {
      const p = raw && typeof raw === "object" ? raw : null;
      if (p?.draftId !== draftId || p.isServerThread !== true) return null;
      let active = p.activeThreadKey;
      const pThread = p.thread && typeof p.thread === "object" ? p.thread : null;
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
      const parsed = JSON.parse(localStorage.getItem("t3code:composer-drafts:v1") || "null");
      const state = parsed?.state || parsed;
      const promotedRedirects = state?.promotedDraftRedirects;
      const draftsMap = state?.drafts;
      const draftThreadsMap = state?.draftThreadsByThreadKey;
      const route = routeFor(promotedRedirects?.[draftId]) || routeFor(draftsMap?.[draftId]?.promotedTo) || routeFor(draftThreadsMap?.[draftId]?.promotedTo);
      if (route) return route;
    } catch {
    }
    try {
      const rootEl = getHudReactRoot();
      const key = rootEl && Object.keys(rootEl).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
      let entry = key && rootEl ? rootEl[key] : null;
      const ancestors = new Set();
      while (entry?.return && !entry.stateNode?.current && ancestors.size < 400 && !ancestors.has(entry)) {
        ancestors.add(entry);
        entry = entry.return;
      }
      if (entry?.return && !entry.stateNode?.current) return "__NEW__";
      const committed = entry?.stateNode?.current || entry?.current || entry;
      const stack = committed ? [committed] : [];
      const seen = new Set();
      while (stack.length && seen.size < 400) {
        const f = stack.pop();
        if (!f || seen.has(f)) continue;
        seen.add(f);
        if (f.memoizedProps?.popout?.threadRef) {
          if (f.sibling) stack.push(f.sibling);
          continue;
        }
        const route = routeFromState(f.memoizedProps) || routeFromState(f.pendingProps);
        if (route) return route;
        let hook = f.memoizedState;
        const hooks = new Set();
        while (hook && typeof hook === "object" && !hooks.has(hook) && hooks.size < 100) {
          hooks.add(hook);
          const hookRoute = routeFromState(hook) || routeFromState(hook.memoizedState);
          if (hookRoute) return hookRoute;
          hook = hook.next;
        }
        if (f.sibling) stack.push(f.sibling);
        if (f.child) stack.push(f.child);
      }
    } catch {
    }
    return "__NEW__";
  }
  function getRouteHint() {
    try {
      const rp = getRouterPathname(findTanStackRouter());
      if (typeof rp === "string" && rp) return rp === "/" ? "__NEW__" : resolvePromotedDraftRoute(rp);
    } catch {
    }
    const hash = window.location.hash || "";
    if (hash.startsWith("#/") || hash.length > 1) {
      return resolvePromotedDraftRoute(hash.slice(1));
    }
    return resolvePromotedDraftRoute(window.location.pathname || "/");
  }
  function toEpochMs(v) {
    if (v == null || v === "") return null;
    if (typeof v === "number") return v;
    if (typeof v === "object" && typeof v.epochMilliseconds === "number") {
      return v.epochMilliseconds;
    }
    if (typeof v === "string") {
      const m = v.match(/\(([^)]+)\)/);
      const parsed = Date.parse(m && m[1] ? m[1] : v);
      return Number.isFinite(parsed) ? parsed : null;
    }
    return null;
  }
  function extractLastThreadIdFromHint(rawHint) {
    const clean = String(rawHint || "").split(/[?#]/, 1)[0] || "";
    if (clean === "__NEW__" || clean === "__ROUTE_invalid__" || /^\/?(?:_t3_env_\/[^/]+\/)?draft(?:\/|$)/i.test(clean) || /^\/?new\/?$/i.test(clean)) return "__NEW__";
    if (!clean) return null;
    const parts = clean.split("/").filter(Boolean);
    const first = parts[0] || "";
    if (first === "_t3_env_" && parts.length === 3 || parts.length === 2 && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(first)) {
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

  // src/renderer/projection.ts
  function buildProjectionPayload(p, stEnvId, uhProps) {
    const thread = p.thread && typeof p.thread === "object" ? p.thread : null;
    const modelSel = thread?.modelSelection && typeof thread.modelSelection === "object" ? thread.modelSelection : null;
    const ctxList = Array.isArray(p.providerThreads) ? p.providerThreads : [];
    const activeDriver = String(modelSel?.provider || modelSel?.instanceId || thread?.providerInstanceId || "");
    const normalizeProjDriver = (driver, providerOrInstance) => {
      const d = String(driver || "").trim();
      const pId = String(providerOrInstance || "").trim();
      if (d === "acpRegistry" && pId.startsWith("acpRegistry_")) return pId;
      return d || pId;
    };
    const driversMatch = (a, b) => {
      const la = String(a || "").trim().toLowerCase();
      const lb = String(b || "").trim().toLowerCase();
      if (!la || !lb) return false;
      if (la === lb) return true;
      return la === "acpregistry" && lb.startsWith("acpregistry_") || lb === "acpregistry" && la.startsWith("acpregistry_");
    };
    const activeId = thread?.activeProviderThreadId;
    const owner = activeId ? ctxList.find((pt) => pt?.id === activeId) : void 0;
    const threadDriver = (pt) => normalizeProjDriver(pt?.driver || pt?.providerThreadRef?.driver, pt?.providerInstanceId || pt?.provider);
    const validCount = (value) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
    const contextStamp = (value) => {
      const ms = toEpochMs(value);
      return Number.isFinite(ms) ? ms : null;
    };
    let contextUsage = null;
    for (const pt of ctxList) {
      if (!pt || activeId && pt.id !== activeId) continue;
      const usage = pt.contextUsage;
      if (usage && validCount(usage.usedTokens) && (!activeDriver || driversMatch(threadDriver(pt), activeDriver))) contextUsage = usage;
    }
    const isRunningStatus = (st) => st === "running" || st === "starting" || st === "in_progress";
    const isActiveTurnStatus = (st) => st === "running" || st === "pending" || st === "starting" || st === "in_progress";
    const providerSessions = Array.isArray(p.providerSessions) ? p.providerSessions : [];
    const providerTurns = Array.isArray(p.providerTurns) ? p.providerTurns : [];
    const runs = Array.isArray(p.runs) ? p.runs : [];
    const sessionDriverOf = (s) => normalizeProjDriver(s?.driver, s?.providerInstanceId || s?.provider);
    const linkedSessionDriverOf = (pt) => {
      const sid = pt?.providerSessionId ?? pt?.sessionId ?? null;
      if (sid == null || String(sid) === "") return "";
      const sess = providerSessions.find((s) => String(s?.id ?? s?.providerSessionId ?? "") === String(sid));
      return sess ? sessionDriverOf(sess) : "";
    };
    const turnDriverOf = (pt) => {
      const nativeTurnRef = pt?.nativeTurnRef;
      return normalizeProjDriver(nativeTurnRef?.driver || pt?.driver, pt?.providerInstanceId || pt?.provider || linkedSessionDriverOf(pt));
    };
    const itemDriverOf = (it) => {
      const drivers = new Set();
      const add = (v) => {
        if (v != null && String(v).trim() !== "") drivers.add(String(v).trim());
      };
      const ntr = it?.nativeTurnRef;
      const nir = it?.nativeItemRef;
      const pay = it?.payload;
      const payNtr = pay?.nativeTurnRef;
      const payNir = pay?.nativeItemRef;
      add(ntr?.driver);
      add(nir?.driver);
      add(payNtr?.driver);
      add(payNir?.driver);
      add(it?.driver);
      add(it?.provider);
      add(pay?.driver);
      add(pay?.provider);
      if (drivers.size === 0) return "";
      if (drivers.size > 1) return "__conflicting_driver__";
      return [...drivers][0] || "";
    };
    const recordStampMs = (rec) => {
      for (const v of [rec?.updatedAt, rec?.completedAt, rec?.completedMs, rec?.startedAt, rec?.startedMs, rec?.createdAt]) {
        const ms = toEpochMs(v);
        if (ms != null) return ms;
      }
      return null;
    };
    const pickLatestRecord = (list, filterFn) => {
      let best = null;
      let bestMs = null;
      for (const item of list) {
        if (!item || filterFn && !filterFn(item)) continue;
        const ms = recordStampMs(item);
        if (!best || ms != null && (bestMs == null || ms >= bestMs) || ms == null && bestMs == null) {
          best = item;
          if (ms != null) bestMs = ms;
        }
      }
      return best;
    };
    const latestDriverSession = activeDriver ? pickLatestRecord(providerSessions, (s) => driversMatch(sessionDriverOf(s), activeDriver)) : pickLatestRecord(providerSessions, Boolean);
    const latestDriverTurn = activeDriver ? pickLatestRecord(providerTurns, (pt) => driversMatch(turnDriverOf(pt), activeDriver)) : pickLatestRecord(providerTurns, Boolean);
    const latestSessionRunning = (() => {
      if (!latestDriverSession || !isRunningStatus(String(latestDriverSession.status || ""))) return false;
      if (latestDriverTurn && !isActiveTurnStatus(String(latestDriverTurn.status || ""))) {
        const sMs = recordStampMs(latestDriverSession);
        const tDoneMs = toEpochMs(latestDriverTurn.completedAt ?? latestDriverTurn.completedMs) ?? recordStampMs(latestDriverTurn);
        if (sMs != null && tDoneMs != null && tDoneMs >= sMs) return false;
      }
      return true;
    })();
    const hasActiveDriverTurn = Boolean(activeDriver) && Boolean(latestDriverTurn && isActiveTurnStatus(String(latestDriverTurn.status || "")));
    const hasActiveDriverWork = Boolean(activeDriver) && (latestSessionRunning || hasActiveDriverTurn);
    const resolveRunDriver = (run) => {
      const ntr = run?.nativeTurnRef;
      let rDrv = String(run?.driver || run?.provider || run?.providerInstanceId || ntr?.driver || "").trim();
      if (!rDrv) {
        const rTurnId = run?.providerTurnId ?? run?.turnId ?? run?.id ?? null;
        if (rTurnId != null && String(rTurnId) !== "") {
          const linked = providerTurns.find((pt) => String(pt?.id ?? pt?.providerTurnId ?? "") === String(rTurnId));
          if (linked) rDrv = turnDriverOf(linked);
        }
      }
      return rDrv;
    };
    const latestRelevantRun = activeDriver ? pickLatestRecord(runs, (r) => {
      const d = resolveRunDriver(r);
      return d ? driversMatch(d, activeDriver) : hasActiveDriverWork;
    }) : pickLatestRecord(runs, Boolean);
    const latestRunRunning = Boolean(latestRelevantRun && isRunningStatus(String(latestRelevantRun.status || "")));
    const CONTENT_EXCLUDE = new Set(["root_turn", "assistant_message", "reasoning", "user_message", "checkpoint", "notification"]);
    const matchTid = (a, b) => {
      if (!a || !b) return false;
      if (a === b) return true;
      const full = (v) => {
        let cur = String(v || "");
        for (let k = 0; k < 4; k++) {
          try {
            const nxt = decodeURIComponent(cur);
            if (nxt === cur) break;
            cur = nxt;
          } catch {
            break;
          }
        }
        return cur;
      };
      return full(a) === full(b);
    };
    const itemKind = (it) => String(it?.kind ?? it?.type ?? "");
    const itemTurnId = (it) => it?.providerTurnId ?? it?.turnId ?? it?.providerTurn?.id ?? null;
    const itemStartedMs = (it) => toEpochMs(it?.startedAt ?? it?.startedMs);
    const itemCompletedMs = (it) => toEpochMs(it?.completedAt ?? it?.completedMs);
    const weightTextTokens = (raw) => {
      if (!raw) return 0;
      const str = typeof raw === "string" ? raw : JSON.stringify(raw);
      let cjk = 0;
      let ascii = 0;
      let other = 0;
      for (let i = 0; i < str.length; i++) {
        const cp = str.charCodeAt(i);
        if (cp >= 19968 && cp <= 40959) cjk++;
        else if (cp <= 127) ascii++;
        else other++;
      }
      return Math.round(cjk * 0.88 + ascii * 0.33 + other * 0.75);
    };
    const sampledAtMs = Number.isFinite(p?.sampledAtMs) ? p.sampledAtMs : Date.now();
    const threadRunning = latestRunRunning || latestSessionRunning || hasActiveDriverTurn;
    const toolObservedEnd = (it, turn) => {
      const completedMs = itemCompletedMs(it);
      if (completedMs != null) return completedMs;
      const status = String(it.status || "").toLowerCase();
      if (status && !["running", "pending", "in_progress", "starting"].includes(status)) return null;
      const turnStatus = String(turn?.status || "");
      if (turn && (toEpochMs(turn.completedAt ?? turn.completedMs) != null || ["completed", "cancelled", "canceled", "failed", "error", "interrupted"].includes(turnStatus))) {
        return null;
      }
      const running = turn ? ["running", "pending", "starting", "in_progress"].includes(turnStatus) || threadRunning : threadRunning;
      const s = itemStartedMs(it);
      if (!running || s == null) return null;
      const updated = toEpochMs(it.updatedAt);
      const obsMs = updated != null && updated > s ? Math.max(sampledAtMs, updated) : sampledAtMs;
      return obsMs > s && obsMs - s < 6e5 ? obsMs : null;
    };
    const rawItems = Array.isArray(p.turnItems) && p.turnItems || Array.isArray(p.items) && p.items || null;
    const rolledBack = new Set(runs.filter((r) => r?.status === "rolled_back" && r.id != null).map((r) => r.id));
    const attempts = Array.isArray(p.attempts) ? p.attempts : [];
    const discarded = new Set(attempts.filter((a) => a?.id != null && rolledBack.has(a.runId)).map((a) => a.id));
    const ownerDriver = threadDriver(owner);
    let latestUsage = null;
    let contextUpdatedMs = null;
    let discardedMs = null;
    let contextCleared = false;
    let siblingPrompt = false;
    for (const turn of providerTurns) {
      if (!turn || turn.threadId && !matchTid(String(turn.threadId), String(thread?.id || ""))) continue;
      if (activeId && turn.providerThreadId !== activeId) {
        if (turn.providerThreadId && turn.turnTokenUsage) siblingPrompt = true;
        continue;
      }
      const driver = turnDriverOf(turn) || ownerDriver;
      if (activeDriver && (driver ? !driversMatch(driver, activeDriver) : !activeId)) continue;
      const usage = turn.tokenUsage;
      const stamp = contextStamp(usage?.updatedAt);
      if (discarded.has(turn.runAttemptId)) {
        contextCleared = true;
        if (stamp != null) discardedMs = Math.max(discardedMs ?? -Infinity, stamp);
        continue;
      }
      if (usage && stamp != null && stamp >= (contextUpdatedMs ?? -Infinity) && validCount(usage.usedTokens)) {
        latestUsage = usage;
        contextUpdatedMs = stamp;
      }
    }
    if (latestUsage || contextCleared) contextUsage = latestUsage;
    else if (contextUsage) contextUpdatedMs = contextStamp(contextUsage.updatedAt ?? owner?.updatedAt);
    const contextMax = contextUsage?.maxTokens;
    for (const item of rawItems || []) {
      if (item?.type !== "compaction" || item.status !== "completed" || rolledBack.has(item.runId) || discarded.has(item.runAttemptId) || item.threadId && !matchTid(String(item.threadId), String(thread?.id || "")) || activeId && item.providerThreadId && item.providerThreadId !== activeId) continue;
      const driver = itemDriverOf(item);
      if (driver && activeDriver && !driversMatch(driver, activeDriver)) continue;
      const stamp = contextStamp(item.completedAt ?? item.updatedAt);
      if (stamp == null || stamp <= (contextUpdatedMs ?? -Infinity)) continue;
      contextUpdatedMs = stamp;
      contextUsage = validCount(item.afterTokenCount) ? { usedTokens: item.afterTokenCount, maxTokens: contextMax } : null;
      contextCleared = !contextUsage;
    }
    const nodeItems = rawItems || (Array.isArray(p.nodes) ? p.nodes : []);
    const toolIntervals = [];
    for (const n of nodeItems) {
      if (!n) continue;
      if (n.threadId != null && !matchTid(String(n.threadId), String(thread?.id || ""))) continue;
      const nTurnId = itemTurnId(n);
      if (nTurnId == null || String(nTurnId) === "") continue;
      const itemDriver = itemDriverOf(n);
      if (itemDriver === "__conflicting_driver__") continue;
      if (itemDriver && activeDriver && itemDriver !== activeDriver) continue;
      if (!CONTENT_EXCLUDE.has(itemKind(n))) {
        const owner2 = providerTurns.find((pt) => String(pt?.id ?? pt?.providerTurnId ?? "") === String(nTurnId));
        if (!owner2) continue;
        const ownerDriver2 = turnDriverOf(owner2);
        if (ownerDriver2 && activeDriver && ownerDriver2 !== activeDriver) continue;
        if (!ownerDriver2 && activeDriver && modelSel?.provider) continue;
        if (itemDriver && ownerDriver2 && itemDriver !== ownerDriver2) continue;
        const s = itemStartedMs(n);
        const e = toolObservedEnd(n, owner2);
        const ownerId = String(owner2?.id ?? owner2?.providerTurnId ?? nTurnId);
        if (s != null && e != null && e > s) toolIntervals.push([s, e, ownerId, ownerDriver2 || itemDriver || null]);
      }
    }
    const turns = providerTurns.map((pt) => {
      const ptId = pt?.id ?? pt?.providerTurnId ?? null;
      const turnId = ptId == null ? null : String(ptId);
      const startedMs = toEpochMs(pt?.startedAt ?? pt?.startedMs);
      const resolvedTurnDriver = turnDriverOf(pt);
      const driver = resolvedTurnDriver || (!modelSel?.provider && !modelSel?.instanceId ? activeDriver || null : null);
      const effectiveItemGuardDriver = driver || activeDriver || null;
      let streamDecode = null;
      if (turnId) {
        let lastToolEndMs = -Infinity;
        let toolsInTurn = 0;
        let asstCount = 0;
        const assts = [];
        const pTid = String(thread?.id || "");
        for (const it of nodeItems) {
          if (!it) continue;
          if (pTid && it.threadId != null && !matchTid(String(it.threadId), pTid)) continue;
          const itTurnId = itemTurnId(it);
          if (itTurnId == null || String(itTurnId) !== turnId) continue;
          const itDriver = itemDriverOf(it);
          if (itDriver === "__conflicting_driver__") continue;
          if (itDriver && effectiveItemGuardDriver && itDriver !== effectiveItemGuardDriver) continue;
          const k = itemKind(it);
          if (k === "assistant_message") {
            asstCount++;
            const s = itemStartedMs(it);
            const e = itemCompletedMs(it);
            if (s != null && e != null) assts.push({ s, e, it });
          } else if (!CONTENT_EXCLUDE.has(k)) {
            toolsInTurn++;
            const e = toolObservedEnd(it, pt);
            if (e != null && e > lastToolEndMs) lastToolEndMs = e;
          }
        }
        if (assts.length) {
          const floor = lastToolEndMs === -Infinity ? -Infinity : lastToolEndMs - 50;
          const cands = assts.filter((a) => a.s >= floor && a.e > a.s + 180);
          if (cands.length) {
            cands.sort((a, b) => a.e - b.e || a.s - b.s);
            const last = cands[cands.length - 1];
            const streamSec = (last.e - last.s) / 1e3;
            if (streamSec >= 0.18) {
              let visFraction = null;
              const turnHasText = assts.some((a) => a.it?.text != null);
              if (turnHasText) {
                const lastWeight = weightTextTokens(last.it?.text);
                let allWeight = 0;
                for (const a of assts) allWeight += weightTextTokens(a.it?.text);
                let toolArgWeight = 0;
                for (const it of nodeItems) {
                  if (!it) continue;
                  if (pTid && it.threadId != null && !matchTid(String(it.threadId), pTid)) continue;
                  const itTurnId = itemTurnId(it);
                  if (itTurnId == null || String(itTurnId) !== turnId) continue;
                  const itDriver = itemDriverOf(it);
                  if (itDriver === "__conflicting_driver__") continue;
                  if (itDriver && effectiveItemGuardDriver && itDriver !== effectiveItemGuardDriver) continue;
                  if (!CONTENT_EXCLUDE.has(itemKind(it)) && itemKind(it) !== "assistant_message") {
                    toolArgWeight += weightTextTokens(it.input || it.pattern || it.arguments || "") + 18;
                  }
                }
                if (toolsInTurn === 0) visFraction = 1;
                else if (allWeight + toolArgWeight > 0) visFraction = lastWeight / (allWeight + toolArgWeight);
              } else if (toolsInTurn === 0 && asstCount === 1) {
                visFraction = 1;
              }
              streamDecode = { streamSec, visFraction };
            }
          }
        }
      }
      let lastItemMs = null;
      let itemOutput = 0;
      const waits = [];
      for (const it of nodeItems) {
        if (!it || !turnId || String(itemTurnId(it) ?? "") !== turnId) continue;
        if (it.threadId != null && !matchTid(String(it.threadId), String(thread?.id || ""))) continue;
        const itemDriver = itemDriverOf(it);
        if (itemDriver === "__conflicting_driver__") continue;
        if (itemDriver && effectiveItemGuardDriver && itemDriver !== effectiveItemGuardDriver) continue;
        const itemStart = itemStartedMs(it);
        if (startedMs != null && itemStart != null && itemStart < startedMs) continue;
        const stamps = [itemCompletedMs(it), toEpochMs(it.updatedAt), itemStart].filter((v) => Number.isFinite(v));
        const itUsage = it.usage;
        const explicit = Number(it.outputTokens ?? itUsage?.outputTokens ?? it.tokenCount);
        const contentOutput = explicit > 0 ? explicit : weightTextTokens(it.text || it.content || it.delta || "") || Math.max(0, Number(it.charCount) || 0) * 0.28;
        if (toEpochMs(pt?.completedAt ?? pt?.completedMs) == null && itemCompletedMs(it) == null && (contentOutput > 0 || ["running", "in_progress", "starting"].includes(String(it.status || "")) || itemStart != null)) {
          const observed = toEpochMs(it.updatedAt) ?? sampledAtMs;
          if (itemStart == null || observed >= itemStart) stamps.push(observed);
        }
        if (stamps.length) lastItemMs = Math.max(lastItemMs ?? -Infinity, ...stamps);
        if (itemKind(it) === "assistant_message" || itemKind(it) === "reasoning") {
          itemOutput += contentOutput;
        } else if (!CONTENT_EXCLUDE.has(itemKind(it))) {
          const end = toolObservedEnd(it, pt);
          if (itemStart != null && end != null && end > itemStart) waits.push([itemStart, end]);
        }
      }
      let itemEstimateTps = null;
      const turnUsage = pt?.turnTokenUsage;
      const output = Number(turnUsage?.outputTokens) > 0 ? Number(turnUsage?.outputTokens) : itemOutput;
      if (startedMs != null && Number.isFinite(startedMs) && lastItemMs != null && lastItemMs > startedMs + 50 && output > 0) {
        let cursor = startedMs;
        let waitMs = 0;
        for (const [start, end] of waits.sort((a, b) => a[0] - b[0])) {
          const left = Math.max(startedMs, cursor, start);
          const right = Math.min(lastItemMs, end);
          if (right > left) waitMs += right - left;
          cursor = Math.max(cursor, right);
        }
        const netSec = (lastItemMs - startedMs - waitMs) / 1e3;
        const rate = output / netSec;
        if (netSec > 0.05 && Number.isFinite(rate) && rate > 0 && rate <= 1500) itemEstimateTps = Math.round(rate * 10) / 10;
      }
      const nativeTurnRef = pt?.nativeTurnRef;
      return {
        id: turnId,
        providerTurnId: pt?.providerTurnId != null && String(pt.providerTurnId) !== "" ? String(pt.providerTurnId) : null,
        nativeTurnId: nativeTurnRef?.nativeId != null && String(nativeTurnRef.nativeId) !== "" ? String(nativeTurnRef.nativeId) : null,
        status: typeof pt?.status === "string" ? pt.status : null,
        driver,
        startedMs,
        lastItemMs,
        itemEstimateTps,
        itemOutputTokens: itemOutput,
        completedMs: toEpochMs(pt?.completedAt),
        usage: turnUsage || null,
        streamDecode
      };
    });
    const rawSubagents = Array.isArray(p.subagents) ? p.subagents : [];
    const subagentField = (...values) => values.find((v) => typeof v === "string" && v.trim() !== "");
    const subagents = rawSubagents.map((s) => {
      const rawSubRunId = s?.runId ?? s?.run_id ?? null;
      const selection = s?.modelSelection;
      const childThreadId = s?.childThreadId ?? s?.child_thread_id ?? s?.threadId;
      return {
        childThreadId: typeof childThreadId === "string" ? childThreadId : null,
        driver: subagentField(s?.driver, selection?.driver),
        provider: subagentField(s?.provider, selection?.provider),
        providerInstanceId: subagentField(s?.providerInstanceId, s?.instanceId, selection?.providerInstanceId, selection?.instanceId),
        model: subagentField(s?.model, s?.modelId, s?.selectedModel, selection?.model),
        runId: rawSubRunId != null && String(rawSubRunId).trim() !== "" ? String(rawSubRunId).trim() : null,
        status: typeof s?.status === "string" ? s.status : null,
        startedAt: s?.startedAt ?? s?.started_at ?? null,
        completedAt: s?.completedAt ?? s?.completed_at ?? null
      };
    });
    const rawMessages = Array.isArray(p.messages) && p.messages.length ? p.messages : Array.isArray(thread?.messages) ? thread.messages : [];
    const humanMsgs = [];
    for (const m of rawMessages) {
      if (!m || typeof m !== "object") continue;
      const pay = m.payload;
      const role = String(m.role ?? pay?.role ?? "").trim().toLowerCase();
      if (role !== "user") continue;
      const createdBy = m.createdBy ?? pay?.createdBy ?? null;
      if (createdBy === "agent") continue;
      const delegatedCompletion = m.delegatedCompletion ?? pay?.delegatedCompletion;
      if (delegatedCompletion != null && delegatedCompletion !== false) continue;
      const hasCreatedBy = createdBy != null && String(createdBy).trim() !== "";
      if (!hasCreatedBy) {
        const rawText = typeof m.text === "string" ? m.text : typeof pay?.text === "string" ? pay.text : typeof m.content === "string" ? m.content : "";
        if (rawText.trimStart().startsWith("Delegated task ")) continue;
      }
      const createdMs = toEpochMs(m.createdAt ?? m.created_at ?? m.timestamp ?? pay?.createdAt ?? pay?.created_at);
      if (createdMs == null || !Number.isFinite(createdMs)) continue;
      const rawRunId = m.runId ?? m.run_id ?? pay?.runId ?? pay?.run_id ?? null;
      const runId = rawRunId != null && String(rawRunId).trim() !== "" ? String(rawRunId).trim() : null;
      humanMsgs.push({ createdMs, runId });
    }
    let taskStartedAtMs = null;
    let taskRunId = null;
    if (humanMsgs.length > 0) {
      humanMsgs.sort((a, b) => b.createdMs - a.createdMs);
      const latestHuman = humanMsgs[0];
      taskRunId = latestHuman.runId || null;
      if (latestHuman.runId) {
        let earliest = latestHuman.createdMs;
        for (const hm of humanMsgs) {
          if (hm.runId === latestHuman.runId && hm.createdMs < earliest) earliest = hm.createdMs;
        }
        taskStartedAtMs = earliest;
      } else {
        taskStartedAtMs = latestHuman.createdMs;
      }
    }
    let activeSubagentCount = 0;
    for (const s of subagents) {
      const st = typeof s.status === "string" ? s.status.trim().toLowerCase() : "";
      const hasCompleted = s.completedAt != null && String(s.completedAt).trim() !== "";
      if (st !== "running" || hasCompleted) continue;
      if (taskRunId && s.runId && s.runId !== taskRunId) continue;
      if (taskStartedAtMs != null) {
        const sMs = toEpochMs(s.startedAt);
        if (sMs != null && sMs < taskStartedAtMs - 2e3) continue;
      }
      activeSubagentCount++;
    }
    const tid = String(thread?.id || "");
    const projectionEnv = stEnvId || thread?.environmentId;
    const uhMatches = Boolean(uhProps && (!tid || String(uhProps.threadId) === tid) && (!projectionEnv || uhProps.environmentId === projectionEnv));
    return {
      sampledAtMs,
      environmentId: String(projectionEnv || (uhMatches && uhProps ? uhProps.environmentId : "") || ""),
      threadId: tid || (uhMatches && uhProps ? String(uhProps.threadId || "") : ""),
      title: String(thread?.title || ""),
      provider: activeDriver,
      model: String(modelSel?.model || ""),
      branch: typeof thread?.branch === "string" ? thread.branch : null,
      repoPath: uhMatches && uhProps?.gitCwd || (typeof thread?.worktreePath === "string" ? thread.worktreePath : null),
      isServerThread: uhMatches && uhProps ? Boolean(uhProps.isServerThread) : true,
      isRunning: threadRunning,
      subagentCount: rawSubagents.length,
      subagents,
      activeSubagentCount,
      taskStartedAtMs,
      taskRunId,
      contextUsage,
      contextCleared: (contextCleared || siblingPrompt) && !contextUsage,
      // Even when an older turn survives, stale live data from the rewind must not win.
      contextUpdatedMs: discardedMs == null ? contextUpdatedMs : Math.max(contextUpdatedMs ?? -Infinity, discardedMs),
      toolIntervals,
      turns,
      gitCwd: uhMatches && uhProps?.gitCwd || (typeof thread?.worktreePath === "string" ? thread.worktreePath : null)
    };
  }
  function readFiberThreadProjection(expectedThreadId, inspect) {
    const route = (expectedThreadId || "").split(/[?#]/, 1)[0] || "";
    const parts = route.split("/").filter(Boolean);
    const scoped = parts[0] === "_t3_env_";
    if (scoped && parts.length !== 3) return null;
    const environment = extractEnvironmentIdFromRouteHint(route);
    if (scoped || environment) {
      try {
        if (!environment || decodeURIComponent(parts[scoped ? 1 : 0] || "") !== environment) return null;
      } catch {
        return null;
      }
    }
    const expected = extractLastThreadIdFromHint(environment && !scoped ? "/_t3_env_/" + parts.join("/") : route);
    if (expected === "__NEW__" || expected === "__ROUTE_invalid__") return null;
    if (expectedThreadId && !expected) return null;
    const fullyDecode = (v) => {
      let cur = String(v || "");
      for (let k = 0; k < 4; k++) {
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
    const safeDecodeOnce = (v) => {
      try {
        return decodeURIComponent(String(v || ""));
      } catch {
        return String(v || "");
      }
    };
    const sameThreadId = (a, b) => {
      const x = String(a || "");
      const y = String(b || "");
      if (x === y) return true;
      if (safeDecodeOnce(x) === safeDecodeOnce(y)) return true;
      return fullyDecode(x) === fullyDecode(y);
    };
    const fiberItemsOf = (st) => {
      const proj = st?.projection;
      if (Array.isArray(st?.turnItems) && st.turnItems.length) return st.turnItems;
      if (Array.isArray(proj?.turnItems) && proj.turnItems.length) return proj.turnItems;
      if (Array.isArray(st?.items) && st.items.length) return st.items;
      return null;
    };
    const withFiberItems = (proj, items) => {
      if (!items) return proj;
      if (proj && (proj.turnItems || proj.items)) return proj;
      const shallow = {};
      for (const k of Object.keys(proj || {})) shallow[k] = proj[k];
      shallow.turnItems = items;
      return shallow;
    };
    let uhProps = null;
    let matchedSt = null;
    let matchedItems = null;
    let fallbackSt = null;
    let fallbackItems = null;
    try {
      const rootEl = getHudReactRoot();
      if (!rootEl) return null;
      const fk = Object.keys(rootEl).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
      if (!fk) return null;
      const entry = rootEl[fk];
      const stack = [entry?.stateNode?.current || entry?.current || entry];
      const seen = new Set();
      let visited = 0;
      while (stack.length && visited < 2e4) {
        const f = stack.pop();
        if (!f || seen.has(f)) continue;
        seen.add(f);
        visited++;
        if (f.sibling) stack.push(f.sibling);
        const mp = f.memoizedProps;
        if (mp?.popout?.threadRef || mp?.["data-side-chat-pane"] != null) continue;
        if ((mp?.embedded || typeof mp?.isServerThread === "boolean") && (environment && mp.environmentId && mp.environmentId !== environment || mp.threadId && (expected || mp.embedded) && !sameThreadId(mp.threadId, expected))) continue;
        try {
          if (mp && typeof mp === "object" && "gitCwd" in mp && "isServerThread" in mp && (!environment || mp.environmentId === environment)) {
            const candTid = String(mp.threadId || "");
            if (!uhProps || expected && sameThreadId(candTid, expected)) {
              uhProps = {
                environmentId: mp.environmentId,
                threadId: mp.threadId,
                isServerThread: Boolean(mp.isServerThread),
                gitCwd: typeof mp.gitCwd === "string" ? mp.gitCwd : null,
                isGitRepo: Boolean(mp.isGitRepo),
                activeProjectName: typeof mp.activeProjectName === "string" ? mp.activeProjectName : null
              };
            }
          }
        } catch {
        }
        try {
          let h = f.memoizedState;
          let d = 0;
          while (h && d < 40) {
            const st = h.memoizedState;
            const proj = st?.projection;
            if (st && typeof st === "object" && proj && Array.isArray(proj.providerTurns)) {
              const pThread = proj.thread;
              const pid = String(pThread?.id || "");
              const env = st.environmentId ?? pThread?.environmentId ?? mp?.environmentId;
              const matchesEnv = !environment || env === environment && (pThread?.environmentId == null || pThread.environmentId === environment) && (mp?.environmentId == null || mp.environmentId === environment);
              if (!expected && !fallbackSt) {
                fallbackSt = st;
                fallbackItems = fiberItemsOf(st);
              }
              if (expected && matchesEnv && sameThreadId(pid, expected) && !matchedSt) {
                matchedSt = st;
                matchedItems = fiberItemsOf(st);
              }
            }
            h = h.next;
            d++;
          }
        } catch {
        }
        if (matchedSt && uhProps && (!expected || sameThreadId(String(uhProps.threadId || ""), expected))) break;
        if (f.child) stack.push(f.child);
      }
    } catch {
    }
    if (matchedSt) {
      const projection = withFiberItems(matchedSt.projection, matchedItems);
      if (inspect) {
        inspect(projection, matchedSt);
        return null;
      }
      return buildProjectionPayload(projection, environment || matchedSt.environmentId, uhProps);
    }
    if (!expectedThreadId && fallbackSt) {
      return buildProjectionPayload(withFiberItems(fallbackSt.projection, fallbackItems), fallbackSt.environmentId, uhProps);
    }
    if (uhProps && (!expected || sameThreadId(String(uhProps.threadId || ""), expected))) {
      return {
        environmentId: String(uhProps.environmentId || ""),
        threadId: String(uhProps.threadId || ""),
        title: "",
        provider: "",
        model: "",
        branch: null,
        repoPath: uhProps.gitCwd || null,
        isServerThread: Boolean(uhProps.isServerThread),
        isRunning: false,
        subagentCount: 0,
        contextUsage: null,
        contextCleared: false,
        contextUpdatedMs: null,
        toolIntervals: [],
        turns: [],
        gitCwd: uhProps.gitCwd || null
      };
    }
    return null;
  }
  async function fetchRemoteThreadProjection(environmentId, threadId) {
    if (!environmentId || !threadId || threadId === "__NEW__" || threadId.startsWith("__ROUTE_") || typeof window.__t3HudRemoteRpc !== "function") return null;
    try {
      const result = await window.__t3HudRemoteRpc(environmentId, "orchestration.getThreadProjection", { threadId }, 4500);
      const projection = result?.ok ? result.value : null;
      const thread = projection?.thread;
      if (!projection || thread?.id !== threadId || thread.environmentId != null && thread.environmentId !== environmentId || projection.environmentId != null && projection.environmentId !== environmentId) return null;
      return projection;
    } catch {
      return null;
    }
  }
  function getHudRemoteProject(request = {}) {
    const wantedEnv = typeof request.environmentId === "string" ? request.environmentId : "";
    const wantedThread = typeof request.threadId === "string" ? request.threadId : "";
    if (!wantedEnv || !wantedThread) return null;
    const routeHint = getRouteHint();
    const route = String(routeHint || "").split(/[?#]/, 1)[0] || "";
    const parts = route.split("/").filter(Boolean);
    let envPart = null;
    const first = parts[0] || "";
    if (first === "_t3_env_" && parts.length === 3) envPart = parts[1] || null;
    else if (parts.length === 2 && extractEnvironmentIdFromRouteHint(route)) envPart = first;
    if (!envPart) return null;
    let routeEnv;
    try {
      routeEnv = decodeURIComponent(envPart);
    } catch {
      return null;
    }
    const scopedRoute = parts.length === 2 ? "/_t3_env_/" + parts.join("/") : route;
    if (routeEnv !== wantedEnv || extractLastThreadIdFromHint(scopedRoute) !== wantedThread) return null;
    const hasControlChars = (s) => {
      for (let i = 0; i < s.length; i++) {
        const code = s.charCodeAt(i);
        if (code <= 31 || code === 127) return true;
      }
      return false;
    };
    try {
      const rootEl = getHudReactRoot();
      const key = rootEl && Object.keys(rootEl).find((name) => name.startsWith("__reactContainer") || name.startsWith("__reactFiber"));
      let entry = key && rootEl ? rootEl[key] : null;
      const ancestors = new Set();
      while (entry?.return && !entry.stateNode?.current && ancestors.size < 400 && !ancestors.has(entry)) {
        ancestors.add(entry);
        entry = entry.return;
      }
      if (entry?.return && !entry.stateNode?.current) return null;
      const committed = entry?.stateNode?.current || entry?.current || entry;
      const stack = committed ? [committed] : [];
      const seen = new Set();
      while (stack.length && seen.size < 2e4) {
        const fiber = stack.pop();
        if (!fiber || seen.has(fiber)) continue;
        seen.add(fiber);
        const props = fiber.memoizedProps;
        if (fiber.sibling) stack.push(fiber.sibling);
        if (props?.popout?.threadRef || props?.["data-side-chat-pane"] != null) continue;
        if ((props?.embedded || typeof props?.isServerThread === "boolean") && (props.environmentId && props.environmentId !== wantedEnv || props.threadId && props.threadId !== wantedThread)) continue;
        const cwd = props?.gitCwd;
        const absolute = typeof cwd === "string" && (cwd.startsWith("/") || /^[A-Za-z]:[\\/]/.test(cwd));
        const safe = absolute && !hasControlChars(cwd) && !cwd.split(/[\\/]+/).includes("..");
        if (props?.isServerThread === true && props.environmentId === wantedEnv && props.threadId === wantedThread && safe) {
          if (getRouteHint() !== routeHint) return null;
          return { environmentId: wantedEnv, threadId: wantedThread, projectRoot: cwd };
        }
        if (fiber.child) stack.push(fiber.child);
      }
    } catch {
    }
    return null;
  }
  if (typeof window !== "undefined") window.__t3HudRemoteProject = getHudRemoteProject;

  // src/renderer/projection-fallback.ts
  function fallbackModelRate(model) {
    const DEFAULT_RATE = { input: 5.4 / 1e6, output: 27 / 1e6, cacheRead: 0.54 / 1e6, cacheWrite: 5.4 / 1e6 };
    const raw = typeof model === "string" ? model.trim().toLowerCase() : "";
    const bracket = raw.indexOf("[");
    const m = (bracket !== -1 ? raw.slice(0, bracket) : raw).trim();
    const slash = m.lastIndexOf("/");
    const bare = slash !== -1 ? m.slice(slash + 1) : m;
    const validNum = (v) => typeof v === "number" && Number.isFinite(v) && v >= 0;
    const toSafeRate = (r) => r && validNum(r.input) && validNum(r.output) && validNum(r.cacheRead) && validNum(r.cacheWrite) ? { input: r.input, output: r.output, cacheRead: r.cacheRead, cacheWrite: r.cacheWrite } : null;
    const rules = typeof window !== "undefined" && Array.isArray(window.__t3HudFallbackModelRateRules) ? window.__t3HudFallbackModelRateRules : typeof globalThis !== "undefined" && Array.isArray(globalThis.__t3HudFallbackModelRateRules) ? globalThis.__t3HudFallbackModelRateRules : null;
    if (rules && rules.length) {
      if (m) {
        for (const rule of rules) {
          if (!rule || typeof rule !== "object") continue;
          const exactHit = Array.isArray(rule.exact) && rule.exact.some((k) => typeof k === "string" && k && (m === k || bare === k));
          const patternHit = Array.isArray(rule.patterns) && rule.patterns.some((p) => typeof p === "string" && p && m.includes(p));
          if (exactHit || patternHit) {
            const safe = toSafeRate(rule);
            if (safe) return safe;
          }
        }
      }
      return { ...DEFAULT_RATE };
    }
    if (m === "local" || bare === "local" || m.includes("mlx-vector-only") || m.includes("local/")) {
      return { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
    }
    if (m.includes("muse-ember")) return { input: 0.1 / 1e6, output: 0.5 / 1e6, cacheRead: 4e-3 / 1e6, cacheWrite: 0.1 / 1e6 };
    if (m.includes("muse-wonder")) return { ...DEFAULT_RATE };
    if (m.includes("deepseek-v4.1-flash") || m.includes("deepseek-flash")) return { input: 0.15 / 1e6, output: 0.6 / 1e6, cacheRead: 0.015 / 1e6, cacheWrite: 0.15 / 1e6 };
    if (m.includes("gpt-6.1-terra")) return { input: 1 / 1e6, output: 5 / 1e6, cacheRead: 0.05 / 1e6, cacheWrite: 1 / 1e6 };
    if (m === "sol" || bare === "sol" || m.includes("gemini-4-neon") || m.includes("gpt-6.2-sol") || m.includes("gpt-6.1-sol") || m.includes("gpt-6") || m.includes("carbon") || m.includes("argon")) {
      return { input: 2 / 1e6, output: 10 / 1e6, cacheRead: 0.1 / 1e6, cacheWrite: 2 / 1e6 };
    }
    if (m.includes("hydrogen")) return { input: 1.5 / 1e6, output: 7.5 / 1e6, cacheRead: 0.075 / 1e6, cacheWrite: 1.5 / 1e6 };
    if (m.includes("opus")) return { input: 5 / 1e6, output: 25 / 1e6, cacheRead: 0.5 / 1e6, cacheWrite: 6.25 / 1e6 };
    if (m.includes("sonnet")) return { input: 3 / 1e6, output: 15 / 1e6, cacheRead: 0.3 / 1e6, cacheWrite: 3.75 / 1e6 };
    if (m.includes("haiku")) return { input: 0.8 / 1e6, output: 4 / 1e6, cacheRead: 0.08 / 1e6, cacheWrite: 1 / 1e6 };
    if (m === "pi" || bare === "pi" || m.includes("magpie")) return { input: 0.8 / 1e6, output: 4 / 1e6, cacheRead: 0.08 / 1e6, cacheWrite: 0.8 / 1e6 };
    return { ...DEFAULT_RATE };
  }
  function buildLocalProjectionFallback(remotePayload) {
    const payload = remotePayload && typeof remotePayload === "object" ? remotePayload : null;
    if (!payload) return { ok: false, error: "Invalid remote payload" };
    const turns = Array.isArray(payload.turns) ? payload.turns : [];
    const rawToolIntervals = Array.isArray(payload.toolIntervals) ? payload.toolIntervals : [];
    const firstTurn = turns[0];
    const isLegacySingleFixture = payload.sampledAtMs == null && turns.length === 1 && Boolean(firstTurn && typeof firstTurn === "object") && !("id" in firstTurn) && !("providerTurnId" in firstTurn) && !("nativeTurnId" in firstTurn);
    const subtractWait = (startMs, endMs, turnId, turnDriver) => {
      if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs <= startMs) return 0;
      const hasTid = turnId != null && String(turnId) !== "";
      const allowLegacySingle = !hasTid && isLegacySingleFixture && turnDriver && turnDriver !== "unknown" && (!payload.provider || String(turnDriver) === String(payload.provider));
      if (!hasTid && !allowLegacySingle) return Math.max(0, endMs - startMs) / 1e3;
      const intervals = [];
      for (const iv of rawToolIntervals) {
        if (!Array.isArray(iv) || !Number.isFinite(iv[0]) || !Number.isFinite(iv[1]) || iv[1] <= iv[0]) continue;
        if (hasTid) {
          if (iv.length < 3 || iv[2] == null || String(iv[2]) === "") continue;
          if (String(iv[2]) !== String(turnId)) continue;
          if (iv.length >= 4 && iv[3] != null && String(iv[3]) !== "") {
            if (turnDriver && turnDriver !== "unknown" && String(iv[3]) !== String(turnDriver)) continue;
          }
        } else if (iv.length !== 2) {
          continue;
        }
        intervals.push([iv[0], iv[1]]);
      }
      intervals.sort((a, b) => a[0] - b[0]);
      const merged = [];
      for (const [s, e] of intervals) {
        const last = merged[merged.length - 1];
        if (last && s <= last[1]) {
          if (e > last[1]) last[1] = e;
        } else {
          merged.push([s, e]);
        }
      }
      let waitMs = 0;
      for (const [s, e] of merged) {
        const os = Math.max(startMs, s);
        const oe = Math.min(endMs, e);
        if (oe > os) waitMs += oe - os;
      }
      return Math.max(0, endMs - startMs - waitMs) / 1e3;
    };
    let sumUncached = 0;
    let sumCached = 0;
    let sumCacheWrite = 0;
    let sumOutput = 0;
    let sumReasoning = 0;
    let sumUsd = 0;
    let sumSavedUsd = 0;
    let pricedTurns = 0;
    let netOutSum = 0;
    let netSecSum = 0;
    let wallOutSum = 0;
    let wallSecSum = 0;
    let lastTurnTps = null;
    let lastTurnNetSec = null;
    let decodeTokSum = 0;
    let decodeSecSum = 0;
    let lastTurnDecodeTps = null;
    let lastStreamSec = null;
    let lastPromptTotal = null;
    let turnCacheRate = null;
    let lastTurnDriver = null;
    let lastTurnModel = null;
    const byModel = {};
    const decodeByModel = {};
    const resolveLocalTurnDriver = (t2) => {
      if (t2 && Object.prototype.hasOwnProperty.call(t2, "driver")) {
        return t2.driver ? String(t2.driver) : "unknown";
      }
      return payload.provider || "unknown";
    };
    for (const t2 of turns) {
      const u = t2?.usage;
      turnCacheRate = null;
      lastTurnTps = null;
      lastTurnNetSec = null;
      lastTurnDecodeTps = null;
      lastStreamSec = null;
      lastTurnDriver = resolveLocalTurnDriver(t2);
      lastTurnModel = u?.models?.[0] || t2?.model || payload.model || null;
      if (!u || typeof u.inputTokens !== "number" || u.usageStatus === "unavailable") {
        continue;
      }
      lastTurnTps = null;
      lastTurnNetSec = null;
      lastTurnDecodeTps = null;
      lastStreamSec = null;
      const driver = resolveLocalTurnDriver(t2);
      let inp = Math.max(0, u.inputTokens || 0);
      const cr = Math.max(0, u.cachedInputTokens || 0);
      const cw = Math.max(0, u.cacheCreationTokens || 0);
      if (driver === "antigravity" && inp >= cr * 2) inp = inp - cr;
      if (inp > 0 && Number.isFinite(u.cachedInputTokens)) turnCacheRate = Math.min(inp, cr) / inp;
      const unc = Math.max(0, inp - cr - cw);
      const out = Math.max(0, u.outputTokens || 0);
      const reas = Math.min(out, Math.max(0, u.reasoningTokens || 0));
      const turnModel = Array.isArray(u.models) && u.models[0] || payload.model || null;
      const r = fallbackModelRate(turnModel || driver);
      sumUsd += unc * r.input + cr * r.cacheRead + cw * r.cacheWrite + out * r.output;
      sumSavedUsd += cr * Math.max(0, r.input - r.cacheRead);
      sumUncached += unc;
      sumCached += cr;
      sumCacheWrite += cw;
      sumOutput += out;
      sumReasoning += reas;
      pricedTurns++;
      lastPromptTotal = inp + out;
      lastTurnDriver = driver;
      lastTurnModel = turnModel;
      if (t2.startedMs != null && t2.completedMs != null && Number.isFinite(t2.startedMs) && Number.isFinite(t2.completedMs) && t2.completedMs > t2.startedMs && out > 0) {
        wallOutSum += out;
        wallSecSum += (t2.completedMs - t2.startedMs) / 1e3;
      }
      const visOut = Math.max(0, out - reas);
      const sd = t2?.streamDecode;
      if (sd && Number.isFinite(sd.streamSec) && sd.streamSec >= 0.18 && sd.visFraction != null && Number.isFinite(sd.visFraction) && sd.visFraction > 0) {
        const streamTok = Math.round(visOut * Math.min(1, sd.visFraction));
        if (streamTok >= 12 && streamTok / sd.streamSec < 900) {
          decodeTokSum += streamTok;
          decodeSecSum += sd.streamSec;
          lastTurnDecodeTps = streamTok / sd.streamSec;
          lastStreamSec = sd.streamSec;
          if (turnModel) {
            const cur = decodeByModel[turnModel] ||= { tok: 0, sec: 0 };
            cur.tok += streamTok;
            cur.sec += sd.streamSec;
          }
        }
      }
      if (t2.startedMs != null && t2.completedMs != null && Number.isFinite(t2.startedMs) && Number.isFinite(t2.completedMs) && t2.completedMs > t2.startedMs + 50 && out >= 15) {
        const netSec = subtractWait(t2.startedMs, t2.completedMs, t2.id ?? t2.providerTurnId ?? null, driver);
        if (netSec > 0.05) {
          netOutSum += out;
          netSecSum += netSec;
          lastTurnTps = out / netSec;
          lastTurnNetSec = netSec;
          if (turnModel) {
            const cur = byModel[turnModel] ||= { tok: 0, sec: 0 };
            cur.tok += out;
            cur.sec += netSec;
          }
        }
      }
    }
    let promptTotal = sumUncached + sumCached + sumCacheWrite;
    let uncachedOut = sumUncached;
    let outputOut = sumOutput;
    let totalUsd = sumUsd;
    let totalSavedUsd = sumSavedUsd;
    let estimated = false;
    const sessionCacheRate = promptTotal > 0 ? sumCached / promptTotal : null;
    const providerSwitched = Boolean(payload.provider && lastTurnDriver && payload.provider !== lastTurnDriver);
    const effDriver = providerSwitched ? payload.provider : lastTurnDriver || payload.provider || "unknown";
    const effModel = providerSwitched ? payload.model || null : lastTurnModel || payload.model || null;
    const effectiveLastPrompt = providerSwitched ? null : lastPromptTotal;
    const effectiveTurnCacheRate = providerSwitched ? null : turnCacheRate;
    let contextUsed = payload.contextUsage?.usedTokens ?? (payload.contextCleared ? null : effectiveLastPrompt);
    if (effDriver === "antigravity" && payload.contextUsage && payload.contextUsage.usedTokens > 0) {
      const agyCacheRatio = effectiveTurnCacheRate ?? sessionCacheRate ?? 0;
      const deduped = agyCacheRatio > 0.01 ? Math.round(payload.contextUsage.usedTokens / (1 + Math.min(1, agyCacheRatio))) : payload.contextUsage.usedTokens;
      contextUsed = deduped;
      if (!payload.isRunning && effectiveLastPrompt != null && deduped > effectiveLastPrompt * 2.5) {
        contextUsed = effectiveLastPrompt;
      }
    }
    let contextMax = payload.contextUsage?.maxTokens != null && Number.isFinite(payload.contextUsage.maxTokens) && payload.contextUsage.maxTokens > 0 ? payload.contextUsage.maxTokens : null;
    let contextMaxSource = contextMax != null ? "reported" : null;
    if (contextMax == null && effDriver === "antigravity") {
      contextMax = /opus|sonnet|haiku|claude/i.test(String(effModel || "")) ? 1e6 : 1048576;
      contextMaxSource = "estimated";
    }
    if (contextMax == null && effDriver === "muse") {
      contextMax = 1007997;
      contextMaxSource = "estimated";
    }
    if (contextMax == null && effDriver === "acpRegistry_devin" && /swe-2/i.test(String(effModel || ""))) {
      contextMax = 262e3;
      contextMaxSource = "estimated";
    }
    if (pricedTurns === 0 && contextUsed != null && Number.isFinite(contextUsed) && contextUsed > 0) {
      promptTotal = contextUsed;
      uncachedOut = contextUsed;
      outputOut = 0;
      const lr = fallbackModelRate(effModel || effDriver);
      totalUsd = contextUsed * lr.input;
      totalSavedUsd = 0;
      estimated = true;
    }
    const hasDecode = decodeSecSum > 0;
    const tokPerSec = hasDecode ? decodeTokSum / decodeSecSum : netSecSum > 0.2 ? netOutSum / netSecSum : null;
    const e2eTokPerSec = wallSecSum > 0.2 && wallOutSum > 0 ? wallOutSum / wallSecSum : tokPerSec;
    const byModelSpeed = Object.fromEntries(
      Object.entries(hasDecode ? decodeByModel : byModel).filter(([, v]) => v.sec > 0.1).map(([k, v]) => [k, Math.round(v.tok / v.sec * 10) / 10])
    );
    const lastDecodeTps = providerSwitched ? null : lastTurnDecodeTps ?? lastTurnTps;
    const lastDurationSec = providerSwitched ? null : lastStreamSec ?? lastTurnNetSec;
    const isLocalTurnActive = (last, selectedProvider) => {
      if (!last) return false;
      const s = String(last.status || "").toLowerCase();
      if (s === "completed" || s === "interrupted" || s === "failed" || s === "error" || s === "cancelled" || s === "canceled") return false;
      if (s === "running" || s === "pending" || s === "starting" || s === "in_progress") {
        const d = last.driver || null;
        if (d != null && selectedProvider != null && String(d) !== String(selectedProvider)) return false;
        return true;
      }
      const completedMs = last.completedMs ?? last.completedAt ?? null;
      const startedMs = last.startedMs ?? last.startedAt ?? null;
      if (completedMs != null && startedMs != null && Number(completedMs) > Number(startedMs)) return false;
      if (completedMs != null && startedMs == null) return false;
      return false;
    };
    const localLatest = turns[turns.length - 1] || null;
    const localSelectedProvider = payload.provider || effDriver;
    const localActive = isLocalTurnActive(localLatest, localSelectedProvider);
    const localRunningWithoutActive = Boolean(payload.isRunning && !localActive);
    const localActiveTurnIds = Boolean(payload.isRunning) && !localRunningWithoutActive && localActive && localLatest ? Array.from(
      new Set(
        [localLatest.id, localLatest.providerTurnId, localLatest.nativeTurnId].filter((v) => v != null && String(v) !== "").map(String)
      )
    ) : [];
    const localEstimateTps = (() => {
      if (!payload.isRunning || turns.length === 0) return null;
      if (localRunningWithoutActive || providerSwitched) return null;
      const last = turns[turns.length - 1];
      const drv = last?.driver || payload.provider || null;
      if (drv && drv !== effDriver) return null;
      const direct = [lastTurnDecodeTps, last?.itemEstimateTps].find(
        (rate) => typeof rate === "number" && Number.isFinite(rate) && rate > 0 && rate <= 1500
      );
      if (direct != null) return Math.round(direct * 10) / 10;
      const out = Number(last?.usage?.outputTokens ?? last?.itemOutputTokens);
      if (!Number.isFinite(out) || out <= 0) return null;
      const sMs = last?.startedMs;
      const eMs = last?.completedMs ?? last?.lastItemMs ?? payload.sampledAtMs ?? Date.now();
      if (sMs == null || eMs == null || !Number.isFinite(sMs) || !Number.isFinite(eMs) || eMs <= sMs + 50) return null;
      const net = subtractWait(sMs, eMs, last?.id ?? last?.providerTurnId ?? null, drv || effDriver);
      if (!(net > 0.05)) return null;
      const raw = out / net;
      return Number.isFinite(raw) && raw > 0 && raw <= 1500 ? Math.round(raw * 10) / 10 : null;
    })();
    const rawSubs = Array.isArray(payload.subagents) ? payload.subagents : [];
    const validChildId = (id) => {
      if (typeof id !== "string" || !id || id !== id.trim() || id === "." || id === ".." || id === payload.threadId) return false;
      for (let i = 0; i < id.length; i++) {
        const code = id.charCodeAt(i);
        if (code < 32 || code === 127 || code === 65533) return false;
      }
      return true;
    };
    const descendantChildThreadIds = [...new Set(rawSubs.map((s) => s?.childThreadId).filter(validChildId))];
    const localTaskRuntime = (() => {
      const mainRunning = Boolean(payload.isRunning);
      const parseTs = (v) => {
        if (v == null || v === "") return null;
        if (typeof v === "number") return Number.isFinite(v) ? v : null;
        const raw = String(v).trim();
        if (!raw) return null;
        const ms = Number.isFinite(Number(raw)) ? Number(raw) : Date.parse(raw);
        return Number.isFinite(ms) ? ms : null;
      };
      const rawTaskRunId = payload.taskRunId ?? null;
      const taskRunId = rawTaskRunId != null && String(rawTaskRunId).trim() !== "" ? String(rawTaskRunId).trim() : null;
      let startedAtMs = parseTs(payload.taskStartedAtMs);
      if (startedAtMs == null) {
        for (const t2 of turns) {
          const sMs = parseTs(t2?.startedMs ?? t2?.startedAt);
          if (sMs != null && (startedAtMs == null || sMs > startedAtMs)) startedAtMs = sMs;
        }
      }
      const isSubInTask = (sub) => {
        if (startedAtMs == null) return true;
        const sMs = parseTs(sub.started_at ?? sub.startedAt);
        if (sMs != null) return sMs >= startedAtMs - 2e3;
        const rawSubRunId = sub?.runId ?? sub?.run_id ?? null;
        return taskRunId != null && rawSubRunId != null && String(rawSubRunId).trim() === taskRunId;
      };
      const activeStatuses = new Set(["running", "starting", "pending", "waiting", "queued", "in_progress"]);
      let activeSubagentCount = 0;
      for (const sub of rawSubs) {
        if (!sub) continue;
        const st = typeof sub.status === "string" ? sub.status.trim().toLowerCase() : "";
        const doneRaw = sub.completed_at ?? sub.completedAt ?? null;
        const hasCompleted = doneRaw != null && String(doneRaw).trim() !== "";
        if (activeStatuses.has(st) && !hasCompleted) activeSubagentCount++;
      }
      if (rawSubs.length === 0 && Number.isFinite(Number(payload.activeSubagentCount))) {
        activeSubagentCount = Math.max(0, Math.floor(Number(payload.activeSubagentCount)));
      }
      const isRunning = Boolean(mainRunning || activeSubagentCount > 0);
      let completedAtMs = null;
      if (!isRunning && startedAtMs != null) {
        const threshold = startedAtMs - 2e3;
        let maxCompleted = null;
        for (const t2 of turns) {
          const sMs = parseTs(t2?.startedMs ?? t2?.startedAt);
          const cMs = parseTs(t2?.completedMs ?? t2?.completedAt);
          if (sMs != null && sMs >= threshold && cMs != null && cMs >= startedAtMs) {
            if (maxCompleted == null || cMs > maxCompleted) maxCompleted = cMs;
          }
        }
        for (const sub of rawSubs) {
          if (!sub || !isSubInTask(sub)) continue;
          const cMs = parseTs(sub.completed_at ?? sub.completedAt);
          if (cMs != null && cMs >= startedAtMs) {
            if (maxCompleted == null || cMs > maxCompleted) maxCompleted = cMs;
          }
        }
        completedAtMs = maxCompleted;
      }
      const nowMs = payload.sampledAtMs != null && Number.isFinite(payload.sampledAtMs) ? payload.sampledAtMs : Date.now();
      let elapsedMs = null;
      if (startedAtMs != null) {
        if (isRunning) elapsedMs = Math.max(0, nowMs - startedAtMs);
        else if (completedAtMs != null) elapsedMs = Math.max(0, completedAtMs - startedAtMs);
      }
      return { isRunning, mainRunning, activeSubagentCount, startedAtMs, completedAtMs, elapsedMs };
    })();
    return {
      ok: true,
      telemetrySource: "remote-projection",
      environmentId: payload.environmentId,
      subagents: rawSubs,
      descendantChildThreadIds,
      isRemote: true,
      threadId: String(payload.threadId || ""),
      projectId: null,
      title: String(payload.title || ""),
      provider: effDriver,
      model: effModel,
      projectTitle: payload.projectTitle || null,
      repoPath: payload.repoPath || null,
      branch: payload.branch || null,
      isRunning: Boolean(payload.isRunning),
      taskRuntime: localTaskRuntime,
      activeTurnIds: localActiveTurnIds,
      turnCount: turns.length,
      stepCount: pricedTurns,
      speed: {
        tokPerSec: tokPerSec != null ? Math.round(tokPerSec * 10) / 10 : null,
        byModel: byModelSpeed,
        lastDecodeTps: localRunningWithoutActive ? null : lastDecodeTps != null ? Math.round(lastDecodeTps * 10) / 10 : null,
        currentTurnEstimateTps: localEstimateTps,
        e2eTokPerSec: e2eTokPerSec != null ? Math.round(e2eTokPerSec * 10) / 10 : null,
        durationSec: localRunningWithoutActive ? null : lastDurationSec != null ? Math.round(lastDurationSec * 10) / 10 : null
      },
      tokens: {
        input: promptTotal,
        uncached: uncachedOut,
        uncachedInput: uncachedOut,
        cached: sumCached,
        cachedInput: sumCached,
        cacheRead: sumCached,
        cacheWrite: sumCacheWrite,
        cacheWriteInput: sumCacheWrite,
        output: outputOut,
        reasoning: sumReasoning,
        mainTotal: promptTotal + outputOut,
        subagentTokens: 0,
        total: promptTotal + outputOut,
        contextUsed: contextUsed ?? null,
        contextCleared: payload.contextCleared,
        contextUpdatedMs: payload.contextUpdatedMs,
        contextMax: contextMax ?? null,
        contextMaxSource
      },
      cache: {
        cachedTokens: sumCached,
        mainCachedTokens: sumCached,
        withSubagentsCachedTokens: sumCached,
        cacheWriteTokens: sumCacheWrite,
        sessionRate: sessionCacheRate,
        mainSessionRate: sessionCacheRate,
        withSubagentsSessionRate: sessionCacheRate,
        turnRate: localRunningWithoutActive ? null : effectiveTurnCacheRate,
        lastTurnRate: localRunningWithoutActive ? null : effectiveTurnCacheRate,
        lastCallRate: null,
        displayRate: effectiveTurnCacheRate ?? sessionCacheRate,
        savedUsd: totalSavedUsd
      },
      cost: {
        sessionUsd: totalUsd,
        subagentUsd: 0,
        withSubagentsUsd: totalUsd,
        subagentCount: Math.max(0, Number(payload.subagentCount) || 0),
        estimated
      }
    };
  }

  // src/renderer/backend-rpc.ts
  var LANE_COLORS = ["var(--hud-fg)", "var(--hud-muted)", "#8e8e8e", "#b5b5b5", "#999999", "#666666"];
  function laneColor(lane) {
    return LANE_COLORS[Math.abs(lane) % LANE_COLORS.length] ?? "var(--hud-fg)";
  }
  var GIT_GRAPH_ICON = `<svg class="t3-git-symbol" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" aria-hidden="true"><circle cx="3.5" cy="4" r="1.7"/><circle cx="3.5" cy="12" r="1.7"/><path d="M3.5 5.7V10.3M8 2.2V13.8"/><circle cx="12.5" cy="4.5" r="1.7"/><path d="M12.5 6.2C12.5 9.2 11.3 10.6 9.8 11.5"/></svg>`;
  var GIT_BRANCH_ICON = `<svg width="11" height="11" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" aria-hidden="true"><circle cx="4" cy="12" r="2"/><circle cx="12" cy="4" r="2"/><path d="M4 2V10M4 10C4 4 10 8 10 4"/></svg>`;
  var REFRESH_ICON = `<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 7V3M20 7H16M4 17V21M4 17H8M5.5 8A7.5 7.5 0 0 1 18 5.5L20 7M4 17L6 18.5A7.5 7.5 0 0 0 18.5 16"/></svg>`;
  var CLOSE_ICON = `<svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><path d="M4 4L12 12M12 4L4 12"/></svg>`;
  async function callBackend(method, ...args) {
    if (typeof popoutScope !== "undefined" && popoutScope) return popoutScope.callBackend(method, ...args);
    const isHubTunnel = method === "getGitGraph" && args[0] === "__HUB_RPC__";
    const hubAction = isHubTunnel ? String(args[1] || "") : "";
    const RPC_TIMEOUT_MS = 8e3;
    const isMutatingBackendMethod = /^(?:set|save|update|delete|clear|write|reset|toggle)[A-Z]/.test(String(method || ""));
    const useReadDeadline = isHubTunnel ? hubAction === "quota:external" || /^(?:[^:]+:)+(?:get|read|list|search|status|context|resolve|check|overview|health|stats|vectorStats|worktreeInfo|catalog|matrix|slashPrompt)(?:[A-Z:]|$)/.test(hubAction) : !isMutatingBackendMethod;
    const scheduleBackendTimer = typeof setTimeout === "function" ? setTimeout : null;
    const cancelBackendTimer = typeof clearTimeout === "function" ? clearTimeout : null;
    const controller = typeof AbortController === "function" ? new AbortController() : null;
    let timer;
    const transport = async () => {
      const post = async (cfg) => {
        const res = await fetch(`${cfg.url}/rpc`, {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-T3-Hud-Token": cfg.token },
          body: JSON.stringify({ method, args }),
          ...controller ? { signal: controller.signal } : {}
        });
        return await res.json();
      };
      const overrideCfg = window.__t3HudOverrideRpc;
      if (overrideCfg?.url && overrideCfg.token) {
        try {
          return await post(overrideCfg);
        } catch (error) {
          if (controller?.signal?.aborted) throw error;
        }
      }
      const bridgeFn = window.__t3HudBridge?.[method];
      if (typeof bridgeFn === "function") return await bridgeFn(...args);
      const httpCfg = window.__t3HudHttpConfig;
      if (httpCfg?.url && httpCfg.token) return post(httpCfg);
      return { ok: false, error: "HUD bridge unavailable" };
    };
    if (!useReadDeadline || !scheduleBackendTimer) return transport();
    try {
      return await Promise.race([
        transport(),
        new Promise((_, reject) => {
          timer = scheduleBackendTimer(() => {
            reject(new Error(`HUD RPC timed out: ${method}`));
            controller?.abort();
          }, RPC_TIMEOUT_MS);
        })
      ]);
    } finally {
      if (timer !== void 0 && cancelBackendTimer) cancelBackendTimer(timer);
    }
  }
  var callRpc = (method, ...args) => callBackend(method, ...args);
  window.__t3HubRpc = async (action, payload) => {
    if (typeof popoutScope !== "undefined" && popoutScope) return popoutScope.hubRpc(action, payload);
    const HUB_RPC_TIMEOUT_MS = 8e3;
    const bridge = window.__t3HubSidecarBridge;
    const normalizedPayload = payload || {};
    if (action === "hub:update:apply") {
      const sidecarPortMatch = typeof bridge?.url === "string" ? /^http:\/\/127\.0\.0\.1:(\d{1,5})$/.exec(bridge.url) : null;
      const sidecarPort = sidecarPortMatch ? Number(sidecarPortMatch[1]) : NaN;
      if (!sidecarPortMatch || !(sidecarPort >= 1 && sidecarPort <= 65535) || typeof bridge?.token !== "string" || bridge.token.trim().length === 0) {
        return { ok: false, code: "HUD_UNAVAILABLE" };
      }
      const response = await fetch(bridge.url + "/hub-rpc", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridge.token },
        body: JSON.stringify({ action, payload: normalizedPayload }),
        redirect: "error"
      });
      if (!response.ok) throw new Error("HUD update response unavailable");
      return response.json();
    }
    const scheduleTimer = typeof setTimeout === "function" ? setTimeout : null;
    const cancelTimer = typeof clearTimeout === "function" ? clearTimeout : null;
    if (typeof action === "string" && action.startsWith("memory:dream:")) {
      const english = typeof hudLang !== "undefined" && hudLang === "en";
      if (!bridge || !bridge.url || !bridge.token) {
        return {
          ok: false,
          status: "unavailable",
          error: english ? "Dream service is not connected. Try again later." : "梦境服务未连接，请稍后重试。"
        };
      }
      const failure = (status, detail, enMessage, zhMessage) => {
        if (action !== "memory:dream:run") {
          return { ok: false, status, error: english ? `${enMessage} (${detail}).` : `${zhMessage}（${detail}）。` };
        }
        return {
          ok: false,
          status: "unknown",
          error: english ? `Dream run result is not yet known. Check the latest record before deciding whether to retry. (${detail})` : `整理结果暂无法确认，请先查看最近记录，再决定是否重试。(${detail})`
        };
      };
      let response;
      let sidecarResult;
      let jsonReadFailed = false;
      const isDreamRead = action === "memory:dream:get" && Boolean(scheduleTimer);
      const dreamController = isDreamRead && typeof AbortController === "function" ? new AbortController() : null;
      let dreamTimer;
      let dreamTimedOut = false;
      try {
        const doDreamFetchAndParse = async () => {
          response = await fetch(bridge.url + "/hub-rpc", {
            method: "POST",
            headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridge.token },
            body: JSON.stringify({ action, payload: normalizedPayload }),
            ...dreamController ? { signal: dreamController.signal } : {}
          });
          try {
            sidecarResult = await response.json();
          } catch (parseErr) {
            if (dreamTimedOut || dreamController?.signal?.aborted) throw parseErr;
            jsonReadFailed = true;
          }
        };
        if (isDreamRead && scheduleTimer) {
          await Promise.race([
            doDreamFetchAndParse(),
            new Promise((_, reject) => {
              dreamTimer = scheduleTimer(() => {
                dreamTimedOut = true;
                const timeoutErr = new Error("HUD RPC timed out: memory:dream:get");
                timeoutErr.code = "TimeoutError";
                reject(timeoutErr);
                dreamController?.abort();
              }, HUB_RPC_TIMEOUT_MS);
            })
          ]);
        } else {
          await doDreamFetchAndParse();
        }
      } catch (error) {
        const errObj = error;
        const kind = String(errObj?.code || errObj?.name || "NetworkError");
        const detail = /^[A-Za-z][A-Za-z0-9_]{0,39}$/.test(kind) ? kind : "NetworkError";
        return failure("unavailable", detail, "Dream service connection failed", "梦境服务连接失败");
      } finally {
        if (dreamTimer !== void 0 && cancelTimer) cancelTimer(dreamTimer);
      }
      if (jsonReadFailed || !sidecarResult || typeof sidecarResult !== "object" || Array.isArray(sidecarResult)) {
        const reason = jsonReadFailed ? "invalid JSON" : "invalid response";
        const detail = `HTTP ${Number(response?.status) || 0}, ${reason}`;
        return failure("invalid_response", detail, "Dream service returned an unreadable response", "梦境服务返回了无法读取的响应");
      }
      if (!response?.ok) {
        const detail = `HTTP ${Number(response?.status) || 0}`;
        return failure("sidecar_error", detail, "Dream service request failed", "梦境服务请求失败");
      }
      return sidecarResult;
    }
    const actionStr = String(action || "");
    const isReadOnlyHub = Boolean(scheduleTimer) && (actionStr === "quota:external" || /^(?:[^:]+:)+(?:get|read|list|search|status|context|resolve|check|overview|health|stats|vectorStats|worktreeInfo|catalog|matrix|slashPrompt)(?:[A-Z:]|$)/.test(actionStr));
    if (actionStr.startsWith("companion:")) {
      const compUrl = typeof bridge?.url === "string" ? bridge.url : "";
      const compToken = typeof bridge?.token === "string" ? bridge.token : "";
      const compPortMatch = /^http:\/\/127\.0\.0\.1:(\d{1,5})$/.exec(compUrl);
      const compPort = compPortMatch ? Number(compPortMatch[1]) : NaN;
      if (compPortMatch && compPort >= 1 && compPort <= 65535 && compToken.trim().length > 0) {
        const compController = isReadOnlyHub && scheduleTimer && typeof AbortController === "function" ? new AbortController() : null;
        let compTimer;
        let compTimedOut = false;
        try {
          const doCompFetch = async () => {
            const r = await fetch(compUrl + "/hub-rpc", {
              method: "POST",
              headers: { "Content-Type": "application/json", "X-T3-Hud-Token": compToken },
              body: JSON.stringify({ action, payload: normalizedPayload }),
              redirect: "error",
              ...compController ? { signal: compController.signal } : {}
            });
            let parsed;
            try {
              parsed = await r.json();
            } catch {
              if (compTimedOut || compController?.signal?.aborted) {
                throw new Error(`HUD RPC timed out: ${actionStr}`);
              }
              return { ok: false, code: "COMPANION_UNAVAILABLE", error: `HTTP ${Number(r.status) || 0}` };
            }
            if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) return parsed;
            return { ok: false, code: "COMPANION_UNAVAILABLE", error: `HTTP ${Number(r.status) || 0}` };
          };
          return isReadOnlyHub && scheduleTimer ? await Promise.race([
            doCompFetch(),
            new Promise((_, reject) => {
              compTimer = scheduleTimer(() => {
                compTimedOut = true;
                reject(new Error(`HUD RPC timed out: ${actionStr}`));
                compController?.abort();
              }, HUB_RPC_TIMEOUT_MS);
            })
          ]) : await doCompFetch();
        } catch (compErr) {
          if (compTimedOut || compController?.signal?.aborted) throw compErr;
          const errObj = compErr;
          const rawMsg = typeof errObj?.message === "string" && errObj.message.trim() ? errObj.message : typeof errObj?.code === "string" && errObj.code.trim() ? errObj.code : typeof errObj?.name === "string" && errObj.name.trim() ? errObj.name : typeof compErr === "string" ? compErr : "NetworkError";
          const sanitized = rawMsg.split(compToken).join("[redacted]").replace(/[\r\n\t]+/g, " ").trim().slice(0, 160) || "NetworkError";
          return { ok: false, code: "COMPANION_UNAVAILABLE", error: sanitized };
        } finally {
          if (compTimer !== void 0 && cancelTimer) cancelTimer(compTimer);
        }
      }
      return await callRpc("getGitGraph", "__HUB_RPC__", action, payload || {});
    }
    const monoNow = () => {
      const ms = typeof performance === "object" && performance !== null && typeof performance.now === "function" ? performance.now() : NaN;
      return Number.isFinite(ms) ? ms : Date.now();
    };
    const hubRpcStartedAt = monoNow();
    const hubRpcWallStartedAt = Date.now();
    const res = await callRpc("getGitGraph", "__HUB_RPC__", action, payload || {});
    if (res && (res.ok || !/Git|Unknown method|unknown action:/i.test(String(res.error || "")))) return res;
    if (bridge && bridge.url && bridge.token) {
      const monoElapsed = monoNow() - hubRpcStartedAt;
      const wallElapsed = Date.now() - hubRpcWallStartedAt;
      const remainingMs = HUB_RPC_TIMEOUT_MS - Math.max(0, Number.isFinite(monoElapsed) ? monoElapsed : 0, Number.isFinite(wallElapsed) ? wallElapsed : 0);
      if (isReadOnlyHub && remainingMs <= 0) {
        throw new Error(`HUD RPC timed out: ${actionStr}`);
      }
      const fbController = isReadOnlyHub && typeof AbortController === "function" ? new AbortController() : null;
      let fbTimer;
      let fbTimedOut = false;
      try {
        const doFallback = async () => {
          const r = await fetch(bridge.url + "/hub-rpc", {
            method: "POST",
            headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridge.token },
            body: JSON.stringify({ action, payload: normalizedPayload }),
            ...fbController ? { signal: fbController.signal } : {}
          });
          return r.ok ? await r.json() : null;
        };
        const parsed = isReadOnlyHub && scheduleTimer ? await Promise.race([
          doFallback(),
          new Promise((_, reject) => {
            fbTimer = scheduleTimer(() => {
              fbTimedOut = true;
              reject(new Error(`HUD RPC timed out: ${actionStr}`));
              fbController?.abort();
            }, remainingMs);
          })
        ]) : await doFallback();
        if (parsed) return parsed;
      } catch (fbErr) {
        if (fbTimedOut) throw fbErr;
      } finally {
        if (fbTimer !== void 0 && cancelTimer) cancelTimer(fbTimer);
      }
    }
    return res;
  };

  // src/renderer/i18n-format.ts
  function formatCompactTokens(n) {
    if (n == null || !Number.isFinite(n)) return "--";
    if (n >= 1e9) return (n / 1e9).toFixed(n >= 1e10 ? 1 : 2) + "B";
    if (n >= 1e6) return (n / 1e6).toFixed(n >= 1e8 ? 0 : n >= 1e7 ? 1 : 2) + "M";
    if (n >= 1e3) return (n / 1e3).toFixed(n >= 1e5 ? 0 : 1) + "k";
    return String(Math.round(n));
  }
  function formatWanTokens(n) {
    if (n == null || !Number.isFinite(n)) return "--";
    if (n >= 1e8) return (n / 1e8).toFixed(2).replace(/\.?0+$/, "") + "亿";
    if (n >= 1e4) {
      const wan = n / 1e4;
      return (wan >= 100 ? Math.round(wan) : wan.toFixed(1).replace(/\.0$/, "")) + "万";
    }
    return Math.round(n).toLocaleString("en-US");
  }
  function formatUsd(v) {
    if (v == null || !Number.isFinite(v)) return "$0.00";
    if (v === 0) return "$0.00";
    if (v < 0.01) return "$" + v.toFixed(4);
    if (v < 1) return "$" + v.toFixed(3);
    return "$" + v.toFixed(2);
  }
  function escapeHtml(s) {
    return String(s ?? "").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }
  // Bilingual i18n (zh / en) with auto-detection
  const I18N = {
    zh: {
      cache: "缓存",
      sub: "子",
      weekLeft: "周余",
      graph: "图谱",
      newSession: "新会话",
      waitingForOutput: "等待输出...",
      contextCapacity: "上下文容量",
      contextMaxLabel: "模型/上报容量",
      contextMaxSourceLabel: "容量来源",
      contextSourceReported: "T3 / ACP 上报",
      contextSourceLocalCatalog: "本地模型目录",
      contextSourceEstimated: "模型族估算",
      contextSourceUnknown: "未知",
      avgCacheHitRate: "含子代理累计缓存命中率",
      agyNote: "自动压缩阈值：未知（HUD 未取得可靠上报）",
      newSessionTitle: "新会话 / 待发消息",
      newSessionDesc: "发送首条消息后将实时显示该会话的速度、累计缓存命中率、会话 Token 与等效费用。",
      currentEngineQuota: "当前引擎额度剩余",
      resetIn: "重置倒计时",
      otherEngineQuota: "其他引擎额度速览",
      hudStatsDetails: "HUD 统计详情",
      hudVersion: "HUD 版本",
      hudSettings: "设置",
      hudSettingsTitle: "打开 T3 Hub 设置",
      hudUpdateCheck: "检查更新",
      hudUpdateChecking: "正在检查更新…",
      hudUpdateCurrent: "已是最新版本",
      hudUpdateAvailable: "有可用更新",
      hudUpdateApply: "更新至 {version}",
      hudUpdateApplying: "正在安装更新…",
      hudUpdateDone: "已更新至 {version}",
      hudUpdateStaged: "已下载并暂存 {version} 全量包，将在 T3 空闲时自动升级，无需手动操作。",
      hudUpdateInterrupted: "上次更新中断。",
      hudUpdateRecover: "恢复上次更新",
      hudUpdateRecovering: "正在恢复更新…",
      hudUpdateRecovered: "已恢复上次更新。",
      hudUpdateUnsupported: "此版本暂无可用热更新包。",
      hudUpdateReleases: "查看发布页",
      hudUpdateCheckFailed: "无法检查更新，请稍后再试。",
      hudUpdateConnectionFailed: "无法连接更新服务，请稍后再试。",
      hudUpdateFailed: "更新失败，请重新检查后再试。",
      hudUpdateUnconfirmed: "更新结果暂未确认，请重新检查已安装版本。",
      hudUpdateBusy: "另一个更新正在进行，请稍后检查。",
      hudUpdateChanged: "可用版本已变更，请重新检查更新。",
      hudUpdateInvalid: "更新包未通过验证，请重新检查更新。",
      hudUpdateUnavailable: "暂时无法更新 HUD，请稍后重试。",
      remaining: "剩余",
      engineModel: "引擎 / 模型",
      streamSpeed: "流式估算速度",
      approxSpeedPrefix: "≈",
      turnSpeedPrefix: "本轮",
      avgSpeed: "均速",
      avgDecodeSpeed: "会话均速",
      lastTurnSpeed: "末轮速度",
      e2eSpeed: "端到端速度 (含首字预填充)",
      turnCacheRate: "本轮缓存命中率",
      cacheSessionShort: "累计缓存",
      cacheSessionTitle: "本轮缓存用量暂缺；当前显示本会话累计命中率",
      cacheUnknownTitle: "暂无缓存数据",
      turnCacheUnavailableNote: "本轮缓存数据暂不可用；顶部显示会话累计命中率（如有）",
      lastCallCacheRate: "最近模型调用（原生记录）",
      mainSessionCacheRate: "主会话累计",
      inclusiveSessionCacheRate: "含子代理累计",
      cacheSaved: "缓存节省费用",
      contextRatio: "模型/上报容量占比",
      totalTokensWithSub: "本会话总 Token (含子智能体)",
      mainSubPrefix: "↳ 主会话 / 子智能体",
      inpCacheRead: "↳ 输入 / 缓存读取",
      outReasoning: "↳ 输出 / 思考推理",
      mainSessionCost: "主会话等效费用",
      subagents: "子智能体",
      totalCost: "单会话总计",
      unknownModel: "未知模型",
      untitled: "未命名会话",
      currentSession: "当前会话",
      rounds: "轮",
      est: " (估)",
      gitGraph: "Git 图谱",
      workingClean: "工作区干净",
      noCommits: "仓库暂无提交记录",
      noMatch: "没有匹配的提交记录",
      loadingGraph: "正在加载 Git 图谱...",
      loadingDetail: "加载提交详情中...",
      noMessage: "(无提交说明)",
      filesCount: "个文件",
      readFail: "读取详情失败",
      overlay: "打开/关闭 Git 图谱悬浮窗 (Option+G)",
      refreshGraph: "刷新图谱",
      filterCommits: "筛选提交...",
      graphColumn: "图",
      descriptionColumn: "描述",
      dateColumn: "日期",
      authorColumn: "作者",
      commitColumn: "提交",
      cleanStatus: "干净",
      switchLanguage: "切换语言",
      close: "关闭 (Esc)",
      collapse: "收起详情",
      uncommitted: "未提交",
      modified: "改",
      newFiles: "新",
      remoteWorkspace: "当前会话运行在远程服务器，本地无法直接读取远端 Git 仓库",
      diffCode: "代码",
      diffTest: "测试",
      diffTotal: "总计",
      branchChanges: "改动",
      worktreeChanges: "工作区改动",
      compareVs: "对比",
      clickToInspect: "点击体检",
      codeHealth: "代码体检",
      insightOverDefensive: "过度防御",
      insightOptimizable: "可优化",
      insightClean: "未检出明显过度防御或冗余信号",
      insightUnavailable: "补丁未加载或已截断，代码体检不可用",
      insightHits: "项",
      loadingBranchDiff: "加载改动体检中..."
    },
    en: {
      cache: "Cache",
      sub: "sub",
      weekLeft: "Wk",
      graph: "Graph",
      newSession: "New",
      waitingForOutput: "Waiting for output...",
      contextCapacity: "Context Capacity",
      contextMaxLabel: "Model / reported capacity",
      contextMaxSourceLabel: "Source",
      contextSourceReported: "T3 / ACP reported",
      contextSourceLocalCatalog: "Local model catalog",
      contextSourceEstimated: "Model-family estimate",
      contextSourceUnknown: "Unknown",
      avgCacheHitRate: "Cumulative cache hit rate (incl. subagents)",
      agyNote: "Auto-compaction threshold: unknown (no reliable HUD report)",
      newSessionTitle: "New session / awaiting message",
      newSessionDesc: "After the first message, speed, cache hit rate, session tokens and cost will show live.",
      currentEngineQuota: "Current engine quota",
      resetIn: "Resets in",
      otherEngineQuota: "Other engines at a glance",
      hudStatsDetails: "HUD statistics details",
      hudVersion: "HUD version",
      hudSettings: "Settings",
      hudSettingsTitle: "Open T3 Hub Settings",
      hudUpdateCheck: "Check for updates",
      hudUpdateChecking: "Checking for updates…",
      hudUpdateCurrent: "Up to date",
      hudUpdateAvailable: "Update available",
      hudUpdateApply: "Update to {version}",
      hudUpdateApplying: "Installing update…",
      hudUpdateDone: "Updated to {version}",
      hudUpdateStaged: "The full {version} package is downloaded and staged. It will install automatically when T3 is idle. No action is needed.",
      hudUpdateInterrupted: "The previous update was interrupted.",
      hudUpdateRecover: "Recover interrupted update",
      hudUpdateRecovering: "Recovering update…",
      hudUpdateRecovered: "The interrupted update was recovered.",
      hudUpdateUnsupported: "This release has no compatible update package.",
      hudUpdateReleases: "View releases",
      hudUpdateCheckFailed: "Could not check for updates. Try again later.",
      hudUpdateConnectionFailed: "Could not reach the update service. Try again later.",
      hudUpdateFailed: "Update failed. Check for updates again before retrying.",
      hudUpdateUnconfirmed: "Update result unconfirmed. Check the installed version again.",
      hudUpdateBusy: "Another update is in progress. Check again shortly.",
      hudUpdateChanged: "The available version changed. Check for updates again.",
      hudUpdateInvalid: "The update package could not be verified. Check for updates again.",
      hudUpdateUnavailable: "HUD updates are currently unavailable. Try again later.",
      remaining: "Left",
      engineModel: "Engine / Model",
      streamSpeed: "Estimated live speed",
      approxSpeedPrefix: "≈",
      turnSpeedPrefix: "Turn",
      avgSpeed: "Avg",
      avgDecodeSpeed: "Avg Decode Speed",
      lastTurnSpeed: "Last Turn Speed",
      e2eSpeed: "End-to-end (incl. prefill)",
      turnCacheRate: "This-turn cache hit rate",
      cacheSessionShort: "Session cache",
      cacheSessionTitle: "Current-turn cache usage is unavailable; showing this chat's cumulative rate",
      cacheUnknownTitle: "No cache data",
      turnCacheUnavailableNote: "Current-turn cache data is unavailable; the top bar shows the cumulative rate when available",
      lastCallCacheRate: "Latest model call (native record)",
      mainSessionCacheRate: "Main session total",
      inclusiveSessionCacheRate: "Total incl. subagents",
      cacheSaved: "Saved via cache",
      contextRatio: "Model / reported capacity usage",
      totalTokensWithSub: "Total tokens (incl. subagents)",
      mainSubPrefix: "↳ Main / subagents",
      inpCacheRead: "↳ Input / cache read",
      outReasoning: "↳ Output / reasoning",
      mainSessionCost: "Main session cost",
      subagents: "Subagents",
      totalCost: "Session total",
      unknownModel: "Unknown model",
      untitled: "Untitled",
      currentSession: "Current session",
      rounds: "turns",
      est: " (est.)",
      gitGraph: "Git Graph",
      workingClean: "Working tree clean",
      noCommits: "No commits yet",
      noMatch: "No matching commits",
      loadingGraph: "Loading Git Graph...",
      loadingDetail: "Loading commit detail...",
      noMessage: "(no message)",
      filesCount: "files",
      readFail: "Failed to load detail",
      overlay: "Toggle Git Graph window (Option+G)",
      refreshGraph: "Refresh graph",
      filterCommits: "Filter commits...",
      graphColumn: "Graph",
      descriptionColumn: "Description",
      dateColumn: "Date",
      authorColumn: "Author",
      commitColumn: "Commit",
      cleanStatus: "Clean",
      switchLanguage: "Switch language",
      close: "Close (Esc)",
      collapse: "Collapse details",
      uncommitted: "Uncommitted",
      modified: "mod",
      newFiles: "new",
      remoteWorkspace: "This thread runs on a remote server; its Git repo is not mounted locally",
      diffCode: "Code",
      diffTest: "Tests",
      diffTotal: "Total",
      branchChanges: "Changes",
      worktreeChanges: "Working tree",
      compareVs: "vs",
      clickToInspect: "Inspect",
      codeHealth: "Code Health",
      insightOverDefensive: "Over-defensive",
      insightOptimizable: "Optimizable",
      insightClean: "No obvious over-defensive or redundant patterns",
      insightUnavailable: "Patch unavailable or truncated — code health check skipped",
      insightHits: "hits",
      loadingBranchDiff: "Loading diff insights..."
    }
  };
  let hudLang = null;
  var hudConfig = { defaultLang: "zh" };
  function t(key) {
    const dict = I18N[hudLang || "zh"] || I18N.zh;
    return dict[key] || key;
  }
  function detectLangFromDom() {
    try {
      const docLang = (document.documentElement.lang || "").toLowerCase();
      if (docLang.startsWith("zh")) return "zh";
      if (docLang.startsWith("en")) return "en";
      const bodyText = document.body ? document.body.innerText || "" : "";
      const zhMarkers = ["想问什么", "本地工作副本", "新会话", "设置", "累计缓存", "图谱"];
      const enMarkers = ["Ask anything", "Local working copy", "New thread", "Settings"];
      let zhHits = 0;
      let enHits = 0;
      for (const m of zhMarkers) if (bodyText.includes(m)) zhHits++;
      for (const m of enMarkers) if (bodyText.includes(m)) enHits++;
      try {
        const textarea = document.querySelector('[data-slot="composer-shell"] textarea');
        const ph = textarea?.placeholder || "";
        if (zhMarkers.some((m) => ph.includes(m))) zhHits += 2;
        if (enMarkers.some((m) => ph.includes(m))) enHits += 2;
      } catch {
      }
      if (zhHits > 0 && zhHits > enHits) return "zh";
      if (enHits > 0 && enHits > zhHits) return "en";
    } catch {
    }
    return null;
  }
  function resolveLang() {
    try {
      const ls = localStorage.getItem("t3-hud-lang");
      if (ls === "zh" || ls === "en") return ls;
    } catch {
    }
    if (hudConfig && (hudConfig.userLang === "zh" || hudConfig.userLang === "en")) {
      return hudConfig.userLang;
    }
    const domLang = detectLangFromDom();
    if (domLang) return domLang;
    if (hudConfig && (hudConfig.defaultLang === "en" || hudConfig.defaultLang === "zh")) {
      return hudConfig.defaultLang;
    }
    return "zh";
  }
  async function switchLang(target) {
    try {
      const nowTs = Date.now();
      if (target === "auto") {
        localStorage.removeItem("t3-hud-lang");
        localStorage.setItem("t3-hud-lang-ts", String(nowTs));
        await callBackend("setConfig", { userLang: "auto", langUpdatedAt: nowTs });
        hudConfig.userLang = "auto";
      } else {
        localStorage.setItem("t3-hud-lang", target);
        localStorage.setItem("t3-hud-lang-ts", String(nowTs));
        await callBackend("setConfig", { userLang: target, langUpdatedAt: nowTs });
        hudConfig.userLang = target;
      }
    } catch {
    }
    hudLang = resolveLang();
    applyLangToDom();
    hideGitStatPopover();
    if (latestStats) renderTopbarStats(latestStats);
    if (drawerOpen) renderGitGraphList();
    if (selectedCommitDetail) renderCommitDetail(selectedCommitDetail);
    if (popover.classList.contains("visible")) {
      if (currentPopoverMode === "context") renderContextRingPopover();
      else renderStatsPopover();
      updateLangSwitchButtons();
    }
  }
  async function syncConfigLang() {
    try {
      const cfg = await callBackend("getConfig");
      if (!cfg || !cfg.ok) return;
      if (typeof cfg.t3EnvironmentId === "string" && cfg.t3EnvironmentId) hudLocalQuotaEnvironmentId = cfg.t3EnvironmentId;
      if (Array.isArray(cfg.fallbackModelRateRules) && cfg.fallbackModelRateRules.length) {
        window.__t3HudFallbackModelRateRules = cfg.fallbackModelRateRules;
      }
      hudConfig = { defaultLang: cfg.defaultLang === "en" ? "en" : "zh", userLang: cfg.userLang };
      const remoteTs = Number(cfg.langUpdatedAt);
      if (!Number.isFinite(remoteTs) || remoteTs <= 0) return;
      const localTs = Number(localStorage.getItem("t3-hud-lang-ts")) || 0;
      if (remoteTs <= localTs) return;
      localStorage.setItem("t3-hud-lang-ts", String(remoteTs));
      if (cfg.userLang === "zh" || cfg.userLang === "en") {
        localStorage.setItem("t3-hud-lang", cfg.userLang);
      } else if (cfg.userLang === null || cfg.userLang === "auto") {
        localStorage.removeItem("t3-hud-lang");
      }
      hudLang = resolveLang();
      applyLangToDom();
    } catch {
    }
  }
  function langSwitchLabel() {
    return hudLang === "zh" ? "EN" : "中文";
  }
  function langSwitchTarget() {
    return hudLang === "zh" ? "en" : "zh";
  }

  // src/renderer/styles-core.ts
  var HUD_CSS_CORE = `
    .t3-hud-composer-spaced {
      padding-top: var(--t3-hud-composer-space, 29px) !important;
    }

    /* Hide T3's redundant right-sidebar quota & context sections while keeping React Fiber live */
    section:has(#thread-details-usage-heading),
    section:has(#thread-details-context-heading) {
      display: none !important;
    }

    #t3-hud-root {
      --hud-bg: color-mix(in srgb, var(--popover, #ffffff) 94%, transparent);
      --hud-bg-solid: var(--popover, #ffffff);
      --hud-fg: var(--foreground, #262626);
      --hud-muted: var(--muted-foreground, #737373);
      --hud-surface: var(--muted, #5d5d5d);
      --hud-border: var(--border, rgba(0, 0, 0, 0.1));
      --hud-hover: color-mix(in srgb, var(--foreground, #262626) 7%, transparent);
      --hud-shadow: 0 8px 30px rgba(0, 0, 0, 0.12), 0 1px 3px rgba(0, 0, 0, 0.06);
      --hud-glass-bg: color-mix(in srgb, var(--popover, #ffffff) 82%, transparent);
      --hud-glass-top: rgba(255, 255, 255, 0.65);
      --hud-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 8px 30px rgba(0, 0, 0, 0.11), 0 1px 3px rgba(0, 0, 0, 0.06);
      --hud-quota-glass-bg: color-mix(in srgb, var(--hud-bg-solid) 68%, transparent);
      --hud-quota-glass-border: color-mix(in srgb, var(--hud-fg) 22%, transparent);
      --hud-quota-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 4px 14px rgba(0, 0, 0, 0.1), 0 1px 3px rgba(0, 0, 0, 0.06);
      --hud-quota-glass-shadow-peak: inset 0 1px 0 var(--hud-glass-top), 0 0 0 1px color-mix(in srgb, var(--hud-fg) 8%, transparent), 0 8px 24px rgba(0, 0, 0, 0.16), 0 2px 6px rgba(0, 0, 0, 0.08);
      --hud-emerald: #5d5d5d;
      --hud-emerald-fill: var(--hud-fg);
      --hud-blue: #5d5d5d;
      --hud-blue-fill: var(--hud-fg);
      --hud-cyan: #5d5d5d;
      --hud-amber: #5d5d5d;
      --hud-amber-fill: var(--hud-fg);
      --hud-orange: #5d5d5d;
      --hud-orange-fill: var(--hud-fg);
      --hud-red: #5d5d5d;
      --hud-red-fill: var(--hud-fg);
      --hud-violet: #5d5d5d;
      font-family: -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      color: var(--hud-fg);
      pointer-events: none;
      position: fixed;
      inset: 0;
      z-index: 9990;
    }
    :is(.dark, [data-theme="dark"]) #t3-hud-root {
      --hud-bg: color-mix(in srgb, var(--popover, #141414) 94%, transparent);
      --hud-bg-solid: var(--popover, #141414);
      --hud-fg: var(--foreground, #f5f5f5);
      --hud-muted: var(--muted-foreground, #a3a3a3);
      --hud-surface: var(--muted, #222222);
      --hud-border: var(--border, rgba(255, 255, 255, 0.12));
      --hud-hover: color-mix(in srgb, var(--foreground, #f5f5f5) 9%, transparent);
      --hud-shadow: 0 14px 40px rgba(0, 0, 0, 0.55), 0 1px 3px rgba(0, 0, 0, 0.35);
      --hud-glass-bg: color-mix(in srgb, var(--popover, #141414) 82%, transparent);
      --hud-glass-top: rgba(255, 255, 255, 0.09);
      --hud-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 14px 40px rgba(0, 0, 0, 0.52), 0 1px 3px rgba(0, 0, 0, 0.32);
      --hud-quota-glass-bg: color-mix(in srgb, var(--hud-bg-solid) 62%, transparent);
      --hud-quota-glass-border: color-mix(in srgb, var(--hud-fg) 26%, transparent);
      --hud-quota-glass-shadow: inset 0 1px 0 var(--hud-glass-top), 0 4px 14px rgba(0, 0, 0, 0.42), 0 1px 3px rgba(0, 0, 0, 0.3);
      --hud-quota-glass-shadow-peak: inset 0 1px 0 var(--hud-glass-top), 0 0 0 1px color-mix(in srgb, var(--hud-fg) 10%, transparent), 0 8px 24px rgba(0, 0, 0, 0.55), 0 2px 6px rgba(0, 0, 0, 0.35);
      --hud-emerald: #5d5d5d;
      --hud-blue: #5d5d5d;
      --hud-cyan: #5d5d5d;
      --hud-amber: #5d5d5d;
      --hud-orange: #5d5d5d;
      --hud-red: #5d5d5d;
      --hud-violet: #5d5d5d;
    }

    #t3-hud-topbar {
      box-sizing: border-box;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      display: inline-flex;
      align-items: center;
      gap: 2px;
      height: 25px;
      padding: 0 7px;
      border-radius: 999px;
      background: var(--hud-glass-bg);
      backdrop-filter: blur(18px) saturate(155%);
      -webkit-backdrop-filter: blur(18px) saturate(155%);
      border: 1px solid var(--hud-border);
      box-shadow: inset 0 1px 0 var(--hud-glass-top), 0 2px 10px rgba(0, 0, 0, 0.06);
      font-size: 11.5px;
      line-height: 1;
      user-select: none;
      transition: opacity 0.15s ease, transform 0.24s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.2s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.24s cubic-bezier(0.22, 1, 0.36, 1);
      max-width: calc(100vw - 80px);
      z-index: 30;
    }
    #t3-hud-topbar:hover {
      border-color: color-mix(in srgb, var(--hud-fg) 20%, var(--hud-border));
      box-shadow: inset 0 1px 0 var(--hud-glass-top), 0 6px 20px rgba(0, 0, 0, 0.09);
    }
    #t3-hud-header-tools, #t3-hud-context-control {
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      z-index: 30;
      align-items: center;
    }
    #t3-hud-header-tools { display: flex; gap: 4px; height: 32px; }
    #t3-hud-header-tools.is-compact #t3-hud-branch { display: none; }
    #t3-hud-header-tools.is-quota-only #t3-hud-git-btn { display: none; }
    #t3-hud-header-tools.has-no-rings #t3-hud-quota-rings { display: none; }
    #t3-hud-context-control { display: inline-flex; justify-content: center; width: 22px; height: 28px; border: 0; padding: 0; background: transparent; color: var(--hud-fg); cursor: pointer; }
    #t3-hud-header-tools.is-hidden, #t3-hud-context-control.is-hidden { display: none !important; }
    #t3-hud-quota-rings { display: inline-flex; align-items: center; gap: 4px; }
    #t3-hud-quota-rings:empty { display: none; }
    .t3-hud-quota-ring { position: relative; box-sizing: border-box; display: inline-flex; flex: 0 0 32px; align-items: center; justify-content: center; width: 32px; height: 32px; border: 1px solid transparent; padding: 0; color: var(--hud-fg); background: transparent; box-shadow: none; backdrop-filter: none; -webkit-backdrop-filter: none; cursor: pointer; border-radius: 50%; transition: background .2s ease, border-color .24s ease, box-shadow .24s ease; }
    .t3-hud-quota-ring:hover, .t3-hud-quota-ring:focus-visible, #t3-hud-context-control:hover, #t3-hud-context-control:focus-visible { background: var(--hud-hover); outline: 2px solid transparent; }
    .t3-hud-quota-ring > svg { width: 100%; height: 100%; transform: rotate(-90deg); overflow: visible; }
    .t3-hud-provider-logo { position: absolute; display: inline-flex; align-items: center; justify-content: center; width: 12px; height: 12px; font-size: 9px; font-weight: 700; line-height: 1; }
    .t3-hud-provider-logo.is-dual { width: 15px; height: 15px; }
    .t3-hud-quota-ring.is-triple .t3-hud-provider-logo { width: 10px; height: 10px; font-size: 8px; }
    .t3-hud-quota-ring.is-triple .t3-hud-provider-logo.is-dual { width: 12px; height: 12px; }
    .t3-hud-provider-logo svg { width: 100%; height: 100%; }
    .t3-hud-quota-ring .quota-arc { transition: stroke-dashoffset .25s ease, stroke-width .24s ease; }
    .t3-hud-quota-ring .quota-track, .t3-hud-quota-ring .quota-manual-track { transition: stroke-width .24s ease; }
    .t3-hud-quota-ring[data-hud-quota-running="true"] {
      background: var(--hud-quota-glass-bg);
      border-color: var(--hud-quota-glass-border);
      box-shadow: var(--hud-quota-glass-shadow);
      backdrop-filter: blur(12px) saturate(170%);
      -webkit-backdrop-filter: blur(12px) saturate(170%);
      animation: t3-hud-quota-breathe 2.2s ease-in-out infinite;
    }
    .t3-hud-quota-ring[data-hud-quota-running="true"] .quota-outer-arc,
    .t3-hud-quota-ring[data-hud-quota-running="true"] .quota-outer-track { stroke-width: 3.1; }
    .t3-hud-quota-ring.is-triple[data-hud-quota-running="true"] .quota-outer-arc,
    .t3-hud-quota-ring.is-triple[data-hud-quota-running="true"] .quota-outer-track { stroke-width: 2.7; }
    @keyframes t3-hud-quota-breathe {
      0%, 100% { box-shadow: var(--hud-quota-glass-shadow); }
      50% { box-shadow: var(--hud-quota-glass-shadow-peak); }
    }

    .t3-qcard-hdr { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 12px; }
    .t3-qcard-title { font-size: 13px; font-weight: 650; color: var(--hud-fg); letter-spacing: -0.01em; }
    .t3-qcard-badge { flex: none; padding: 2px 8px; border-radius: 999px; border: 1px solid color-mix(in srgb, var(--hud-border) 78%, transparent); background: color-mix(in srgb, var(--hud-fg) 7%, transparent); box-shadow: inset 0 1px 0 var(--hud-glass-top); color: var(--hud-muted); font-size: 10.5px; font-weight: 500; animation: t3HudGlassBreath 3.2s ease-in-out infinite; }
    .t3-qcard-win { margin-bottom: 12px; padding: 10px 11px; border-radius: 11px; border: 1px solid color-mix(in srgb, var(--hud-border) 82%, transparent); background: color-mix(in srgb, var(--hud-bg-solid) 64%, transparent); box-shadow: inset 0 1px 0 var(--hud-glass-top); transition: transform 0.22s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.2s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.22s cubic-bezier(0.22, 1, 0.36, 1); }
    .t3-qcard-win:hover { transform: translateY(-1px); border-color: color-mix(in srgb, var(--hud-fg) 18%, var(--hud-border)); }
    .t3-qcard-win:last-child { margin-bottom: 0; }
    .t3-qcard-row { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; margin-bottom: 6px; font-size: 12px; }
    .t3-qcard-lbl { color: var(--hud-fg); font-weight: 500; }
    .t3-qcard-pct { font-variant-numeric: tabular-nums; font-weight: 700; font-size: 12.5px; }
    .t3-qcard-pct.ok { color: #16a34a; }
    .t3-qcard-pct.plenty { color: #00c896; }
    .t3-qcard-pct.mid { color: #d97706; }
    .t3-qcard-pct.err { color: #dc2626; }
    .t3-qcard-track { position: relative; height: 5px; border-radius: 999px; background: color-mix(in srgb, var(--hud-fg) 10%, transparent); overflow: visible; }
    .t3-qcard-fill { height: 100%; border-radius: 999px; transition: width .22s ease; }
    .t3-qcard-fill.ok { background: #16a34a; }
    .t3-qcard-fill.plenty { background: #00c896; }
    .t3-qcard-fill.mid { background: #d97706; }
    .t3-qcard-fill.err { background: #dc2626; }
    .t3-qcard-pace-tick { position: absolute; top: -2px; width: 2px; height: 9px; margin-left: -1px; border-radius: 1px; background: var(--hud-fg, #111827); opacity: .65; pointer-events: none; z-index: 2; }
    .t3-qcard-meta { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 6px; font-size: 11px; color: var(--hud-muted); font-variant-numeric: tabular-nums; }
    .t3-qcard-manual-empty { display: flex; flex-direction: column; gap: 10px; }
    .t3-qcard-manual-hint { font-size: 11.5px; line-height: 1.45; color: var(--hud-muted); }
    .t3-qcard-manual-bar { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 10px; padding-top: 9px; border-top: 1px solid var(--hud-border); }
    .t3-qcard-manual-status { font-size: 10.5px; color: var(--hud-muted); line-height: 1.3; min-width: 0; }
    .t3-qcard-manual-btn { flex: none; padding: 3px 9px; border-radius: 7px; border: 1px solid var(--hud-border); background: color-mix(in srgb, var(--hud-fg) 6%, transparent); box-shadow: inset 0 1px 0 var(--hud-glass-top); color: var(--hud-fg); font: inherit; font-size: 11px; font-weight: 500; cursor: pointer; white-space: nowrap; transition: background 0.16s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.16s cubic-bezier(0.22, 1, 0.36, 1), transform 0.18s cubic-bezier(0.22, 1, 0.36, 1), opacity 0.12s ease; }
    .t3-qcard-manual-btn:hover:not(:disabled) { background: var(--hud-hover); border-color: color-mix(in srgb, var(--hud-fg) 22%, var(--hud-border)); transform: translateY(-0.5px); }
    .t3-qcard-manual-btn:focus-visible { outline: 2px solid var(--hud-fg); outline-offset: 1px; }
    .t3-qcard-manual-btn:disabled { opacity: 0.52; cursor: not-allowed; }
    .t3-qcard-manual-btn.is-primary { align-self: flex-start; padding: 5px 12px; }
    .t3-qcard-manual-error { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 6px; margin-top: 8px; padding: 6px 8px; border-radius: 6px; background: color-mix(in srgb, #dc2626 10%, transparent); border: 1px solid color-mix(in srgb, #dc2626 28%, transparent); color: #dc2626; font-size: 11px; line-height: 1.4; word-break: break-word; }
    .t3-qcard-manual-empty .t3-qcard-manual-error { margin-top: 0; }
    .t3-qcard-manual-error-code { font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 10px; font-weight: 650; }
    .t3-qcard-manual-error-msg { color: var(--hud-fg); }
    #t3-hud-topbar.is-hidden {
      display: none !important;
    }

    .t3-hud-metric {
      display: inline-flex;
      flex: none;
      align-items: center;
      gap: 4px;
      height: 20px;
      padding: 0 5.5px;
      border-radius: 999px;
      color: var(--hud-fg);
      font-variant-numeric: tabular-nums;
      white-space: nowrap;
      cursor: default;
      transition: background 0.12s ease;
    }
    .t3-hud-metric[data-hud-stats-trigger] {
      border: 0;
      background: transparent;
      font: inherit;
      cursor: pointer;
    }
    .t3-hud-metric[data-hud-stats-trigger]:focus-visible,
    .t3-hud-settings-button:focus-visible,
    .t3-hud-update-button:focus-visible,
    .t3-hud-update-release:focus-visible {
      outline: 2px solid var(--hud-fg);
      outline-offset: 1px;
    }
    .t3-hud-ring-svg {
      width: 14px;
      height: 14px;
      display: block;
      flex: none;
      transform: rotate(-90deg);
    }
    .t3-ctx-bar-track {
      height: 5px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 7%, transparent);
      overflow: hidden;
      margin: 9px 0 10px 0;
    }
    .t3-ctx-bar-fill {
      height: 100%;
      border-radius: 999px;
      background: var(--hud-fg);
      transition: width 0.25s ease, background 0.2s ease;
    }
    .t3-ctx-bar-fill.mid { background: var(--hud-amber-fill); }
    .t3-ctx-bar-fill.warn { background: var(--hud-orange-fill); }
    .t3-ctx-bar-fill.err { background: var(--hud-red-fill); }
    .t3-cache-bar-fill { background: var(--hud-emerald-fill); }
    .t3-cache-bar-fill.mid { background: var(--hud-cyan); }
    .t3-cache-bar-fill.low { background: var(--hud-amber-fill); }
    #t3-hud-ring-arc {
      transition: stroke-dashoffset 0.25s ease, stroke 0.2s ease;
    }
    .t3-ctx-heading, .t3-ctx-summary {
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 8px;
      font-variant-numeric: tabular-nums;
    }
    .t3-ctx-heading { font-size: 11px; }
    .t3-ctx-heading > span { color: var(--hud-muted); }
    .t3-ctx-title { font-size: 12px; font-weight: 560; color: var(--hud-fg) !important; white-space: nowrap; }
    .t3-ctx-mono { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; font-variant-numeric: tabular-nums; white-space: nowrap; }
    .t3-ctx-mono.is-strong { font-size: 11.5px; font-weight: 560; color: var(--hud-fg) !important; }
    .t3-ctx-summary { margin-top: 7px; font-size: 11.5px; }
    .t3-ctx-summary > span:first-child { color: var(--hud-muted); }
    .t3-ctx-summary > span:last-child { font-weight: 600; }
    .t3-cache-bar-track { margin-bottom: 0; }
    .t3-hud-tok-wrap {
      display: inline-flex;
      align-items: center;
      gap: 4px;
    }
    .t3-hud-tok-icon {
      width: 12px;
      height: 12px;
      flex: none;
      color: var(--hud-muted);
    }
    #t3-hud-cost {
      display: inline-flex;
      align-items: center;
      gap: 4px;
    }
    .t3-hud-sub-badge {
      color: var(--hud-violet);
      background: color-mix(in srgb, var(--hud-violet) 11%, transparent);
      padding: 0 5px;
      border-radius: 999px;
      font-size: 11px;
      line-height: 17px;
    }
    .t3-hud-quota-track {
      width: 26px;
      height: 4.5px;
      flex: none;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 11%, transparent);
      overflow: hidden;
    }
    .t3-hud-metric:hover {
      background: var(--hud-hover);
    }
    .t3-hud-metric .lbl {
      color: var(--hud-muted);
      font-size: 10.5px;
    }
    .t3-hud-metric .val {
      font-weight: 500;
    }
    .t3-hud-sep {
      width: 1px;
      height: 12px;
      background: var(--hud-border);
      margin: 0 1px;
      flex: none;
    }

    .t3-hud-dot {
      width: 6px;
      height: 6px;
      border-radius: 999px;
      background: var(--hud-muted);
      flex: none;
    }
    .t3-hud-dot.running {
      background: #10b981;
      box-shadow: 0 0 0 0 rgba(16, 185, 129, 0.52), 0 0 6px rgba(16, 185, 129, 0.42);
      animation: t3HudBreath 1.6s ease-in-out infinite;
    }
    html.dark .t3-hud-dot.running,
    #t3-hud-root[data-theme="dark"] .t3-hud-dot.running {
      background: #34d399;
    }
    .t3-hud-dot.ready {
      background: var(--hud-fg);
      animation: none;
    }
    @keyframes t3HudBreath {
      0%, 100% {
        box-shadow: 0 0 0 0 rgba(16, 185, 129, 0.52), 0 0 6px rgba(16, 185, 129, 0.42);
        transform: scale(1);
        opacity: 1;
      }
      50% {
        box-shadow: 0 0 0 4.5px rgba(16, 185, 129, 0), 0 0 10px rgba(16, 185, 129, 0.22);
        transform: scale(1.1);
        opacity: 0.85;
      }
    }
    @media (prefers-reduced-motion: reduce) {
      .t3-hud-dot.running {
        animation: none;
        box-shadow: 0 0 6px rgba(16, 185, 129, 0.42);
      }
      .t3-hud-quota-ring[data-hud-quota-running="true"] { animation: none !important; }
      .t3-hud-quota-ring .quota-arc, .t3-hud-quota-ring .quota-track, .t3-hud-quota-ring .quota-manual-track { transition: none !important; }
    }

    #t3-hud-git-btn {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      height: 21px;
      padding: 0 7px;
      border-radius: 5px;
      border: 0;
      background: transparent;
      color: var(--hud-fg);
      font: inherit;
      font-size: 11.5px;
      font-weight: 500;
      cursor: pointer;
      white-space: nowrap;
      transition: background 0.12s ease, color 0.12s ease;
    }
    #t3-hud-git-btn:hover {
      background: var(--hud-hover);
    }
    #t3-hud-git-btn.active {
      background: color-mix(in srgb, var(--hud-blue) 11%, transparent);
      color: var(--hud-blue);
    }
    #t3-hud-git-btn:hover .t3-git-symbol,
    #t3-hud-git-btn.active .t3-git-symbol {
      color: var(--hud-blue);
    }
    .t3-hud-branch-text {
      max-width: 110px;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-hud-dirty-dot {
      font-size: 10px;
      padding: 1px 4px;
      border-radius: 4px;
      background: color-mix(in srgb, var(--hud-amber) 12%, transparent);
      color: var(--hud-amber);
      font-variant-numeric: tabular-nums;
    }

    /* Hover breakdown card above bottom HUD capsule */
    #t3-hud-popover {
      box-sizing: border-box;
      pointer-events: none;
      position: fixed;
      width: 324px;
      max-width: calc(100vw - 24px);
      padding: 10px 12px;
      border-radius: 14px;
      background: var(--hud-glass-bg);
      backdrop-filter: blur(18px) saturate(155%);
      -webkit-backdrop-filter: blur(18px) saturate(155%);
      border: 1px solid var(--hud-border);
      box-shadow: var(--hud-glass-shadow);
      font-size: 11.5px;
      line-height: 1.5;
      opacity: 0;
      visibility: hidden;
      overflow-y: auto;
      transform: translateY(3px);
      transition: opacity 0.18s cubic-bezier(0.22, 1, 0.36, 1), transform 0.22s cubic-bezier(0.22, 1, 0.36, 1);
      z-index: 60;
    }
    #t3-hud-popover.is-context-compact {
      padding: 10px 13px;
      border-radius: 10px;
    }
    #t3-hud-popover.visible {
      opacity: 1;
      visibility: visible;
      transform: translateY(0);
      pointer-events: auto;
    }
    .t3-pop-sec-hdr {
      font-size: 10.5px;
      font-weight: 600;
      color: var(--hud-muted);
      margin-top: 7px;
      margin-bottom: 3px;
      padding-top: 6px;
      border-top: 1px solid var(--hud-border);
      display: flex;
      justify-content: space-between;
      align-items: center;
    }
    [data-t3-hud-version] .t3-pop-sec-hdr {
      flex-wrap: wrap;
      gap: 4px 8px;
    }
    .t3-hud-version-label {
      display: inline-flex;
      align-items: center;
      gap: 6px;
    }
    .t3-hud-version-actions, .t3-hud-update-info {
      display: flex;
      align-items: center;
      gap: 8px;
    }
    .t3-hud-version-actions {
      max-width: 100%;
      margin-inline-start: auto;
      font-variant-numeric: tabular-nums;
    }
    .t3-hud-version-actions > span {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-hud-update-info {
      justify-content: space-between;
      color: var(--hud-muted);
      font-size: 10.5px;
    }
    .t3-hud-update-info > :not(:empty):not([hidden]) { margin-top: 3px; }
    .t3-hud-update-release {
      color: var(--hud-fg);
      text-decoration: underline;
      text-underline-offset: 2px;
      white-space: nowrap;
    }
    .t3-hud-update-button[aria-disabled="true"] { cursor: default; opacity: 0.6; }
    .t3-quota-row {
      display: grid;
      grid-template-columns: minmax(0, 1.35fr) minmax(48px, 0.8fr) auto;
      align-items: center;
      gap: 8px;
      padding: 2px 0;
      font-variant-numeric: tabular-nums;
    }
    .t3-quota-lbl {
      color: var(--hud-muted);
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      font-size: 11px;
    }
    .t3-quota-track {
      height: 6px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 12%, transparent);
      overflow: hidden;
    }
    .t3-quota-fill, #t3-hud-quota-bar {
      height: 100%;
      border-radius: 999px;
      background: var(--hud-emerald-fill);
      transition: width 0.25s ease, background 0.2s ease;
    }
    .t3-quota-fill.ok, #t3-hud-quota-bar.ok { background: #16a34a; }
    .t3-quota-fill.plenty, #t3-hud-quota-bar.plenty { background: #00c896; }
    .t3-quota-fill.mid, #t3-hud-quota-bar.mid { background: var(--hud-amber-fill); }
    .t3-quota-fill.warn, #t3-hud-quota-bar.warn { background: var(--hud-orange-fill); }
    .t3-quota-fill.err, #t3-hud-quota-bar.err { background: var(--hud-red-fill); }
    .t3-quota-val {
      font-weight: 500;
      font-size: 11px;
      text-align: right;
      min-width: 32px;
    }
    .t3-quota-val, #t3-hud-quota { color: var(--hud-emerald); }
    .t3-quota-val.ok, #t3-hud-quota.ok { color: #16a34a; }
    .t3-quota-val.plenty, #t3-hud-quota.plenty { color: #00c896; }
    .t3-quota-val.mid, #t3-hud-quota.mid { color: var(--hud-amber); }
    .t3-quota-val.warn, #t3-hud-quota.warn { color: var(--hud-orange); }
    .t3-quota-val.err, #t3-hud-quota.err { color: var(--hud-red); }
    .t3-pop-title {
      font-weight: 600;
      font-size: 12px;
      margin-bottom: 6px;
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 8px;
      border-bottom: 1px solid var(--hud-border);
      padding-bottom: 5px;
    }
    .t3-pop-row {
      display: flex;
      justify-content: space-between;
      align-items: center;
      gap: 8px;
      padding: 1.5px 0;
      font-variant-numeric: tabular-nums;
    }
    .t3-pop-row span:first-child {
      color: var(--hud-muted);
    }
    .t3-pop-row span:last-child {
      font-weight: 500;
    }
    .t3-lang-switch, .t3-hud-update-button, .t3-hud-settings-button {
      border: 1px solid var(--hud-border);
      background: var(--hud-surface);
      color: var(--hud-fg);
      font: inherit;
      font-size: 10.5px;
      font-weight: 600;
      padding: 2px 7px;
      border-radius: 999px;
      cursor: pointer;
      flex: none;
      line-height: 1.2;
      transition: background 0.12s ease;
    }
    .t3-hud-settings-button {
      display: inline-flex;
      align-items: center;
      gap: 4px;
    }
    .t3-hud-settings-button svg { flex: none; }
    .t3-lang-switch:hover, .t3-hud-settings-button:hover, .t3-hud-update-button:not([aria-disabled="true"]):hover {
      background: var(--hud-hover);
    }

    /* Non-modal, draggable Git Graph window. Host dialogs always take priority. */
    #t3-hud-git-drawer {
      --git-graph-width: 52px;
      --git-columns: var(--git-graph-width) minmax(0, 1fr) 112px 112px 88px;
      --git-lane-bg: color-mix(in srgb, var(--hud-fg) 2%, var(--hud-bg-solid));
      box-sizing: border-box;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      width: min(920px, calc(100vw - 48px));
      height: min(600px, calc(100vh - 96px));
      left: calc((100vw - min(920px, calc(100vw - 48px))) / 2);
      top: calc((100vh - min(600px, calc(100vh - 96px))) / 2);
      display: flex;
      flex-direction: column;
      border-radius: 14px;
      background: var(--hud-bg-solid);
      border: 1px solid var(--hud-border);
      box-shadow: var(--hud-shadow);
      overflow: hidden;
      z-index: 9995;
      transition: opacity 0.15s ease, visibility 0.15s ease;
    }
    #t3-hud-git-drawer * {
      box-sizing: border-box;
    }
    #t3-hud-git-drawer.closed,
    #t3-hud-git-drawer.occluded {
      visibility: hidden;
      opacity: 0;
      pointer-events: none;
    }
    @keyframes t3HudGlassBreath {
      0%, 100% {
        box-shadow: inset 0 1px 0 var(--hud-glass-top, rgba(255, 255, 255, 0.65)), 0 0 0 1px color-mix(in srgb, var(--hud-fg) 6%, transparent);
      }
      50% {
        box-shadow: inset 0 1px 0 var(--hud-glass-top, rgba(255, 255, 255, 0.65)), 0 0 0 2.5px color-mix(in srgb, var(--hud-fg) 4%, transparent), 0 4px 14px color-mix(in srgb, var(--hud-fg) 5%, transparent);
      }
    }
    @media (prefers-reduced-motion: reduce) {
      .t3-qcard-badge {
        animation: none !important;
      }
      .t3-qcard-win,
      .t3-qcard-win:hover,
      .t3-qcard-manual-btn,
      .t3-qcard-manual-btn:hover,
      .t3-commit-summary-card,
      .t3-commit-summary-card:hover,
      #t3-hud-topbar,
      #t3-hud-topbar:hover {
        transition: none !important;
        transform: none !important;
      }
    }
`;

  // src/renderer/styles-popovers.ts
  var HUD_CSS_POPOVERS = `
    .t3-git-hdr {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      flex: none;
      height: 44px;
      padding: 0 14px;
      border-bottom: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-surface) 45%, var(--hud-bg-solid));
      cursor: grab;
      user-select: none;
      touch-action: none;
    }
    .t3-git-hdr:active {
      cursor: grabbing;
    }
    .t3-git-hdr-left {
      display: flex;
      align-items: center;
      gap: 7px;
      min-width: 0;
      flex: 1;
    }
    .t3-git-repo {
      font-weight: 600;
      font-size: 13px;
      flex: none;
      white-space: nowrap;
    }
    .t3-git-symbol {
      display: block;
      flex: none;
    }
    .t3-git-repo-state {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
      max-width: 240px;
      padding: 3px 7px;
      border: 1px solid var(--hud-border);
      border-radius: 6px;
      background: var(--hud-bg-solid);
      color: var(--hud-muted);
      font-size: 10.5px;
    }
    .t3-git-branch-pill {
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-git-hdr-actions {
      display: flex;
      align-items: center;
      gap: 4px;
      flex: none;
    }
    .t3-git-icon-btn {
      border: 1px solid transparent;
      background: transparent;
      color: var(--hud-muted);
      width: 26px;
      height: 26px;
      padding: 0;
      border-radius: 6px;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      cursor: pointer;
      transition: background 0.12s, color 0.12s;
    }
    .t3-git-icon-btn:hover {
      background: var(--hud-hover);
      color: var(--hud-fg);
    }

    .t3-git-search {
      flex: 1 1 150px;
      min-width: 0;
      max-width: 210px;
      height: 26px;
      margin-left: auto;
      padding: 0 8px;
      border-radius: 6px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      font: inherit;
      font-size: 11.5px;
      outline: none;
    }
    .t3-git-search:focus {
      border-color: #5d5d5d;
    }
    #t3-hud-git-drawer button:focus-visible,
    .t3-git-row:focus-visible {
      outline: 2px solid #5d5d5d;
      outline-offset: -2px;
    }
    .t3-git-status-badge {
      flex: none;
      padding-left: 6px;
      border-left: 1px solid var(--hud-border);
      white-space: nowrap;
      font-variant-numeric: tabular-nums;
    }

    .t3-git-branch-diff-bar {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 10px;
      flex: none;
      padding: 6px 14px;
      border-bottom: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-surface) 30%, var(--hud-bg-solid));
      min-width: 0;
    }
    .t3-git-branch-diff-bar.hidden {
      display: none;
    }
    .t3-git-branch-diff-pill {
      display: inline-flex;
      align-items: center;
      gap: 7px;
      min-width: 0;
      max-width: calc(100% - 84px);
      height: 26px;
      padding: 0 10px;
      border-radius: 999px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      font: inherit;
      font-size: 11.5px;
      font-variant-numeric: tabular-nums;
      cursor: pointer;
      transition: background 0.12s ease, border-color 0.12s ease, box-shadow 0.12s ease;
    }
    .t3-git-branch-diff-pill:hover {
      background: var(--hud-hover);
      border-color: color-mix(in srgb, var(--hud-fg) 28%, var(--hud-border));
    }
    .t3-git-branch-diff-pill.active {
      border-color: var(--hud-fg);
      background: var(--hud-hover);
      box-shadow: 0 0 0 1px color-mix(in srgb, var(--hud-fg) 14%, transparent);
    }
    .t3-git-branch-diff-sym {
      flex: none;
      font-weight: 600;
      color: var(--hud-muted);
    }
    .t3-git-branch-diff-label {
      flex: none;
      font-weight: 600;
      color: var(--hud-fg);
      white-space: nowrap;
    }
    .t3-git-branch-diff-base {
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      color: var(--hud-muted);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11px;
    }
    .t3-git-branch-diff-nums {
      flex: none;
      display: inline-flex;
      align-items: center;
      gap: 6px;
      margin-left: 2px;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11.5px;
      font-weight: 600;
      white-space: nowrap;
    }
    .t3-git-branch-diff-hint {
      flex: none;
      font-size: 11px;
      color: var(--hud-muted);
      white-space: nowrap;
      user-select: none;
    }

    #t3-git-stat-popover {
      box-sizing: border-box;
      position: fixed;
      z-index: 2147483002;
      pointer-events: none;
      min-width: 196px;
      max-width: 280px;
      padding: 10px 14px;
      border-radius: 12px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      box-shadow: var(--hud-shadow);
      color: var(--hud-fg);
      font-size: 12px;
      line-height: 1.45;
      font-variant-numeric: tabular-nums;
      opacity: 0;
      visibility: hidden;
      transform: translateY(2px);
      transition: opacity 0.1s ease, transform 0.1s ease;
    }
    #t3-git-stat-popover.visible {
      opacity: 1;
      visibility: visible;
      transform: translateY(0);
    }
    .t3-git-stat-pop-grid {
      display: grid;
      grid-template-columns: minmax(48px, 1fr) auto auto;
      align-items: baseline;
      gap: 4px 14px;
    }
    .t3-git-stat-pop-lbl {
      color: var(--hud-muted);
      font-size: 12px;
      white-space: nowrap;
    }
    .t3-git-stat-pop-num {
      text-align: right;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 12px;
      font-weight: 500;
      white-space: nowrap;
    }
    .t3-git-stat-pop-sep {
      grid-column: 1 / -1;
      height: 1px;
      background: var(--hud-border);
      margin: 4px 0;
    }
    .t3-git-stat-pop-total-lbl {
      color: var(--hud-fg);
      font-weight: 600;
      font-size: 12px;
      white-space: nowrap;
    }
    .t3-git-stat-pop-total-num {
      font-weight: 600;
    }

    .t3-git-list {
      flex: 1 1 0;
      min-height: 0;
      overflow-y: auto;
      overflow-x: hidden;
    }
    .t3-git-table-head,
    .t3-git-row {
      display: grid;
      grid-template-columns: var(--git-columns);
      align-items: stretch;
    }
    .t3-git-table-head {
      height: 34px;
      position: sticky;
      top: 0;
      z-index: 2;
      background: color-mix(in srgb, var(--hud-surface) 70%, var(--hud-bg-solid));
      box-shadow: 0 1px 0 var(--hud-border);
      color: var(--hud-muted);
      font-size: 12px;
      font-weight: 500;
    }
    .t3-git-table-head > div {
      display: flex;
      align-items: center;
      min-width: 0;
      padding: 0 12px;
      font-family: inherit;
      font-size: 12px;
    }
    .t3-git-table-head > div + div {
      border-left: 1px solid var(--hud-border);
    }
    .t3-git-table-head > div:nth-child(2) {
      border-left: 0;
    }
    .t3-git-table-head > div::before { display: none; }
    .t3-git-row {
      height: 38px;
      cursor: pointer;
      font-variant-numeric: tabular-nums;
      transition: background 0.1s ease;
    }
    .t3-git-row > div:not(.t3-git-graph-cell) {
      border-bottom: 1px solid color-mix(in srgb, var(--hud-border) 55%, transparent);
    }
    .t3-git-row:hover {
      background: var(--hud-hover);
    }
    .t3-git-row.selected {
      background: var(--hud-hover);
    }
    .t3-git-graph-cell,
    .t3-git-table-head > div:first-child {
      background: var(--git-lane-bg);
      border-right: 1px solid var(--hud-border);
    }
    .t3-git-graph-cell {
      display: flex;
      align-items: center;
      overflow: hidden;
    }
    .t3-git-main-cell {
      min-width: 0;
      display: flex;
      align-items: center;
      gap: 7px;
      padding: 0 12px;
      font-size: 13px;
    }
    .t3-git-refs {
      display: flex;
      align-items: center;
      gap: 4px;
      flex: 0 1 auto;
      min-width: 0;
      max-width: 78%;
    }
    .t3-git-ref {
      display: inline-flex;
      align-items: center;
      gap: 4px;
      min-width: 0;
      max-width: 155px;
      height: 21px;
      padding: 0 5px;
      border-radius: 6px;
      border: 1px solid var(--hud-border);
      background: var(--hud-surface);
      color: var(--hud-muted);
      font-size: 11px;
      font-weight: 400;
      white-space: nowrap;
      flex: 0 1 auto;
      overflow: hidden;
    }
    .t3-git-ref svg {
      flex: none;
    }
    .t3-git-ref.short {
      flex-shrink: 0;
    }
    .t3-git-ref-label {
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .t3-git-ref.head {
      flex: none;
      background: rgba(0, 0, 0, 0.04);
      border-color: rgba(0, 0, 0, 0.12);
      color: #5d5d5d;
      font-weight: 600;
    }
    html.dark .t3-git-ref.head {
      color: #5d5d5d;
    }

    .t3-git-subj {
      flex: 1;
      min-width: 0;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
      color: var(--hud-fg);
    }
    .t3-git-row-stat {
      flex: none;
      margin-left: auto;
      display: inline-flex;
      align-items: center;
      gap: 5px;
      padding: 1px 6px;
      border-radius: 999px;
      border: 1px solid transparent;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11px;
      font-weight: 500;
      font-variant-numeric: tabular-nums;
      white-space: nowrap;
      transition: background 0.1s ease, border-color 0.1s ease;
    }
    .t3-git-row-stat:hover {
      background: var(--hud-bg-solid);
      border-color: var(--hud-border);
    }
    .t3-git-date,
    .t3-git-author,
    .t3-git-sha {
      position: relative;
      display: flex;
      align-items: center;
      min-width: 0;
      padding: 0 12px;
      color: var(--hud-muted);
      font-size: 12.5px;
    }
    .t3-git-date::before,
    .t3-git-author::before,
    .t3-git-sha::before {
      content: "";
      position: absolute;
      left: 0;
      top: 10px;
      bottom: 10px;
      width: 1px;
      background: var(--hud-border);
    }
    .t3-git-cell-text {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-git-sha {
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 12px;
    }

    /* Commit detail split pane inside drawer */
    #t3-hud-commit-pane {
      border-top: 1px solid var(--hud-border);
      background: var(--hud-surface);
      flex: 0 0 48%;
      min-height: 0;
      max-height: 48%;
      display: flex;
      flex-direction: column;
      overflow: hidden;
    }
    #t3-hud-commit-pane.hidden {
      display: none;
    }
    .t3-commit-hdr {
      display: flex;
      justify-content: space-between;
      align-items: flex-start;
      gap: 8px;
      padding: 8px 12px 6px;
      border-bottom: 1px solid var(--hud-border);
      font-size: 11.5px;
      flex: none;
    }
    .t3-commit-msg {
      font-weight: 600;
      white-space: pre-wrap;
      word-break: break-word;
      max-height: 54px;
      overflow-y: auto;
    }
    #t3-commit-meta {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-commit-body {
      flex: 1;
      min-height: 0;
      overflow: auto;
      padding: 8px 12px 12px;
      font-size: 11px;
    }
    .t3-commit-summary-card {
      display: flex;
      flex-direction: column;
      gap: 7px;
      padding: 10px 12px;
      margin-bottom: 10px;
      border-radius: 12px;
      border: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-bg-solid) 78%, transparent);
      backdrop-filter: blur(18px) saturate(155%);
      -webkit-backdrop-filter: blur(18px) saturate(155%);
      box-shadow: inset 0 1px 0 var(--hud-glass-top, rgba(255, 255, 255, 0.65)), 0 4px 16px rgba(0, 0, 0, 0.05);
      font-variant-numeric: tabular-nums;
      transition: transform 0.24s cubic-bezier(0.22, 1, 0.36, 1), border-color 0.22s cubic-bezier(0.22, 1, 0.36, 1), box-shadow 0.24s cubic-bezier(0.22, 1, 0.36, 1);
      animation: t3HudGlassBreath 3.2s ease-in-out infinite;
    }
    .t3-commit-summary-card:hover {
      transform: translateY(-1px);
      border-color: color-mix(in srgb, var(--hud-fg) 20%, var(--hud-border));
    }
    .t3-commit-summary-row {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      gap: 8px 16px;
      font-size: 11.5px;
    }
    .t3-commit-summary-item {
      display: inline-flex;
      align-items: baseline;
      gap: 6px;
      white-space: nowrap;
    }
    .t3-commit-summary-lbl {
      color: var(--hud-muted);
      font-weight: 500;
    }
    .t3-commit-summary-item.is-total .t3-commit-summary-lbl {
      color: var(--hud-fg);
      font-weight: 600;
    }
    .t3-commit-summary-nums {
      display: inline-flex;
      align-items: baseline;
      gap: 5px;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11.5px;
      font-weight: 600;
    }
    .t3-commit-ratio-wrap {
      display: flex;
      align-items: center;
      gap: 8px;
    }
    .t3-commit-ratio-bar {
      flex: 1;
      height: 4px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 10%, transparent);
      overflow: hidden;
      display: flex;
    }
    .t3-commit-ratio-code {
      height: 100%;
      background: var(--hud-fg);
      transition: width 0.2s ease;
    }
    .t3-commit-ratio-test {
      height: 100%;
      background: color-mix(in srgb, var(--hud-fg) 30%, transparent);
      transition: width 0.2s ease;
    }
    .t3-commit-ratio-meta {
      flex: none;
      font-size: 10px;
      color: var(--hud-muted);
      white-space: nowrap;
    }
    .t3-insights-panel {
      padding: 8px 10px;
      margin-bottom: 8px;
      border-radius: 8px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
    }
    .t3-insights-hdr {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      margin-bottom: 6px;
    }
    .t3-insights-title {
      font-size: 11.5px;
      font-weight: 600;
      color: var(--hud-fg);
    }
    .t3-insights-count {
      font-size: 10.5px;
      color: var(--hud-muted);
      font-variant-numeric: tabular-nums;
    }
    .t3-insights-clean {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      font-size: 11px;
      font-weight: 500;
      color: #059669;
    }
    html.dark .t3-insights-clean,
    #t3-hud-root[data-theme="dark"] .t3-insights-clean {
      color: #34d399;
    }
    .t3-insight-unavailable {
      font-size: 11px;
      line-height: 1.45;
      color: #b45309;
      background: rgba(217, 119, 6, 0.08);
      border: 1px solid rgba(217, 119, 6, 0.24);
      border-radius: 6px;
      padding: 5px 8px;
    }
    html.dark .t3-insight-unavailable,
    #t3-hud-root[data-theme="dark"] .t3-insight-unavailable {
      color: #fbbf24;
      background: rgba(251, 191, 36, 0.1);
      border-color: rgba(251, 191, 36, 0.26);
    }
    @media (prefers-reduced-motion: reduce) {
      .t3-commit-summary-card {
        animation: none;
        transition: none;
        transform: none;
      }
    }
`;

  // src/renderer/styles-git.ts
  var HUD_CSS_GIT = `
    .t3-insights-list {
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .t3-insight-item {
      padding: 6px 8px;
      border-radius: 6px;
      border: 1px solid var(--hud-border);
      background: color-mix(in srgb, var(--hud-surface) 42%, var(--hud-bg-solid));
    }
    .t3-insight-item-hdr {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
    }
    .t3-insight-tag {
      flex: none;
      display: inline-flex;
      align-items: center;
      height: 17px;
      padding: 0 6px;
      border-radius: 4px;
      font-size: 10px;
      font-weight: 600;
      white-space: nowrap;
      border: 1px solid var(--hud-border);
    }
    .t3-insight-tag.over-defensive {
      background: rgba(217, 119, 6, 0.12);
      border-color: rgba(217, 119, 6, 0.32);
      color: #b45309;
    }
    html.dark .t3-insight-tag.over-defensive,
    #t3-hud-root[data-theme="dark"] .t3-insight-tag.over-defensive {
      background: rgba(251, 191, 36, 0.14);
      border-color: rgba(251, 191, 36, 0.34);
      color: #fbbf24;
    }
    .t3-insight-tag.optimizable {
      background: rgba(100, 116, 139, 0.11);
      border-color: rgba(100, 116, 139, 0.28);
      color: #475569;
    }
    html.dark .t3-insight-tag.optimizable,
    #t3-hud-root[data-theme="dark"] .t3-insight-tag.optimizable {
      background: rgba(148, 163, 184, 0.14);
      border-color: rgba(148, 163, 184, 0.30);
      color: #cbd5e1;
    }
    .t3-insight-item-title {
      flex: 1;
      min-width: 0;
      font-size: 11.5px;
      font-weight: 600;
      color: var(--hud-fg);
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .t3-insight-item-cnt {
      flex: none;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10px;
      color: var(--hud-muted);
      padding: 0 5px;
      border-radius: 999px;
      background: color-mix(in srgb, var(--hud-fg) 6%, transparent);
    }
    .t3-insight-detail {
      margin-top: 3px;
      font-size: 10.5px;
      line-height: 1.45;
      color: var(--hud-muted);
      word-break: break-word;
    }
    .t3-insight-locs {
      display: flex;
      flex-wrap: wrap;
      gap: 4px 6px;
      margin-top: 5px;
    }
    .t3-insight-loc-btn {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      max-width: 100%;
      padding: 2px 7px;
      border-radius: 5px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10px;
      line-height: 1.35;
      cursor: pointer;
      transition: background 0.1s ease, border-color 0.1s ease;
    }
    .t3-insight-loc-btn:hover {
      background: var(--hud-hover);
      border-color: color-mix(in srgb, var(--hud-fg) 30%, var(--hud-border));
    }
    .t3-insight-loc-btn.is-active {
      border-color: var(--hud-fg);
      background: color-mix(in srgb, var(--hud-fg) 9%, var(--hud-bg-solid));
    }
    .t3-insight-loc-ref {
      flex: none;
      font-weight: 600;
      white-space: nowrap;
    }
    .t3-insight-loc-snippet {
      min-width: 0;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      color: var(--hud-muted);
      max-width: 240px;
    }
    .t3-insight-loc-btn:focus-visible,
    .t3-commit-file:focus-visible,
    .t3-git-branch-diff-pill:focus-visible {
      outline: 2px solid var(--hud-fg);
      outline-offset: 1px;
    }
    .t3-commit-files {
      display: flex;
      flex-direction: column;
      gap: 1px;
    }
    .t3-commit-file {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      width: 100%;
      padding: 3px 6px;
      border-radius: 5px;
      border: 1px solid transparent;
      background: transparent;
      color: inherit;
      text-align: left;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 11px;
      cursor: pointer;
      transition: background 0.1s ease, border-color 0.1s ease;
    }
    .t3-commit-file:hover {
      background: var(--hud-hover);
    }
    .t3-commit-file.is-active {
      background: var(--hud-hover);
      border-color: color-mix(in srgb, var(--hud-fg) 32%, transparent);
    }
    .t3-commit-file-left {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
      flex: 1;
    }
    .t3-file-cat-badge {
      flex: none;
      display: inline-flex;
      align-items: center;
      height: 16px;
      padding: 0 5px;
      border-radius: 4px;
      font-family: -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      font-size: 9.5px;
      font-weight: 600;
      white-space: nowrap;
      border: 1px solid var(--hud-border);
    }
    .t3-file-cat-badge.code {
      background: color-mix(in srgb, var(--hud-fg) 7%, transparent);
      color: var(--hud-fg);
    }
    .t3-file-cat-badge.test {
      background: transparent;
      color: var(--hud-muted);
    }
    .t3-commit-file-path {
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
      min-width: 0;
    }
    .t3-commit-file-right {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      flex: none;
      font-variant-numeric: tabular-nums;
    }
    .t3-file-insight-badge {
      display: inline-flex;
      align-items: center;
      height: 16px;
      padding: 0 5px;
      border-radius: 999px;
      border: 1px solid rgba(217, 119, 6, 0.30);
      background: rgba(217, 119, 6, 0.10);
      color: #b45309;
      font-family: -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      font-size: 9.5px;
      font-weight: 600;
      white-space: nowrap;
    }
    html.dark .t3-file-insight-badge,
    #t3-hud-root[data-theme="dark"] .t3-file-insight-badge {
      border-color: rgba(251, 191, 36, 0.32);
      background: rgba(251, 191, 36, 0.13);
      color: #fbbf24;
    }
    .t3-diff-add { color: #059669; }
    .t3-diff-del { color: #dc2626; }
    html.dark .t3-diff-add,
    #t3-hud-root[data-theme="dark"] .t3-diff-add { color: #34d399; }
    html.dark .t3-diff-del,
    #t3-hud-root[data-theme="dark"] .t3-diff-del { color: #f87171; }
    .t3-patch-box {
      margin-top: 8px;
      padding: 4px 0;
      border-radius: 8px;
      border: 1px solid var(--hud-border);
      background: var(--hud-bg-solid);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 10.5px;
      line-height: 1.48;
      overflow-x: auto;
    }
    .t3-patch-file {
      border-left: 2px solid transparent;
      transition: background 0.12s ease, border-color 0.12s ease;
    }
    .t3-patch-file + .t3-patch-file {
      border-top: 1px solid var(--hud-border);
      margin-top: 4px;
      padding-top: 4px;
    }
    .t3-patch-file.is-highlighted {
      border-left-color: var(--hud-fg);
      background: color-mix(in srgb, var(--hud-fg) 2.5%, transparent);
    }
    .t3-patch-line {
      display: block;
      padding: 0 10px;
      white-space: pre;
      min-height: 1.48em;
    }
    .t3-patch-line.t3-diff-add {
      background: rgba(5, 150, 105, 0.08);
    }
    .t3-patch-line.t3-diff-del {
      background: rgba(220, 38, 38, 0.08);
    }
    html.dark .t3-patch-line.t3-diff-add,
    #t3-hud-root[data-theme="dark"] .t3-patch-line.t3-diff-add {
      background: rgba(52, 211, 153, 0.12);
    }
    html.dark .t3-patch-line.t3-diff-del,
    #t3-hud-root[data-theme="dark"] .t3-patch-line.t3-diff-del {
      background: rgba(248, 113, 113, 0.12);
    }
    .t3-patch-hunk {
      color: var(--hud-muted);
      background: color-mix(in srgb, var(--hud-fg) 4%, transparent);
    }
    .t3-patch-meta {
      color: var(--hud-muted);
      font-weight: 600;
    }
    .t3-patch-line.is-line-highlighted {
      box-shadow: inset 3px 0 0 var(--hud-fg);
      background: color-mix(in srgb, var(--hud-fg) 10%, transparent);
    }
    .t3-empty-msg {
      padding: 28px 16px;
      text-align: center;
      color: var(--hud-muted);
      font-size: 12px;
    }
    @media (max-width: 679px) {
      #t3-hud-git-drawer {
        --git-columns: var(--git-graph-width) minmax(0, 1fr) 96px 72px;
      }
      .t3-git-repo-state,
      .t3-git-row > .t3-git-author,
      .t3-git-table-head > .t3-git-author {
        display: none;
      }
      .t3-git-hdr { padding: 0 10px; }
      .t3-git-hdr-left { gap: 6px; }
      .t3-git-hdr-actions { gap: 2px; }
      .t3-git-branch-diff-bar { padding: 5px 10px; }
      .t3-git-branch-diff-pill { max-width: 100%; }
      .t3-git-branch-diff-hint { display: none; }
      .t3-git-main-cell { padding: 0 9px; gap: 5px; }
      .t3-git-date, .t3-git-sha { padding: 0 9px; font-size: 11px; }
      .t3-git-refs { max-width: 55%; }
      .t3-git-ref { max-width: 95px; font-size: 10px; }
      .t3-git-ref:nth-child(n+2) { display: none; }
      #t3-hud-topbar { max-width: calc(100vw - 24px); }
      #t3-hud-quota-item, #t3-hud-quota-sep { display: none !important; }
      #t3-hud-cache-lbl { display: none; }
    }
    @media (max-width: 559px) {
      .t3-hud-compact-hide { display: none; }
      #t3-hud-dirty { display: none !important; }
      #t3-hud-topbar { font-size: 10.5px; padding: 0 5px; gap: 0; }
      .t3-hud-metric { padding: 0 4px; }
      #t3-hud-git-btn { font-size: 10.5px; padding: 0 5px; }
    }
    @media (max-width: 399px) {
      #t3-hud-git-drawer {
        width: calc(100vw - 24px);
        left: 12px;
        --git-columns: var(--git-graph-width) minmax(0, 1fr) 80px 62px;
      }
      .t3-git-hdr-left .t3-git-symbol { display: none; }
      .t3-git-date, .t3-git-sha { padding: 0 5px; font-size: 10px; }
    }
    /* OpenAI monochrome chrome. Quota is the sole semantic-color exception. */
    #t3-hud-root{--hud-bg:#fff;--hud-bg-solid:#fff;--hud-fg:#0d0d0d;--hud-muted:#5d5d5d;--hud-surface:#f7f7f8;--hud-border:#ececec;--hud-hover:rgba(0,0,0,.04);--hud-emerald:var(--hud-fg);--hud-blue:var(--hud-fg);--hud-cyan:var(--hud-fg);--hud-amber:var(--hud-muted);--hud-orange:var(--hud-fg);--hud-red:var(--hud-fg);--hud-violet:var(--hud-fg);--hud-emerald-fill:var(--hud-fg);--hud-blue-fill:var(--hud-fg);--hud-amber-fill:var(--hud-fg);--hud-orange-fill:var(--hud-fg);--hud-red-fill:var(--hud-fg)}
    .t3-hud-composer-spaced{padding-top:var(--t3-hud-composer-space,29px)!important}
    #t3-hud-topbar{height:27px;padding:0 7px;border-radius:8px;background:var(--hud-bg-solid);backdrop-filter:none;-webkit-backdrop-filter:none;box-shadow:0 1px 3px #00000005;font-size:10px}
    #t3-hud-git-btn{font-size:10px}.t3-hud-sub-badge{background:var(--hud-surface);color:var(--hud-muted)}#t3-hud-git-btn.active{background:var(--hud-fg);color:var(--hud-bg-solid)}#t3-hud-git-btn.active .t3-git-symbol{color:inherit}
    #t3-hud-root .t3-quota-fill,#t3-hud-root #t3-hud-quota-bar{background:#16a34a}#t3-hud-root .t3-quota-val,#t3-hud-root #t3-hud-quota{color:#16a34a}
    #t3-hud-root .t3-quota-fill.plenty,#t3-hud-root #t3-hud-quota-bar.plenty{background:#00c896}#t3-hud-root .t3-quota-val.plenty,#t3-hud-root #t3-hud-quota.plenty{color:#00c896}
    #t3-hud-root .t3-quota-fill.mid,#t3-hud-root .t3-quota-fill.warn,#t3-hud-root #t3-hud-quota-bar.mid,#t3-hud-root #t3-hud-quota-bar.warn{background:#d97706}#t3-hud-root .t3-quota-val.mid,#t3-hud-root .t3-quota-val.warn,#t3-hud-root #t3-hud-quota.mid,#t3-hud-root #t3-hud-quota.warn{color:#d97706}
    #t3-hud-root .t3-quota-fill.err,#t3-hud-root #t3-hud-quota-bar.err{background:#dc2626}#t3-hud-root .t3-quota-val.err,#t3-hud-root #t3-hud-quota.err{color:#dc2626}
    #t3-hud-root :is(.t3-diff-add,.t3-diff-del,.t3-patch-hunk){color:var(--hud-fg)}#t3-hud-root .t3-diff-add{font-weight:600}#t3-hud-root .t3-diff-del{opacity:.65}
    #t3-hud-topbar { width: max-content; max-width: none; }
    #t3-hud-topbar.is-tight .t3-hud-metric { padding: 0 3px; }
    #t3-hud-topbar.is-tight .t3-hud-sub-badge,
    #t3-hud-topbar.is-mini :is(.lbl, #t3-hud-speed-label) { display: none; }
    #t3-hud-topbar.is-mini { gap: 1px; padding: 0 4px; }
    #t3-hud-topbar.is-mini .t3-hud-metric { gap: 2px; padding: 0 2px; }
    #t3-hud-topbar.is-mini .t3-hud-sep { margin: 0; }
    #t3-hud-topbar .is-overflow-hidden, #t3-hud-quota-rings .is-overflow-hidden { display: none; }

    /* Subagent split-pane capsule & independent plan dock/board */
    #t3-hud-sub-bar {
      box-sizing: border-box;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      position: fixed;
      display: inline-flex;
      align-items: center;
      gap: 2px;
      height: 27px;
      padding: 0 7px;
      border-radius: 8px;
      background: var(--hud-bg-solid);
      border: 1px solid var(--hud-border);
      box-shadow: 0 1px 3px #00000005;
      font-size: 10px;
      line-height: 1;
      user-select: none;
      width: max-content;
      max-width: none;
      transition: opacity 0.15s ease;
      z-index: 42;
    }
    #t3-hud-sub-bar.is-hidden {
      display: none !important;
    }
    #t3-hud-sub-bar.is-tight .t3-hud-metric {
      padding: 0 3px;
    }
    #t3-hud-sub-bar.is-mini {
      gap: 1px;
      padding: 0 4px;
    }
    #t3-hud-sub-bar.is-mini .t3-hud-metric {
      gap: 2px;
      padding: 0 2px;
    }
    #t3-hud-sub-bar.is-mini .lbl {
      display: none;
    }
    #t3-hud-sub-bar.is-mini .t3-hud-sep {
      margin: 0;
    }
    #t3-hud-sub-bar .is-overflow-hidden {
      display: none;
    }

    #t3-hud-sub-plan-dock {
      box-sizing: border-box;
      position: fixed;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      pointer-events: none;
      z-index: 43;
      -webkit-app-region: no-drag;
    }
    #t3-hud-sub-plan-dock[hidden],
    #t3-hud-sub-plan-handle[hidden],
    #t3-hud-sub-plan-board[hidden] {
      display: none !important;
    }
    #t3-hud-sub-plan-handle {
      box-sizing: border-box;
      position: relative;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      gap: 5px;
      height: 24px;
      padding: 0 10px;
      border: 1px solid var(--hud-border);
      border-radius: 999px;
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      box-shadow: 0 1px 3px rgba(0, 0, 0, 0.07);
      font: 500 11.5px/1 -apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif;
      white-space: nowrap;
      cursor: pointer;
      pointer-events: auto;
      -webkit-app-region: no-drag;
      transition: background-color 0.15s, border-color 0.15s;
    }
    #t3-hud-root[data-theme="dark"] #t3-hud-sub-plan-handle {
      box-shadow: 0 1px 4px rgba(0, 0, 0, 0.4);
    }
    #t3-hud-sub-plan-handle:hover,
    #t3-hud-sub-plan-handle:focus-visible {
      background: var(--hud-surface);
      outline: 1.5px solid var(--hud-fg);
      outline-offset: 1px;
    }
    .t3-sub-plan-indicator {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      white-space: nowrap;
      line-height: 1;
    }
    .t3-sub-plan-icon {
      display: inline-flex;
      align-items: center;
      color: var(--hud-muted);
      flex: none;
    }
    .t3-sub-plan-status {
      color: var(--hud-fg);
      font-weight: 500;
    }
    .t3-sub-plan-count {
      color: var(--hud-muted);
      font-variant-numeric: tabular-nums;
      font-weight: 500;
    }
    #t3-hud-sub-plan-board {
      box-sizing: border-box;
      position: fixed;
      z-index: 62;
      display: block;
      min-height: 0;
      padding: 0;
      max-width: calc(100vw - 16px);
      overflow: auto;
      overscroll-behavior: contain;
      pointer-events: auto;
      border: 1px solid var(--hud-border);
      border-radius: 12px;
      background: var(--hud-bg-solid);
      color: var(--hud-fg);
      box-shadow: var(--hud-shadow);
      font-size: 12px;
      line-height: 1.55;
      -webkit-app-region: no-drag;
    }
    .t3-sub-plan-popover {
      padding: 13px 15px;
    }
    .t3-sub-plan-summary {
      display: flex;
      align-items: baseline;
      justify-content: space-between;
      gap: 8px;
      margin-bottom: 10px;
      padding-bottom: 8px;
      border-bottom: 1px solid var(--hud-border);
      color: var(--hud-muted);
      font-size: 11px;
    }
    .t3-sub-plan-summary strong {
      color: var(--hud-fg);
      font-size: 12px;
      font-weight: 600;
      letter-spacing: -0.01em;
      font-variant-numeric: tabular-nums;
    }
    .t3-sub-plan-steps {
      display: flex;
      flex-direction: column;
      gap: 8px;
      margin: 0;
      padding: 0;
      list-style: none;
    }
    .t3-sub-plan-step {
      display: flex;
      gap: 9px;
      align-items: flex-start;
      min-width: 0;
      font-size: 11.5px;
      line-height: 1.55;
      color: var(--hud-fg);
    }
    .t3-sub-plan-step-icon {
      display: grid;
      place-items: center;
      flex: none;
      width: 16px;
      height: 16px;
      margin-top: 2px;
      border: 1.5px solid var(--hud-border);
      border-radius: 50%;
      font-size: 9.5px;
      font-weight: 700;
      line-height: 1;
      color: var(--hud-muted);
    }
    .t3-sub-plan-step-text {
      min-width: 0;
      overflow-wrap: anywhere;
    }
    .t3-sub-plan-step.is-completed {
      color: var(--hud-muted);
    }
    .t3-sub-plan-step.is-completed .t3-sub-plan-step-icon {
      background: var(--hud-fg);
      border-color: var(--hud-fg);
      color: var(--hud-bg-solid);
    }
    .t3-sub-plan-step.is-completed .t3-sub-plan-step-text {
      text-decoration: line-through;
    }
    .t3-sub-plan-step.is-in-progress {
      font-weight: 580;
      color: var(--hud-fg);
    }
    .t3-sub-plan-step.is-in-progress .t3-sub-plan-step-icon {
      border-color: var(--hud-fg);
      color: var(--hud-fg);
      background: var(--hud-surface);
    }
    .t3-sub-plan-doc {
      max-height: 280px;
      overflow: auto;
      white-space: pre-wrap;
      overflow-wrap: anywhere;
      color: var(--hud-muted);
      font-size: 11px;
    }
    @media(max-width:639px){#t3-hud-popover{max-height:calc(100dvh - 120px);overflow:auto}}
    @media(prefers-reduced-motion:reduce){#t3-hud-root *,#t3-hud-root *:before,#t3-hud-root *:after{animation:none!important;transition:none!important}}

`;

  // src/renderer/speed-streamer.ts
  function createHudTurnSpeedState(routeKey) {
    return {
      route: String(routeKey || ""),
      active: false,
      awaitingFreshSample: false,
      baselineStepCount: null,
      lastIdleStepCount: null,
      baselineMessageId: "",
      baselineCaptured: false,
      baselineProvider: ""
    };
  }
  function resolveHudTurnSpeed(state, stats, liveTps, routeKey, liveSample) {
    const route = String(routeKey ?? stats?.threadId ?? stats?.nonThreadRoute ?? "");
    const routeChanged = state.route !== route;
    if (routeChanged) {
      state.route = route;
      state.active = false;
      state.awaitingFreshSample = false;
      state.baselineStepCount = null;
      state.lastIdleStepCount = null;
      state.baselineMessageId = "";
      state.baselineCaptured = false;
      state.baselineProvider = "";
    }
    let liveMessageId = "";
    let liveSampleConfirmedNewTurn = null;
    if (typeof liveSample === "boolean") {
      liveSampleConfirmedNewTurn = liveSample;
    } else if (liveSample && typeof liveSample === "object") {
      liveMessageId = String(liveSample.messageId || "");
      if (typeof liveSample.liveSampleConfirmedNewTurn === "boolean") liveSampleConfirmedNewTurn = liveSample.liveSampleConfirmedNewTurn;
      else if (typeof liveSample.confirmedNewTurn === "boolean") liveSampleConfirmedNewTurn = liveSample.confirmedNewTurn;
      else if (typeof liveSample.confirmed === "boolean") liveSampleConfirmedNewTurn = liveSample.confirmed;
    }
    const currentProvider = String(stats?.provider || stats?.driver || "");
    const stepCount = typeof stats?.stepCount === "number" && Number.isFinite(stats.stepCount) ? stats.stepCount : null;
    const running = Boolean(stats?.ok && stats.isRunning);
    const providerMatches = !state.baselineProvider || !currentProvider || state.baselineProvider === currentProvider;
    const liveRate = !routeChanged && providerMatches && typeof liveTps === "number" && Number.isFinite(liveTps) && liveTps > 0 ? liveTps : null;
    let started = false;
    if (running && !state.active) {
      state.active = true;
      state.awaitingFreshSample = false;
      state.baselineStepCount = state.lastIdleStepCount ?? stepCount;
      started = true;
    }
    if (!running && state.active) {
      state.active = false;
      state.awaitingFreshSample = true;
    }
    if (running) {
      if (liveRate != null) {
        const baselineMessageId = state.baselineMessageId ? String(state.baselineMessageId) : "";
        const baselineProvider = state.baselineProvider ? String(state.baselineProvider) : "";
        if (started) {
          const confirmed = state.baselineCaptured === true && liveSampleConfirmedNewTurn === true && liveMessageId !== "" && liveMessageId !== baselineMessageId && (!baselineProvider || !currentProvider || baselineProvider === currentProvider);
          if (confirmed) return { kind: "estimated", value: liveRate, routeChanged, started };
        } else if (!(state.baselineCaptured === true && baselineMessageId !== "" && liveMessageId !== "" && liveMessageId === baselineMessageId)) {
          return { kind: "estimated", value: liveRate, routeChanged, started };
        }
      }
      const currentEstimate = Number(stats?.speed?.currentTurnEstimateTps);
      if (Number.isFinite(currentEstimate) && currentEstimate > 0) return { kind: "estimated", value: currentEstimate, routeChanged, started };
      return { kind: "waiting", value: null, routeChanged, started };
    }
    if (liveRate != null) {
      if (!state.active && !state.awaitingFreshSample) {
        state.active = true;
        state.baselineStepCount = state.lastIdleStepCount ?? stepCount;
        started = true;
      }
      return { kind: "estimated", value: liveRate, routeChanged, started };
    }
    if (state.awaitingFreshSample) {
      const freshTurn = stepCount != null && state.baselineStepCount != null && stepCount > state.baselineStepCount;
      if (!freshTurn) return { kind: "none", value: null, routeChanged, started };
      state.awaitingFreshSample = false;
    }
    const lastTurnTps = Number(stats?.speed?.lastDecodeTps);
    const view = Number.isFinite(lastTurnTps) && lastTurnTps > 0 ? { kind: "turn", value: lastTurnTps, routeChanged, started } : { kind: "none", value: null, routeChanged, started };
    if (!state.active && !state.awaitingFreshSample && stepCount != null) state.lastIdleStepCount = stepCount;
    return view;
  }
  function createHudSessionSpeedState() {
    return { route: "", threadId: "", provider: "", kind: "unknown", value: null };
  }
  function resolveHudSessionSpeed(state, stats, routeKey) {
    const route = String(routeKey || "");
    const clear = () => {
      state.threadId = "";
      state.provider = "";
      state.kind = "unknown";
      state.value = null;
    };
    if (state.route !== route) {
      state.route = route;
      clear();
    }
    if (stats?.nonThreadRoute === "new") {
      clear();
      state.kind = "new";
      state.value = 0;
    } else if (stats?.ok) {
      const threadId = String(stats.threadId || "");
      const provider = String(stats.provider || "");
      if (state.threadId && threadId && state.threadId !== threadId) clear();
      if (state.kind === "new") {
        state.kind = "unknown";
        state.value = null;
      }
      if (state.kind === "last" && state.provider && provider && state.provider !== provider) {
        state.kind = "unknown";
        state.value = null;
      }
      if (threadId) state.threadId = threadId;
      if (provider) state.provider = provider;
      const valid = (value) => typeof value === "number" && Number.isFinite(value) && value > 0;
      if (valid(stats.speed?.tokPerSec)) {
        state.kind = "average";
        state.value = stats.speed.tokPerSec;
      } else if (state.kind !== "average" && valid(stats.speed?.lastDecodeTps)) {
        state.kind = "last";
        state.value = stats.speed.lastDecodeTps;
      } else if (state.kind === "unknown" && stats.turnCount === 0 && stats.tokens?.output === 0) {
        state.kind = "new";
        state.value = 0;
      }
    }
    return { kind: state.kind, value: state.value };
  }
  function isCurrentStatsSnapshot(requestId, latestRequestId, requestedRoute, currentRoute) {
    if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return false;
    return requestId === latestRequestId && String(requestedRoute ?? "") === String(currentRoute ?? "");
  }
  function isHiddenStreamNode(el, root2, cache) {
    let cur = el;
    const trail = [];
    const finish = (hidden) => {
      if (cache) for (const node of trail) cache.set(node, hidden);
      return hidden;
    };
    for (let guard = 0; cur && guard < 128; guard++) {
      if (cache?.has(cur)) return finish(cache.get(cur));
      if (cur.nodeType === 1) trail.push(cur);
      try {
        if (cur.nodeType !== 3) {
          if (cur.hidden === true || cur.getAttribute?.("hidden") != null || cur.getAttribute?.("aria-hidden") === "true") return finish(true);
          const tag = String(cur.tagName || cur.localName || cur.nodeName || "").toLowerCase();
          if (tag === "details" && cur.open !== true && cur.getAttribute?.("open") == null) return finish(true);
          const style = cur.style;
          if (style && typeof style !== "string") {
            const inlineDisplay = String(style.display || "");
            if (inlineDisplay === "none" || style.visibility === "hidden" || style.visibility === "collapse") return finish(true);
          } else if (typeof style === "string") {
            if (/display\s*:\s*none|visibility\s*:\s*(hidden|collapse)/i.test(style)) return finish(true);
          }
          let visOk = null;
          if (typeof cur.checkVisibility === "function") {
            try {
              visOk = cur.checkVisibility({ checkVisibilityCSS: true });
            } catch {
              visOk = null;
            }
          }
          if (visOk !== true) {
            const view = cur.ownerDocument?.defaultView;
            const computed = typeof view?.getComputedStyle === "function" ? view.getComputedStyle(cur) : typeof getComputedStyle === "function" ? getComputedStyle(cur) : null;
            const cDisplay = computed?.display || "";
            const cVis = computed?.visibility || "";
            const cPos = computed?.position || "";
            if (cDisplay === "none" || cVis === "hidden" || cVis === "collapse") return finish(true);
            if (visOk === false && cur.isConnected !== false && cDisplay !== "contents") return finish(true);
            if (cur.offsetParent === null && tag !== "html" && tag !== "body" && cur.isConnected !== false && cPos !== "fixed" && cDisplay !== "contents") {
              return finish(true);
            }
          }
        }
      } catch {
      }
      if (cur === root2) break;
      cur = cur.parentElement || cur.parentNode || cur.parent || null;
    }
    return finish(false);
  }
  function visibleStreamText(el, root2, cache) {
    const seen = cache || new WeakMap();
    const collect = (node) => {
      if (!node || isHiddenStreamNode(node, root2, seen)) return "";
      if (node.nodeType === 3) return String(node.textContent || node.nodeValue || "");
      const kids = node.childNodes?.length ? node.childNodes : node.children;
      if (kids?.length) return Array.from(kids, (k) => collect(k)).join("");
      try {
        return typeof node.innerText !== "string" ? String(node.textContent || "") : node.innerText;
      } catch {
        return "";
      }
    };
    return collect(el);
  }
  function getAssistantStreamSnapshot(chatCol) {
    if (!chatCol || typeof chatCol.querySelectorAll !== "function") return null;
    let nodes;
    try {
      nodes = Array.from(chatCol.querySelectorAll('[data-message-role], [data-timeline-row-kind="thinking"]'));
    } catch {
      return null;
    }
    const attr = (node, name, key) => node?.getAttribute?.(name) || node?.dataset?.[key] || "";
    const role = (node) => attr(node, "data-message-role", "messageRole");
    const fiberTurnId = (node) => {
      try {
        const rec = node;
        for (const k of Object.keys(rec || {})) {
          if (!k.startsWith("__reactFiber$") && !k.startsWith("__reactProps$")) continue;
          let cur = rec?.[k];
          for (let depth = 0; cur && depth < 5; depth++) {
            const props = cur.memoizedProps || cur;
            const row = props?.row;
            const message = props?.message;
            const item = props?.item;
            const tid = props?.turnId || props?.providerTurnId || row?.turnId || row?.providerTurnId || message?.turnId || item?.providerTurnId;
            if (typeof tid === "string" && tid.trim()) return tid.trim();
            cur = cur.return || null;
          }
        }
      } catch {
      }
      return "";
    };
    const nodeTurnId = (node) => attr(node, "data-turn-id", "turnId") || attr(node, "data-provider-turn-id", "providerTurnId") || fiberTurnId(node);
    const hiddenCache = new WeakMap();
    let lastUserIdx = -1;
    for (let i = 0; i < nodes.length; i++) if (role(nodes[i]) === "user") lastUserIdx = i;
    let turnNodes = nodes.slice(lastUserIdx + 1).filter((node) => role(node) === "assistant" || attr(node, "data-timeline-row-kind", "timelineRowKind") === "thinking");
    let visible = turnNodes.filter((node) => !isHiddenStreamNode(node, chatCol, hiddenCache));
    if (!visible.length) return null;
    let unboundedNoUser = false;
    const tail = visible[visible.length - 1];
    const tailTurnId = nodeTurnId(tail);
    let lockedTurnId = tailTurnId || null;
    let start = nodes.indexOf(tail);
    while (start > lastUserIdx + 1) {
      const prev = nodes[start - 1];
      const rowTurnId = nodeTurnId(prev);
      if (lockedTurnId && rowTurnId !== lockedTurnId) break;
      if (!lockedTurnId && rowTurnId) lockedTurnId = rowTurnId;
      start--;
    }
    if (lastUserIdx === -1 && !lockedTurnId) {
      if (nodes.length !== 1 || visible.length !== 1) return null;
      unboundedNoUser = true;
    }
    const tailIdx = nodes.indexOf(tail);
    turnNodes = turnNodes.filter((node) => nodes.indexOf(node) >= start && nodes.indexOf(node) <= tailIdx);
    visible = turnNodes.filter((node) => !isHiddenStreamNode(node, chatCol, hiddenCache));
    const rowId = (node) => attr(node, "data-message-id", "messageId") || attr(node, "data-timeline-row-id", "timelineRowId");
    const messageId = String(rowId(turnNodes.find((node) => rowId(node)) || visible[0]));
    const snapshotTurnId = lockedTurnId;
    const texts = [];
    for (const node of visible) {
      let text = visibleStreamText(node, chatCol, hiddenCache);
      const extras = node.querySelectorAll?.('[data-streaming="true"], [data-thinking="true"], [class*="streaming"], [class*="thinking"]') || [];
      for (const extra of extras) {
        const extraText = visibleStreamText(extra, chatCol, hiddenCache);
        if (extraText && !text.includes(extraText)) text += extraText;
      }
      texts.push(text);
    }
    return { messageId, turnId: snapshotTurnId, text: texts.join("\n"), unboundedNoUser, hasUserAnchor: lastUserIdx >= 0 };
  }
  function canSampleHudStream(stats, snapshot) {
    if (!(stats?.ok === true && stats.isRunning === true && Boolean(snapshot))) return false;
    const hasExplicitList = Array.isArray(stats.activeTurnIds);
    const activeIds = hasExplicitList ? (stats.activeTurnIds || []).filter(Boolean).map(String) : stats.activeTurnId != null && String(stats.activeTurnId) !== "" ? [String(stats.activeTurnId)] : null;
    const snapTurnId = String(snapshot?.turnId || "");
    if (hasExplicitList) {
      if (!activeIds || activeIds.length === 0 || !snapTurnId || !activeIds.includes(snapTurnId)) return false;
    } else if (activeIds) {
      if (!snapTurnId || !activeIds.includes(snapTurnId)) return false;
    } else if (snapTurnId) {
      return false;
    }
    return true;
  }
  function createHudStreamSampler() {
    return { samples: [], messageId: "", provider: "", lastGrowthAt: 0, liveTps: null };
  }
  function advanceHudStreamSampler(sampler, snapshot, now, enabled, estimateTokens) {
    const previousRate = sampler.liveTps;
    const clear = (stalled = false) => {
      const changed = sampler.liveTps != null || sampler.samples.length > 0;
      sampler.samples = [];
      sampler.messageId = "";
      sampler.provider = "";
      sampler.lastGrowthAt = 0;
      sampler.liveTps = null;
      return { liveTps: null, changed, stalled };
    };
    if (!enabled || !snapshot) return clear();
    const messageId = String(snapshot.messageId || "");
    if (sampler.messageId && messageId && sampler.messageId !== messageId) {
      sampler.samples = [];
      sampler.lastGrowthAt = 0;
      sampler.liveTps = null;
    }
    if (messageId) sampler.messageId = messageId;
    const estTok = estimateTokens(snapshot.text);
    if (sampler.samples.length > 0) {
      const prev = sampler.samples[sampler.samples.length - 1];
      if (estTok > prev.tok + 1.2) {
        sampler.lastGrowthAt = now;
      } else if (estTok < prev.tok - 20) {
        sampler.samples = [{ t: now, tok: estTok }];
        sampler.lastGrowthAt = 0;
        sampler.liveTps = null;
        return { liveTps: null, changed: previousRate != null, stalled: false };
      }
    }
    sampler.samples.push({ t: now, tok: estTok });
    while (sampler.samples.length > 1 && now - sampler.samples[0].t > 1600) sampler.samples.shift();
    if (sampler.lastGrowthAt > 0 && now - sampler.lastGrowthAt <= 1300 && sampler.samples.length >= 2) {
      const first = sampler.samples[0];
      const last = sampler.samples[sampler.samples.length - 1];
      const dt = (last.t - first.t) / 1e3;
      const dTok = last.tok - first.tok;
      if (dt >= 0.22 && dTok >= 1.8) {
        const inst = Math.min(950, dTok / dt);
        sampler.liveTps = sampler.liveTps != null ? sampler.liveTps * 0.55 + inst * 0.45 : inst;
      }
    } else if (sampler.liveTps != null && now - sampler.lastGrowthAt > 1400) {
      return clear(true);
    }
    return { liveTps: sampler.liveTps, changed: sampler.liveTps !== previousRate, stalled: false };
  }

  // src/renderer/dom-shell.ts
  var styleEl = document.createElement("style");
  styleEl.id = "t3-hud-styles";
  styleEl.textContent = [HUD_CSS_CORE, HUD_CSS_POPOVERS, HUD_CSS_GIT].join("\n");
  document.head.appendChild(styleEl);
  var root = document.createElement("div");
  root.id = "t3-hud-root";
  var RING_CIRC = 32.67;
  root.innerHTML = `
    <div id="t3-hud-topbar" class="is-hidden">
      <button class="t3-hud-metric" data-hud-hover="stats" data-hud-stats-trigger type="button" aria-controls="t3-hud-popover" title="${escapeHtml(t("hudStatsDetails"))}">
        <span id="t3-hud-dot" class="t3-hud-dot"></span>
        <span class="val"><span id="t3-hud-speed-label"></span><span id="t3-hud-speed">-- tok/s</span></span>
      </button>
      <span class="t3-hud-sep"></span>
      <div id="t3-hud-cache-item" class="t3-hud-metric" data-hud-metric="cache" data-hud-hover="stats">
        <span class="lbl" id="t3-hud-cache-lbl">缓存</span>
        <span id="t3-hud-cache" class="val">--%</span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="tokens" data-hud-hover="stats">
        <span class="t3-hud-tok-wrap">
          <svg class="t3-hud-tok-icon" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14a9 3 0 0 0 18 0V5"/><path d="M3 12a9 3 0 0 0 18 0"/></svg>
          <span id="t3-hud-tokens" class="val">0 tok</span>
        </span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="cost" data-hud-hover="stats">
        <span id="t3-hud-cost" class="val">$0.00</span>
      </div>
    </div>
    <div id="t3-hud-header-tools" class="is-hidden" data-t3-hud-header-tools>
      <button id="t3-hud-git-btn" type="button" title="打开/关闭 Git 图谱悬浮窗 (Option+G)" aria-controls="t3-hud-git-drawer" aria-expanded="false">
        ${GIT_GRAPH_ICON}
        <span id="t3-hud-branch" class="t3-hud-branch-text">Git 图谱</span>
        <span id="t3-hud-dirty" class="t3-hud-dirty-dot" style="display:none"></span>
      </button>
      <span id="t3-hud-quota-rings"></span>
    </div>
    <button id="t3-hud-context-control" class="is-hidden" type="button" data-hud-hover="context" aria-label="上下文容量：未知">
      <svg class="t3-hud-ring-svg" viewBox="0 0 14 14" aria-hidden="true">
        <circle cx="7" cy="7" r="5.2" fill="none" stroke="color-mix(in srgb, var(--hud-fg) 16%, transparent)" stroke-width="2.1" />
        <circle id="t3-hud-ring-arc" cx="7" cy="7" r="5.2" fill="none" stroke="var(--hud-fg)" stroke-width="2.1" stroke-linecap="round" stroke-dasharray="${RING_CIRC}" stroke-dashoffset="${RING_CIRC}" />
      </svg>
    </button>

    <div id="t3-hud-sub-bar" class="is-hidden" role="status" aria-label="子智能体统计">
      <div class="t3-hud-metric" data-hud-metric="speed">
        <span id="t3-hud-sub-dot" class="t3-hud-dot"></span>
        <span class="val"><span id="t3-hud-sub-speed">-- tok/s</span></span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="cache">
        <span class="lbl" id="t3-hud-sub-cache-lbl">缓存</span>
        <span id="t3-hud-sub-cache" class="val">--%</span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="tokens">
        <span class="t3-hud-tok-wrap">
          <svg class="t3-hud-tok-icon" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14a9 3 0 0 0 18 0V5"/><path d="M3 12a9 3 0 0 0 18 0"/></svg>
          <span id="t3-hud-sub-tokens" class="val">0 tok</span>
        </span>
      </div>
      <span class="t3-hud-sep"></span>
      <div class="t3-hud-metric" data-hud-metric="cost">
        <span id="t3-hud-sub-cost" class="val">$0.00</span>
      </div>
    </div>
    <div id="t3-hud-sub-plan-dock" hidden>
      <button id="t3-hud-sub-plan-handle" type="button" hidden aria-haspopup="true" aria-controls="t3-hud-sub-plan-board" aria-expanded="false"></button>
    </div>
    <div id="t3-hud-sub-plan-board" hidden role="region"></div>

    <div id="t3-hud-popover"></div>
    <div id="t3-git-stat-popover" role="tooltip" aria-hidden="true"></div>

    <aside id="t3-hud-git-drawer" class="closed" aria-label="Git 图谱" aria-hidden="true">
      <div class="t3-git-hdr" id="t3-git-drag-handle">
        <div class="t3-git-hdr-left">
          ${GIT_GRAPH_ICON}
          <span class="t3-git-repo" id="t3-git-repo-title">Git 图谱</span>
          <span class="t3-git-repo-state">
            <span class="t3-git-branch-pill" id="t3-git-branch-pill">HEAD</span>
            <span id="t3-git-worktree-status" class="t3-git-status-badge"></span>
          </span>
          <input id="t3-git-search-input" class="t3-git-search" type="search" placeholder="筛选提交..." aria-label="筛选提交..." />
        </div>
        <div class="t3-git-hdr-actions">
          <button class="t3-lang-switch" id="t3-git-lang" type="button" title="Switch language">EN</button>
          <button class="t3-git-icon-btn" id="t3-git-refresh" type="button" title="刷新图谱" aria-label="刷新图谱">${REFRESH_ICON}</button>
          <button class="t3-git-icon-btn" id="t3-git-close" type="button" title="关闭 (Esc)" aria-label="关闭 (Esc)">${CLOSE_ICON}</button>
        </div>
      </div>
      <div class="t3-git-branch-diff-bar hidden" id="t3-git-branch-diff-bar"></div>
      <div class="t3-git-list" id="t3-git-list" role="table" aria-label="Git 图谱">
        <div class="t3-empty-msg">正在加载 Git 图谱...</div>
      </div>
      <div id="t3-hud-commit-pane" class="hidden">
        <div class="t3-commit-hdr">
          <div style="min-width:0;flex:1">
            <div class="t3-commit-msg" id="t3-commit-msg"></div>
            <div style="color:var(--hud-muted);font-size:10.5px;margin-top:2px" id="t3-commit-meta"></div>
          </div>
          <button class="t3-git-icon-btn" id="t3-commit-close" type="button" title="收起详情" aria-label="收起详情">${CLOSE_ICON}</button>
        </div>
        <div class="t3-commit-body" id="t3-commit-body"></div>
      </div>
    </aside>
  `;
  document.body.appendChild(root);
  const hudThemes = {
    white: ["#ffffff", "#f8fafc", "#e2e8f0", "#0f172a", "#475569", "#2563eb"],
    dark: ["#14161a", "#1e2128", "#2e333d", "#f8fafc", "#94a3b8", "#60a5fa"],
    sky: ["#f4f9ff", "#eaf3ff", "#bfdbfe", "#0c4a6e", "#0369a1", "#0284c7"],
    emerald: ["#f2fdf7", "#e6faef", "#a7f3d0", "#064e3b", "#047857", "#059669"],
    violet: ["#faf7ff", "#f3e8ff", "#ddd6fe", "#3b0764", "#6d28d9", "#7c3aed"]
  };
  function syncHudTheme(event) {
    const customDetail = event?.detail;
    let theme = customDetail?.theme;
    if (!theme) {
      try {
        theme = localStorage.getItem("t3-hub-theme");
      } catch {
      }
    }
    if (!theme || !Object.hasOwn(hudThemes, theme)) theme = "white";
    const tuple = hudThemes[theme];
    const [bg, surface, border, ink, muted, accent] = tuple;
    const variables = {
      "hud-bg": bg,
      "hud-bg-solid": bg,
      "hud-surface": surface,
      "hud-border": border,
      "hud-fg": ink,
      "hud-muted": muted,
      "hud-accent": accent,
      "hud-hover": theme === "dark" ? "#ffffff0f" : "#0f172a08",
      "hud-shadow": theme === "dark" ? "0 14px 40px #00000066" : "0 8px 30px #0f172a14,0 1px 3px #0f172a08"
    };
    for (const [key, value] of Object.entries(variables)) root.style.setProperty(`--${key}`, value);
    for (const color of ["emerald", "blue", "cyan", "violet"]) root.style.setProperty(`--hud-${color}`, accent);
    root.dataset.theme = theme;
    root.style.colorScheme = theme === "dark" ? "dark" : "light";
  }
  syncHudTheme();
  window.addEventListener("t3-hub-theme-change", syncHudTheme);
  window.addEventListener("t3-hud-update-state", onExternalHudUpdateState);
  window.addEventListener("storage", syncHudTheme);
  document.querySelectorAll(".t3-hud-details-section").forEach((el) => el.remove());
  var topbar = document.getElementById("t3-hud-topbar");
  var dotEl = document.getElementById("t3-hud-dot");
  var speedEl = document.getElementById("t3-hud-speed");
  var speedLabelEl = document.getElementById("t3-hud-speed-label");
  var cacheEl = document.getElementById("t3-hud-cache");
  var cacheLblEl = document.getElementById("t3-hud-cache-lbl");
  var tokensEl = document.getElementById("t3-hud-tokens");
  var costEl = document.getElementById("t3-hud-cost");
  var subBar = document.getElementById("t3-hud-sub-bar");
  var subDotEl = document.getElementById("t3-hud-sub-dot");
  var subSpeedEl = document.getElementById("t3-hud-sub-speed");
  var subCacheLblEl = document.getElementById("t3-hud-sub-cache-lbl");
  var subCacheEl = document.getElementById("t3-hud-sub-cache");
  var subTokensEl = document.getElementById("t3-hud-sub-tokens");
  var subCostEl = document.getElementById("t3-hud-sub-cost");
  var subPlanDock = document.getElementById("t3-hud-sub-plan-dock");
  var subPlanHandle = document.getElementById("t3-hud-sub-plan-handle");
  var subPlanBoard = document.getElementById("t3-hud-sub-plan-board");
  var headerTools = document.getElementById("t3-hud-header-tools");
  var quotaRings = document.getElementById("t3-hud-quota-rings");
  var contextControl = document.getElementById("t3-hud-context-control");
  var ringArcEl = document.getElementById("t3-hud-ring-arc");
  var branchBtnText = document.getElementById("t3-hud-branch");
  var dirtyBadge = document.getElementById("t3-hud-dirty");
  var gitBtn = document.getElementById("t3-hud-git-btn");
  var popover = document.getElementById("t3-hud-popover");
  var statsTrigger = root.querySelector("[data-hud-stats-trigger]");
  var gitLangBtn = document.getElementById("t3-git-lang");
  var drawer = document.getElementById("t3-hud-git-drawer");
  var branchDiffBarEl = document.getElementById("t3-git-branch-diff-bar");
  var gitStatPopoverEl = document.getElementById("t3-git-stat-popover");
  var repoTitleEl = document.getElementById("t3-git-repo-title");
  var branchPillEl = document.getElementById("t3-git-branch-pill");
  var statusBadgeEl = document.getElementById("t3-git-worktree-status");
  var gitListEl = document.getElementById("t3-git-list");
  var searchInput = document.getElementById("t3-git-search-input");
  var commitPane = document.getElementById("t3-hud-commit-pane");
  var commitMsgEl = document.getElementById("t3-commit-msg");
  var commitMetaEl = document.getElementById("t3-commit-meta");
  var commitBodyEl = document.getElementById("t3-commit-body");
  var BRANCH_DIFF_SELECTION_KEY = "__t3_branch_diff__";
  var currentPathHint = getRouteHint();
  var latestStats = null;
  var lastRemotePayload = null;
  var liveStreamTps = null;
  var turnSpeedState = createHudTurnSpeedState(currentPathHint);
  var sessionSpeedState = createHudSessionSpeedState();
  var latestGraph = null;
  var drawerOpen = false;
  var selectedCommitHash = null;
  var selectedCommitDetail = null;
  var activeStatPopoverTrigger = null;
  var activeDetailJumpKey = null;
  var detailReqSeq = 0;
  var branchDiffReqSeq = 0;
  var lastLoadedGraphThreadId = null;
  var customDrawerPos = null;
  var spacedComposerStack = null;
  var currentPopoverMode = "stats";
  var currentPopoverProvider = null;
  var popoverHideTimer;
  var hudUpdateState = {};
  var externalQuotaProviders = [];
  var hudLocalQuotaEnvironmentId = "";
  var externalQuotaFetchedAt = 0;
  var externalQuotaInFlight = null;
  var externalQuotaNeedsRecheck = false;
  var externalQuotaPendingTimer = null;
  var externalQuotaPendingRetries = 0;
  var agyManualState = { canProbe: false, cooldownUntil: null, latched: false, probing: false, lastError: null };
  var agyManualProbeSeq = 0;
  var agyManualPendingTimer = null;
  var agyManualPendingRetries = 0;
  var lastExternalQuotaEnvId = "";
  var lastLocalHasNativeAgy = false;
  var externalQuotaSkippedLocalAgy = false;
  var remoteExternalQuotaByEnv = new Map();
  var EXTERNAL_QUOTA_PENDING_MAX_RETRIES = 3;
  var EXTERNAL_QUOTA_PENDING_DELAY_MS = 6e3;
  var AGY_MANUAL_PENDING_MAX_RETRIES = 4;
  var AGY_MANUAL_PENDING_DELAY_MS = 4e3;
  var streamSampler = createHudStreamSampler();
  var lastIdleMessageId = "";
  var lastIdleTextLen = 0;

  // src/renderer/quota-external.ts
  var QUOTA_SNAPSHOT_TTL_MS = 30 * 6e4;
  function clearExternalQuotaPendingTimer() {
    if (externalQuotaPendingTimer) {
      if (typeof clearTimeout === "function") clearTimeout(externalQuotaPendingTimer);
      externalQuotaPendingTimer = null;
    }
  }
  function clearAgyManualPendingTimer() {
    if (agyManualPendingTimer) {
      if (typeof clearTimeout === "function") clearTimeout(agyManualPendingTimer);
      agyManualPendingTimer = null;
    }
  }
  function invalidateAgyManualProbe() {
    if (typeof agyManualProbeSeq === "number") agyManualProbeSeq = agyManualProbeSeq + 1;
    clearAgyManualPendingTimer();
    agyManualPendingRetries = 0;
    if (typeof agyManualState === "object" && agyManualState) {
      agyManualState.probing = false;
    }
  }
  function isCurrentAgyManualProbe(seq, targetEnvId) {
    if (disposed || document?.hidden) return false;
    if (seq !== agyManualProbeSeq) return false;
    if (!isConfirmedLocalQuotaEnv(targetEnvId)) return false;
    const obs = readExternalQuotaObservation();
    if (obs.hasNativeAgy) return false;
    const liveEnvId = String(obs.environmentId || "").trim().toLowerCase();
    return liveEnvId === targetEnvId.toLowerCase();
  }
  function syncAgyManualStateFromResponse(res) {
    if (!res || typeof res !== "object" || typeof agyManualState !== "object" || !agyManualState) return;
    if (res.agySkippedRemote === true || res.agySkippedNative === true) return;
    const isManualProtocol = res.agyManualOnly === true;
    if (typeof res.agyCanProbe === "boolean") {
      agyManualState.canProbe = res.agyCanProbe;
    } else if (isManualProtocol) {
      agyManualState.canProbe = false;
    }
    if (res.agyCooldownUntil !== void 0) {
      if (res.agyCooldownUntil === null || res.agyCooldownUntil === "") {
        agyManualState.cooldownUntil = null;
      } else if (typeof res.agyCooldownUntil === "number" && Number.isFinite(res.agyCooldownUntil)) {
        agyManualState.cooldownUntil = res.agyCooldownUntil;
      } else if (typeof res.agyCooldownUntil === "string" && res.agyCooldownUntil.trim()) {
        const parsedCooldown = Date.parse(res.agyCooldownUntil);
        agyManualState.cooldownUntil = Number.isFinite(parsedCooldown) ? parsedCooldown : null;
      } else {
        agyManualState.cooldownUntil = null;
      }
    } else if (isManualProtocol || typeof res.agyCanProbe === "boolean") {
      agyManualState.cooldownUntil = null;
    }
    if (typeof res.agyLatched === "boolean") {
      agyManualState.latched = res.agyLatched;
    } else if (isManualProtocol) {
      agyManualState.latched = false;
    }
  }
  function isConfirmedLocalQuotaEnv(envId) {
    return typeof envId === "string" && envId.length > 0 && typeof hudLocalQuotaEnvironmentId === "string" && hudLocalQuotaEnvironmentId.length > 0 && envId.toLowerCase() === hudLocalQuotaEnvironmentId.toLowerCase();
  }
  function getValidRemoteExternalQuotas(environmentId, now = Date.now()) {
    const ttlMs = QUOTA_SNAPSHOT_TTL_MS;
    for (const [envKey, entry] of remoteExternalQuotaByEnv) {
      if (!entry || !Number.isFinite(entry.observedAt) || now - entry.observedAt >= ttlMs) {
        remoteExternalQuotaByEnv.delete(envKey);
      }
    }
    const envId = typeof environmentId === "string" ? environmentId.trim() : "";
    const localEnvId = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId.trim() : "";
    if (!envId || !localEnvId || envId.toLowerCase() === localEnvId.toLowerCase()) return [];
    const cached = remoteExternalQuotaByEnv.get(envId.toLowerCase());
    return Array.isArray(cached?.providers) ? cached.providers : [];
  }
  function refreshRemoteExternalQuotas() {
    return;
  }
  function hasNativeAgyQuotaWindows(liveState = null) {
    try {
      const state = liveState || readLiveT3State();
      const envId = typeof state?.environmentId === "string" ? state.environmentId : "";
      if (!envId || hudLocalQuotaEnvironmentId && !isConfirmedLocalQuotaEnv(envId)) return false;
      const live = state?.usage;
      const providers = Array.isArray(live?.providers) ? live.providers : [];
      const sources = hudUsageSources(live);
      const merged = mergeUsageLimitProviders(providers, sources);
      return merged.some(
        (p) => String(p?.driver || "").toLowerCase() === "antigravity" && Array.isArray(p?.usageLimits?.windows) && p.usageLimits.windows.length > 0
      );
    } catch {
      return false;
    }
  }
  function readExternalQuotaObservation() {
    const state = (() => {
      try {
        return readLiveT3State();
      } catch {
        return null;
      }
    })();
    return {
      environmentId: typeof state?.environmentId === "string" ? state.environmentId : "",
      hasNativeAgy: Boolean(state) && hasNativeAgyQuotaWindows(state)
    };
  }
  function quotaObservationChanged(before, after) {
    return before.environmentId !== after.environmentId || before.hasNativeAgy !== after.hasNativeAgy;
  }
  function refreshExternalQuotas(force = false, fromPendingFollowUp = false, fromEnvironmentRecheck = false, fromQuotaPush = false) {
    if (disposed || document.hidden) return;
    const observation = readExternalQuotaObservation();
    const { environmentId: currentEnvId, hasNativeAgy } = observation;
    const hasKnownLocalEnv = typeof hudLocalQuotaEnvironmentId === "string" && hudLocalQuotaEnvironmentId.length > 0;
    const isRemote = Boolean(currentEnvId && hasKnownLocalEnv && currentEnvId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase());
    if (isRemote) {
      if (currentEnvId) lastExternalQuotaEnvId = currentEnvId;
      clearExternalQuotaPendingTimer();
      externalQuotaPendingRetries = 0;
      invalidateAgyManualProbe();
      refreshRemoteExternalQuotas();
      return;
    }
    if (externalQuotaInFlight) {
      if (fromQuotaPush || quotaObservationChanged(externalQuotaInFlight, observation)) externalQuotaNeedsRecheck = true;
      return;
    }
    const isLocal = isConfirmedLocalQuotaEnv(currentEnvId);
    const switchedBackToLocal = Boolean(isLocal && lastExternalQuotaEnvId && lastExternalQuotaEnvId.toLowerCase() !== currentEnvId.toLowerCase());
    const localNativeAgyChanged = isLocal && lastLocalHasNativeAgy !== hasNativeAgy;
    const needsInitialLocalAgy = isLocal && externalQuotaSkippedLocalAgy;
    if (currentEnvId) lastExternalQuotaEnvId = currentEnvId;
    const now = Date.now();
    const bypassThrottle = force || fromPendingFollowUp || fromEnvironmentRecheck || fromQuotaPush || switchedBackToLocal || localNativeAgyChanged || needsInitialLocalAgy;
    if (!bypassThrottle && now - externalQuotaFetchedAt < 115e3) return;
    if (typeof window.__t3HubRpc !== "function") return;
    if (!fromPendingFollowUp) {
      externalQuotaPendingRetries = 0;
      clearExternalQuotaPendingTimer();
    }
    if (isLocal) lastLocalHasNativeAgy = hasNativeAgy;
    externalQuotaInFlight = observation;
    const rpcPayload = {};
    if (force) rpcPayload.force = true;
    else if (fromQuotaPush) rpcPayload.force = false;
    if (currentEnvId) rpcPayload.environmentId = currentEnvId;
    if (!hasKnownLocalEnv && !currentEnvId) {
      rpcPayload.skipLocalAgy = true;
    }
    if (hasNativeAgy) {
      rpcPayload.observedEnvId = currentEnvId;
      rpcPayload.hasNativeAgyQuota = true;
    }
    const sentSkipLocalAgy = rpcPayload.skipLocalAgy === true;
    void window.__t3HubRpc("quota:external", rpcPayload).then((raw) => {
      const res = raw;
      if (disposed) return;
      externalQuotaFetchedAt = Date.now();
      let activeIsRemote = false;
      if (res && res.ok && Array.isArray(res.providers)) {
        if (typeof res.t3EnvironmentId === "string" && res.t3EnvironmentId.trim()) {
          if (hudLocalQuotaEnvironmentId && res.t3EnvironmentId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase()) {
            externalQuotaProviders = externalQuotaProviders.filter((p) => String(p?.driver || "").toLowerCase() !== "antigravity");
          }
          hudLocalQuotaEnvironmentId = res.t3EnvironmentId;
        }
        if (isConfirmedLocalQuotaEnv(currentEnvId)) lastLocalHasNativeAgy = hasNativeAgy;
        const isRemoteNow = Boolean(currentEnvId && hudLocalQuotaEnvironmentId && currentEnvId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase());
        const latestEnvId = readExternalQuotaObservation().environmentId || currentEnvId;
        activeIsRemote = Boolean(latestEnvId && hudLocalQuotaEnvironmentId && latestEnvId.toLowerCase() !== hudLocalQuotaEnvironmentId.toLowerCase());
        const isAgy = (p) => String(p?.driver || "").toLowerCase() === "antigravity";
        if (sentSkipLocalAgy) {
          externalQuotaSkippedLocalAgy = true;
          if (isConfirmedLocalQuotaEnv(latestEnvId)) {
            externalQuotaNeedsRecheck = true;
          }
        } else if (isConfirmedLocalQuotaEnv(currentEnvId)) {
          externalQuotaSkippedLocalAgy = false;
        }
        if (!isRemoteNow && !sentSkipLocalAgy) {
          syncAgyManualStateFromResponse(res);
        }
        if (!(isRemoteNow && res.providers.length === 0)) {
          const preserveAgy = res.agySkippedNative === true || res.agySkippedRemote === true || sentSkipLocalAgy || isRemoteNow && !res.providers.some(isAgy);
          externalQuotaProviders = preserveAgy ? [...res.providers, ...externalQuotaProviders.filter(isAgy)] : res.providers;
        }
        if (latestStats) renderTopbarStats(latestStats);
        else {
          const quota = computeQuotaAndContext(null);
          renderQuotaRing(quota.providerQuotas, quota.activeQuotaRingId, quota.runningQuotaRingIds);
          scheduleLayoutSync();
          if (typeof popover !== "undefined" && popover?.classList?.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
            renderQuotaRingPopover(currentPopoverProvider);
          }
        }
      }
      if (!activeIsRemote && res?.pending === true && !disposed && externalQuotaPendingRetries < EXTERNAL_QUOTA_PENDING_MAX_RETRIES) {
        externalQuotaPendingRetries = externalQuotaPendingRetries + 1;
        clearExternalQuotaPendingTimer();
        externalQuotaPendingTimer = 
          setTimeout(() => {
            externalQuotaPendingTimer = null;
            refreshExternalQuotas(false, true);
          }, EXTERNAL_QUOTA_PENDING_DELAY_MS)
        ;
      } else {
        clearExternalQuotaPendingTimer();
        externalQuotaPendingRetries = 0;
      }
    }).catch(() => {
      externalQuotaFetchedAt = Date.now();
      clearExternalQuotaPendingTimer();
      externalQuotaPendingRetries = 0;
    }).finally(() => {
      externalQuotaInFlight = null;
      const current = readExternalQuotaObservation();
      const recheck = externalQuotaNeedsRecheck || quotaObservationChanged(observation, current);
      externalQuotaNeedsRecheck = false;
      if (!disposed && recheck && isConfirmedLocalQuotaEnv(current.environmentId)) {
        refreshExternalQuotas(false, false, true);
      }
    });
  }
  function scheduleAgyManualPendingPoll(seq, targetEnvId, baselineAgySig = "[]") {
    if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
      if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
      return;
    }
    const maxRetries = AGY_MANUAL_PENDING_MAX_RETRIES;
    const delayMs = AGY_MANUAL_PENDING_DELAY_MS;
    const rerenderAll = () => {
      if (latestStats) {
        renderTopbarStats(latestStats);
      } else {
        const quota = computeQuotaAndContext(null);
        renderQuotaRing(quota.providerQuotas, quota.activeQuotaRingId, quota.runningQuotaRingIds);
        scheduleLayoutSync();
        if (typeof popover !== "undefined" && popover?.classList?.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
          renderQuotaRingPopover(currentPopoverProvider);
        }
      }
    };
    if (agyManualPendingRetries >= maxRetries) {
      clearAgyManualPendingTimer();
      agyManualPendingRetries = 0;
      agyManualState.probing = false;
      rerenderAll();
      return;
    }
    agyManualPendingRetries = agyManualPendingRetries + 1;
    clearAgyManualPendingTimer();
    agyManualPendingTimer = 
      setTimeout(() => {
        agyManualPendingTimer = null;
        if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
          if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
          return;
        }
        if (typeof window.__t3HubRpc !== "function") return;
        const readOnlyPayload = { environmentId: targetEnvId };
        void window.__t3HubRpc("quota:external", readOnlyPayload).then((raw) => {
          const res = raw;
          if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
            if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
            return;
          }
          externalQuotaFetchedAt = Date.now();
          if (!res || res.ok !== true) {
            const rawCode = typeof res?.code === "string" && res.code.trim() ? res.code.trim() : null;
            const rawMsg = typeof res?.error === "string" && res.error.trim() ? res.error.trim() : hudLang === "zh" ? "手动查询失败，请稍后重试" : "Manual quota check failed. Please retry.";
            agyManualState.lastError = { code: rawCode, message: rawMsg };
            clearAgyManualPendingTimer();
            agyManualPendingRetries = 0;
            agyManualState.probing = false;
            rerenderAll();
            return;
          }
          const isAgy = (p) => String(p?.driver || "").toLowerCase() === "antigravity";
          if (Array.isArray(res.providers)) {
            if (typeof res.t3EnvironmentId === "string" && res.t3EnvironmentId) {
              hudLocalQuotaEnvironmentId = res.t3EnvironmentId;
            }
            syncAgyManualStateFromResponse(res);
            const preserveAgy = res.agySkippedNative === true || res.agySkippedRemote === true || res.pending === true && !res.providers.some(isAgy);
            externalQuotaProviders = preserveAgy ? [...res.providers, ...externalQuotaProviders.filter(isAgy)] : res.providers;
          }
          const nextAgySig = JSON.stringify((Array.isArray(res.providers) ? res.providers : []).filter(isAgy));
          const gotNewData = Boolean(nextAgySig && nextAgySig !== "[]" && nextAgySig !== baselineAgySig);
          if (res.pending === true && !gotNewData && agyManualPendingRetries < maxRetries) {
            rerenderAll();
            scheduleAgyManualPendingPoll(seq, targetEnvId, baselineAgySig);
          } else {
            agyManualState.lastError = null;
            clearAgyManualPendingTimer();
            agyManualPendingRetries = 0;
            agyManualState.probing = false;
            rerenderAll();
          }
        }).catch((err) => {
          if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
            if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
            return;
          }
          const errObj = err;
          const rawCode = typeof errObj?.code === "string" && errObj.code.trim() ? errObj.code.trim() : null;
          const rawMsg = typeof errObj?.message === "string" && errObj.message.trim() ? errObj.message.trim() : typeof err === "string" && err.trim() ? err.trim() : hudLang === "zh" ? "手动查询失败，请稍后重试" : "Manual quota check failed. Please retry.";
          agyManualState.lastError = { code: rawCode, message: rawMsg };
          clearAgyManualPendingTimer();
          agyManualPendingRetries = 0;
          agyManualState.probing = false;
          rerenderAll();
        });
      }, delayMs)
    ;
  }
  function triggerManualAgyQuotaProbe() {
    if (disposed || document?.hidden) return;
    if (typeof window === "undefined" || typeof window.__t3HubRpc !== "function") return;
    if (typeof agyManualState !== "object" || !agyManualState) return;
    const observation = readExternalQuotaObservation();
    const currentEnvId = typeof observation.environmentId === "string" ? observation.environmentId.trim() : "";
    if (!isConfirmedLocalQuotaEnv(currentEnvId)) return;
    if (observation.hasNativeAgy) return;
    if (agyManualState.probing) return;
    const now = Date.now();
    if (typeof agyManualState.cooldownUntil === "number" && Number.isFinite(agyManualState.cooldownUntil) && now < agyManualState.cooldownUntil) {
      return;
    }
    const seq = agyManualProbeSeq + 1;
    agyManualProbeSeq = seq;
    const targetEnvId = currentEnvId;
    const isAgy = (p) => String(p?.driver || "").toLowerCase() === "antigravity";
    const baselineAgySig = JSON.stringify(Array.isArray(externalQuotaProviders) ? externalQuotaProviders.filter(isAgy) : []);
    const rerenderPopover = () => {
      if (typeof popover !== "undefined" && popover?.classList?.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
        renderQuotaRingPopover(currentPopoverProvider);
      }
    };
    const rerenderAll = () => {
      if (latestStats) {
        renderTopbarStats(latestStats);
      } else {
        const quota = computeQuotaAndContext(null);
        renderQuotaRing(quota.providerQuotas, quota.activeQuotaRingId, quota.runningQuotaRingIds);
        scheduleLayoutSync();
        rerenderPopover();
      }
    };
    clearAgyManualPendingTimer();
    agyManualPendingRetries = 0;
    agyManualState.lastError = null;
    agyManualState.probing = true;
    rerenderPopover();
    const maxRetries = AGY_MANUAL_PENDING_MAX_RETRIES;
    void window.__t3HubRpc("quota:external", { environmentId: targetEnvId, manualAgyProbe: true }).then((raw) => {
      const res = raw;
      if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
        if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
        return;
      }
      externalQuotaFetchedAt = Date.now();
      if (!res || res.ok !== true) {
        const rawCode = typeof res?.code === "string" && res.code.trim() ? res.code.trim() : null;
        const rawMsg = typeof res?.error === "string" && res.error.trim() ? res.error.trim() : hudLang === "zh" ? "手动查询失败，请稍后重试" : "Manual quota check failed. Please retry.";
        agyManualState.lastError = { code: rawCode, message: rawMsg };
        clearAgyManualPendingTimer();
        agyManualPendingRetries = 0;
        agyManualState.probing = false;
        rerenderAll();
        return;
      }
      if (Array.isArray(res.providers)) {
        if (typeof res.t3EnvironmentId === "string" && res.t3EnvironmentId) {
          hudLocalQuotaEnvironmentId = res.t3EnvironmentId;
        }
        syncAgyManualStateFromResponse(res);
        const preserveAgy = res.agySkippedNative === true || res.agySkippedRemote === true || res.pending === true && !res.providers.some(isAgy);
        externalQuotaProviders = preserveAgy ? [...res.providers, ...externalQuotaProviders.filter(isAgy)] : res.providers;
      }
      const nextAgySig = JSON.stringify((Array.isArray(res.providers) ? res.providers : []).filter(isAgy));
      const gotNewData = Boolean(nextAgySig && nextAgySig !== "[]" && nextAgySig !== baselineAgySig);
      if (res.pending === true && !gotNewData && maxRetries > 0) {
        rerenderAll();
        scheduleAgyManualPendingPoll(seq, targetEnvId, baselineAgySig);
      } else {
        agyManualState.lastError = null;
        clearAgyManualPendingTimer();
        agyManualPendingRetries = 0;
        agyManualState.probing = false;
        rerenderAll();
      }
    }).catch((err) => {
      if (!isCurrentAgyManualProbe(seq, targetEnvId)) {
        if (!disposed && seq === agyManualProbeSeq) invalidateAgyManualProbe();
        return;
      }
      const errObj = err;
      const rawCode = typeof errObj?.code === "string" && errObj.code.trim() ? errObj.code.trim() : null;
      const rawMsg = typeof errObj?.message === "string" && errObj.message.trim() ? errObj.message.trim() : typeof err === "string" && err.trim() ? err.trim() : hudLang === "zh" ? "手动查询失败，请稍后重试" : "Manual quota check failed. Please retry.";
      agyManualState.lastError = { code: rawCode, message: rawMsg };
      clearAgyManualPendingTimer();
      agyManualPendingRetries = 0;
      agyManualState.probing = false;
      rerenderAll();
    });
  }

  // src/renderer/layout.ts
  var lastLayoutState = {
    hidden: null,
    top: "",
    left: "",
    right: ""
  };
  var observedHeader = null;
  var observedChatCol = null;
  var observedComposer = null;
  var observedSubComposer = null;
  var layoutResizeObserver = typeof ResizeObserver === "function" ? new ResizeObserver(() => {
    scheduleLayoutSync();
  }) : null;
  function ensureLayoutObservers(header, chatCol, composer, subComposer = null) {
    if (!layoutResizeObserver) return;
    if (header !== observedHeader || chatCol !== observedChatCol || composer !== observedComposer || subComposer !== observedSubComposer) {
      layoutResizeObserver.disconnect();
      observedHeader = header || null;
      observedChatCol = chatCol || null;
      observedComposer = composer || null;
      observedSubComposer = subComposer || null;
      if (observedHeader) layoutResizeObserver.observe(observedHeader);
      if (observedChatCol) layoutResizeObserver.observe(observedChatCol);
      if (observedComposer) layoutResizeObserver.observe(observedComposer);
      if (observedSubComposer) layoutResizeObserver.observe(observedSubComposer);
    }
  }
  function setComposerTopSpacing(stackEl) {
    if (spacedComposerStack && spacedComposerStack !== stackEl) {
      spacedComposerStack.classList.remove("t3-hud-composer-spaced");
      spacedComposerStack.style.removeProperty("--t3-hud-composer-space");
      spacedComposerStack = null;
    }
    if (stackEl && !stackEl.classList.contains("t3-hud-composer-spaced")) {
      stackEl.classList.add("t3-hud-composer-spaced");
    }
    if (stackEl) {
      const spacing = `${(topbar.offsetHeight || 26) + 2}px`;
      if (stackEl.style.getPropertyValue("--t3-hud-composer-space") !== spacing) {
        stackEl.style.setProperty("--t3-hud-composer-space", spacing);
      }
    }
    spacedComposerStack = stackEl || null;
  }
  let composerShell = null;
  var composerSurface = null;
  var composerSurfaceEditor = null;
  var composerSurfaceShell = null;
  function findComposerShell() {
    if (!composerShell?.isConnected || composerShell.closest?.("[data-side-chat-pane]")) {
      const candidate = document.querySelector('[data-slot="composer-shell"]');
      composerShell = candidate?.closest?.("[data-side-chat-pane]") ? Array.from(document.querySelectorAll('[data-slot="composer-shell"]')).find((el) => !el.closest("[data-side-chat-pane]")) || null : candidate;
    }
    return composerShell;
  }
  function findComposerSurface(shell) {
    if (shell === composerSurfaceShell && composerSurface?.isConnected && shell.contains(composerSurface) && composerSurfaceEditor?.isConnected && composerSurface.contains(composerSurfaceEditor)) {
      return composerSurface;
    }
    composerSurface = null;
    composerSurfaceEditor = null;
    composerSurfaceShell = null;
    const editor = shell.querySelector('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]');
    for (let node = editor?.parentElement; node && shell.contains(node); node = node.parentElement) {
      const css = getComputedStyle(node);
      const rect = node.getBoundingClientRect();
      const background = css.backgroundColor && !/^(transparent|rgba\(0,\s*0,\s*0,\s*0\))$/.test(css.backgroundColor);
      const border = parseFloat(css.borderTopWidth) > 0 && css.borderTopStyle !== "none";
      if (parseFloat(css.borderRadius || css.borderTopLeftRadius) >= 6 && (background || border) && rect.width >= 180 && rect.height >= 28) {
        composerSurface = node;
        composerSurfaceEditor = editor;
        composerSurfaceShell = shell;
        return node;
      }
      if (node === shell) break;
    }
    return shell;
  }
  // Audit: NEVER cover Settings, Non-Chat Routes, or Modals/Dialogs
  function isChatComposerVisibleAndUncovered(shell) {
    try {
      const hint = getRouteHint();
      const check = (s) => s === "/settings" || s.startsWith("/settings/") || s === "/usage" || s.startsWith("/usage/") || s === "/pair" || s.startsWith("/pair/");
      if (check(hint)) return null;
      const path = window.location.pathname || "";
      if (check(path)) return null;
    } catch {
    }
    if (shell === void 0) shell = document.querySelector('[data-slot="composer-shell"]');
    if (!shell) return null;
    const surface = findComposerSurface(shell);
    let sRect = null;
    try {
      sRect = surface.getBoundingClientRect();
    } catch {
    }
    if (!sRect) return null;
    if (!(sRect.width >= 180 && sRect.height >= 28 && sRect.top > 40 && sRect.bottom <= window.innerHeight + 4)) {
      return null;
    }
    try {
      const dialogs = document.querySelectorAll(
        '[role="dialog"], [role="alertdialog"], [data-slot="dialog-popup"], [data-slot="sheet-popup"], [data-slot="drawer-popup"]'
      );
      for (const d of dialogs) {
        try {
          if (d.hasAttribute("data-closed")) continue;
          let invisible = false;
          for (let el = d; el; el = el.parentElement) {
            const css = getComputedStyle(el);
            if (el.hidden || el.inert || el.hasAttribute("inert") || el.getAttribute("aria-hidden") === "true" || css.display === "none" || css.visibility === "hidden" || Number(css.opacity) === 0) {
              invisible = true;
              break;
            }
            if (el === document.body) break;
          }
          if (invisible) continue;
          const r = d.getBoundingClientRect();
          if (!(r.width > 100 && r.height > 80)) continue;
          const slot = d.getAttribute("data-slot") || "";
          const modal = d.getAttribute("aria-modal") === "true" || d.getAttribute("role") === "alertdialog" || ["dialog-popup", "sheet-popup"].includes(slot);
          const overlaps = r.left < sRect.right && r.right > sRect.left && r.top < sRect.bottom && r.bottom > sRect.top;
          if (modal || overlaps) return null;
        } catch {
        }
      }
    } catch {
    }
    try {
      const hit = document.elementFromPoint(sRect.left + sRect.width / 2, Math.max(4, sRect.top + 10));
      if (hit && !shell.contains(hit) && !root.contains(hit)) {
        if (hit !== popover && !popover.contains(hit) && hit !== topbar && !topbar.contains(hit)) {
          return null;
        }
      }
    } catch {
    }
    return { shell, surface, sRect };
  }
  function syncUiVisibility(composer) {
    const vis = isChatComposerVisibleAndUncovered(composer);
    drawer.classList.toggle("occluded", !vis);
    drawer.setAttribute("aria-hidden", String(!vis || !drawerOpen));
    if (!vis) {
      if (lastLayoutState.hidden !== true) {
        topbar.classList.add("is-hidden");
        lastLayoutState.hidden = true;
      }
      if (popover.classList.contains("visible")) {
        popover.classList.remove("visible");
        window.dispatchEvent(new CustomEvent("t3-hud-popover-change", { detail: { visible: false } }));
      }
      headerTools.classList.add("is-hidden");
      contextControl.classList.add("is-hidden");
      if (typeof resetSubagentPaneState === "function") resetSubagentPaneState(true);
      try {
        const hint = getRouteHint();
        if ((hint === "/settings" || hint.startsWith("/settings/")) && drawerOpen) {
          toggleDrawer(false);
        }
      } catch {
      }
      return false;
    }
    return true;
  }
  function hudFreeIntervals(left, right, obstacles) {
    let intervals = [{ left, right }];
    for (const item of obstacles || []) {
      if (!item || item.right <= item.left) continue;
      intervals = intervals.flatMap((gap) => {
        if (item.right <= gap.left || item.left >= gap.right) return [gap];
        return [
          { left: gap.left, right: Math.min(gap.right, item.left - 3) },
          { left: Math.max(gap.left, item.right + 3), right: gap.right }
        ].filter((part) => part.right > part.left);
      });
    }
    return intervals;
  }
  function calculateHudLayout({
    header,
    title,
    headerObstacles,
    attach,
    model,
    footerObstacles,
    viewportWidth,
    headerFullWidth = 152,
    headerCompactWidth = 96,
    headerCompactGitWidth = headerCompactWidth,
    ringCount = 0
  }) {
    const result = {
      header: null,
      context: null,
      stats: null
    };
    if (header && header.width >= 120) {
      const left = Math.max(header.left + 8, title ? title.right + 8 : header.left + 8);
      const gaps = hudFreeIntervals(left, Math.min(header.right - 8, viewportWidth - 8), headerObstacles);
      let bestPriority = -1;
      for (const gap of gaps) {
        const available = gap.right - gap.left;
        const gitFits = available >= headerCompactGitWidth;
        const ringsWithGit = !gitFits ? 0 : available >= headerCompactWidth ? ringCount : Math.min(ringCount, Math.floor((available - headerCompactGitWidth) / 36));
        const quotaOnly = ringCount > 0 && ringsWithGit === 0 && available >= 32;
        if (!gitFits && !quotaOnly) continue;
        const compact = quotaOnly || available < headerFullWidth;
        const maxVisibleRings = quotaOnly ? 1 : ringsWithGit;
        const width = quotaOnly ? 32 : !compact ? headerFullWidth : headerCompactGitWidth + maxVisibleRings * 36;
        const priority = maxVisibleRings * 3 + (quotaOnly ? 0 : compact ? 1 : 2);
        if (priority > bestPriority || priority === bestPriority && result.header && gap.right > result.header.left + result.header.width) {
          bestPriority = priority;
          result.header = { left: gap.right - width, top: header.top + (header.height - 32) / 2, width, compact, quotaOnly, maxVisibleRings };
        }
      }
    }
    if (attach && model && model.left > attach.right && model.width > 0 && attach.width > 0) {
      const contextRight = model.left - 3;
      const contextLeft = contextRight - 22;
      const occupied = (footerObstacles || []).some((rect) => rect.right > contextLeft && rect.left < contextRight);
      if (!occupied && contextLeft > attach.right + 3) {
        result.context = { left: contextLeft, top: model.top + (model.height - 28) / 2, width: 22 };
        const gaps = hudFreeIntervals(attach.right + 5, contextLeft - 4, footerObstacles).filter((gap) => gap.right - gap.left >= 42).sort((a, b) => b.right - b.left - (a.right - a.left));
        if (gaps.length) {
          const gap = gaps[0];
          result.stats = { left: gap.left, top: model.top + (model.height - 27) / 2, width: gap.right - gap.left };
        }
      }
    }
    return result;
  }
  function visibleHudRect(node, includeAriaHiddenSpacer = false) {
    const el = node;
    if (!el || el.hidden || el.closest?.("[hidden], [inert]") || (includeAriaHiddenSpacer ? el.parentElement : el)?.closest?.('[aria-hidden="true"]')) {
      return null;
    }
    const rect = el.getBoundingClientRect();
    if (!(rect.width > 0 && rect.height > 0)) return null;
    if (!includeAriaHiddenSpacer && typeof getComputedStyle === "function" && /^(hidden|collapse)$/.test(getComputedStyle(el).visibility)) {
      return null;
    }
    return rect;
  }
  function measureHudTitleRect(title) {
    const rect = visibleHudRect(title);
    if (!rect || !title || title.closest?.('button, [role="button"]') || title.tagName === "INPUT") return rect;
    const textRects = [];
    try {
      const range = document.createRange();
      const walker = document.createTreeWalker(title, 4);
      for (let text = walker.nextNode(); text; text = walker.nextNode()) {
        if (!text.data.trim() || text.parentElement?.closest('[hidden], [aria-hidden="true"]')) continue;
        range.selectNodeContents(text);
        textRects.push(...Array.from(range.getClientRects()));
      }
    } catch {
    }
    let content = textRects.filter((part) => part.width > 0 && part.height > 0);
    if (!content.length) {
      content = [...title.querySelectorAll?.("span, b, em, i, strong") || []].map((node) => visibleHudRect(node)).filter((r) => Boolean(r));
    }
    if (!content.length) return rect;
    const left = Math.max(rect.left, Math.min(...content.map((part) => part.left)));
    const right = Math.min(rect.right, Math.max(...content.map((part) => part.right)));
    return right > left ? { top: rect.top, bottom: rect.bottom, height: rect.height, left, right, width: right - left } : rect;
  }
  function placeHudElement(element, layout) {
    element.classList.toggle("is-hidden", !layout);
    if (!layout) return;
    element.style.left = `${Math.round(layout.left)}px`;
    element.style.top = `${Math.round(layout.top)}px`;
    element.style.right = "auto";
  }
  function measureHudHeaderWidths() {
    const clone = gitBtn.cloneNode(true);
    clone.style.position = "fixed";
    clone.style.left = "-10000px";
    clone.style.visibility = "hidden";
    clone.style.pointerEvents = "none";
    clone.setAttribute("aria-hidden", "true");
    clone.tabIndex = -1;
    root.appendChild(clone);
    const full = clone.getBoundingClientRect().width;
    const label = clone.querySelector("#t3-hud-branch");
    if (label) label.style.display = "none";
    const compact = clone.getBoundingClientRect().width;
    clone.remove();
    const count = quotaRings.children.length;
    const ringSpace = count * 36;
    return {
      headerFullWidth: full > 0 ? Math.ceil(full + ringSpace) + 2 : Infinity,
      headerCompactWidth: compact > 0 ? Math.ceil(compact + ringSpace) + 2 : Infinity,
      headerCompactGitWidth: compact > 0 ? Math.ceil(compact) + 2 : Infinity,
      ringCount: count
    };
  }
  function findHudLayoutAnchors(header, composer, footer) {
    const title = header?.querySelector('input[aria-label="Thread title"]') || header?.querySelector("input.min-w-0.flex-1") || header?.querySelector("[data-thread-title-chevron]")?.closest('button[aria-haspopup="menu"]') || header?.querySelector('[aria-label^="Thread actions for"], h1, h2');
    const attach = (footer || composer)?.querySelector("svg.lucide-paperclip")?.closest("button") || composer?.querySelector('button[aria-label="Attach files"]');
    return { title, attach };
  }
  function collectHudLayoutObstacles(container, selector, row, excluded, spacerSelector) {
    if (!row) return [];
    return [...container?.querySelectorAll(selector) || []].filter((node) => !excluded.some((anchor) => anchor && (node.contains(anchor) || anchor.contains(node)))).map((node) => visibleHudRect(node, Boolean(spacerSelector && node.matches(spacerSelector)))).filter((rect) => Boolean(rect && rect.top < row.bottom && rect.bottom > row.top));
  }
  function fitHudStatsBar(element, layout) {
    if (!layout) return null;
    const available = layout.left + layout.width - Math.round(layout.left);
    const metrics = ["cache", "tokens", "cost"].map((key) => element.querySelector(`[data-hud-metric="${key}"]`)).filter((m) => Boolean(m));
    const hide = (metric, hidden) => {
      metric.classList.toggle("is-overflow-hidden", hidden);
      metric.previousElementSibling?.classList.toggle("is-overflow-hidden", hidden);
    };
    element.classList.remove("is-hidden", "is-tight", "is-mini");
    for (const metric of metrics) hide(metric, false);
    const fits = () => element.getBoundingClientRect().width <= available;
    if (fits()) return layout;
    element.classList.add("is-tight");
    if (fits()) return layout;
    element.classList.add("is-mini");
    if (fits()) return layout;
    for (const metric of metrics) {
      hide(metric, true);
      if (fits()) return layout;
    }
    return null;
  }
  function fitHudQuotaRings(rings, maxVisibleRings) {
    const ordered = [...rings.children];
    const active = ordered.filter((button) => button.hasAttribute("data-hud-quota-active")).sort((a, b) => Number(b.hasAttribute("data-hud-quota-primary")) - Number(a.hasAttribute("data-hud-quota-primary")));
    const visible = new Set([...active, ...ordered.filter((button) => !active.includes(button))].slice(0, maxVisibleRings));
    for (const button of ordered) button.classList.toggle("is-overflow-hidden", !visible.has(button));
  }
  function updateLayoutPosition() {
    if (document.hidden) return;
    const graphLabel = t(window.innerWidth < 640 ? "graph" : "gitGraph");
    if (branchBtnText.textContent !== graphLabel) branchBtnText.textContent = graphLabel;
    if (customDrawerPos) {
      const rect = drawer.getBoundingClientRect();
      customDrawerPos.left = Math.max(8, Math.min(window.innerWidth - rect.width - 8, customDrawerPos.left));
      customDrawerPos.top = Math.max(8, Math.min(window.innerHeight - rect.height - 8, customDrawerPos.top));
      drawer.style.left = `${customDrawerPos.left}px`;
      drawer.style.top = `${customDrawerPos.top}px`;
    }
    const header = document.querySelector("header[data-chat-header]");
    const chatCol = document.querySelector("[data-chat-column]");
    const composer = findComposerShell();
    if (!syncUiVisibility(composer)) {
      ensureLayoutObservers(header, chatCol, composer, null);
      return;
    }
    const subShell = syncSubagentPane(composer, chatCol);
    ensureLayoutObservers(header, chatCol, composer, subShell);
    setComposerTopSpacing(null);
    const model = composer?.querySelector("[data-chat-provider-model-picker]");
    const footer = composer?.querySelector('[data-chat-composer-footer="true"]');
    const { title, attach } = findHudLayoutAnchors(header, composer, footer);
    const hRect = visibleHudRect(header);
    const titleRect = measureHudTitleRect(title);
    const modelRect = visibleHudRect(model);
    const attachRect = visibleHudRect(attach);
    const headerSpacer = ':scope > span[aria-hidden="true"]';
    const headerObstacles = collectHudLayoutObstacles(header, `button, [role="button"], ${headerSpacer}`, hRect, [title], 'span[aria-hidden="true"]');
    const footerObstacles = collectHudLayoutObstacles(
      footer,
      'button, [role="button"], [data-resting-block], [data-resting-controls-separator], [data-resting-controls-overflow]',
      modelRect,
      [attach, model]
    );
    const layout = calculateHudLayout({
      header: hRect,
      title: titleRect,
      headerObstacles,
      attach: attachRect,
      model: modelRect,
      footerObstacles,
      viewportWidth: window.innerWidth,
      ...measureHudHeaderWidths()
    });
    headerTools.classList.toggle("is-compact", !!layout.header?.compact);
    headerTools.classList.toggle("is-quota-only", !!layout.header?.quotaOnly);
    const visibleRings = layout.header?.maxVisibleRings || 0;
    headerTools.classList.toggle("has-no-rings", visibleRings === 0);
    fitHudQuotaRings(quotaRings, visibleRings);
    const statsLayout = fitHudStatsBar(topbar, layout.stats);
    placeHudElement(headerTools, layout.header);
    placeHudElement(contextControl, layout.context);
    placeHudElement(topbar, statsLayout);
    lastLayoutState.hidden = !statsLayout;
  }

  // src/renderer/subagent-pane-dom.ts
  // --- Subagent split-pane HUD (speed/cache/tok/cost + independent plan) ---
  var SUB_PLAN_LIST_CHECKS_ICON = '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m3 7 2 2 4-4"/><path d="m3 17 2 2 4-4"/><path d="M13 6h8"/><path d="M13 12h8"/><path d="M13 18h8"/></svg>';
  var subPaneThreadId = null;
  var subPaneReqSeq = 0;
  var subPanePollTimer = null;
  var subPaneInFlight = false;
  var subPaneStats = null;
  var subPaneBoard = null;
  var subPanePlanOpen = false;
  var subPanePlanPinned = false;
  var subPanePlanHovering = false;
  var subPanePlanHideTimer = null;
  var subPaneLastBarSig = "";
  var subPaneLastPlanPillSig = "";
  var subPaneLastPlanBoardSig = "";
  var subPaneActiveShell = null;
  var subPaneActiveSurface = null;
  function sameSubagentThreadId(a, b) {
    const x = String(a ?? "").trim();
    const y = String(b ?? "").trim();
    if (!x || !y) return false;
    if (x === y) return true;
    const decodeAll = (v) => {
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
  function isSubagentNodeVisible(el) {
    if (!el) return false;
    let cur = el;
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
      }
      if (cur === document.body) break;
    }
    return true;
  }
  function findSubagentComposerSurface(shell) {
    if (!shell) return null;
    const editor = shell.querySelector?.('textarea,[contenteditable="true"],[contenteditable="plaintext-only"]') || null;
    for (let node = editor?.parentElement; node && (node === shell || shell.contains?.(node)); node = node.parentElement) {
      try {
        const css = typeof getComputedStyle === "function" ? getComputedStyle(node) : {};
        const rect = node.getBoundingClientRect?.();
        const background = css.backgroundColor && !/^(transparent|rgba\(0,\s*0,\s*0,\s*0\))$/.test(css.backgroundColor);
        const border = parseFloat(css.borderTopWidth) > 0 && css.borderTopStyle !== "none";
        if (rect && parseFloat(css.borderRadius || css.borderTopLeftRadius) >= 6 && (background || border) && rect.width >= 180 && rect.height >= 28) {
          return node;
        }
      } catch {
      }
      if (node === shell) break;
    }
    return shell;
  }
  function isSubagentSurfaceCovered(shell, surface, sRect) {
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
          const modal = d.getAttribute?.("aria-modal") === "true" || d.getAttribute?.("role") === "alertdialog" || ["dialog-popup", "sheet-popup"].includes(slot);
          const overlaps = r.left < sRect.right && r.right > sRect.left && r.top < sRect.bottom && r.bottom > sRect.top;
          if (modal || overlaps) return true;
        } catch {
        }
      }
    } catch {
    }
    try {
      if (typeof document.elementFromPoint === "function") {
        const hit = document.elementFromPoint(sRect.left + sRect.width / 2, Math.max(4, sRect.top + 10));
        if (hit && hit !== shell && !shell.contains?.(hit) && (!surface || hit !== surface && !surface.contains?.(hit)) && (!root || hit !== root && !root.contains?.(hit))) {
          return true;
        }
      }
    } catch {
    }
    return false;
  }
  var SUBPANE_EXPLICIT_MARKER_SEL = "[data-subagent-pane], [data-subagent-thread-id]";
  var SUBPANE_EXCLUDED_CONTAINER_SEL = 'aside, nav, [data-sidebar], [data-slot="sidebar"], [role="dialog"], [aria-modal="true"], [data-slot="dialog"], [data-slot="sheet"]';
  function crossesSubagentBoundary(el, resolvedMainCol) {
    if (!el || typeof el !== "object") return false;
    if (el === document.body || el === document.documentElement) return true;
    if (resolvedMainCol && (el === resolvedMainCol || el.contains?.(resolvedMainCol))) return true;
    return false;
  }
  function hasExplicitSubagentPaneAncestor(startNode, resolvedMainCol, sel = SUBPANE_EXPLICIT_MARKER_SEL) {
    for (let node = startNode, depth = 0; node && depth < 24; node = node.parentElement, depth++) {
      if (crossesSubagentBoundary(node, resolvedMainCol)) break;
      try {
        if (node.matches?.(sel)) return true;
      } catch {
      }
    }
    return false;
  }
  function findSubagentComposerShell(mainShell = null, mainCol = null, mainThreadId = null) {
    const resolvedMainCol = mainCol ?? document.querySelector?.("[data-chat-column]") ?? null;
    const resolvedMainShell = mainShell ?? (resolvedMainCol?.querySelector?.('[data-slot="composer-shell"], [data-composer]') || (typeof findComposerShell === "function" ? findComposerShell() : null));
    const resolvedMainTid = typeof mainThreadId === "string" && mainThreadId.trim() ? mainThreadId.trim() : getMainThreadIdForSubagentGuard();
    const seen = new Set();
    const candidates = [];
    for (const sel of ['[data-slot="composer-shell"]', "[data-composer]"]) {
      let list = [];
      try {
        list = Array.from(document.querySelectorAll?.(sel) || []);
      } catch {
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
      let sRect = null;
      try {
        sRect = surface?.getBoundingClientRect?.() || null;
      } catch {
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
  function committedPaneFiber(entry) {
    let top = entry;
    for (let i = 0; top.return && i < 400; i++) top = top.return;
    const current = top.stateNode?.current;
    if (!current || current === top) return entry;
    return top.alternate === current ? entry.alternate || null : null;
  }
  function readSidePaneSubagentProjection(shell, environmentId, childThreadId, inspect) {
    const pane = shell.closest?.('[data-side-chat-pane][data-testid="side-thread-pane"]') || shell;
    const main = document.querySelector?.("[data-chat-column]") || null;
    const seen = new Set();
    let result = null;
    const visit = (fiber) => {
      const node = fiber.stateNode;
      if (node?.nodeType === 1 && (crossesSubagentBoundary(node, main) || main?.contains?.(node))) return false;
      const props = fiber.memoizedProps;
      if (props?.popout || props?.["data-side-chat-pane"] && props["data-side-chat-pane"] !== childThreadId) return false;
      if (props && inspect && (props.parentThreadId || props.thread || props.threadRef || props.subagent || props.delegatedTask || props.task || props.environmentId)) inspect(props);
      let hook = fiber.memoizedState;
      for (let d = 0; hook && d < 40; d++, hook = hook.next) {
        const st = hook.memoizedState;
        const proj = st?.projection;
        const thread = proj?.thread;
        if (!st || !proj || thread?.id !== childThreadId) continue;
        const envs = [st.environmentId, proj.environmentId, thread.environmentId, props?.environmentId].filter((v) => v != null);
        if (environmentId && (!envs.length || envs.some((v) => v !== environmentId))) continue;
        inspect?.(proj);
        const items = Array.isArray(st.turnItems) ? st.turnItems : st.items;
        if (!result || !Array.isArray(result.providerTurns) && Array.isArray(proj.providerTurns)) {
          result = !proj.turnItems && Array.isArray(items) ? { ...proj, turnItems: items } : proj;
        }
      }
      return true;
    };
    const entryFor = (el) => {
      const key = Object.keys(el).find((k) => k.startsWith("__reactFiber"));
      const entry = key && el[key];
      return entry && typeof entry === "object" ? committedPaneFiber(entry) : null;
    };
    const rootFiber = entryFor(pane);
    const stack = rootFiber ? [rootFiber] : [];
    while (stack.length && seen.size < 2e3) {
      const fiber = stack.pop();
      if (seen.has(fiber)) continue;
      seen.add(fiber);
      if (fiber !== rootFiber && fiber.sibling) stack.push(fiber.sibling);
      if (visit(fiber) && fiber.child) stack.push(fiber.child);
      if (result && !inspect) return result;
    }
    for (let el = shell, depth = 0; el && depth < 24; el = el.parentElement, depth++) {
      if (crossesSubagentBoundary(el, main)) break;
      let fiber = entryFor(el);
      for (let i = 0; fiber && i < 80; i++, fiber = fiber.return) {
        const node = fiber.stateNode;
        if (node?.nodeType === 1 && pane !== shell && node !== pane && !pane.contains?.(node)) break;
        if (seen.has(fiber) && fiber !== rootFiber) break;
        if (!seen.has(fiber) && !visit(fiber)) break;
        seen.add(fiber);
      }
      if (pane !== shell && el === pane) break;
    }
    return result;
  }
  function resolveSubagentThreadId(subShell, mainThreadId, mainCol = null) {
    if (!subShell) return null;
    const resolvedMainCol = mainCol ?? document.querySelector?.("[data-chat-column]") ?? null;
    if (resolvedMainCol && (subShell === resolvedMainCol || resolvedMainCol.contains?.(subShell))) {
      return null;
    }
    const mainNorm = typeof mainThreadId === "string" ? mainThreadId.trim() : "";
    const hasAuthoritativeDescendants = Boolean(
      latestStats?.ok === true && Array.isArray(latestStats.descendantChildThreadIds) && (!mainNorm || !latestStats.threadId || sameSubagentThreadId(latestStats.threadId, mainNorm))
    );
    const descendantIds = Array.isArray(latestStats?.descendantChildThreadIds) ? latestStats.descendantChildThreadIds : [];
    const isKnownDescendant = (id) => descendantIds.some((d) => typeof d === "string" && sameSubagentThreadId(d, id));
    const sidePane = subShell.closest?.('[data-side-chat-pane][data-testid="side-thread-pane"]');
    const sideId = sidePane?.getAttribute?.("data-side-chat-pane");
    if (sidePane && (!sideId || !mainNorm || sameSubagentThreadId(sideId, mainNorm))) return null;
    const inExplicitSubPane = hasExplicitSubagentPaneAncestor(subShell, resolvedMainCol, SUBPANE_EXPLICIT_MARKER_SEL);
    let bestId = null;
    let bestTier = 0;
    let parentMismatch = false;
    let sideParentMatch = false;
    const hasControlChars = (s) => {
      for (let i = 0; i < s.length; i++) {
        const code = s.charCodeAt(i);
        if (code <= 31 || code === 127) return true;
      }
      return false;
    };
    const checkParentThreadId = (rawParent) => {
      if (typeof rawParent !== "string") return false;
      const pv = rawParent.trim();
      if (!pv || pv === "__NEW__" || pv.startsWith("__ROUTE_")) return false;
      if (mainNorm && !sameSubagentThreadId(pv, mainNorm)) {
        parentMismatch = true;
        return true;
      }
      return false;
    };
    if (sideId && (sideId.trim() !== sideId || hasControlChars(sideId) || sideId === "." || sideId === ".." || sideId === "__NEW__" || sideId.startsWith("__ROUTE_"))) return null;
    const sideEnv = sideId ? getConfirmedRemoteMainEnvId() || hudLocalQuotaEnvironmentId || "" : "";
    const inspectSideOwner = (id, parent, env) => {
      if (!sideId || id !== sideId) return;
      if (env && sideEnv && env !== sideEnv) parentMismatch = true;
      if (!parent) return;
      if (sameSubagentThreadId(parent, mainNorm)) sideParentMatch = true;
      else parentMismatch = true;
    };
    const consider = (raw, explicitSubKey) => {
      if (typeof raw !== "string") return false;
      const val = raw.trim();
      if (!val || val === "__NEW__" || val.startsWith("__ROUTE_") || hasControlChars(val) || val === "." || val === "..") {
        return false;
      }
      if (mainNorm && sameSubagentThreadId(val, mainNorm)) return false;
      const lower = val.toLowerCase();
      const isDelegated = lower.startsWith("thread:delegated-task:") || lower.startsWith("thread%3adelegated-task%3a") || lower.startsWith("thread:subagent") || lower.startsWith("thread%3asubagent") || lower.startsWith("thread:child") || lower.startsWith("thread%3achild");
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
    const inspectProps = (raw) => {
      const p = raw && typeof raw === "object" ? raw : null;
      if (!p) return false;
      const subagent = p.subagent;
      const task = p.task;
      const delegatedTask = p.delegatedTask;
      const thread = p.thread;
      const threadRef = p.threadRef;
      if (sideId) {
        inspectSideOwner(p.childThreadId ?? p.threadId ?? thread?.id ?? threadRef?.threadId, p.parentThreadId, p.environmentId);
        inspectSideOwner(thread?.id, thread?.parentThreadId, thread?.environmentId);
        for (const child of [subagent, task, delegatedTask, threadRef]) {
          inspectSideOwner(child?.childThreadId ?? child?.threadId, child?.parentThreadId, child?.environmentId);
        }
        return parentMismatch;
      }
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
        task?.threadId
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
    const visitedFibers = new Set();
    for (let node = subShell, depth = 0; node && depth < 24; node = node.parentElement, depth++) {
      if (crossesSubagentBoundary(node, resolvedMainCol)) break;
      const hNode = node;
      try {
        const parent = hNode.getAttribute?.("data-parent-thread-id") ?? hNode.dataset?.parentThreadId;
        if (checkParentThreadId(parent)) return null;
        inspectSideOwner(hNode.getAttribute?.("data-subagent-thread-id") ?? hNode.getAttribute?.("data-thread-id") ?? (node === sidePane ? sideId : null), parent, hNode.getAttribute?.("data-environment-id"));
        consider(hNode.getAttribute?.("data-subagent-thread-id") ?? hNode.dataset?.subagentThreadId, true);
        consider(hNode.getAttribute?.("data-thread-id") ?? hNode.dataset?.threadId, false);
      } catch {
      }
      try {
        const rec = node;
        const keys = Object.keys(rec);
        for (const k of keys) {
          if (k.startsWith("__reactProps")) {
            if (inspectProps(rec[k])) return null;
          } else if (!sidePane && k.startsWith("__reactFiber")) {
            let cur = rec[k];
            for (let step = 0; cur && step < 80; step++, cur = cur.return) {
              if (visitedFibers.has(cur)) break;
              visitedFibers.add(cur);
              const sn = cur.stateNode;
              if (sn && typeof sn === "object" && sn.nodeType === 1) {
                if (crossesSubagentBoundary(sn, resolvedMainCol)) break;
              }
              if (inspectProps(cur.memoizedProps)) return null;
            }
          }
        }
      } catch {
      }
      if (node === sidePane) break;
    }
    if (sideId) {
      const known = latestStats?.threadId && hasAuthoritativeDescendants && isKnownDescendant(sideId);
      readSidePaneSubagentProjection(subShell, sideEnv, sideId, inspectProps);
      return !parentMismatch && (known || sideParentMatch) ? sideId : null;
    }
    return parentMismatch ? null : bestId;
  }
  function extractEnvironmentIdFromRouteHint(rawHint) {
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
  function isRemoteMainSession() {
    if (latestStats?.isRemote === true || latestStats?.telemetrySource === "remote-projection") return true;
    const localEnv = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId.trim().toLowerCase() : "";
    const remoteEnv = typeof lastRemotePayload?.environmentId === "string" ? lastRemotePayload.environmentId.trim().toLowerCase() : "";
    if (remoteEnv && (!localEnv || remoteEnv !== localEnv)) return true;
    try {
      const liveEnv = typeof readLiveT3State === "function" ? String(readLiveT3State()?.environmentId || "").trim().toLowerCase() : "";
      if (liveEnv && localEnv && liveEnv !== localEnv) return true;
    } catch {
    }
    return false;
  }
  function getConfirmedRemoteMainEnvId() {
    if (!isRemoteMainSession()) return "";
    const local = String(hudLocalQuotaEnvironmentId || "").trim().toLowerCase();
    const route = extractEnvironmentIdFromRouteHint(getRouteHint());
    const env = String(lastRemotePayload?.environmentId || latestStats?.environmentId || route || readLiveT3State?.()?.environmentId || "").trim();
    if (!env || env.toLowerCase() === local || route && route !== env) return "";
    return env;
  }
  function isConfirmedLocalMainSession() {
    if (isRemoteMainSession()) return false;
    const localEnv = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId.trim().toLowerCase() : "";
    let routeEnv = "";
    try {
      routeEnv = typeof getRouteHint === "function" ? extractEnvironmentIdFromRouteHint(getRouteHint()).toLowerCase() : "";
    } catch {
    }
    let liveEnv = "";
    try {
      liveEnv = typeof readLiveT3State === "function" ? String(readLiveT3State()?.environmentId || "").trim().toLowerCase() : "";
    } catch {
    }
    const statsConfirmedLocal = Boolean(
      latestStats?.ok === true && latestStats.isRemote !== true && latestStats.telemetrySource !== "remote-projection"
    );
    const hasRemoteProjectionEvidence = Boolean(
      lastRemotePayload && (!localEnv || !lastRemotePayload.environmentId || String(lastRemotePayload.environmentId).trim().toLowerCase() !== localEnv)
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
  function getMainThreadIdForSubagentGuard() {
    const fromStats = typeof latestStats?.threadId === "string" ? latestStats.threadId.trim() : "";
    if (fromStats && fromStats !== "__NEW__" && !fromStats.startsWith("__ROUTE_")) return fromStats;
    try {
      const hint = getRouteHint();
      const target = extractEnvironmentIdFromRouteHint(hint) && !/^\/?_t3_env_\//.test(hint) ? "/_t3_env_/" + hint.replace(/^\//, "") : hint;
      const fromHint = extractLastThreadIdFromHint(target);
      if (typeof fromHint === "string" && fromHint && fromHint !== "__NEW__" && !fromHint.startsWith("__ROUTE_")) {
        return fromHint.trim();
      }
    } catch {
    }
    return "";
  }
  function normalizeSubagentBoard(rawRes, expectedChildThreadId) {
    const env = rawRes && typeof rawRes === "object" ? rawRes : null;
    if (!env || env.ok === false || env.success === false) return null;
    let board = env.data ?? env.result ?? env;
    if (board && typeof board === "object" && board.board && typeof board.board === "object") {
      board = board.board;
    }
    if (!board || typeof board !== "object" || board.cleared === true || board.planReadError) return null;
    const expected = String(expectedChildThreadId || "").trim();
    if (!expected) return null;
    if (board.threadId != null && String(board.threadId).trim() !== "" && !sameSubagentThreadId(board.threadId, expected)) {
      return null;
    }
    const rawSteps = Array.isArray(board.steps) ? board.steps : [];
    const steps = [];
    for (let i = 0; i < rawSteps.length; i++) {
      const item = rawSteps[i];
      const st = typeof item === "string" ? { text: item } : item && typeof item === "object" ? item : null;
      if (!st) continue;
      const text = String(st.text || st.title || st.content || st.step || "").trim();
      if (!text) continue;
      const rawStatus = String(st.status || st.state || (st.completed ? "completed" : "pending")).toLowerCase().trim().replace(/_/g, "-");
      const status = /^(completed|done|success|succeeded)$/.test(rawStatus) ? "completed" : /^(in-progress|running|active|started)$/.test(rawStatus) ? "in-progress" : "pending";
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
      done
    };
  }

  // src/renderer/subagent-pane-render.ts
  var subPaneRemoteEnv = "";
  function computeSubagentBarLayout(subShell, subSurface) {
    if (!subShell || !subSurface) return null;
    let sRect = null;
    try {
      sRect = subSurface.getBoundingClientRect?.() || null;
    } catch {
    }
    if (!sRect || !(sRect.width >= 180 && sRect.height >= 28)) return null;
    const footer = subShell.querySelector?.('[data-chat-composer-footer="true"]') || null;
    const model = subShell.querySelector?.("[data-chat-provider-model-picker]") || null;
    const attach = (footer || subShell).querySelector?.("svg.lucide-paperclip")?.closest?.("button") || subShell.querySelector?.('button[aria-label="Attach files"]') || null;
    const modelRect = visibleHudRect(model);
    const attachRect = visibleHudRect(attach);
    const footerRect = visibleHudRect(footer);
    const rowRect = modelRect || attachRect || footerRect || {
      left: sRect.left,
      right: sRect.right,
      top: sRect.bottom - 34,
      bottom: sRect.bottom,
      width: sRect.width,
      height: 34
    };
    const footerObstacles = collectHudLayoutObstacles(
      footer || subShell,
      'button, [role="button"], [data-resting-block], [data-resting-controls-separator], [data-resting-controls-overflow]',
      rowRect,
      [attach, model]
    );
    const leftBound = attachRect && attachRect.right < sRect.right - 40 ? attachRect.right + 5 : sRect.left + 8;
    const rightBound = modelRect && modelRect.left > leftBound ? modelRect.left - 6 : sRect.right - 8;
    if (rightBound - leftBound < 42) return null;
    const gaps = hudFreeIntervals(leftBound, rightBound, footerObstacles).filter((gap2) => gap2.right - gap2.left >= 42).sort((a, b) => b.right - b.left - (a.right - a.left));
    if (!gaps.length) return null;
    const gap = gaps[0];
    const top = modelRect ? modelRect.top + (modelRect.height - 27) / 2 : attachRect ? attachRect.top + (attachRect.height - 27) / 2 : sRect.bottom - 27 - 6;
    return { left: gap.left, top, width: gap.right - gap.left };
  }
  function fitSubagentStatsBar(element, layout) {
    if (!element || !layout) return null;
    const available = layout.left + layout.width - Math.round(layout.left);
    if (available < 42) return null;
    const metrics = ["cost", "tokens", "cache"].map((key) => element.querySelector?.(`[data-hud-metric="${key}"]`)).filter((m) => Boolean(m));
    const hideMetric = (metric, hidden) => {
      metric.classList.toggle("is-overflow-hidden", hidden);
      metric.previousElementSibling?.classList.toggle("is-overflow-hidden", hidden);
    };
    element.classList.remove("is-hidden", "is-tight", "is-mini");
    for (const metric of metrics) hideMetric(metric, false);
    const fits = () => {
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
  function renderSubagentBar(stats) {
    if (!subBar) return;
    const validTps = (v) => typeof v === "number" && Number.isFinite(v) && v > 0;
    const isRunning = Boolean(stats?.ok && (stats.isRunning || stats.taskRuntime?.isRunning));
    const nextDotClass = !stats?.ok ? "t3-hud-dot" : isRunning ? "t3-hud-dot running" : "t3-hud-dot ready";
    const rawTps = stats?.ok ? validTps(stats.speed?.prevDecodeTps) ? stats.speed.prevDecodeTps : validTps(stats.speed?.lastDecodeTps) ? stats.speed.lastDecodeTps : validTps(stats.speed?.tokPerSec) ? stats.speed.tokPerSec : null : null;
    const nextSpeed = rawTps != null ? `${rawTps.toFixed(1)} tok/s` : "-- tok/s";
    let nextCacheLabel = t("cache");
    let nextCache = "--%";
    let nextTokens = "0 tok";
    let nextCost = "$0.00";
    if (stats?.ok) {
      const cacheView = resolveHudCacheDisplay(stats);
      nextCache = cacheView.rate != null ? `${Math.round(cacheView.rate * 100)}%` : "--%";
      if (cacheView.kind === "session") nextCacheLabel = t("cacheSessionShort");
      const tokVal = stats.tokens?.mainTotal ?? stats.tokens?.total;
      nextTokens = tokVal != null && Number.isFinite(Number(tokVal)) ? `${formatCompactTokens(Number(tokVal))} tok` : "0 tok";
      const costVal = stats.cost?.sessionUsd ?? stats.cost?.withSubagentsUsd;
      nextCost = formatUsd(costVal);
    }
    const sig = `${nextDotClass}|${nextSpeed}|${nextCacheLabel}|${nextCache}|${nextTokens}|${nextCost}|${hudLang}`;
    if (sig !== subPaneLastBarSig) {
      subPaneLastBarSig = sig;
      if (subDotEl) subDotEl.className = nextDotClass;
      if (subSpeedEl) subSpeedEl.textContent = nextSpeed;
      if (subCacheLblEl) subCacheLblEl.textContent = nextCacheLabel;
      if (subCacheEl) subCacheEl.textContent = nextCache;
      if (subTokensEl) subTokensEl.textContent = nextTokens;
      if (subCostEl) subCostEl.textContent = nextCost;
    }
  }
  function buildSubagentPlanBoardHtml(board) {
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
    const bodyHtml = steps.length > 0 ? `<ol class="t3-sub-plan-steps">${steps.map((s) => {
      const stClass = s.status === "completed" ? "completed" : s.status === "in-progress" ? "in-progress" : "pending";
      const glyph = stClass === "completed" ? "✓" : stClass === "in-progress" ? "•" : "";
      return `<li class="t3-sub-plan-step is-${stClass}"><span class="t3-sub-plan-step-icon" aria-hidden="true">${glyph}</span><span class="t3-sub-plan-step-text">${escapeHtml(s.text)}</span></li>`;
    }).join("")}</ol>` : `<div class="t3-sub-plan-doc">${escapeHtml(String(board.planMarkdown || "").slice(0, 1800))}</div>`;
    const regionLabel = isEn ? "Subagent plan progress" : "子智能体计划进度";
    return `<div class="t3-sub-plan-popover" role="region" aria-label="${escapeHtml(regionLabel)}">${summaryHtml}${bodyHtml}</div>`;
  }
  function positionSubagentPlanBoard() {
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
  function renderSubagentPlanUi(subSurface) {
    if (!subPlanDock || !subPlanHandle || !subPlanBoard) return;
    const board = subPaneBoard;
    if (!board || !subSurface) {
      subPlanDock.hidden = true;
      subPlanHandle.hidden = true;
      subPlanHandle.setAttribute?.("aria-expanded", "false");
      subPlanBoard.hidden = true;
      if (subPaneLastPlanBoardSig) {
        subPaneLastPlanBoardSig = "";
        subPlanBoard.innerHTML = "";
      }
      return;
    }
    const isEn = hudLang === "en";
    const statusText = board.total > 0 ? board.done ? isEn ? "Done" : "已完成" : isEn ? "Pending" : "待处理" : isEn ? "Plan" : "计划";
    const countHtml = board.total > 0 ? `<span class="t3-sub-plan-count">${board.completed}/${board.total}</span>` : "";
    const pillHtml = `<span class="t3-sub-plan-indicator" aria-hidden="true"><span class="t3-sub-plan-icon">${SUB_PLAN_LIST_CHECKS_ICON}</span><span class="t3-sub-plan-status">${escapeHtml(statusText)}</span>${countHtml}</span>`;
    const ariaLabel = board.total > 0 ? isEn ? `Subagent plan: ${statusText} ${board.completed}/${board.total}` : `子智能体计划：${statusText} ${board.completed}/${board.total}` : isEn ? "View subagent plan" : "查看子智能体计划";
    const pillSig = `${pillHtml}\0${ariaLabel}`;
    if (pillSig !== subPaneLastPlanPillSig) {
      subPaneLastPlanPillSig = pillSig;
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
        subPaneLastPlanBoardSig = boardHtml;
        subPlanBoard.innerHTML = boardHtml;
      }
      positionSubagentPlanBoard();
    } else {
      subPlanBoard.hidden = true;
    }
  }
  function clearSubagentTimers() {
    if (subPanePollTimer != null) {
      if (typeof clearTimeout === "function") clearTimeout(subPanePollTimer);
      subPanePollTimer = null;
    }
    if (subPanePlanHideTimer != null) {
      if (typeof clearTimeout === "function") clearTimeout(subPanePlanHideTimer);
      subPanePlanHideTimer = null;
    }
  }
  function resetSubagentPaneState(hideDom = true) {
    subPaneRemoteEnv = "";
    subPaneReqSeq = subPaneReqSeq + 1;
    clearSubagentTimers();
    subPaneInFlight = false;
    subPaneThreadId = null;
    subPaneStats = null;
    subPaneBoard = null;
    subPanePlanOpen = false;
    subPanePlanPinned = false;
    subPanePlanHovering = false;
    subPaneLastBarSig = "";
    subPaneLastPlanPillSig = "";
    subPaneLastPlanBoardSig = "";
    subPaneActiveShell = null;
    subPaneActiveSurface = null;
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
  function setSubagentPlanOpen(open, pinned = false) {
    const nextOpen = Boolean(open) && Boolean(subPaneBoard);
    subPanePlanOpen = nextOpen;
    subPanePlanPinned = nextOpen && Boolean(pinned);
    if (!nextOpen) subPanePlanHovering = false;
    renderSubagentPlanUi(subPaneActiveSurface);
  }
  function scheduleSubagentPlanClose() {
    if (subPanePlanHideTimer != null && typeof clearTimeout === "function") {
      clearTimeout(subPanePlanHideTimer);
    }
    if (typeof setTimeout !== "function") return;
    subPanePlanHideTimer = 
      setTimeout(() => {
        subPanePlanHideTimer = null;
        if (!subPanePlanPinned && !subPanePlanHovering) {
          setSubagentPlanOpen(false, false);
        }
      }, 120)
    ;
  }
  function isCurrentPaneEnvironment() {
    return subPaneRemoteEnv ? getConfirmedRemoteMainEnvId() === subPaneRemoteEnv : isConfirmedLocalMainSession();
  }
  function scheduleSubagentPoll() {
    if (subPanePollTimer != null && typeof clearTimeout === "function") {
      clearTimeout(subPanePollTimer);
      subPanePollTimer = null;
    }
    if (disposed || document?.hidden || typeof isActiveHudInstance === "function" && !isActiveHudInstance() || !subPaneThreadId || !isCurrentPaneEnvironment()) {
      return;
    }
    if (typeof setTimeout !== "function") return;
    const expectedTid = subPaneThreadId;
    const isRunning = Boolean(subPaneStats?.ok && (subPaneStats.isRunning || subPaneStats.taskRuntime?.isRunning));
    const delay = isRunning ? 1500 : 4e3;
    subPanePollTimer = 
      setTimeout(() => {
        subPanePollTimer = null;
        if (disposed || document?.hidden || typeof isActiveHudInstance === "function" && !isActiveHudInstance() || subPaneThreadId !== expectedTid) {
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
        subPaneActiveShell = liveShell;
        subPaneActiveSurface = findSubagentComposerSurface(liveShell);
        void fetchSubagentPaneData(expectedTid);
      }, delay)
    ;
  }
  function remoteSubagentBoard(projection, child) {
    if (projection.thread?.id !== child) return null;
    let best = null;
    let newest = -1, order = -1;
    const consider = (item, value) => {
      const time = Date.parse(String(item.updatedAt || item.completedAt || item.startedAt || "")) || 0;
      const ordinal = Number(item.ordinal) || 0;
      if (time < newest || time === newest && ordinal < order) return;
      if (!value.cleared && !normalizeSubagentBoard(value, child)) return;
      newest = time;
      order = ordinal;
      best = value;
    };
    for (const plan of Array.isArray(projection.plans) ? projection.plans : []) {
      if (plan?.threadId !== child || String(plan.status).toLowerCase() === "superseded" || !["todo_list", "proposed_plan"].includes(plan.kind || plan.type)) continue;
      consider(plan, { threadId: child, steps: plan.steps, planMarkdown: plan.markdown || plan.planMarkdown });
    }
    for (const outer of Array.isArray(projection.turnItems) ? projection.turnItems : []) {
      const item = outer?.item || outer;
      if (!item || !["mcp_tool_call", "dynamic_tool", "dynamic_tool_call", "tool_call"].includes(item.type || item.kind) || outer.parentItemId || outer.parent_item_id || item.parentItemId || item.parent_item_id || !/^(completed|succeeded|success|done)$/i.test(item.status) || item.isError || item.error || item.output?.isError || item.output?.error || item.output?.ok === false) continue;
      const name = String(item.toolName || item.tool || item.name || "");
      const match = /^(?:mcp__(.+)__|([\w.-]+)\.)?plan_update$/.exec(name);
      if (!match) continue;
      const namespaces = [
        match[1],
        match[2],
        item.serverName,
        item.server,
        /^mcp:([\w.-]+)$/.exec(item.toolSource?.key || "")?.[1]
      ].filter(Boolean);
      if (namespaces.some((ns) => !/^(?:t3[_-](?:hub|code)|briking[_-]t3[_-]hub)$/i.test(ns)) || new Set(namespaces.map((ns) => String(ns).toLowerCase())).size > 1) continue;
      const args = item.input ?? item.arguments;
      if (!args || typeof args !== "object") continue;
      const owners = [outer.threadId, outer.thread?.id, item.threadId, item.thread?.id, args.threadId];
      if (!owners.includes(child) || owners.some((id) => id != null && id !== child)) continue;
      consider({ ...outer, ...item }, { threadId: child, steps: args.steps, cleared: args.clear === true });
    }
    return best;
  }
  async function fetchRemotePaneData(shell, env, child, main, current) {
    const fiber = readSidePaneSubagentProjection(shell, env, child);
    const fiberParent = fiber?.thread?.parentThreadId;
    if (fiberParent && !sameSubagentThreadId(fiberParent, main)) return [null, null];
    let payload = fiber && buildProjectionPayload(fiber, env);
    let board = fiber && remoteSubagentBoard(fiber, child);
    const needsStats = !payload || !payload.turns.length && !payload.contextUsage;
    if ((needsStats || !board) && typeof window.__t3HudRemoteRpc === "function") {
      const raw = await fetchRemoteThreadProjection(env, child);
      if (!current()) return [null, null];
      if (raw) {
        const parent = raw.thread.parentThreadId;
        if (parent && !sameSubagentThreadId(parent, main)) return [null, null];
        if (needsStats) payload = buildProjectionPayload(raw, env);
        board = remoteSubagentBoard(raw, child) || board;
      }
    }
    if (!payload || !payload.turns.length && !payload.contextUsage && !payload.isRunning) return [null, board];
    const priced = await callBackend("priceRemoteProjection", payload).catch(() => null);
    const matches = priced?.ok && (!priced.threadId || priced.threadId === child) && (!priced.environmentId || priced.environmentId === env);
    return [matches ? priced : buildLocalProjectionFallback(payload), board];
  }
  async function fetchSubagentPaneData(childThreadId) {
    if (disposed || document?.hidden || typeof isActiveHudInstance === "function" && !isActiveHudInstance() || !childThreadId || !isCurrentPaneEnvironment()) {
      return;
    }
    if (subPanePollTimer != null && typeof clearTimeout === "function") {
      clearTimeout(subPanePollTimer);
      subPanePollTimer = null;
    }
    const reqSeq = subPaneReqSeq + 1;
    subPaneReqSeq = reqSeq;
    const reqRoute = typeof getRouteHint === "function" ? getRouteHint() : "";
    const reqMainTid = getMainThreadIdForSubagentGuard();
    subPaneInFlight = true;
    try {
      const remoteEnv = subPaneRemoteEnv;
      const current = () => !disposed && !document.hidden && reqSeq === subPaneReqSeq && subPaneThreadId === childThreadId && (typeof isActiveHudInstance !== "function" || isActiveHudInstance()) && reqRoute === getRouteHint() && reqMainTid === getMainThreadIdForSubagentGuard() && isCurrentPaneEnvironment();
      if (remoteEnv && !subPaneActiveShell) return;
      const [statsRes, boardRes] = remoteEnv ? await fetchRemotePaneData(subPaneActiveShell, remoteEnv, childThreadId, reqMainTid, current) : await Promise.all([
        Promise.resolve().then(() => current() && isConfirmedLocalMainSession() ? callBackend("getThreadStats", childThreadId) : null).catch(() => null),
        Promise.resolve().then(() => current() && isConfirmedLocalMainSession() ? callBackend("getGitGraph", "__HUB_RPC__", "board:get", { threadId: childThreadId, strictThreadMatch: true }) : null).catch(() => null)
      ]);
      if (disposed || document?.hidden || typeof isActiveHudInstance === "function" && !isActiveHudInstance() || reqSeq !== subPaneReqSeq || subPaneThreadId !== childThreadId) {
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
      subPaneActiveShell = liveShell;
      subPaneActiveSurface = findSubagentComposerSurface(liveShell);
      subPaneInFlight = false;
      if (statsRes && statsRes.ok === true && (!statsRes.threadId || sameSubagentThreadId(statsRes.threadId, childThreadId))) {
        subPaneStats = statsRes;
      } else {
        subPaneStats = null;
      }
      const nextBoard = normalizeSubagentBoard(boardRes, childThreadId);
      subPaneBoard = nextBoard;
      if (!nextBoard) {
        subPanePlanOpen = false;
        subPanePlanPinned = false;
        subPanePlanHovering = false;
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
        subPaneInFlight = false;
        if (isCurrentPaneEnvironment()) scheduleSubagentPoll();
        else resetSubagentPaneState(true);
      }
    } finally {
      if (reqSeq === subPaneReqSeq) subPaneInFlight = false;
    }
  }
  function syncSubagentPane(mainShell = null, mainCol = null) {
    const remoteEnv = getConfirmedRemoteMainEnvId();
    if (disposed || document?.hidden || typeof isActiveHudInstance === "function" && !isActiveHudInstance() || !remoteEnv && !isConfirmedLocalMainSession()) {
      if (subPaneThreadId !== null || subBar && !subBar.classList.contains("is-hidden")) {
        resetSubagentPaneState(true);
      }
      return null;
    }
    const mainTid = getMainThreadIdForSubagentGuard();
    const subShell = findSubagentComposerShell(mainShell, mainCol, mainTid);
    if (!subShell) {
      if (subPaneThreadId !== null || subBar && !subBar.classList.contains("is-hidden")) {
        resetSubagentPaneState(true);
      }
      return null;
    }
    const childThreadId = resolveSubagentThreadId(subShell, mainTid, mainCol);
    if (!childThreadId || remoteEnv && typeof window.__t3HudRemoteRpc !== "function" && !readSidePaneSubagentProjection(subShell, remoteEnv, childThreadId)) {
      resetSubagentPaneState(true);
      return null;
    }
    const subSurface = findSubagentComposerSurface(subShell);
    if (remoteEnv !== subPaneRemoteEnv || !sameSubagentThreadId(childThreadId, subPaneThreadId)) {
      resetSubagentPaneState(false);
      subPaneRemoteEnv = remoteEnv;
      subPaneThreadId = childThreadId;
      subPaneActiveShell = subShell;
      subPaneActiveSurface = subSurface;
      renderSubagentBar(null);
      renderSubagentPlanUi(null);
      const initialBarLayout = computeSubagentBarLayout(subShell, subSurface);
      const fitted2 = fitSubagentStatsBar(subBar, initialBarLayout);
      if (subBar) placeHudElement(subBar, fitted2);
      void fetchSubagentPaneData(childThreadId);
      return subShell;
    }
    subPaneActiveShell = subShell;
    subPaneActiveSurface = subSurface;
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
  var unbindSubagentPlanEvents = null;
  function bindSubagentPlanEvents() {
    if (unbindSubagentPlanEvents) unbindSubagentPlanEvents();
    if (!subPlanHandle || !subPlanBoard) return;
    const onHandleEnter = () => {
      if (subPanePlanHideTimer != null && typeof clearTimeout === "function") {
        clearTimeout(subPanePlanHideTimer);
        subPanePlanHideTimer = null;
      }
      subPanePlanHovering = true;
      setSubagentPlanOpen(true, subPanePlanPinned);
    };
    const onHandleLeave = (e) => {
      const rel = e?.relatedTarget;
      if (rel && (subPlanHandle.contains?.(rel) || subPlanBoard.contains?.(rel))) return;
      subPanePlanHovering = false;
      scheduleSubagentPlanClose();
    };
    const onHandleClick = (e) => {
      e?.preventDefault?.();
      e?.stopPropagation?.();
      if (subPlanHandle.hidden || !subPaneBoard) return;
      if (subPanePlanPinned) {
        setSubagentPlanOpen(false, false);
      } else {
        setSubagentPlanOpen(true, true);
      }
    };
    const onBoardEnter = () => {
      if (subPanePlanHideTimer != null && typeof clearTimeout === "function") {
        clearTimeout(subPanePlanHideTimer);
        subPanePlanHideTimer = null;
      }
      subPanePlanHovering = true;
    };
    const onBoardLeave = (e) => {
      const rel = e?.relatedTarget;
      if (rel && (subPlanHandle.contains?.(rel) || subPlanBoard.contains?.(rel))) return;
      subPanePlanHovering = false;
      scheduleSubagentPlanClose();
    };
    const onDocPointerDown = (e) => {
      if (!subPanePlanOpen) return;
      const target = e.target;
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
  function cleanupSubagentPane() {
    resetSubagentPaneState(true);
    if (typeof unbindSubagentPlanEvents === "function") unbindSubagentPlanEvents();
  }
  // --- End subagent split-pane HUD ---

  // src/renderer/window-scope.ts
  function getHudReactRoot() {
    return typeof popoutScope !== "undefined" && popoutScope ? popoutScope.root : document.getElementById("root");
  }
  function threadPortals(host, root2) {
    const key = root2 && Object.keys(root2).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
    const entry = key && root2 ? root2[key] : void 0;
    const stack = [entry?.stateNode?.current];
    const seen = new Set();
    const found = new Map();
    while (stack.length && seen.size < 3e4) {
      const fiber = stack.pop();
      if (!fiber || seen.has(fiber)) continue;
      seen.add(fiber);
      if (fiber.sibling) stack.push(fiber.sibling);
      const p = fiber.memoizedProps?.popout;
      if (!p?.threadRef) {
        if (fiber.child && fiber.memoizedProps?.["data-chat-column"] == null) stack.push(fiber.child);
        continue;
      }
      const { environmentId, threadId } = p.threadRef;
      const portal = fiber.child, child = p.window;
      if (!child || !p.chat || portal?.stateNode?.containerInfo !== p.chat || typeof environmentId !== "string" || !environmentId || typeof threadId !== "string" || !threadId || !/^t3-thread-popout:\d+$/.test(p.name)) continue;
      try {
        if (child === host || child.closed || child.opener !== host || child.location.href !== "about:blank" || child.document !== p.chat.ownerDocument || !p.chat.isConnected || p.popups?.ownerDocument !== child.document) continue;
        const pathname = `/_t3_env_/${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`;
        found.set(child, { pathname, portal, chat: p.chat, environmentId });
      } catch {
      }
    }
    return found;
  }
  function watchThreadPortals(previous) {
    const mounted = new Map();
    function sync() {
      if (disposed) return;
      const current = threadPortals(window, document.getElementById("root"));
      for (const [child, slot] of mounted) {
        const next = current.get(child);
        if (next?.chat !== slot.chat || next.pathname !== slot.pathname) slot.close();
      }
      for (const [child, info] of current) {
        let slot = mounted.get(child);
        if (!slot) {
          const { chat, environmentId, pathname } = info;
          const doc = chat.ownerDocument;
          const active = () => {
            try {
              return !disposed && mounted.get(child) === slot && chat.isConnected && !child.closed && child.opener === window && child.document === doc && child.location.href === "about:blank";
            } catch {
              return false;
            }
          };
          const close = () => {
            if (!slot || mounted.get(child) !== slot) return;
            mounted.delete(child);
            try {
              child.removeEventListener("pagehide", close);
            } catch {
            }
            try {
              slot.cleanup?.();
            } catch {
            }
            try {
              slot.drawer?.destroy();
            } catch {
            }
            try {
              if (child.__t3HudCleanup === slot.cleanup) delete child.__t3HudCleanup;
            } catch {
            }
          };
          slot = {
            chat,
            pathname,
            close,
            root: { __reactContainer$portal: { child: info.portal.child } },
            router: { state: { location: { pathname } } },
            callBackend: (method, ...args) => active() ? callBackend(method, ...args) : { ok: false },
            hubRpc: (action, payload) => active() && window.__t3HubRpc ? window.__t3HubRpc(action, payload) : { ok: false }
          };
          mounted.set(child, slot);
          try {
            child.addEventListener("pagehide", close, { once: true });
            child.__t3HudReleaseVersion = window.__t3HudReleaseVersion;
            child.__t3HubDrawerEmbedded = true;
            child.__t3HudRemoteRpc = async (env, ...args) => active() && env === environmentId && window.__t3HudRemoteRpc ? window.__t3HudRemoteRpc(env, ...args) : { ok: false };
            mountT3Hud(child, doc, child.history, slot);
            slot.cleanup = child.__t3HudCleanup;
          } catch (error) {
            close();
            console.warn("[T3 HUD] Thread window mount failed", error);
            continue;
          }
        }
        slot.root.__reactContainer$portal = { child: info.portal.child };
        const hub = window.__t3SidecarHub;
        if (!slot.drawer && hub?.installThreadDrawer) {
          const pathname = info.pathname;
          const saved = previous?.get(info.chat);
          previous?.delete(info.chat);
          hub.installThreadDrawer(child, info.chat.ownerDocument, {
            pathname,
            search: "",
            hash: "",
            href: "t3code://app/#" + pathname
          }, slot.router, saved?.pathname === pathname ? saved.snapshot : null);
          slot.drawer = child.__t3SidecarHub;
        }
        const id = "t3-hub-memory";
        const factory = hub?.pluginHost?.mountedFactory?.(id);
        if (slot.drawer && slot.memoryFactory !== factory) {
          if (factory) slot.drawer.pluginHost.register(id, factory);
          else slot.drawer.pluginHost.unmount(id);
          slot.memoryFactory = factory;
        }
      }
    }
    const timer = setInterval(sync, 1200);
    return () => {
      clearInterval(timer);
      const snapshots = new WeakMap();
      for (const slot of mounted.values()) {
        if (slot.drawer?.snapshot && slot.chat.isConnected) {
          snapshots.set(slot.chat, { pathname: slot.pathname, snapshot: slot.drawer.snapshot() });
        }
        slot.close();
      }
      return snapshots;
    };
  }

  // src/renderer/context-live.ts
  var cleanupDragListeners = null;
  (() => {
    const handle = document.getElementById("t3-git-drag-handle");
    if (!handle) return;
    let startX = 0;
    let startY = 0;
    let origLeft = 0;
    let origTop = 0;
    function onPointerMove(e) {
      const rect = drawer.getBoundingClientRect();
      const nextLeft = Math.max(8, Math.min(window.innerWidth - rect.width - 8, origLeft + (e.clientX - startX)));
      const nextTop = Math.max(8, Math.min(window.innerHeight - rect.height - 8, origTop + (e.clientY - startY)));
      customDrawerPos = { left: nextLeft, top: nextTop };
      drawer.style.left = `${nextLeft}px`;
      drawer.style.top = `${nextTop}px`;
      drawer.style.right = "auto";
    }
    function stopDrag() {
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", stopDrag);
      window.removeEventListener("pointercancel", stopDrag);
      cleanupDragListeners = null;
    }
    handle.addEventListener("pointerdown", (e) => {
      const target = e.target;
      if (e.button !== 0 || target?.closest("button, input")) return;
      hideGitStatPopover();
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
  var providerCatalogCache = new WeakMap();
  function sanitizeProviderCatalog(rawArr) {
    if (!Array.isArray(rawArr) || rawArr.length === 0) return [];
    const cached = providerCatalogCache.get(rawArr);
    if (cached && cached.refs.length === rawArr.length * 2) {
      let unchanged = true;
      for (let i = 0; i < rawArr.length; i++) {
        const item = rawArr[i];
        const snap = item && typeof item === "object" && item.snapshot && typeof item.snapshot === "object" ? item.snapshot : null;
        const limits = item && typeof item === "object" ? item.usageLimits ?? snap?.usageLimits : void 0;
        const wins = limits && typeof limits === "object" ? limits.windows : void 0;
        if (limits !== cached.refs[i * 2] || wins !== cached.refs[i * 2 + 1]) {
          unchanged = false;
          break;
        }
      }
      if (unchanged) return cached.result;
    }
    const refs = [];
    const result = [];
    const toStamp = (value) => {
      if (typeof value === "string") {
        const trimmed = value.trim();
        return trimmed ? trimmed : void 0;
      }
      if (typeof value === "number" && Number.isFinite(value)) return value;
      return void 0;
    };
    const pickString = (...values) => {
      for (const value of values) {
        if (typeof value === "string" && value.trim()) return value.trim();
      }
      return "";
    };
    for (let i = 0; i < rawArr.length; i++) {
      const rawItem = rawArr[i];
      const raw = rawItem && typeof rawItem === "object" && !Array.isArray(rawItem) ? rawItem : null;
      const snap = raw && raw.snapshot && typeof raw.snapshot === "object" && !Array.isArray(raw.snapshot) ? raw.snapshot : null;
      const limitsRaw = raw ? raw.usageLimits ?? snap?.usageLimits : void 0;
      const winsRaw = limitsRaw && typeof limitsRaw === "object" ? limitsRaw.windows : void 0;
      refs.push(limitsRaw, winsRaw);
      if (result.length >= 32 || !raw || !limitsRaw || typeof limitsRaw !== "object" || Array.isArray(limitsRaw)) continue;
      const limits = limitsRaw;
      const rawWindows = Array.isArray(limits.windows) ? limits.windows : [];
      if (!rawWindows.length) continue;
      const windows = [];
      for (let j = 0; j < rawWindows.length && windows.length < 16; j++) {
        const wRaw = rawWindows[j];
        if (!wRaw || typeof wRaw !== "object" || Array.isArray(wRaw)) continue;
        const w = wRaw;
        const usedPercent = w.usedPercent;
        if (typeof usedPercent !== "number" || !Number.isFinite(usedPercent) || usedPercent < 0 || usedPercent > 100) continue;
        const win = {
          id: typeof w.id === "string" ? w.id : "",
          kind: typeof w.kind === "string" ? w.kind : "",
          label: typeof w.label === "string" ? w.label : "",
          usedPercent
        };
        if (typeof w.resetsAt === "string" && w.resetsAt.trim()) {
          win.resetsAt = w.resetsAt.trim();
        } else if (typeof w.resetsAt === "number" && Number.isFinite(w.resetsAt) && w.resetsAt > 0) {
          const resetMs = w.resetsAt < 1e12 ? w.resetsAt * 1e3 : w.resetsAt;
          const resetDate = new Date(resetMs);
          if (Number.isFinite(resetDate.getTime())) win.resetsAt = resetDate.toISOString();
        }
        if (typeof w.windowDurationMins === "number" && Number.isFinite(w.windowDurationMins) && w.windowDurationMins > 0) {
          win.windowDurationMins = w.windowDurationMins;
        }
        const windowCheckedAt = toStamp(w.checkedAt);
        if (windowCheckedAt !== void 0) win.checkedAt = windowCheckedAt;
        windows.push(win);
      }
      if (!windows.length) continue;
      const instanceId = pickString(snap?.instanceId, snap?.providerInstanceId, raw.instanceId, raw.providerInstanceId);
      const driver = pickString(snap?.driver, snap?.driverKind, raw.driver, raw.driverKind);
      if (!instanceId || !driver || instanceId.length > 128 || driver.length > 128) continue;
      const usageLimits = { windows };
      const limitsCheckedAt = toStamp(limits.checkedAt);
      if (limitsCheckedAt !== void 0) usageLimits.checkedAt = limitsCheckedAt;
      const provider = { instanceId, driver, usageLimits };
      const displayName = pickString(snap?.displayName, raw.displayName);
      if (displayName) provider.displayName = displayName;
      const providerCheckedAt = toStamp(raw.checkedAt) ?? toStamp(snap?.checkedAt) ?? limitsCheckedAt;
      if (providerCheckedAt !== void 0) provider.checkedAt = providerCheckedAt;
      result.push(provider);
    }
    providerCatalogCache.set(rawArr, { refs, result });
    return result;
  }
  function readLiveT3State() {
    let usage = null;
    let contextWindow = null;
    let selectedModel = null;
    let selectedProvider = null;
    let environmentId = null;
    try {
      const loc = typeof window !== "undefined" ? window.location : null;
      const raw = (typeof getRouterPathname === "function" ? getRouterPathname(findTanStackRouter()) : "") || loc?.hash?.replace(/^#/, "") || loc?.pathname || "";
      const parts = (raw.split(/[?#]/, 1)[0] || "").split("/").filter(Boolean);
      const firstPart = parts[0] || "";
      const scoped = firstPart === "_t3_env_" && (parts.length === 3 || parts.length === 4 && parts[2] === "draft");
      if (firstPart === "_t3_env_" && !scoped) return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
      const native = parts.length === 2 && Boolean(extractEnvironmentIdFromRouteHint(raw.split(/[?#]/, 1)[0]));
      const routeEnv = scoped || native ? decodeURIComponent(parts[scoped ? 1 : 0] || "") : "";
      const routeParts = scoped ? parts.slice(2) : parts;
      const isDraft = routeParts[0]?.toLowerCase() === "draft";
      const draftId = isDraft && routeParts[1] ? decodeURIComponent(routeParts[1]) : "";
      const isLauncher = Boolean(raw) && (!parts.length || /^new$/i.test(firstPart) && parts.length === 1);
      const threadId = isDraft || isLauncher ? "" : scoped || native ? decodeURIComponent(parts.at(-1) || "") : parts.length === 1 && typeof extractLastThreadIdFromHint === "function" ? extractLastThreadIdFromHint(raw) || "" : "";
      const explicitDraft = scoped && isDraft;
      let needsOwner = Boolean(routeEnv || isDraft || isLauncher || threadId);
      environmentId = routeEnv || (isDraft || isLauncher ? null : "");
      const header = document.querySelector?.("header[data-chat-header]");
      const rootEl = getHudReactRoot();
      if (!rootEl) return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
      const fk = Object.keys(rootEl).find((k) => k.startsWith("__reactContainer") || k.startsWith("__reactFiber"));
      if (!fk) return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
      let entry = rootEl[fk];
      const ancestors = new Set();
      while (entry?.return && !entry.stateNode?.current && ancestors.size < 400 && !ancestors.has(entry)) {
        ancestors.add(entry);
        entry = entry.return;
      }
      if (entry?.return && !entry.stateNode?.current) {
        return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
      }
      const rootFiber = entry?.stateNode?.current || entry?.current || entry;
      const stack = [
        { fiber: rootFiber, underOwner: false, inheritedEnv: "" }
      ];
      const catalogByEnv = new Map();
      const catalogRankByEnv = new Map();
      const catalogState = {
        owner: null,
        ownerRank: Number.POSITIVE_INFINITY
      };
      const recordCatalog = (raw2, rank, envKey) => {
        const catalog = sanitizeProviderCatalog(raw2);
        if (!catalog.length) return false;
        if (envKey !== null) {
          const prevRank = catalogRankByEnv.get(envKey);
          if (prevRank === void 0 || rank < prevRank) {
            catalogByEnv.set(envKey, catalog);
            catalogRankByEnv.set(envKey, rank);
          }
        } else if (!catalogState.owner || rank < catalogState.ownerRank) {
          catalogState.owner = catalog;
          catalogState.ownerRank = rank;
        }
        return true;
      };
      const collectCatalog = (fiberNode, props, envKey) => {
        if (Array.isArray(props.providers) && recordCatalog(props.providers, 0, envKey)) return;
        if (Array.isArray(props.instanceEntries) && recordCatalog(props.instanceEntries, 1, envKey)) return;
        if (Array.isArray(props.providerEntries) && recordCatalog(props.providerEntries, 2, envKey)) return;
        if (envKey === null) return;
        if (typeof props.providerInstanceId !== "string" || !Array.isArray(props.sources)) return;
        let hook = fiberNode.memoizedState;
        const seenHooks = new Set();
        for (let i = 0; i < 24 && hook && typeof hook === "object" && !seenHooks.has(hook); i++) {
          seenHooks.add(hook);
          if (Array.isArray(hook.memoizedState) && recordCatalog(hook.memoizedState, 3, envKey)) return;
          hook = hook.next;
        }
      };
      const seen = new Set();
      while (stack.length && seen.size < 2e4) {
        const frame = stack.pop();
        if (!frame) break;
        const f = frame.fiber;
        if (!f || seen.has(f)) continue;
        seen.add(f);
        const p = f.memoizedProps;
        if (f.sibling) stack.push({ fiber: f.sibling, underOwner: frame.underOwner, inheritedEnv: frame.inheritedEnv });
        if (p?.popout?.threadRef || p?.["data-side-chat-pane"] != null) continue;
        let nextUnderOwner = frame.underOwner;
        let nextInheritedEnv = frame.inheritedEnv;
        if (p) {
          const scopeMatches = threadId ? p.isServerThread === true && p.threadId === threadId : draftId ? p.draftId === draftId : explicitDraft || isLauncher ? p.isServerThread === false : !isDraft;
          const pAnchor = p.anchor;
          const ownerMatches = (!routeEnv || p.environmentId === routeEnv) && scopeMatches && (!header || !pAnchor || pAnchor.current === header);
          const foreignScope = routeEnv && p.environmentId && p.environmentId !== routeEnv || p.threadId && (threadId || p.embedded) && p.threadId !== threadId || draftId && p.draftId && p.draftId !== draftId;
          if ((p.embedded || typeof p.isServerThread === "boolean") && foreignScope) continue;
          const isOwnerNode = Boolean(ownerMatches && typeof p.isServerThread === "boolean");
          if (!usage && isOwnerNode) {
            environmentId = routeEnv || (typeof p.environmentId === "string" ? p.environmentId : "");
            needsOwner = false;
          }
          const pUsage = p.usage;
          if (!usage && ownerMatches && pUsage && !needsOwner && (Array.isArray(pUsage.providers) || Array.isArray(pUsage.sources) || Array.isArray(pUsage.usageLimitSources))) {
            usage = pUsage;
          }
          const matchesSelection = ownerMatches || p.isServerThread === void 0 && !foreignScope;
          const pCtxWin = p.contextWindow;
          if (!contextWindow && matchesSelection && typeof pCtxWin?.usedTokens === "number") {
            contextWindow = pCtxWin;
          }
          const pModelSel = p.modelSelection;
          if (!selectedModel && matchesSelection && typeof p.selectedModel === "string") {
            selectedModel = p.selectedModel;
            selectedProvider = (typeof p.selectedProvider === "string" ? p.selectedProvider : null) || selectedProvider;
          } else if (!selectedModel && matchesSelection && typeof pModelSel?.model === "string") {
            selectedModel = pModelSel.model;
            selectedProvider = (typeof pModelSel.instanceId === "string" ? pModelSel.instanceId : typeof pModelSel.provider === "string" ? pModelSel.provider : null) || selectedProvider;
          }
          const propEnv = typeof p.environmentId === "string" && p.environmentId.trim() ? p.environmentId : "";
          const inOwner = frame.underOwner || isOwnerNode;
          const activeEnv = routeEnv || environmentId || "";
          if (propEnv) {
            if (!routeEnv || propEnv === routeEnv) collectCatalog(f, p, propEnv);
          } else if (inOwner && (!frame.inheritedEnv || !activeEnv || frame.inheritedEnv === activeEnv)) {
            collectCatalog(f, p, null);
          }
          nextUnderOwner = inOwner;
          nextInheritedEnv = propEnv || frame.inheritedEnv;
        }
        const hasInlineProviders = Array.isArray(usage?.providers) && usage.providers.length > 0;
        const resolvedEnv = environmentId || routeEnv || "";
        const hasMatchingCatalog = Boolean(resolvedEnv && catalogByEnv.has(resolvedEnv)) || Boolean(catalogState.owner);
        if (usage && selectedModel && (contextWindow || usage.contextWindow) && (hasInlineProviders || hasMatchingCatalog)) break;
        if (f.child) stack.push({ fiber: f.child, underOwner: nextUnderOwner, inheritedEnv: nextInheritedEnv });
      }
      if (needsOwner) {
        selectedModel = null;
        selectedProvider = null;
        contextWindow = null;
      } else if (!(Array.isArray(usage?.providers) && usage.providers.length > 0)) {
        const resolvedEnv = environmentId || routeEnv || "";
        const catalog = resolvedEnv ? catalogByEnv.get(resolvedEnv) || catalogState.owner : catalogState.owner;
        if (catalog && catalog.length) {
          usage = usage ? { ...usage, providers: catalog } : { providers: catalog };
        }
      }
      if (environmentId === null && draftId && typeof getRouteHint === "function") {
        const promotedEnv = /^\/_t3_env_\/([^/]+)\/[^/]+$/.exec(getRouteHint())?.[1];
        if (promotedEnv) environmentId = decodeURIComponent(promotedEnv);
      }
      selectedModel ||= typeof usage?.model === "string" ? usage.model : null;
      selectedProvider ||= typeof usage?.providerInstanceId === "string" ? usage.providerInstanceId : null;
    } catch {
    } finally {
      if (typeof refreshStats === "function") {
        refreshStats._observeSelection?.({ usage, contextWindow, selectedModel, selectedProvider, environmentId });
      }
    }
    return { usage, contextWindow, selectedModel, selectedProvider, environmentId };
  }
  function formatResetShort(isoStr) {
    if (!isoStr) return "";
    const ms = Date.parse(isoStr) - Date.now();
    if (!Number.isFinite(ms) || ms <= 0) return "";
    const mins = Math.round(ms / 6e4);
    if (mins < 60) return `${mins}m`;
    const hrs = Math.floor(mins / 60);
    if (hrs < 48) {
      const remM = mins % 60;
      return remM > 0 && hrs < 12 ? `${hrs}h${remM}m` : `${hrs}h`;
    }
    return `${(ms / 864e5).toFixed(1)}d`;
  }
  function contextColor(_pct) {
    return "var(--hud-fg)";
  }
  function isValidHudCacheRate(rate) {
    return typeof rate === "number" && Number.isFinite(rate) && rate >= 0 && rate <= 1;
  }
  function resolveHudCacheDisplay(stats) {
    if (!stats?.ok || stats.nonThreadRoute === "new") return { kind: "unknown", rate: null };
    const prevTurnRate = stats.cache?.prevTurnRate;
    if (prevTurnRate != null) return isValidHudCacheRate(prevTurnRate) ? { kind: "prevTurn", rate: prevTurnRate } : { kind: "unknown", rate: null };
    const turnRate = stats.cache?.turnRate;
    if (turnRate != null) return isValidHudCacheRate(turnRate) ? { kind: "turn", rate: turnRate } : { kind: "unknown", rate: null };
    const sessionRate = stats.cache?.withSubagentsSessionRate ?? stats.cache?.sessionRate ?? stats.cache?.mainSessionRate;
    if (sessionRate != null) return isValidHudCacheRate(sessionRate) ? { kind: "session", rate: sessionRate } : { kind: "unknown", rate: null };
    return { kind: "unknown", rate: null };
  }
  function refreshHudStatsPopover(popoverElement, mode, activeElement, renderStats) {
    if (mode !== "stats" || !popoverElement?.classList?.contains("visible")) return false;
    if (typeof renderStats !== "function") return false;
    const selector = activeElement?.tagName === "A" ? "a" : "button";
    const controls = activeElement && popoverElement.contains?.(activeElement) ? Array.from(popoverElement.querySelectorAll?.(selector) || []) : [];
    const focusIndex = activeElement ? controls.indexOf(activeElement) : -1;
    const scrollTop = popoverElement.scrollTop;
    renderStats();
    popoverElement.scrollTop = scrollTop;
    if (focusIndex >= 0) {
      const nextControl = popoverElement.querySelectorAll?.(selector)?.[focusIndex];
      try {
        nextControl?.focus?.({ preventScroll: true });
      } catch {
        try {
          nextControl?.focus?.();
        } catch {
        }
      }
    }
    return true;
  }
  function cacheColor(_rate) {
    return "var(--hud-fg)";
  }

  // src/renderer/quota-compute.ts
  const quotaBurnSamples = new Map();
  var QUOTA_BURN_WINDOW_MS = 60 * 60 * 1e3;
  var QUOTA_BURN_MIN_SPAN_MS = 5 * 60 * 1e3;
  function recordQuotaBurnEstimate(sampleKey, usedPercent, nowMs = Date.now()) {
    if (!sampleKey || typeof usedPercent !== "number" || !Number.isFinite(usedPercent)) return { burnShort: null, justReset: false };
    const clamped = Math.max(0, Math.min(100, usedPercent));
    let list = quotaBurnSamples.get(sampleKey);
    if (!Array.isArray(list)) {
      list = [];
      quotaBurnSamples.set(sampleKey, list);
    }
    const prev = list.length ? list[list.length - 1] : null;
    let justReset = false;
    if (prev && prev.usedPercent - clamped >= 40) {
      justReset = true;
      list.length = 0;
    }
    if (!prev || nowMs - prev.ts >= 3e4 || Math.abs(clamped - prev.usedPercent) >= 0.5) {
      list.push({ ts: nowMs, usedPercent: clamped });
    }
    const cutoff = nowMs - QUOTA_BURN_WINDOW_MS;
    while (list.length > 1 && list[0].ts < cutoff) list.shift();
    if (list.length > 24) list.splice(0, list.length - 24);
    if (list.length < 2) return { burnShort: null, justReset };
    const first = list[0];
    const last = list[list.length - 1];
    const spanMs = last.ts - first.ts;
    const deltaUsed = last.usedPercent - first.usedPercent;
    if (spanMs < QUOTA_BURN_MIN_SPAN_MS || deltaUsed < 0.5) return { burnShort: null, justReset };
    const remaining = Math.max(0, 100 - clamped);
    if (remaining <= 0) return { burnShort: "0m", justReset };
    const ratePerHour = deltaUsed / (spanMs / 36e5);
    if (!Number.isFinite(ratePerHour) || ratePerHour <= 0) return { burnShort: null, justReset };
    const hoursLeft = remaining / ratePerHour;
    let burnShort = null;
    if (hoursLeft < 0.25) burnShort = "<15m";
    else if (hoursLeft < 1) burnShort = `~${Math.max(15, Math.round(hoursLeft * 60))}m`;
    else if (hoursLeft < 48) burnShort = `~${hoursLeft.toFixed(1)}h`;
    else if (hoursLeft < 24 * 14) burnShort = `~${(hoursLeft / 24).toFixed(1)}d`;
    return { burnShort, justReset };
  }
  function selectHudFiveHourWindow(windows) {
    return windows.find((w) => {
      if (w.windowDurationMins != null) return w.windowDurationMins === 300;
      return /(?:^|[^\d])(?:5\s*[-_ ]?\s*(?:h|hours?|小时)|five\s*[-_ ]?\s*hours?)(?:$|[^a-z])/i.test(`${w.kind || ""} ${w.id || ""} ${w.label || ""}`);
    }) || null;
  }
  function isMonthlyWindow(w) {
    if (!w) return false;
    const kind = String(w.kind || "").trim().toLowerCase();
    if (kind === "monthly") return true;
    if (kind === "fivehour" || kind === "five_hour" || kind === "5h" || kind === "daily" || kind === "weekly" || kind === "session") {
      return false;
    }
    if (typeof w.windowDurationMins === "number" && Number.isFinite(w.windowDurationMins) && w.windowDurationMins > 0) {
      return w.windowDurationMins >= 28 * 1440;
    }
    return /monthly|month|月/i.test(`${w.id || ""} ${w.label || ""}`);
  }
  function parseQuotaResetMs(raw) {
    if (typeof raw === "number") {
      if (!Number.isFinite(raw) || raw <= 0) return null;
      return raw < 1e12 ? raw * 1e3 : raw;
    }
    if (typeof raw === "string" && raw.trim()) {
      const parsed = Date.parse(raw.trim());
      return Number.isFinite(parsed) ? parsed : null;
    }
    return null;
  }
  function quotaWindowDurationMins(w) {
    const reported = w.windowDurationMins;
    if (typeof reported === "number" && Number.isFinite(reported) && reported > 0) return reported;
    if (isMonthlyWindow(w)) return 43200;
    const kind = String(w.kind || "").toLowerCase();
    if (kind === "weekly" || /weekly|周/i.test(`${w.id || ""} ${w.label || ""}`)) return 10080;
    if (kind === "daily") return 1440;
    return 300;
  }
  function resolveQuotaRingIdsForProvider(rawProvider, rawModel, providerQuotas) {
    const quotas = Array.isArray(providerQuotas) ? providerQuotas : [];
    if (!quotas.length) return [];
    const providerRaw = String(rawProvider || "").trim().toLowerCase();
    const modelRaw = String(rawModel || "").trim().toLowerCase();
    const findId = (pred) => {
      const hit = quotas.find(pred);
      return hit ? hit.instanceId : null;
    };
    const fields = (q) => `${q.instanceId || ""} ${q.providerInstanceId || ""} ${q.driver || ""} ${q.logoKey || ""}`.toLowerCase();
    if (/(?:^|\/)opencode-go(?:\/|$)/.test(modelRaw) || modelRaw.startsWith("opencode-go")) {
      const hit = findId((q) => String(q.instanceId || "").toLowerCase() === "opencode-go") || findId((q) => fields(q).includes("opencode-go")) || findId((q) => fields(q).includes("opencode"));
      if (hit) return [hit];
    }
    if (modelRaw.startsWith("muse/") || /(?:^|\/)muse(?:\/|$)/.test(modelRaw)) {
      const hit = findId((q) => String(q.instanceId || "").toLowerCase() === "muse") || findId((q) => fields(q).split(/[\s:_-]+/).includes("muse"));
      if (hit) return [hit];
    }
    const isThirdPartyModel = /opus|sonnet|haiku|claude|gpt|o1\b|o3\b|o4\b/i.test(modelRaw);
    const isGeminiModel = /gemini/i.test(modelRaw);
    const isAgyProvider = providerRaw === "antigravity" || providerRaw.startsWith("antigravity");
    if (isAgyProvider || !providerRaw && (isThirdPartyModel || isGeminiModel)) {
      const geminiRing = findId((q) => String(q.instanceId || "").toLowerCase().endsWith(":gemini"));
      const claudeRing = findId((q) => String(q.instanceId || "").toLowerCase().endsWith(":claude"));
      const baseRing = findId(
        (q) => String(q.providerInstanceId || "").toLowerCase() === "antigravity" && !String(q.instanceId || "").toLowerCase().includes(":")
      );
      const manualRing = findId((q) => String(q.instanceId || "").toLowerCase() === "antigravity:manual");
      if (isThirdPartyModel) {
        if (claudeRing) return [claudeRing];
        if (baseRing && quotas.find((q) => q.instanceId === baseRing)?.driver === "antigravity-claude") return [baseRing];
        if (manualRing && !geminiRing && !claudeRing) return [manualRing];
        return [];
      }
      if (isGeminiModel) {
        if (geminiRing) return [geminiRing];
        if (baseRing) return [baseRing];
        if (manualRing) return [manualRing];
        return [];
      }
      if (isAgyProvider) {
        if (baseRing) return [baseRing];
        if (manualRing && !geminiRing && !claudeRing) return [manualRing];
        const fallback = geminiRing || claudeRing || manualRing;
        return fallback ? [fallback] : [];
      }
    }
    if (providerRaw) {
      const exact = findId((q) => String(q.instanceId || "").toLowerCase() === providerRaw) || findId((q) => String(q.providerInstanceId || "").toLowerCase() === providerRaw) || findId((q) => String(q.driver || "").toLowerCase() === providerRaw) || findId((q) => String(q.logoKey || "").toLowerCase() === providerRaw);
      if (exact) return [exact];
      const normalized = providerRaw.replace(/^acpregistry[_:-]?/, "");
      if (normalized !== providerRaw) {
        const hit = findId((q) => fields(q).includes(normalized)) || findId((q) => fields(q).includes(providerRaw));
        if (hit) return [hit];
      }
      if (providerRaw.includes("devin")) {
        const hit = findId((q) => fields(q).includes("devin"));
        if (hit) return [hit];
      }
      if (providerRaw.includes("opencode-go")) {
        const hit = findId((q) => String(q.instanceId || "").toLowerCase() === "opencode-go") || findId((q) => fields(q).includes("opencode-go")) || findId((q) => fields(q).includes("opencode"));
        if (hit) return [hit];
      }
      if (providerRaw.includes("opencode")) {
        const hit = findId((q) => fields(q).includes("opencode"));
        if (hit) return [hit];
      }
      if (providerRaw === "openai") {
        const hit = findId((q) => fields(q).includes("codex") || fields(q).includes("openai"));
        if (hit) return [hit];
      }
      if (providerRaw === "claudeagent" || providerRaw === "claude") {
        const hit = findId((q) => String(q.instanceId || "").toLowerCase() === "claudeagent") || findId((q) => String(q.instanceId || "").toLowerCase() === "claude") || findId((q) => String(q.driver || "").toLowerCase() === providerRaw);
        if (hit) return [hit];
      }
      if (providerRaw.includes("muse")) {
        const hit = findId((q) => fields(q).includes("muse"));
        if (hit) return [hit];
      }
      if (providerRaw.includes("codex")) {
        const hit = findId((q) => fields(q).includes("codex"));
        if (hit) return [hit];
      }
    }
    if (/(?:^|\/)codex(?:\/|$)/.test(modelRaw) || modelRaw.startsWith("codex")) {
      const hit = findId((q) => fields(q).includes("codex"));
      if (hit) return [hit];
    }
    if (modelRaw.includes("devin")) {
      const hit = findId((q) => fields(q).includes("devin"));
      if (hit) return [hit];
    }
    return [];
  }
  function readRunningFiberProviders(targetEnvironmentId) {
    const out = [];
    const expectedEnv = targetEnvironmentId?.trim().toLowerCase();
    if (!expectedEnv) return out;
    try {
      const rootOf = () => {
        try {
          const getter = globalThis["getHudReactRoot"];
          if (typeof getter === "function") {
            const root2 = getter();
            if (root2 && typeof root2 === "object") return root2;
          }
        } catch {
        }
        const doc = globalThis["document"];
        if (!doc) return null;
        const byId = typeof doc.getElementById === "function" ? doc.getElementById("root") : null;
        if (byId && typeof byId === "object") return byId;
        const bySel = typeof doc.querySelector === "function" ? doc.querySelector("#root") : null;
        return bySel && typeof bySel === "object" ? bySel : null;
      };
      const rootEl = rootOf();
      if (!rootEl) return out;
      const keys = Object.keys(rootEl);
      const fk = keys.find((k) => k.startsWith("__reactContainer")) || keys.find((k) => k.startsWith("__reactFiber"));
      if (!fk) return out;
      let entry = rootEl[fk];
      const ancestors = new Set();
      while (entry?.["return"] && !entry["stateNode"]?.["current"] && ancestors.size < 400 && !ancestors.has(entry)) {
        ancestors.add(entry);
        entry = entry["return"];
      }
      if (entry?.["return"] && !entry["stateNode"]?.["current"]) {
        return out;
      }
      const committedRoot = entry?.["stateNode"]?.["current"] || entry?.["current"] || entry;
      const isRecord = (v) => Boolean(v) && typeof v === "object";
      const statusIsRunning = (v) => typeof v === "string" && ["running", "starting", "in_progress", "in-progress"].includes(v.trim().toLowerCase());
      const strOf = (...vals) => {
        for (const v of vals) {
          if (typeof v === "string" && v.trim()) return v.trim();
        }
        return "";
      };
      const isCompleteThread = (o) => {
        const hasId = typeof o["id"] === "string" && o["id"].trim() !== "";
        const hasEnv = typeof o["environmentId"] === "string" && o["environmentId"].trim() !== "";
        const hasRunObj = isRecord(o["runtime"]) || isRecord(o["latestRun"]);
        return hasId && hasEnv && hasRunObj;
      };
      const inspectThread = (o) => {
        if (!isCompleteThread(o)) return;
        if (o["deletedAt"] || o["archivedAt"] || o["deleted"] === true || o["archived"] === true) return;
        const threadEnv = String(o["environmentId"] || "").trim().toLowerCase();
        if (threadEnv !== expectedEnv) return;
        const runtime = isRecord(o["runtime"]) ? o["runtime"] : null;
        const latestRun = isRecord(o["latestRun"]) ? o["latestRun"] : null;
        const running = o["remoteWorking"] === true || statusIsRunning(runtime?.["status"]) || statusIsRunning(latestRun?.["status"]) || statusIsRunning(o["runStatus"]);
        if (!running) return;
        const modelSelection = isRecord(o["modelSelection"]) ? o["modelSelection"] : null;
        const provider = strOf(
          modelSelection?.provider,
          modelSelection?.instanceId,
          o.providerInstanceId,
          modelSelection?.providerInstanceId,
          o.provider,
          o.driver,
          modelSelection?.driver
        );
        const model = strOf(modelSelection?.model, o.model);
        if (!provider && !model) return;
        if (!out.some((t2) => t2.provider === provider && t2.model === model)) out.push({ provider, model });
      };
      const inspectContainer = (value) => {
        if (Array.isArray(value)) {
          for (const item of value) {
            if (isRecord(item)) inspectThread(item);
          }
          return;
        }
        if (isRecord(value)) inspectThread(value);
      };
      const seen = new Set();
      const stack = committedRoot ? [committedRoot] : [];
      let visited = 0;
      while (stack.length && visited < 2500) {
        const node = stack.pop();
        if (!isRecord(node)) continue;
        if (seen.has(node)) continue;
        seen.add(node);
        visited++;
        if (node["sibling"]) stack.push(node["sibling"]);
        const props = isRecord(node["memoizedProps"]) ? node["memoizedProps"] : null;
        if (props) {
          const popout = isRecord(props["popout"]) ? props["popout"] : null;
          if (popout?.["threadRef"] || props["data-side-chat-pane"] != null) continue;
          inspectThread(props);
          try {
            for (const v of Object.values(props)) inspectContainer(v);
          } catch {
          }
        }
        let hook = node["memoizedState"];
        const seenHooks = new Set();
        for (let i = 0; i < 24 && isRecord(hook) && !seenHooks.has(hook); i++) {
          seenHooks.add(hook);
          const ms = hook["memoizedState"];
          inspectContainer(ms);
          if (isRecord(ms)) {
            try {
              for (const v of Object.values(ms)) inspectContainer(v);
            } catch {
            }
          }
          hook = hook["next"];
        }
        if (node["child"]) stack.push(node["child"]);
      }
    } catch {
      return [];
    }
    return out;
  }
  function collectRunningQuotaRingIds(stats, activeProviderRaw, activeModelRaw, providerQuotas, targetEnvironmentId) {
    const ids = new Set();
    const addFor = (provider, model) => {
      for (const id of resolveQuotaRingIdsForProvider(provider, model, providerQuotas)) ids.add(id);
    };
    const st = stats || null;
    const taskRuntime = st && typeof st["taskRuntime"] === "object" && st["taskRuntime"] !== null ? st["taskRuntime"] : null;
    const hasMainRunningFlag = typeof taskRuntime?.["mainRunning"] === "boolean";
    const mainRunning = hasMainRunningFlag ? taskRuntime["mainRunning"] === true : Boolean(st?.["isRunning"] === true || taskRuntime?.["isRunning"] === true);
    const subs = Array.isArray(st?.["subagents"]) ? st["subagents"] : [];
    if (mainRunning) {
      addFor(activeProviderRaw, activeModelRaw);
      const statsProvider = typeof st?.["provider"] === "string" ? st["provider"] : "";
      const statsModel = typeof st?.["model"] === "string" ? st["model"] : "";
      if (statsProvider || statsModel) addFor(statsProvider || activeProviderRaw, statsModel || activeModelRaw);
    }
    for (const s of subs) {
      if (!s || typeof s !== "object") continue;
      const status = typeof s["status"] === "string" ? s["status"].trim().toLowerCase() : "";
      const completedAt = s["completedAt"] ?? s["completed_at"];
      const hasCompleted = completedAt != null && String(completedAt).trim() !== "";
      const running = s["isRunning"] === true || ["running", "starting", "in_progress", "in-progress", "pending"].includes(status) && !hasCompleted;
      if (!running) continue;
      const modelSelection = s["modelSelection"] && typeof s["modelSelection"] === "object" ? s["modelSelection"] : null;
      const provider = strField(s, ["driver", "provider", "providerInstanceId", "instanceId"]) || strField(modelSelection, ["provider", "instanceId", "providerInstanceId", "driver"]);
      const model = strField(s, ["model", "modelId", "selectedModel"]) || strField(modelSelection, ["model"]);
      if (provider || model) addFor(provider, model);
    }
    function strField(o, keys) {
      if (!o) return "";
      for (const k of keys) {
        const v = o[k];
        if (typeof v === "string" && v.trim()) return v.trim();
      }
      return "";
    }
    for (const t2 of readRunningFiberProviders(targetEnvironmentId)) addFor(t2.provider, t2.model);
    return [...ids];
  }
  function mergeUsageLimitProviders(providers, sources, externalProviders = [], now = Date.now()) {
    const providerKey = (provider) => String(provider?.instanceId || provider?.providerInstanceId || provider?.driver || "").toLowerCase();
    const driverKey = (provider) => String(provider?.driver || "").toLowerCase();
    const timestamp = (value) => value == null ? null : toEpochMs(value);
    const agyPool = (text) => /claude|gpt|3p/i.test(text) ? "Claude" : /gemini/i.test(text) ? "Gemini" : "";
    const windowKey = (win, pool) => {
      const duration = win.windowDurationMins;
      let id = String(win.id || win.label || win.kind || "").trim().toLowerCase();
      if (pool) id = id.replace(/^(?:gemini|gem|claude|gpt|3p)[\s_-]+/, "");
      id = id.replace(/[\s_-]+/g, "");
      if (/^(?:wk|week|weekly)$/.test(id)) id = "weekly";
      if (/^(?:mo|month|monthly)$/.test(id) || String(win.kind || "").trim().toLowerCase() === "monthly") id = "monthly";
      if (/^(?:5h|5hour|fivehour)$/.test(id) || id === "session" && duration === 300) id = "5h";
      const standardDuration = id === "5h" ? 300 : id === "weekly" || win.kind === "weekly" ? 10080 : id === "monthly" ? 43200 : null;
      return JSON.stringify([pool, id, duration === standardDuration ? null : duration ?? null]);
    };
    const byInstance = new Map();
    const add = (provider, accountPool = "") => {
      const key = providerKey(provider);
      if (!key) return;
      const windows = Array.isArray(provider.usageLimits?.windows) ? provider.usageLimits.windows.filter((win) => Number.isFinite(win?.usedPercent) && win.usedPercent >= 0 && win.usedPercent <= 100) : [];
      const checkedAt = timestamp(provider.usageLimits?.checkedAt ?? provider.checkedAt) ?? 0;
      const entry = byInstance.get(key) || { checkedAt: 0, windows: new Map() };
      if (!entry.provider || windows.length && (!entry.windows.size || checkedAt > entry.checkedAt)) {
        const instanceId = provider.instanceId || provider.providerInstanceId || entry.provider?.instanceId || provider.driver;
        entry.provider = { ...entry.provider, ...provider, instanceId };
        entry.checkedAt = checkedAt;
      }
      byInstance.set(key, entry);
      const isAgy = driverKey(entry.provider) === "antigravity";
      for (const win of windows) {
        const windowPool = isAgy ? agyPool(`${win.id || ""} ${win.label || ""}`) : "";
        const pool = windowPool || accountPool;
        const id = windowKey(win, pool || (isAgy ? "Gemini" : ""));
        const previous = entry.windows.get(id);
        const sampleTime = timestamp(win.checkedAt) ?? checkedAt;
        if (previous && sampleTime <= previous.checkedAt) continue;
        let sample = win;
        if (!windowPool && accountPool) {
          sample = { ...sample, label: `${accountPool} · ${win.label || win.id || win.kind || "Quota"}` };
        }
        const priorDuration = previous?.window.windowDurationMins;
        if (sample.windowDurationMins == null && priorDuration != null) {
          sample = { ...sample, windowDurationMins: priorDuration };
        }
        entry.windows.set(id, { window: sample, checkedAt: sampleTime });
      }
    };
    for (const provider of providers) add(provider);
    const addAccount = (account, usageLimits, source) => {
      if (!Array.isArray(usageLimits?.windows) || !usageLimits.windows.length) return;
      const instanceId = account.providerInstanceId || account.instanceId;
      const driver = driverKey(account);
      const existing = byInstance.get(String(instanceId || account.id || "").toLowerCase())?.provider || (!instanceId && driver ? [...byInstance.values()].find((entry) => driverKey(entry.provider) === driver)?.provider : null);
      const resolvedDriver = String(existing?.driver || account.driver || instanceId || "");
      const accountPool = resolvedDriver.toLowerCase() === "antigravity" ? agyPool(String(account.label || "")) || agyPool(String(account.id || "")) : "";
      add(
        {
          instanceId: String(instanceId || existing?.instanceId || driver || account.id || ""),
          driver: resolvedDriver,
          displayName: existing?.displayName || (typeof account.displayName === "string" ? account.displayName : void 0) || (accountPool ? void 0 : typeof account.label === "string" ? account.label : void 0),
          usageLimits: {
            ...usageLimits,
            windows: usageLimits.windows,
            checkedAt: usageLimits.checkedAt ?? account.checkedAt ?? source.checkedAt
          }
        },
        accountPool
      );
    };
    for (const rawSource of sources) {
      const source = rawSource && typeof rawSource === "object" ? rawSource : null;
      if (!source) continue;
      if (source.kind === "http" && Array.isArray(source.quotaAccounts)) {
        for (const account of source.quotaAccounts) {
          if (account) addAccount(account, { windows: account.windows }, source);
        }
      }
      if (Array.isArray(source.accounts)) {
        for (const account of source.accounts) {
          if (account) addAccount(account, account.usageLimits, source);
        }
      }
    }
    for (const provider of externalProviders) {
      const key = providerKey(provider);
      const isMuse = driverKey(provider) === "muse" || key === "muse";
      if (!isMuse) {
        if (!key || [...byInstance].some(([id, entry]) => entry.windows.size && (id === key || key.includes("devin") && id.includes("devin")))) {
          continue;
        }
        add(provider);
        continue;
      }
      if (!key) continue;
      const isSessionLike = (w) => {
        const kindLow = String(w.kind || "").trim().toLowerCase();
        const labelId = String(w.label || w.id || "");
        return !isMonthlyWindow(w) && kindLow !== "weekly" && kindLow !== "daily" && w.windowDurationMins !== 1440 && !/weekly|周|daily|日额度/i.test(labelId);
      };
      const extWindows = (Array.isArray(provider.usageLimits?.windows) ? provider.usageLimits.windows : []).filter(
        (win) => Number.isFinite(win?.usedPercent) && win.usedPercent >= 0 && win.usedPercent <= 100
      );
      if (!extWindows.length) continue;
      const extCheckedAt = timestamp(provider.usageLimits?.checkedAt ?? provider.checkedAt) ?? 0;
      const existingEntry = byInstance.get(key) || [...byInstance.values()].find((entry) => driverKey(entry.provider) === "muse") || null;
      if (!existingEntry || !existingEntry.windows.size) {
        add(provider);
        continue;
      }
      let changed = false;
      for (const extWin of extWindows) {
        const extSampleTime = timestamp(extWin.checkedAt) ?? extCheckedAt;
        let match;
        let sessionMatches = [];
        if (isSessionLike(extWin)) {
          sessionMatches = [...existingEntry.windows.entries()].filter(([, sample]) => isSessionLike(sample.window)).sort((a, b) => {
            if (b[1].checkedAt !== a[1].checkedAt) return b[1].checkedAt - a[1].checkedAt;
            return (b[1].window.windowDurationMins != null ? 1 : 0) - (a[1].window.windowDurationMins != null ? 1 : 0);
          });
          match = sessionMatches[0];
        } else {
          const targetKey = windowKey(extWin, "");
          const prevSample2 = existingEntry.windows.get(targetKey);
          if (prevSample2) match = [targetKey, prevSample2];
        }
        if (!match) {
          existingEntry.windows.set(windowKey(extWin, ""), { window: extWin, checkedAt: extSampleTime });
          changed = true;
          continue;
        }
        const [prevKey, prevSample] = match;
        const prevResetMs = parseQuotaResetMs(prevSample.window.resetsAt);
        const extResetMs = parseQuotaResetMs(extWin.resetsAt);
        const prevExpiredAndExtFresh = prevResetMs != null && prevResetMs < now - 6e4 && extResetMs != null && extResetMs > now;
        const isFresher = extSampleTime > prevSample.checkedAt || prevExpiredAndExtFresh;
        if (!isFresher) continue;
        const nativeDuration = prevSample.window.windowDurationMins != null ? prevSample.window.windowDurationMins : sessionMatches.find(([, sample]) => sample.window.windowDurationMins != null)?.[1].window.windowDurationMins;
        const mergedWin = nativeDuration != null ? { ...extWin, windowDurationMins: nativeDuration } : extWin;
        const nextKey = windowKey(mergedWin, "");
        if (sessionMatches.length) {
          for (const [k] of sessionMatches) existingEntry.windows.delete(k);
        }
        if (prevKey !== nextKey) existingEntry.windows.delete(prevKey);
        existingEntry.windows.set(nextKey, { window: mergedWin, checkedAt: Math.max(extSampleTime, prevSample.checkedAt) });
        changed = true;
      }
      if (changed && existingEntry.provider) {
        if (extCheckedAt > existingEntry.checkedAt) existingEntry.checkedAt = extCheckedAt;
        const prevCheckedAt = existingEntry.provider.usageLimits?.checkedAt;
        existingEntry.provider = {
          ...existingEntry.provider,
          planName: existingEntry.provider.planName || provider.planName,
          usageLimits: {
            ...existingEntry.provider.usageLimits,
            checkedAt: timestamp(prevCheckedAt) != null && timestamp(prevCheckedAt) >= extCheckedAt ? prevCheckedAt : extCheckedAt || prevCheckedAt,
            windows: existingEntry.provider.usageLimits.windows
          }
        };
      }
    }
    return [...byInstance.values()].filter((entry) => Boolean(entry.provider) && entry.windows.size > 0).map(({ provider, windows }) => ({
      ...provider,
      usageLimits: { ...provider.usageLimits, windows: [...windows.values()].map((sample) => sample.window) }
    }));
  }
  var hudQuotaSnapshots = new Map();
  var HUD_QUOTA_SNAPSHOT_TTL_MS = 30 * 6e4;
  function hudUsageSources(usage) {
    if (Array.isArray(usage?.sources) && usage.sources.length) return usage.sources;
    return Array.isArray(usage?.usageLimitSources) ? usage.usageLimitSources : [];
  }
  function readHudQuotaProviders(usage, environmentId, localEnvironmentId, externalProviders, now = Date.now(), remoteExternalProviders = []) {
    if (environmentId === null) return [];
    const providers = Array.isArray(usage?.providers) ? usage.providers : [];
    const sources = hudUsageSources(usage);
    if (environmentId === void 0) return mergeUsageLimitProviders(providers, sources, externalProviders);
    const local = !environmentId || typeof localEnvironmentId === "string" && localEnvironmentId.length > 0 && environmentId.toLowerCase() === localEnvironmentId.toLowerCase();
    const key = environmentId || localEnvironmentId || "";
    for (const [id, snapshot] of hudQuotaSnapshots) {
      if (now - snapshot.observedAt >= HUD_QUOTA_SNAPSHOT_TTL_MS) hudQuotaSnapshots.delete(id);
    }
    const unscoped = hudQuotaSnapshots.get("");
    if (localEnvironmentId && unscoped) {
      const scoped = hudQuotaSnapshots.get(localEnvironmentId);
      if (!scoped || unscoped.observedAt > scoped.observedAt) hudQuotaSnapshots.set(localEnvironmentId, unscoped);
      hudQuotaSnapshots.delete("");
    }
    const merged = mergeUsageLimitProviders(providers, sources);
    if (merged.length) hudQuotaSnapshots.set(key, { observedAt: now, providers: merged });
    const current = merged.length ? merged : hudQuotaSnapshots.get(key)?.providers || [];
    if (!local) {
      if (!Array.isArray(remoteExternalProviders) || !remoteExternalProviders.length) return current;
      const nativeHasAgy = current.some(
        (p) => String(p?.driver || "").toLowerCase() === "antigravity" && Array.isArray(p?.usageLimits?.windows) && p.usageLimits.windows.length > 0
      );
      const eligibleRemote = nativeHasAgy ? remoteExternalProviders.filter((p) => String(p?.driver || "").toLowerCase() !== "antigravity") : remoteExternalProviders;
      return eligibleRemote.length ? mergeUsageLimitProviders(current, [], eligibleRemote) : current;
    }
    if (!Array.isArray(externalProviders) || !externalProviders.length) return current;
    const eligible = environmentId ? externalProviders : externalProviders.filter((provider) => String(provider?.driver || "").toLowerCase() !== "antigravity");
    return mergeUsageLimitProviders(current, [], eligible, now);
  }
  function computeQuotaAndContext(stats) {
    const { usage: live, contextWindow: liveCtx, selectedModel, selectedProvider, environmentId } = readLiveT3State();
    const rawLiveContext = live?.contextWindow ?? liveCtx ?? null;
    const activeProviderRaw = (selectedProvider || live?.providerInstanceId || stats?.provider || "").toLowerCase();
    const rawLiveCtxDrv = String(rawLiveContext?.driver || "").toLowerCase();
    const rawLiveCtxInst = String(rawLiveContext?.providerInstanceId || rawLiveContext?.provider || "").toLowerCase();
    const liveCtxProvider = (rawLiveCtxDrv === "acpregistry" && rawLiveCtxInst.startsWith("acpregistry_") ? rawLiveCtxInst : "") || rawLiveCtxDrv || rawLiveCtxInst || (live?.contextWindow ? String(live?.providerInstanceId || live?.provider || "").toLowerCase() : "") || "";
    const liveCtxMatches = !activeProviderRaw || rawLiveCtxInst === activeProviderRaw || (liveCtxProvider ? liveCtxProvider === activeProviderRaw || liveCtxProvider === "acpregistry" && activeProviderRaw.startsWith("acpregistry_") || activeProviderRaw === "acpregistry" && liveCtxProvider.startsWith("acpregistry_") : !selectedProvider);
    const liveContext = rawLiveContext && liveCtxMatches ? rawLiveContext : null;
    const activeModelRaw = (selectedModel || stats?.model || "").toLowerCase();
    const dedupeLiveAgy = (usedTokens, displayRate) => {
      const rate = Number(displayRate);
      if (activeProviderRaw === "antigravity" && Number.isFinite(rate)) {
        if (rate > 0.01) return Math.round(usedTokens / (1 + Math.min(1, rate)));
      }
      return usedTokens;
    };
    let ctxUsed;
    let ctxMax;
    let ctxMaxSource = null;
    let ctxPct;
    const validLive = liveContext && Number.isSafeInteger(liveContext.usedTokens) && liveContext.usedTokens >= 0 ? liveContext : null;
    if (!stats || !stats.ok) {
      if (!stats?.nonThreadRoute && stats?.tokens?.contextUsed == null && !stats?.tokens?.contextCleared && validLive) {
        ctxUsed = dedupeLiveAgy(validLive.usedTokens, stats?.cache?.displayRate);
        ctxMax = stats?.tokens?.contextMax ?? validLive.maxTokens ?? null;
        ctxMaxSource = stats?.tokens?.contextMaxSource || (validLive.maxTokens && validLive.maxTokens > 0 ? "reported" : null);
        ctxPct = ctxUsed != null && ctxMax != null && ctxMax > 0 ? Math.max(0, Math.min(100, ctxUsed / ctxMax * 100)) : null;
      } else {
        ctxUsed = 0;
        ctxMax = stats?.tokens?.contextMax ?? null;
        ctxMaxSource = stats?.tokens?.contextMaxSource || null;
        ctxPct = 0;
      }
    } else {
      const tokens = stats.tokens;
      const liveStamp = validLive?.updatedAt != null ? toEpochMs(validLive.updatedAt) : null;
      const missing = tokens?.contextUsed == null && !tokens?.contextCleared;
      const fresher = live?.contextWindow && liveStamp != null && Number.isFinite(liveStamp) && liveStamp > (tokens?.contextUpdatedMs ?? -Infinity) && (!tokens?.contextCleared || tokens.contextUpdatedMs != null);
      const useLive = validLive && (missing || fresher);
      ctxUsed = useLive ? dedupeLiveAgy(validLive.usedTokens, stats.cache?.displayRate) : tokens?.contextUsed ?? null;
      const liveMax = useLive && validLive.maxTokens && validLive.maxTokens > 0 ? validLive.maxTokens : null;
      ctxMax = liveMax ?? tokens?.contextMax ?? liveContext?.maxTokens ?? null;
      ctxMaxSource = liveMax != null ? "reported" : tokens?.contextMaxSource || (liveContext?.maxTokens && liveContext.maxTokens > 0 ? "reported" : null);
      ctxPct = ctxUsed != null && ctxMax != null && ctxMax > 0 ? Math.max(0, Math.min(100, ctxUsed / ctxMax * 100)) : null;
    }
    const extProviders = typeof externalQuotaProviders !== "undefined" && Array.isArray(externalQuotaProviders) ? externalQuotaProviders : [];
    const localEnvironmentId = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId : "";
    const remoteExtProviders = typeof getValidRemoteExternalQuotas === "function" ? getValidRemoteExternalQuotas(environmentId) : [];
    const mergedProviders = typeof readHudQuotaProviders === "function" ? readHudQuotaProviders(live, environmentId, localEnvironmentId, extProviders, Date.now(), remoteExtProviders) : [];
    const isLocalForManualAgy = environmentId === void 0 ? true : Boolean(
      typeof environmentId === "string" && environmentId.length > 0 && localEnvironmentId && environmentId.toLowerCase() === localEnvironmentId.toLowerCase()
    );
    const isAgyWithWindows = (p) => String(p?.driver || "").toLowerCase() === "antigravity" && Array.isArray(p?.usageLimits?.windows) && p.usageLimits.windows.length > 0;
    let nativeHasAgy = false;
    if (typeof mergeUsageLimitProviders === "function") {
      const nativeDirect = mergeUsageLimitProviders(
        Array.isArray(live?.providers) ? live.providers : [],
        typeof hudUsageSources === "function" ? hudUsageSources(live) : []
      );
      if (nativeDirect.some(isAgyWithWindows)) {
        nativeHasAgy = true;
      } else if (environmentId !== void 0 && environmentId !== null && typeof hudQuotaSnapshots !== "undefined") {
        const snapKey = environmentId || localEnvironmentId || "";
        const cachedNative = hudQuotaSnapshots.get(snapKey)?.providers;
        if (Array.isArray(cachedNative) && cachedNative.some(isAgyWithWindows)) {
          nativeHasAgy = true;
        }
      }
    }
    const manualState = typeof agyManualState === "object" && agyManualState ? agyManualState : { canProbe: false, cooldownUntil: null, latched: false, probing: false, lastError: null };
    const shouldShowManualPlaceholder = Boolean(
      isLocalForManualAgy && !nativeHasAgy && manualState.canProbe === true && !mergedProviders.some(isAgyWithWindows)
    );
    if (!mergedProviders.length && !shouldShowManualPlaceholder) {
      return {
        primaryMonthly: null,
        primaryWeekly: null,
        primaryFiveHour: null,
        providerQuotas: [],
        runningQuotaRingIds: [],
        currentWindows: [],
        otherWindows: [],
        ctxUsed,
        ctxMax,
        ctxMaxSource: ctxMaxSource || "unknown",
        ctxPct,
        activeModelRaw,
        activeProviderRaw
      };
    }
    const activeProv = mergedProviders.find((p) => p.instanceId?.toLowerCase() === activeProviderRaw && p.usageLimits?.windows?.length) || mergedProviders.find((p) => p.driver?.toLowerCase() === activeProviderRaw && p.usageLimits?.windows?.length) || null;
    const isWeeklyQuotaWindow = (w) => {
      if (!w || isMonthlyWindow(w)) return false;
      const kind = String(w.kind || "").trim().toLowerCase();
      if (kind === "weekly") return true;
      if (kind === "fivehour" || kind === "five_hour" || kind === "5h" || kind === "daily" || kind === "session") {
        return false;
      }
      if (typeof w.windowDurationMins === "number" && Number.isFinite(w.windowDurationMins) && w.windowDurationMins > 0) {
        return w.windowDurationMins >= 7 * 1440;
      }
      return /(?:^|[\s_-])(?:weekly|week)(?:$|[\s_-])|每周|周额度|周限额|(?:^|[\s·(（])周(?!期)/i.test(
        `${w.id || ""} ${w.label || ""}`
      );
    };
    const toWinItem = (w, prefix = "", burnScope = "") => {
      if (!w || typeof w.usedPercent !== "number" || !Number.isFinite(w.usedPercent) || w.usedPercent < 0 || w.usedPercent > 100) return null;
      const rem = Math.round(100 - w.usedPercent);
      const resetsAtMs = parseQuotaResetMs(w.resetsAt);
      const durationMins = quotaWindowDurationMins(w);
      let remainingTimePct = null;
      let paceRatio = null;
      let tone = rem >= 50 ? "ok" : rem >= 20 ? "mid" : "err";
      const nowMs = Date.now();
      const hasFreshResetTime = resetsAtMs != null && resetsAtMs > nowMs - 6e4;
      if (resetsAtMs != null && hasFreshResetTime && Number.isFinite(durationMins) && durationMins > 0) {
        const rawTimePct = Math.max(0, Math.min(100, (resetsAtMs - nowMs) / (durationMins * 6e4) * 100));
        remainingTimePct = Math.round(rawTimePct);
        paceRatio = rawTimePct > 0 ? Math.round(rem / rawTimePct * 100) / 100 : 0;
        const allowPlenty = isMonthlyWindow(w) || isWeeklyQuotaWindow(w);
        if (rem <= 0) {
          tone = "err";
        } else if (rawTimePct <= 0.5) {
          tone = allowPlenty ? "plenty" : "ok";
        } else {
          const ratio = rem / rawTimePct;
          tone = ratio >= 1.5 ? allowPlenty ? "plenty" : "ok" : ratio >= 0.85 ? "ok" : ratio >= 0.5 ? "mid" : "err";
        }
      }
      const reset = formatResetShort(w.resetsAt);
      const rawLbl = String(w.label || w.id || "Quota").replace(" (shared)", "");
      const burnInfo = typeof recordQuotaBurnEstimate === "function" && burnScope ? recordQuotaBurnEstimate(`${burnScope}:${w.id || ""}:${rawLbl}`, w.usedPercent) : { burnShort: null, justReset: false };
      return {
        id: String(w.id || ""),
        kind: w.kind,
        windowDurationMins: w.windowDurationMins,
        label: prefix ? `${prefix} · ${rawLbl}` : rawLbl,
        remainingPct: rem,
        tone,
        resetsAtMs,
        remainingTimePct,
        paceRatio,
        reset,
        burnShort: burnInfo.burnShort,
        justReset: burnInfo.justReset
      };
    };
    const quotaEnvironment = environmentId || localEnvironmentId;
    const activeScopeKey = activeProv ? `${quotaEnvironment}:${String(activeProv.instanceId || activeProv.driver || "active").toLowerCase()}` : "";
    const currentWindows = (activeProv?.usageLimits?.windows || []).map((w) => toWinItem(w, "", activeScopeKey)).filter((w) => Boolean(w));
    const isWeeklyWindow = (w) => isWeeklyQuotaWindow(w);
    const isAgyClaudeWindow = (w) => /claude|gpt|3p/i.test(String(w.label || "")) || /claude|gpt|3p/i.test(String(w.id || ""));
    const isAgyGeminiWindow = (w) => /gemini/i.test(String(w.label || "")) || /gemini/i.test(String(w.id || ""));
    const isThirdPartyModel = /opus|sonnet|haiku|claude|gpt|o1\b|o3\b|o4\b/i.test(activeModelRaw);
    let primaryMonthly = null;
    const monthlyCandidates = currentWindows.filter(isMonthlyWindow);
    if (monthlyCandidates.length === 1) {
      primaryMonthly = monthlyCandidates[0] || null;
    } else if (monthlyCandidates.length > 1) {
      primaryMonthly = (isThirdPartyModel ? monthlyCandidates.find(isAgyClaudeWindow) || monthlyCandidates.find(isAgyGeminiWindow) : monthlyCandidates.find(isAgyGeminiWindow) || monthlyCandidates.find(isAgyClaudeWindow)) || monthlyCandidates[0] || null;
    }
    let primaryWeekly = null;
    const weeklyCandidates = currentWindows.filter(isWeeklyWindow);
    if (weeklyCandidates.length === 1) {
      primaryWeekly = weeklyCandidates[0] || null;
    } else if (weeklyCandidates.length > 1) {
      if (isThirdPartyModel) {
        primaryWeekly = weeklyCandidates.find(isAgyClaudeWindow) || weeklyCandidates[0] || null;
      } else {
        primaryWeekly = weeklyCandidates.find(isAgyGeminiWindow) || weeklyCandidates[0] || null;
      }
    }
    const otherWindows = [];
    const providerQuotas = [];
    let activeQuotaRingId = "";
    const provDisplayName = {
      muse: "Muse",
      codex: "Codex",
      openai: "Codex",
      antigravity: "AGY",
      claudeagent: "Claude",
      claude: "Claude",
      opencode: "OpenCode",
      "opencode-go": "OpenCode Go",
      devin: "Devin",
      acpregistry_devin: "Devin"
    };
    const resolveLogoKey = (instanceId, driver) => {
      const idLow = String(instanceId || "").toLowerCase();
      const drvLow = String(driver || "").toLowerCase();
      if (idLow.includes("opencode") || drvLow.includes("opencode")) return "opencode";
      if (idLow.includes("devin") || drvLow.includes("devin")) return "devin";
      return drvLow || idLow;
    };
    const resolveDisplayName = (instanceId, driver) => {
      const idLow = String(instanceId || "").toLowerCase();
      const drvLow = String(driver || "").toLowerCase();
      if (provDisplayName[idLow]) return provDisplayName[idLow];
      if (idLow.includes("opencode-go") || idLow.includes("opencode_go")) return "OpenCode Go";
      if (idLow.includes("opencode") || drvLow === "opencode") return "OpenCode";
      if (idLow.includes("devin") || drvLow.includes("devin")) return "Devin";
      return provDisplayName[drvLow] || instanceId || "Provider";
    };
    for (const p of mergedProviders) {
      if (!p.usageLimits?.windows?.length) continue;
      const instanceId = String(p.instanceId || p.driver || "");
      const driver = String(p.driver || p.instanceId || "").toLowerCase();
      const pName = typeof p.displayName === "string" && p.displayName.trim() ? p.displayName.trim() : resolveDisplayName(instanceId, driver);
      const logoKey = resolveLogoKey(instanceId, driver);
      const scopeKey = `${quotaEnvironment}:${instanceId.toLowerCase() || driver}`;
      const windows = p === activeProv ? currentWindows : p.usageLimits.windows.map((w) => toWinItem(w, "", scopeKey)).filter((w) => Boolean(w));
      if (driver === "antigravity") {
        const claudePool = windows.filter(isAgyClaudeWindow);
        const geminiPool = windows.filter((w) => isAgyGeminiWindow(w) || !isAgyClaudeWindow(w));
        const gemMonthly = geminiPool.find(isMonthlyWindow) || null;
        const gemWeekly = geminiPool.find(isWeeklyWindow) || null;
        const gemFive = selectHudFiveHourWindow(geminiPool.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w)));
        const claudeMonthly = claudePool.find(isMonthlyWindow) || null;
        const claudeWeekly = claudePool.find(isWeeklyWindow) || null;
        const claudeFive = selectHudFiveHourWindow(claudePool.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w)));
        const agyManualEligible = Boolean(isLocalForManualAgy && !nativeHasAgy);
        const agyCheckedAt = p.usageLimits?.checkedAt ?? p.checkedAt ?? null;
        const agyManualMeta = agyManualEligible ? {
          manualProbeEligible: true,
          checkedAt: agyCheckedAt,
          cooldownUntil: manualState.cooldownUntil ?? null,
          probing: Boolean(manualState.probing),
          manualError: manualState.lastError || null
        } : { manualProbeEligible: false };
        if (gemMonthly || gemWeekly || gemFive) {
          providerQuotas.push({
            instanceId: claudePool.length ? `${instanceId}:gemini` : instanceId,
            providerInstanceId: instanceId,
            driver: "antigravity",
            logoKey: "antigravity",
            name: claudePool.length ? `${pName} · Gemini` : pName,
            monthly: gemMonthly,
            weekly: gemWeekly,
            fiveHour: gemFive,
            ...agyManualMeta
          });
        }
        if (claudeMonthly || claudeWeekly || claudeFive) {
          providerQuotas.push({
            instanceId: `${instanceId}:claude`,
            providerInstanceId: instanceId,
            driver: "antigravity-claude",
            logoKey: "antigravity-claude",
            name: `${pName} · Claude`,
            monthly: claudeMonthly,
            weekly: claudeWeekly,
            fiveHour: claudeFive,
            ...agyManualMeta
          });
        }
        if (p === activeProv) {
          const activeRings = providerQuotas.filter((quota) => quota.providerInstanceId === instanceId);
          activeQuotaRingId = (isThirdPartyModel ? activeRings.at(-1) : activeRings[0])?.instanceId || "";
        }
      } else {
        let monthly = p === activeProv ? primaryMonthly : windows.find(isMonthlyWindow) || null;
        let weekly = p === activeProv ? primaryWeekly : windows.find(isWeeklyWindow) || null;
        let fiveHour = selectHudFiveHourWindow(windows.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w)));
        if (!fiveHour && logoKey === "devin") {
          fiveHour = windows.find(
            (w) => !isMonthlyWindow(w) && !isWeeklyWindow(w) && (String(w.kind || "").toLowerCase() === "daily" || w.windowDurationMins === 1440)
          ) || null;
        }
        if (!monthly && !weekly && !fiveHour && windows.length) {
          const isExplicitBudgetWindow = (w) => ["monthly", "daily", "credits", "acu"].includes(String(w.kind || "").toLowerCase()) || /monthly|month|daily|acu|credit|月/i.test(`${w.id || ""} ${w.label || ""}`);
          const budgetWindows = windows.filter(isExplicitBudgetWindow).filter((w) => !isMonthlyWindow(w)).sort((a, b) => (Number(b.windowDurationMins) || 0) - (Number(a.windowDurationMins) || 0));
          weekly = budgetWindows[0] || null;
          fiveHour = budgetWindows[1] || null;
        }
        if (monthly || weekly || fiveHour) {
          providerQuotas.push({ instanceId, driver, logoKey, name: pName, monthly, weekly, fiveHour });
          if (p === activeProv) activeQuotaRingId = instanceId;
        }
      }
      if (p !== activeProv) {
        for (const w of p.usageLimits.windows) {
          const item = toWinItem(w, pName, scopeKey);
          if (item) otherWindows.push(item);
        }
      }
    }
    const hasAgyRing = providerQuotas.some((q) => q.driver === "antigravity" || q.driver === "antigravity-claude");
    if (!hasAgyRing && isLocalForManualAgy && !nativeHasAgy && manualState.canProbe === true) {
      providerQuotas.push({
        instanceId: "antigravity:manual",
        providerInstanceId: "antigravity",
        driver: "antigravity",
        logoKey: "antigravity",
        name: "AGY",
        monthly: null,
        weekly: null,
        fiveHour: null,
        manualPlaceholder: true,
        manualProbeEligible: true,
        checkedAt: null,
        cooldownUntil: manualState.cooldownUntil ?? null,
        probing: Boolean(manualState.probing),
        manualError: manualState.lastError || null
      });
      if (!activeQuotaRingId && activeProviderRaw === "antigravity") {
        activeQuotaRingId = "antigravity:manual";
      }
    }
    const runningQuotaRingIds = collectRunningQuotaRingIds(
      stats,
      activeProviderRaw,
      activeModelRaw,
      providerQuotas,
      environmentId === null ? null : quotaEnvironment
    );
    return {
      primaryMonthly,
      primaryWeekly,
      primaryFiveHour: selectHudFiveHourWindow(currentWindows.filter((w) => !isMonthlyWindow(w) && !isWeeklyWindow(w))),
      providerQuotas,
      activeQuotaRingId,
      runningQuotaRingIds,
      currentWindows,
      otherWindows,
      ctxUsed,
      ctxMax,
      ctxMaxSource: ctxMaxSource || "unknown",
      ctxPct,
      activeModelRaw,
      activeProviderRaw
    };
  }
  function renderQuotaRowsHtml(items) {
    return items.map((q) => {
      const metaParts = [];
      if (q.justReset) metaParts.push(hudLang === "zh" ? "已重置" : "reset");
      else if (q.burnShort) metaParts.push(`${hudLang === "zh" ? "约" : ""}${q.burnShort}`);
      if (q.reset) metaParts.push(q.reset);
      const rstTxt = metaParts.length ? ` <span style="color:var(--hud-muted);font-weight:400;font-size:10px">(${escapeHtml(metaParts.join(" · "))})</span>` : "";
      return `
          <div class="t3-quota-row">
            <span class="t3-quota-lbl" title="${escapeHtml(q.label)}">${escapeHtml(q.label)}</span>
            <div class="t3-quota-track"><div class="t3-quota-fill ${q.tone}" style="width:${q.remainingPct}%"></div></div>
            <span class="t3-quota-val ${q.tone}">${q.remainingPct}%${rstTxt}</span>
          </div>
        `;
    }).join("");
  }
  function formatContextPair(used, max) {
    if (hudLang === "en") {
      const u = formatCompactTokens(used);
      const m = formatCompactTokens(max);
      return `${u} / ${m}`;
    }
    return `${formatWanTokens(used)} / ${formatWanTokens(max)}`;
  }

  // src/renderer/update-popover.ts
  function updateLangSwitchButtons() {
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
  function applyLangToDom() {
    if (cacheLblEl) cacheLblEl.textContent = t("cache");
    if (subCacheLblEl) subCacheLblEl.textContent = t("cache");
    if (subPaneThreadId) {
      subPaneLastBarSig = "";
      subPaneLastPlanPillSig = "";
      subPaneLastPlanBoardSig = "";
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
    const pairs = [
      [refresh, "refreshGraph"],
      [close, "close"],
      [cclose, "collapse"]
    ];
    for (const [button, key] of pairs) {
      if (button) {
        button.title = t(key);
        button.setAttribute("aria-label", t(key));
      }
    }
    updateLangSwitchButtons();
  }
  function renderContextRingPopover() {
    const qInfo = computeQuotaAndContext(latestStats);
    const s = latestStats && latestStats.ok ? latestStats : null;
    const usedTxt = qInfo.ctxUsed != null ? formatContextPair(qInfo.ctxUsed, qInfo.ctxMax) : "0";
    const pctNum = qInfo.ctxPct != null ? qInfo.ctxPct : 0;
    const pctTxt = qInfo.ctxPct != null ? `${qInfo.ctxPct.toFixed(1)}%` : "0.0%";
    const sourceMap = {
      reported: "contextSourceReported",
      "local-catalog": "contextSourceLocalCatalog",
      estimated: "contextSourceEstimated",
      unknown: "contextSourceUnknown"
    };
    const contextSourceKey = sourceMap[qInfo.ctxMaxSource] || "contextSourceUnknown";
    const contextCapacityText = qInfo.ctxMax != null ? `${formatCompactTokens(qInfo.ctxMax)} · ${t(contextSourceKey)}` : `-- · ${t("contextSourceUnknown")}`;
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
  function resolveModelAvgSpeed(stats, activeModelRaw) {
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
  function syncHudUpdateFooter() {
    const check = popover.querySelector('[data-t3-hud-update="check"]');
    if (!check) return;
    const apply = popover.querySelector('[data-t3-hud-update="apply"]');
    const status = popover.querySelector("[data-t3-hud-update-status]");
    const releases = popover.querySelector("[data-t3-hud-update-release]");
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
  function hudUpdateResult(result, expectedVersion, recovering) {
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
        if ((recoverable || result.status === "available") && typeof result.availableVersion === "string" && /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/.test(result.availableVersion)) {
          return {
            message: recoverable ? "hudUpdateInterrupted" : "hudUpdateAvailable",
            availableVersion: result.availableVersion,
            recoverable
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
  function emitHudUpdateState(detail) {
    if (typeof window.dispatchEvent !== "function" || typeof CustomEvent !== "function") return;
    try {
      window.dispatchEvent(new CustomEvent("t3-hud-update-state", { detail: { source: "renderer", ...detail } }));
    } catch {
    }
  }
  function onExternalHudUpdateState(event) {
    if (disposed) return;
    const detail = event?.detail;
    if (!detail || typeof detail !== "object" || detail.source === "renderer") return;
    if (detail.busy) {
      const recovering = detail.busyKind === "recover";
      const applying = detail.busyKind === "apply" || recovering;
      hudUpdateState = {
        busy: true,
        availableVersion: typeof detail.availableVersion === "string" ? detail.availableVersion || void 0 : void 0,
        recoverable: recovering,
        message: applying ? recovering ? "hudUpdateRecovering" : "hudUpdateApplying" : "hudUpdateChecking"
      };
      syncHudUpdateFooter();
      return;
    }
    const status = detail.status;
    const semverOk = typeof detail.availableVersion === "string" && /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/.test(detail.availableVersion);
    if (status === "current") hudUpdateState = { message: "hudUpdateCurrent" };
    else if (status === "unsupported") hudUpdateState = { message: "hudUpdateUnsupported" };
    else if (status === "available" && semverOk) {
      hudUpdateState = { message: "hudUpdateAvailable", availableVersion: detail.availableVersion, recoverable: false };
    } else if (status === "recoverable" && semverOk) {
      hudUpdateState = { message: "hudUpdateInterrupted", availableVersion: detail.availableVersion, recoverable: true };
    } else if (status === "staged" && semverOk) {
      hudUpdateState = { message: "hudUpdateStaged", stagedVersion: detail.availableVersion };
    } else if (status === "updated") {
      hudUpdateState = { message: "hudUpdateDone", installedVersion: typeof detail.currentVersion === "string" ? detail.currentVersion : "" };
    } else if (status === "recovered") {
      hudUpdateState = { message: "hudUpdateRecovered" };
    } else if (status === "error") {
      switch (detail.errorCode) {
        case "UPDATE_BUSY":
          hudUpdateState = { message: "hudUpdateBusy" };
          break;
        case "UPDATE_CHANGED":
          hudUpdateState = { message: "hudUpdateChanged" };
          break;
        case "UPDATE_INVALID":
          hudUpdateState = { message: "hudUpdateInvalid" };
          break;
        case "HUD_UNAVAILABLE":
        case "UPDATE_UNAVAILABLE":
          hudUpdateState = { message: "hudUpdateUnavailable" };
          break;
        default:
          hudUpdateState = { message: detail.failedAction === "apply" ? "hudUpdateFailed" : "hudUpdateCheckFailed" };
          break;
      }
    } else {
      return;
    }
    syncHudUpdateFooter();
  }
  async function onHudUpdateClick(event) {
    const target = event.target;
    const button = target?.closest?.("[data-t3-hud-update]");
    if (!button || currentPopoverMode !== "stats" || !popover.classList.contains("visible")) return;
    event.stopPropagation();
    if (hudUpdateState.busy) return;
    const apply = button.getAttribute("data-t3-hud-update") === "apply";
    const expectedVersion = apply ? hudUpdateState.availableVersion : null;
    if (apply && !expectedVersion) return;
    const recovering = Boolean(apply && hudUpdateState.recoverable);
    const applyMessage = recovering ? "hudUpdateRecovering" : "hudUpdateApplying";
    hudUpdateState = {
      busy: true,
      availableVersion: expectedVersion,
      recoverable: recovering,
      message: apply ? applyMessage : "hudUpdateChecking"
    };
    syncHudUpdateFooter();
    emitHudUpdateState({
      busy: true,
      busyKind: apply ? recovering ? "recover" : "apply" : "check",
      availableVersion: expectedVersion || "",
      currentVersion: window.__t3HudReleaseVersion || ""
    });
    const action = apply ? "hub:update:apply" : "hub:update:check";
    let next;
    let rawResult = null;
    try {
      rawResult = await window.__t3HubRpc?.(action, apply ? { expectedVersion } : {});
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
      hudUpdateState = next;
      syncHudUpdateFooter();
    }
    emitHudUpdateState({
      busy: false,
      busyKind: "",
      status: broadcastStatus,
      currentVersion: rawResult?.currentVersion || next.installedVersion || window.__t3HudReleaseVersion || "",
      availableVersion: next.stagedVersion || next.availableVersion || (broadcastStatus === "unsupported" && typeof rawResult?.availableVersion === "string" ? rawResult.availableVersion : ""),
      releaseUrl: typeof rawResult?.releaseUrl === "string" ? rawResult.releaseUrl : "",
      errorCode: rawResult?.ok === false && typeof rawResult.code === "string" ? rawResult.code : "",
      failedAction: broadcastStatus === "error" ? apply ? "apply" : "check" : ""
    });
  }
  function renderStatsPopover() {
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
    const allQuotasHtml = qInfo.currentWindows.length || qInfo.otherWindows.length ? `
          ${qInfo.currentWindows.length ? `<div class="t3-pop-sec-hdr"><span>${escapeHtml(t("currentEngineQuota"))}</span><span>${escapeHtml(t("resetIn"))}</span></div>
                 ${renderQuotaRowsHtml(qInfo.currentWindows)}` : ""}
          ${qInfo.otherWindows.length ? `<div class="t3-pop-sec-hdr"><span>${escapeHtml(t("otherEngineQuota"))}</span><span>${escapeHtml(t("remaining"))}</span></div>
                 ${renderQuotaRowsHtml(qInfo.otherWindows)}` : ""}
        ` : "";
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
    const ctxLine = qInfo.ctxUsed != null ? `${formatContextPair(qInfo.ctxUsed, qInfo.ctxMax)}${qInfo.ctxPct != null ? ` (${qInfo.ctxPct.toFixed(1)}%)` : ""}` : "--";
    const cacheText = (rate) => isValidHudCacheRate(rate) ? `${(rate * 100).toFixed(1)}%` : "--";
    const cacheView = resolveHudCacheDisplay(s);
    const turnCacheRateValid = isValidHudCacheRate(s.cache?.turnRate);
    const turnCache = turnCacheRateValid ? cacheText(s.cache.turnRate) : "--";
    const turnCacheNote = turnCacheRateValid ? "" : `<div style="margin-top:2px;font-size:10px;color:var(--hud-muted)">${escapeHtml(t(cacheView.kind === "session" ? "turnCacheUnavailableNote" : "cacheUnknownTitle"))}</div>`;
    const lastCallCache = cacheText(s.cache.lastCallRate);
    const mainSessionCache = cacheText(s.cache.mainSessionRate);
    const inclusiveSessionCache = cacheText(s.cache.withSubagentsSessionRate ?? s.cache.sessionRate);
    const avgSpeed = resolveModelAvgSpeed(s, qInfo.activeModelRaw);
    const speedColor = (value) => value != null && value >= 150 ? "var(--hud-cyan)" : "var(--hud-fg)";
    const formatSpeed = (value) => value != null ? `${value.toFixed(1)} tok/s` : "--";
    const liveSpeedValue = liveStreamTps != null ? liveStreamTps : Number.isFinite(Number(s.speed.currentTurnEstimateTps)) && Number(s.speed.currentTurnEstimateTps) > 0 ? Number(s.speed.currentTurnEstimateTps) : null;
    const liveSpeedLine = liveSpeedValue != null ? `<div class="t3-pop-row"><span>${escapeHtml(t("streamSpeed"))}</span><span style="color:var(--hud-blue)">≈${formatSpeed(liveSpeedValue)}</span></div>` : "";
    const e2eLine = s.speed.e2eTokPerSec != null ? `<div class="t3-pop-row"><span>${escapeHtml(t("e2eSpeed"))}</span><span>${s.speed.e2eTokPerSec.toFixed(1)} tok/s</span></div>` : "";
    const subTokLine = s.cost.subagentCount > 0 && s.tokens.subagentTokens > 0 ? `<div class="t3-pop-row"><span>${escapeHtml(t("mainSubPrefix"))} (${escapeHtml(s.cost.subagentCount)})</span><span>${formatCompactTokens(s.tokens.mainTotal)} / +${formatCompactTokens(s.tokens.subagentTokens)}</span></div>` : "";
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
      ${s.cost.subagentCount > 0 ? `<div class="t3-pop-row"><span>${escapeHtml(t("subagents"))} (${escapeHtml(s.cost.subagentCount)})</span><span style="color:var(--hud-violet)">+${formatUsd(s.cost.subagentUsd)}</span></div>
             <div class="t3-pop-row"><span>${escapeHtml(t("totalCost"))}</span><span style="font-weight:700">${formatUsd(s.cost.withSubagentsUsd)}</span></div>` : ""}
      ${allQuotasHtml}
      ${versionHtml}
    `;
    syncHudUpdateFooter();
  }

  // src/renderer/quota-popover.ts
  function renderQuotaRingCardHtml(provider) {
    if (!provider) {
      return `<div class="t3-qcard-hdr"><span class="t3-qcard-title">${escapeHtml(hudLang === "zh" ? "引擎额度" : "Provider Quota")}</span></div><div style="color:var(--hud-muted);font-size:11px">${escapeHtml(hudLang === "zh" ? "暂无额度数据" : "No quota data yet")}</div>`;
    }
    const nowMs = Date.now();
    const isProbing = provider.probing === true;
    const cooldownUntil = typeof provider.cooldownUntil === "number" && Number.isFinite(provider.cooldownUntil) ? provider.cooldownUntil : null;
    const cooldownRemainingMs = cooldownUntil != null ? cooldownUntil - nowMs : 0;
    const isCoolingDown = !isProbing && cooldownRemainingMs > 0;
    const cooldownMins = isCoolingDown ? Math.max(1, Math.ceil(cooldownRemainingMs / 6e4)) : 0;
    const probeDisabled = isProbing || isCoolingDown;
    const renderManualErrorHtml = (err) => {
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
      const hintText = hudLang === "zh" ? "已关闭后台自动轮询，点击下方按钮手动调用一次官方 /usage 查询当前额度" : "Background polling is off. Click below to run one official /usage check for current quota.";
      const btnText = isProbing ? hudLang === "zh" ? "查询中…" : "Checking…" : isCoolingDown ? hudLang === "zh" ? `${cooldownMins} 分钟后可刷` : `Retry in ${cooldownMins}m` : hudLang === "zh" ? "手动查询额度" : "Check Quota";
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
    const title = isDualClaude ? "Antigravity · Claude / 3P" : isAgyGemini ? "Antigravity · Gemini" : provider.name || provider.instanceId || "Quota";
    const isWindowExhausted = (q) => Boolean(q && Number.isFinite(q.remainingPct) && Math.round(q.remainingPct) <= 0);
    const monthlyExhausted = isWindowExhausted(provider.monthly);
    const weeklyExhausted = isWindowExhausted(provider.weekly);
    const visibleWeekly = monthlyExhausted ? null : provider.weekly;
    const visibleFiveHour = monthlyExhausted || weeklyExhausted ? null : provider.fiveHour;
    const visibleRingCount = (provider.monthly ? 1 : 0) + (visibleWeekly ? 1 : 0) + (visibleFiveHour ? 1 : 0);
    const isTripleRing = visibleRingCount === 3;
    const badge = isTripleRing ? hudLang === "zh" ? "三环额度" : "Triple Ring" : isDualClaude ? hudLang === "zh" ? "双标独立池" : "Dual Pool" : isAgyGemini ? hudLang === "zh" ? "Gemini 独立池" : "Gemini Pool" : visibleRingCount === 2 ? hudLang === "zh" ? "双环额度" : "Dual Ring" : hudLang === "zh" ? "额度" : "Quota";
    const monthlyLabelFor = () => hudLang === "zh" ? "月额度（外圈）" : "Monthly (outer)";
    const outerLabelFor = (q) => {
      const raw = String(q.label || "").trim();
      if (!raw || q.kind === "weekly" || /weekly|周/i.test(raw)) {
        return hudLang === "zh" ? "周额度（外圈）" : "Weekly (outer)";
      }
      return hudLang === "zh" ? `${raw}（外圈）` : `${raw} (outer)`;
    };
    const weeklyLabelFor = (q) => {
      if (provider.monthly && visibleFiveHour) {
        return hudLang === "zh" ? "周额度（中圈）" : "Weekly (middle)";
      }
      if (provider.monthly) {
        return hudLang === "zh" ? "周额度（内圈）" : "Weekly (inner)";
      }
      return outerLabelFor(q);
    };
    const innerLabelFor = (q) => {
      const hasOuter = Boolean(provider.monthly || visibleWeekly);
      const posZh = hasOuter ? "（内圈）" : "";
      const posEn = hasOuter ? " (inner)" : "";
      if (String(q.kind || "").toLowerCase() === "daily" || Number(q.windowDurationMins) === 1440) {
        return hudLang === "zh" ? `日额度${posZh}` : `Daily${posEn}`;
      }
      if (provider.driver === "muse" || q.kind !== "fiveHour" && !/5\s*[-_ ]?\s*h|five\s*[-_ ]?\s*hour/i.test(String(q.label || ""))) {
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
    const formatManualAge = (ts) => {
      let ms = null;
      if (typeof ts === "number" && Number.isFinite(ts)) ms = ts;
      else if (typeof ts === "string" && ts.trim()) {
        const parsed = Date.parse(ts);
        if (Number.isFinite(parsed)) ms = parsed;
      }
      if (ms == null) return "";
      const diffMs = Math.max(0, nowMs - ms);
      const mins = Math.floor(diffMs / 6e4);
      if (mins < 1) return hudLang === "zh" ? "刚刚" : "just now";
      if (mins < 60) return hudLang === "zh" ? `${mins} 分钟前` : `${mins}m ago`;
      const hrs = Math.floor(mins / 60);
      if (hrs < 24) return hudLang === "zh" ? `${hrs} 小时前` : `${hrs}h ago`;
      const days = Math.floor(hrs / 24);
      return hudLang === "zh" ? `${days} 天前` : `${days}d ago`;
    };
    const renderWin = (q, label) => {
      const pct = Math.max(0, Math.min(100, Math.round(Number(q.remainingPct) || 0)));
      const tone = q.tone === "err" ? "err" : q.tone === "mid" ? "mid" : q.tone === "plenty" ? "plenty" : "ok";
      let leftMeta = "";
      if (q.justReset) {
        leftMeta = hudLang === "zh" ? "已重置" : "Just reset";
      } else if (q.burnShort) {
        const dur = String(q.burnShort).replace(/^~/, "");
        leftMeta = hudLang === "zh" ? tone === "err" ? `偏快 · 约 ${dur} 触顶` : `约 ${dur} 用完` : tone === "err" ? `Fast · ~${dur} to cap` : `~${dur} left`;
      }
      const rightMeta = q.reset ? hudLang === "zh" ? `${q.reset} 重置` : `Resets in ${q.reset}` : "";
      const metaRow = leftMeta || rightMeta ? `<div class="t3-qcard-meta"><span>${escapeHtml(leftMeta)}</span><span>${escapeHtml(rightMeta)}</span></div>` : "";
      const timePct = typeof q.remainingTimePct === "number" && Number.isFinite(q.remainingTimePct) ? Math.max(0, Math.min(100, Math.round(q.remainingTimePct))) : null;
      const paceTip = timePct != null ? hudLang === "zh" ? `剩余时间 ${timePct}% · 进度条超过刻度线代表额度充裕` : `Time remaining ${timePct}% · bar past tick means quota is ahead` : "";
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
    const sections = [];
    if (provider.monthly) {
      sections.push(renderWin(provider.monthly, monthlyLabelFor()));
    }
    if (visibleWeekly) {
      sections.push(renderWin(visibleWeekly, weeklyLabelFor(visibleWeekly)));
    }
    if (visibleFiveHour) {
      sections.push(renderWin(visibleFiveHour, innerLabelFor(visibleFiveHour)));
    }
    const manualFooter = provider.manualProbeEligible === true && sections.length ? (() => {
      const age = formatManualAge(provider.checkedAt);
      const statusText = hudLang === "zh" ? age ? `手动快照 · ${age} · 零后台轮询` : "手动快照 · 零后台轮询" : age ? `Manual snapshot · ${age} · No polling` : "Manual snapshot · No polling";
      const btnText = isProbing ? hudLang === "zh" ? "查询中…" : "Checking…" : isCoolingDown ? hudLang === "zh" ? `${cooldownMins} 分钟后可刷` : `Retry in ${cooldownMins}m` : hudLang === "zh" ? "手动刷新" : "Refresh";
      return `
            <div class="t3-qcard-manual-bar">
              <span class="t3-qcard-manual-status">${escapeHtml(statusText)}</span>
              <button class="t3-qcard-manual-btn" type="button" data-hud-agy-probe="1"${probeDisabled ? " disabled" : ""}>${escapeHtml(btnText)}</button>
            </div>
            ${manualErrorHtml}
          `;
    })() : "";
    return `
      <div class="t3-qcard-hdr">
        <span class="t3-qcard-title">${escapeHtml(title)}</span>
        <span class="t3-qcard-badge">${escapeHtml(badge)}</span>
      </div>
      ${sections.length ? sections.join("") : `<div style="color:var(--hud-muted);font-size:11px">${escapeHtml(hudLang === "zh" ? "暂无额度数据" : "No quota data yet")}</div>`}
      ${manualFooter}
    `;
  }
  function renderQuotaRingPopover(providerId) {
    popover.style.width = "276px";
    const qInfo = computeQuotaAndContext(latestStats);
    const list = Array.isArray(qInfo.providerQuotas) ? qInfo.providerQuotas : [];
    const target = list.find((p) => p.instanceId === providerId) || list.find((p) => p.providerInstanceId === providerId) || (providerId === "antigravity:manual" ? list.find((p) => p.providerInstanceId === "antigravity" || p.driver === "antigravity") : null) || null;
    if (providerId === "antigravity:manual" && target && target.instanceId !== providerId) {
      currentPopoverProvider = target.instanceId;
    }
    popover.innerHTML = renderQuotaRingCardHtml(target);
  }
  function showPopoverAbove(anchorEl, mode, providerId = null) {
    currentPopoverMode = mode;
    currentPopoverProvider = mode === "quota" ? providerId : null;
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
  function hidePopoverDelayed() {
    clearTimeout(popoverHideTimer);
    popoverHideTimer = 
      setTimeout(() => {
        if (!popover.matches(":hover") && !popover.contains(document.activeElement)) {
          popover.classList.remove("visible");
          window.dispatchEvent(new CustomEvent("t3-hud-popover-change", { detail: { visible: false } }));
        }
      }, 140)
    ;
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
  quotaRings.addEventListener("mouseover", (event) => {
    const button = event.target?.closest?.(".t3-hud-quota-ring");
    if (!button || button.contains(event.relatedTarget)) return;
    clearTimeout(popoverHideTimer);
    showPopoverAbove(button, "quota", button.getAttribute("data-hud-provider"));
  });
  quotaRings.addEventListener("mouseout", (event) => {
    const button = event.target?.closest?.(".t3-hud-quota-ring");
    if (button && !button.contains(event.relatedTarget)) hidePopoverDelayed();
  });
  quotaRings.addEventListener("focusin", (event) => {
    const button = event.target?.closest?.(".t3-hud-quota-ring");
    if (!button) return;
    clearTimeout(popoverHideTimer);
    showPopoverAbove(button, "quota", button.getAttribute("data-hud-provider"));
  });
  quotaRings.addEventListener("focusout", (event) => {
    const button = event.target?.closest?.(".t3-hud-quota-ring");
    if (button && !button.contains(event.relatedTarget)) hidePopoverDelayed();
  });
  quotaRings.addEventListener("click", (event) => {
    const button = event.target?.closest?.(".t3-hud-quota-ring");
    if (!button) return;
    clearTimeout(popoverHideTimer);
    showPopoverAbove(button, "quota", button.getAttribute("data-hud-provider"));
  });
  popover.addEventListener("mouseenter", () => clearTimeout(popoverHideTimer));
  popover.addEventListener("mouseleave", () => hidePopoverDelayed());
  popover.addEventListener("focusin", () => clearTimeout(popoverHideTimer));
  popover.addEventListener("focusout", () => hidePopoverDelayed());
  popover.addEventListener("click", (event) => {
    const target = event.target;
    if (target?.closest?.('[data-t3-hud-settings="open"]') && currentPopoverMode === "stats" && popover.classList.contains("visible")) {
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
    const control = popover.querySelector('[data-t3-hud-update="check"]') || popover.querySelector(".t3-lang-switch");
    control?.focus();
  });
  gitLangBtn?.addEventListener("click", () => void switchLang(langSwitchTarget()));
  const HUD_PROVIDER_LOGOS = { "codex": '<svg xmlns="http://www.w3.org/2000/svg" viewBox="100 100 411 411" fill="currentColor"><path fill-rule="evenodd" clip-rule="evenodd" d="M252.794 108.802C289.191 99.0484 326.265 110.305 351.148 135.135C385.113 126.072 422.85 134.862 449.492 161.505C476.136 188.149 484.925 225.888 475.862 259.85V259.854C500.696 284.735 511.95 321.81 502.198 358.207C492.447 394.602 464.161 421.084 430.215 430.217C421.083 464.162 394.603 492.448 358.206 502.199C321.812 511.951 284.734 500.693 259.852 475.864C225.887 484.927 188.15 476.137 161.507 449.495C134.864 422.851 126.073 385.111 135.136 351.149C110.304 326.266 99.0496 289.192 108.801 252.795C118.552 216.4 146.84 189.918 180.784 180.785C189.917 146.841 216.396 118.553 252.794 108.802ZM374.292 407.145C374.292 411.271 372.092 415.086 368.517 417.148L283.723 466.102C302.487 480.585 327.555 486.459 352.217 479.852C386.997 470.532 410.068 439.312 410.555 405.006V317.717C410.555 315.08 409.125 312.621 406.843 311.303L374.292 292.509V407.145ZM251.868 415.897C248.296 417.959 243.893 417.959 240.317 415.897L155.526 366.942C152.366 390.436 159.811 415.08 177.866 433.136H177.863C203.325 458.594 241.896 462.962 271.85 446.232L347.449 402.586C349.735 401.268 351.148 398.8 351.148 396.163V358.579L251.868 415.897ZM368.602 220.628C366.319 219.309 363.474 219.318 361.191 220.637L328.641 239.431L427.921 296.749C431.496 298.811 433.697 302.627 433.697 306.752V404.661C455.622 395.654 473.244 376.881 479.851 352.218C489.169 317.442 473.668 281.85 444.201 264.274L368.602 220.628ZM177.303 206.34C155.377 215.348 137.756 234.122 131.148 258.783C121.832 293.561 137.331 329.153 166.799 346.727L242.398 390.373C244.68 391.692 247.525 391.684 249.807 390.366L282.357 371.572L183.078 314.253C179.504 312.189 177.303 308.375 177.303 304.251V206.34ZM259.849 279.145V331.858L305.5 358.213L351.15 331.858V279.145L305.5 252.789L259.849 279.145ZM327.276 144.9C308.512 130.418 283.445 124.543 258.782 131.15C224.002 140.471 200.931 171.691 200.445 205.995V293.286C200.445 295.923 201.875 298.381 204.158 299.7L236.707 318.493V203.856C236.707 199.731 238.909 195.916 242.483 193.853L327.276 144.9ZM433.137 177.867C407.675 152.407 369.103 148.038 339.149 164.769L263.55 208.415C261.265 209.734 259.852 212.202 259.852 214.838V252.423L359.132 195.105C362.703 193.041 367.108 193.041 370.682 195.105L455.473 244.06C458.635 220.567 451.189 195.922 433.135 177.867H433.137Z"/></svg>', "openai": '<svg xmlns="http://www.w3.org/2000/svg" viewBox="100 100 411 411" fill="currentColor"><path fill-rule="evenodd" clip-rule="evenodd" d="M252.794 108.802C289.191 99.0484 326.265 110.305 351.148 135.135C385.113 126.072 422.85 134.862 449.492 161.505C476.136 188.149 484.925 225.888 475.862 259.85V259.854C500.696 284.735 511.95 321.81 502.198 358.207C492.447 394.602 464.161 421.084 430.215 430.217C421.083 464.162 394.603 492.448 358.206 502.199C321.812 511.951 284.734 500.693 259.852 475.864C225.887 484.927 188.15 476.137 161.507 449.495C134.864 422.851 126.073 385.111 135.136 351.149C110.304 326.266 99.0496 289.192 108.801 252.795C118.552 216.4 146.84 189.918 180.784 180.785C189.917 146.841 216.396 118.553 252.794 108.802ZM374.292 407.145C374.292 411.271 372.092 415.086 368.517 417.148L283.723 466.102C302.487 480.585 327.555 486.459 352.217 479.852C386.997 470.532 410.068 439.312 410.555 405.006V317.717C410.555 315.08 409.125 312.621 406.843 311.303L374.292 292.509V407.145ZM251.868 415.897C248.296 417.959 243.893 417.959 240.317 415.897L155.526 366.942C152.366 390.436 159.811 415.08 177.866 433.136H177.863C203.325 458.594 241.896 462.962 271.85 446.232L347.449 402.586C349.735 401.268 351.148 398.8 351.148 396.163V358.579L251.868 415.897ZM368.602 220.628C366.319 219.309 363.474 219.318 361.191 220.637L328.641 239.431L427.921 296.749C431.496 298.811 433.697 302.627 433.697 306.752V404.661C455.622 395.654 473.244 376.881 479.851 352.218C489.169 317.442 473.668 281.85 444.201 264.274L368.602 220.628ZM177.303 206.34C155.377 215.348 137.756 234.122 131.148 258.783C121.832 293.561 137.331 329.153 166.799 346.727L242.398 390.373C244.68 391.692 247.525 391.684 249.807 390.366L282.357 371.572L183.078 314.253C179.504 312.189 177.303 308.375 177.303 304.251V206.34ZM259.849 279.145V331.858L305.5 358.213L351.15 331.858V279.145L305.5 252.789L259.849 279.145ZM327.276 144.9C308.512 130.418 283.445 124.543 258.782 131.15C224.002 140.471 200.931 171.691 200.445 205.995V293.286C200.445 295.923 201.875 298.381 204.158 299.7L236.707 318.493V203.856C236.707 199.731 238.909 195.916 242.483 193.853L327.276 144.9ZM433.137 177.867C407.675 152.407 369.103 148.038 339.149 164.769L263.55 208.415C261.265 209.734 259.852 212.202 259.852 214.838V252.423L359.132 195.105C362.703 193.041 367.108 193.041 370.682 195.105L455.473 244.06C458.635 220.567 451.189 195.922 433.135 177.867H433.137Z"/></svg>', "muse": '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 287.56 191" fill="none"><defs><linearGradient id="muse-a" x1="61" y1="117" x2="259" y2="127" gradientUnits="userSpaceOnUse"><stop offset="0" stop-color="#0064e1"/><stop offset=".4" stop-color="#0064e1"/><stop offset=".83" stop-color="#0073ee"/><stop offset="1" stop-color="#0082fb"/></linearGradient><linearGradient id="muse-b" x1="45" y1="139" x2="45" y2="66" gradientUnits="userSpaceOnUse"><stop offset="0" stop-color="#0082fb"/><stop offset="1" stop-color="#0064e0"/></linearGradient></defs><path fill="#0081fb" d="m31.06,125.96c0,10.98 2.41,19.41 5.56,24.51 4.13,6.68 10.29,9.51 16.57,9.51 8.1,0 15.51-2.01 29.79-21.76 11.44-15.83 24.92-38.05 33.99-51.98l15.36-23.6c10.67-16.39 23.02-34.61 37.18-46.96 11.56-10.08 24.03-15.68 36.58-15.68 21.07,0 41.14,12.21 56.5,35.11 16.81,25.08 24.97,56.67 24.97,89.27 0,19.38-3.82,33.62-10.32,44.87-6.28,10.88-18.52,21.75-39.11,21.75l0-31.02c17.63,0 22.03-16.2 22.03-34.74 0-26.42-6.16-55.74-19.73-76.69-9.63-14.86-22.11-23.94-35.84-23.94-14.85,0-26.8,11.2-40.23,31.17-7.14,10.61-14.47,23.54-22.7,38.13l-9.06,16.05c-18.2,32.27-22.81,39.62-31.91,51.75-15.95,21.24-29.57,29.29-47.5,29.29-21.27,0-34.72-9.21-43.05-23.09-6.8-11.31-10.14-26.15-10.14-43.06z"/><path fill="url(#muse-a)" d="m24.49,37.3c14.24-21.95 34.79-37.3 58.36-37.3 13.65,0 27.22,4.04 41.39,15.61 15.5,12.65 32.02,33.48 52.63,67.81l7.39,12.32c17.84,29.72 27.99,45.01 33.93,52.22 7.64,9.26 12.99,12.02 19.94,12.02 17.63,0 22.03-16.2 22.03-34.74l27.4-.86c0,19.38-3.82,33.62-10.32,44.87-6.28,10.88-18.52,21.75-39.11,21.75-12.8,0-24.14-2.78-36.68-14.61-9.64-9.08-20.91-25.21-29.58-39.71l-25.79-43.08c-12.94-21.62-24.81-37.74-31.68-45.04-7.39-7.85-16.89-17.33-32.05-17.33-12.27,0-22.69,8.61-31.41,21.78z"/><path fill="url(#muse-b)" d="m82.35,31.23c-12.27,0-22.69,8.61-31.41,21.78-12.33,18.61-19.88,46.33-19.88,72.95 0,10.98 2.41,19.41 5.56,24.51l-26.48,17.44c-6.8-11.31-10.14-26.15-10.14-43.06 0-30.75 8.44-62.8 24.49-87.55 14.24-21.95 34.79-37.3 58.36-37.3z"/></svg>', "antigravity": '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><image href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAYAAABzenr0AAAAAXNSR0IArs4c6QAAAERlWElmTU0AKgAAAAgAAYdpAAQAAAABAAAAGgAAAAAAA6ABAAMAAAABAAEAAKACAAQAAAABAAAAIKADAAQAAAABAAAAIAAAAACshmLzAAAGPElEQVRYCcVXbYidxRU+Z2be73u3G9JUsQ0EtXGNaZtWGyKtdRuJWEVRaegfK6Kl4g8Ff9TEWOhCo2lLE/pDWrXW/GgsrYJCCc2Psn4QE02IKKn4hWLElDTIxmT37r3vOzPnHM+Vpppd1/2I0IGX+84wM88z5zznmfcC/J8bLhT/xMMXnItjsAKOGwMT8PrA/f96fSF7zZvAO08OLbPRbknH5crkGA7YY1bMuJuw4+YpW2cb88f3vDEfIvMicGD0wnOSIDvLngzhmDTJB0jZCUvpCYNuHCvbM4dcwGuyJ/e+MlcScyawd+/FRe3NTlfD2qQjE8kJ4WwcuTwOkh1HzDuIySS0rIcXq164HHftG58LCTeXSf05R6T9ExRYiwzjiUBMEahE4WAFqgSQnNg8kU4aeHUndbfrknvnsvecIvDo7qsW1Zi+wI1ZCj2s3STGbBKpmpD+A60JwlaHbNklW3QpSz2PZURrWn8fPTobiTlFYMx+4WoK+NUmJhNAjlEsZ2CoMsCVIWgsQXRByHqhxENB8SwGvk7BHzhtAiMyYiaeO3yDgrOnFIiyfrxBIw6FoLSQpLEBvAsQkhoCNcjcNNH79TI8/DA+80z8LBKzRqDZfWSoptaans98TaVEJQCcgqMEckCoDYO3UYJtmNJGCXSZuFdX0v3Gq4uLryn4S6dFoBcHrwict7sh79ZNhSGUIDFDqyRSNqZBoWCipkBPH3vg065E6XKUyVZu/LrTJtCJ1eV1qKTxldS+ghgqFCWBMbGJWAqAJmLoRwAprYFhUqj/4GQoQ3dYYOS3CCM8UxQ+MwU3jm7+8mS3+mbt26H2LQVvQ/BKIBZGCxEStkBgkFUDpCJkqbVKK4zQxYidMGA7K/9xCy+FP8G7CyLQmVh0cZRyifet2vfBYxtIwSXkqoNcxWYNiQgjixh9NA2MJRL2QAtSYiwXF2m9RsEXRqAXB9ZS1Lz7lgQlQEE1HwvQ02sBpqiICg+gBiWAAcRmIpiBYA5sco1KYSpuLlUCf5spAjMa0fD27Tlkgy+wb63U0DekGuBYAXMuegOoFxo0WopGK8EpgRRYMiCp2EMlnlvcwAD1korrN5e4o5fcOnJ199NIzKiBxpxxvkr6XPFt3wcWavXBPzq9SKq1aNR+sNFjS0TFVgII0jPGalCcAZuy2JQi52f3uFih4AfmRcDH8vuG80pC1VVwAcq14DILkjgF/aee/nESfA1AJSB2ORlzvQe5ClGNAZxyCipOx2JclUreT8M8CGgm40P715lYRqAW40lwSknB73ypzh6EERX8x22fvv75u7+WH6sh3w+IhVZnALA67CiHcJmKZRuiqmVK+1QNrHzwwDkmpnuRWqXeeWq9qUXOUhF7x8sb8t9P2eOU7iW/am6wmGxPUE1bmDIkdczYQaq/s+PuL711ymTtmKkD/b4uW8dUDjIVDOr/qvgCyPxlNvD+2t0bsx1amn+M6LIGranB6QWaLA5p1XfFaW06gZGnnYTses25ukvSB9ecu3fJyKZpq2caYPOLwPJ2FEw9WlQS3Ejyw+ERmSb6aQRWfHHZhSD5Kj25B+4TMFrcZuvBDeXhmfCmju/ehO9rhWyJxhjPoJe0iY3g6nYbLpo6dxoB9uZmo98UwJmqO01VdPvFHntk6sLZ+oMF7IgMewhNGgTVpmzhmX86dd0pBM773XtfV9B1+tRaZgaUubC55+DPzpycunC2/q47sGGJG1UPdQS0GongBa4d/o2s+uTajwk8JtaKu9NwUiA7NRVXqtf94eA9yegnF8znfd/G5Dmt6G1sIFHPANVEW33j5+vXq4X+t/2PwPmHj96kwN9DSRojSQFsn+3B8V+enLjQ31DDvUQwSgh5FPBK4sr/XMS3ndzvIx8Y2nbkUstuq+GsheIGjbj31PHWv3w3Hjo58XR+v71ZlqKDXbrHBWrUHTR6XwPftmeDewKHtr6/XL+st6mdf0XDv0hzf8iy3PripmxBf7VmIrr6PlmuWfirpmCVQRw3ImN6wdxsLNvbjeRnGrZWw74zmORHnzd4n9T+Tfim3hI/UEt+hPTTgQCWMNq7cNWWD5axLbX28d8H70r2qY9P8+uZTrXQ8W9tljXOwdl6VTy/0D0+t3UfAoMJQboJ7md2AAAAAElFTkSuQmCC" width="32" height="32"/></svg>' };
  var HUD_CLAUDE_LOGO = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><g transform="translate(12 12)" stroke="#d97757" stroke-width="2.1" stroke-linecap="round"><line x1="0" y1="-7.5" x2="0" y2="7.5"/><line x1="-7.5" y1="0" x2="7.5" y2="0"/><line x1="-5.3" y1="-5.3" x2="5.3" y2="5.3"/><line x1="-5.3" y1="5.3" x2="5.3" y2="-5.3"/></g></svg>';
  var HUD_AGY_CLAUDE_DUAL_LOGO = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><defs><linearGradient id="t3-agy-dual" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#ea4335"/><stop offset="48%" stop-color="#fbbc05"/><stop offset="100%" stop-color="#4285f4"/></linearGradient></defs><path d="M2.4 14.8C5.1 13.8 6.9 4.8 8.9 4.8s3.3 9 5.6 10" stroke="url(#t3-agy-dual)" stroke-width="2.5" stroke-linecap="round"/><circle cx="15.8" cy="14.8" r="5.8" fill="var(--hud-bg, #ffffff)"/><g transform="translate(15.8 14.8)" stroke="#d97757" stroke-width="1.7" stroke-linecap="round"><line x1="0" y1="-4.4" x2="0" y2="4.4"/><line x1="-4.4" y1="0" x2="4.4" y2="0"/><line x1="-3.1" y1="-3.1" x2="3.1" y2="3.1"/><line x1="-3.1" y1="3.1" x2="3.1" y2="-3.1"/></g></svg>';
  var HUD_OPENCODE_LOGO = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none"><path fill-rule="evenodd" clip-rule="evenodd" d="M4.5 2h15v20h-15V2zm3.8 3.8v12.4h7.4V5.8H8.3z" fill="currentColor"/><rect x="8.3" y="11.4" width="7.4" height="6.8" fill="currentColor" fill-opacity="0.3"/></svg>';
  var HUD_DEVIN_LOGO = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><polygon points="7.8,1.4 12.1,3.9 12.1,8.8 7.8,11.3 3.5,8.8 3.5,3.9"/><polygon points="7.8,12.7 12.1,15.2 12.1,20.1 7.8,22.6 3.5,20.1 3.5,15.2"/><polygon points="15.8,7.1 20.1,9.6 20.1,14.5 15.8,17.0 11.5,14.5 11.5,9.6"/></svg>';
  HUD_PROVIDER_LOGOS.claude = HUD_CLAUDE_LOGO;
  HUD_PROVIDER_LOGOS.claudeagent = HUD_CLAUDE_LOGO;
  HUD_PROVIDER_LOGOS["antigravity-claude"] = HUD_AGY_CLAUDE_DUAL_LOGO;
  HUD_PROVIDER_LOGOS.opencode = HUD_OPENCODE_LOGO;
  HUD_PROVIDER_LOGOS["opencode-go"] = HUD_OPENCODE_LOGO;
  HUD_PROVIDER_LOGOS.opencodego = HUD_OPENCODE_LOGO;
  HUD_PROVIDER_LOGOS.devin = HUD_DEVIN_LOGO;
  HUD_PROVIDER_LOGOS.acpregistry_devin = HUD_DEVIN_LOGO;
  function hudQuotaRingMarkup(provider, running) {
    const key = String(provider.logoKey || provider.driver || provider.instanceId || "").toLowerCase();
    const logo = HUD_PROVIDER_LOGOS[key] || escapeHtml(String(provider.name || "?").slice(0, 1).toUpperCase());
    const dualClass = key === "antigravity-claude" ? " is-dual" : "";
    const runningAttr = running ? ' data-hud-quota-running="true"' : "";
    if (provider.manualPlaceholder) {
      const placeholderText = escapeHtml(
        hudLang === "zh" ? "AGY · 仅手动查询（点击手动刷新额度）" : "AGY · Manual check only (click to check)"
      );
      const track = '<circle class="quota-manual-track quota-outer-track" cx="16" cy="16" r="13.5" fill="none" stroke="color-mix(in srgb, var(--hud-fg) 22%, transparent)" stroke-width="2" stroke-dasharray="3 3"/>';
      return `<button class="t3-hud-quota-ring is-manual-placeholder" type="button" data-hud-provider="${escapeHtml(provider.instanceId)}"${runningAttr} title="${placeholderText}" aria-label="${placeholderText}"><svg viewBox="0 0 32 32" aria-hidden="true">${track}</svg><span class="t3-hud-provider-logo${dualClass}" aria-hidden="true">${logo}</span></button>`;
    }
    const roundedPctFor = (q) => Math.max(0, Math.min(100, Math.round(Number(q.remainingPct) || 0)));
    const isWindowExhausted = (q) => Boolean(q && Number.isFinite(q.remainingPct) && roundedPctFor(q) <= 0);
    const monthlyExhausted = isWindowExhausted(provider.monthly);
    const weeklyExhausted = isWindowExhausted(provider.weekly);
    const visibleWeekly = monthlyExhausted ? null : provider.weekly;
    const visibleFiveHour = monthlyExhausted || weeklyExhausted ? null : provider.fiveHour;
    const monthlyLabel = hudLang === "zh" ? "月额度（外圈）" : "Monthly quota (outer)";
    const weeklyLabelFor = (q) => {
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
    const innerLabelFor = (q) => {
      if (!q) return "";
      const hasOuter = Boolean(provider.monthly || visibleWeekly);
      const posZh = hasOuter ? "（内圈）" : "";
      const posEn = hasOuter ? " (inner)" : "";
      if (String(q.kind || "").toLowerCase() === "daily" || Number(q.windowDurationMins) === 1440) {
        return hudLang === "zh" ? `日额度${posZh}` : `Daily quota${posEn}`;
      }
      if (provider.driver === "muse" || q.kind !== "fiveHour" && !/5\s*[-_ ]?\s*h|five\s*[-_ ]?\s*hour/i.test(String(q.label || ""))) {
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
    const description = (quota, label) => quota ? `${label}: ${roundedPctFor(quota)}% ${hudLang === "zh" ? "剩余" : "remaining"}${quota.reset ? ` · ${quota.reset}` : ""}` : null;
    const parts = [
      provider.name,
      description(provider.monthly || null, monthlyLabel),
      description(visibleWeekly, outerLabelFor(visibleWeekly || null)),
      description(visibleFiveHour, innerLabelFor(visibleFiveHour || null))
    ].filter(Boolean);
    const entries = [];
    if (provider.monthly) entries.push({ quota: provider.monthly, kind: "month" });
    if (visibleWeekly) entries.push({ quota: visibleWeekly, kind: "week" });
    if (visibleFiveHour) entries.push({ quota: visibleFiveHour, kind: "five" });
    const isTriple = entries.length === 3;
    const center = isTriple ? 18 : 16;
    const strokeWidth = isTriple ? 1.8 : 2;
    const radii = isTriple ? [15.2, 12.1, 9] : entries.map((_, i) => i === 0 ? 13.5 : 9.5);
    const arcFor = (entry, index) => {
      const quota = entry.quota;
      if (!quota || !Number.isFinite(quota.remainingPct)) return "";
      const radius = radii[index] ?? 13.5;
      const isOuter = index === 0;
      const circumference = 2 * Math.PI * radius;
      const clampedPct = roundedPctFor(quota);
      const offset = circumference * (1 - clampedPct / 100);
      const color = quota.tone === "err" ? "#dc2626" : quota.tone === "mid" ? "#d97706" : quota.tone === "plenty" ? "#00c896" : "#16a34a";
      const trackClass = isOuter ? "quota-track quota-outer-track" : "quota-track";
      const arcClass = isOuter ? `quota-arc quota-${entry.kind}-arc quota-outer-arc` : `quota-arc quota-${entry.kind}-arc`;
      const zeroAttrs = clampedPct <= 0 ? ' stroke-opacity="0" stroke-linecap="butt"' : ' stroke-linecap="round"';
      return `<circle class="${trackClass}" cx="${center}" cy="${center}" r="${radius}" fill="none" stroke="color-mix(in srgb, var(--hud-fg) 14%, transparent)" stroke-width="${strokeWidth}"/><circle class="${arcClass}" cx="${center}" cy="${center}" r="${radius}" fill="none" stroke="${color}" stroke-width="${strokeWidth}"${zeroAttrs} stroke-dasharray="${circumference.toFixed(2)}" stroke-dashoffset="${offset.toFixed(2)}"/>`;
    };
    const text = escapeHtml(parts.join(" · "));
    const viewBox = isTriple ? "0 0 36 36" : "0 0 32 32";
    const tripleClass = isTriple ? " is-triple" : "";
    return `<button class="t3-hud-quota-ring${tripleClass}" type="button" data-hud-provider="${escapeHtml(provider.instanceId)}"${runningAttr} title="${text}" aria-label="${text}"><svg viewBox="${viewBox}" aria-hidden="true">${entries.map(arcFor).join("")}</svg><span class="t3-hud-provider-logo${dualClass}" aria-hidden="true">${logo}</span></button>`;
  }
  let lastQuotaRingsSig = "";
  function renderQuotaRing(providers, activeQuotaRingId, runningProviderIds) {
    const runningSet = new Set();
    if (typeof runningProviderIds === "string") {
      if (runningProviderIds) runningSet.add(runningProviderIds);
    } else if (runningProviderIds) {
      try {
        for (const id of runningProviderIds) {
          if (id != null && String(id)) runningSet.add(String(id));
        }
      } catch {
      }
    }
    const signatureWindow = (w) => {
      if (!w) return null;
      const { paceRatio: _paceRatio, resetsAtMs: _resetsAtMs, ...rendered } = w;
      return rendered;
    };
    const signatureProviders = providers.map((provider) => ({
      ...provider,
      monthly: signatureWindow(provider.monthly),
      weekly: signatureWindow(provider.weekly),
      fiveHour: signatureWindow(provider.fiveHour)
    }));
    const signature = JSON.stringify([hudLang, signatureProviders, [...runningSet].sort()]);
    if (signature !== lastQuotaRingsSig) {
      lastQuotaRingsSig = signature;
      const activeButton = document.activeElement?.closest?.(".t3-hud-quota-ring");
      const activeProvider2 = activeButton && quotaRings.contains(activeButton) ? activeButton.getAttribute("data-hud-provider") : null;
      quotaRings.innerHTML = providers.map((provider) => hudQuotaRingMarkup(provider, runningSet.has(provider.instanceId))).join("");
      if (activeProvider2 != null) {
        const replacement = [...quotaRings.children].find((button) => button.getAttribute("data-hud-provider") === activeProvider2);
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

  // src/renderer/stats-render.ts
  let lastTopbarSig = "";
  var lastTaskRuntimeSig = "";
  function renderTopbarStats(stats) {
    if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
    latestStats = stats;
    if (turnSpeedState.route !== String(currentPathHint || "")) {
      resolveHudTurnSpeed(turnSpeedState, { ok: false }, null, currentPathHint);
      resetLiveStreamSampler(currentPathHint);
    }
    const nextProvider = String(stats?.provider || "");
    const samplerProvider = String(streamSampler?.provider || "");
    const providerChanged = Boolean(
      nextProvider && (turnSpeedState.baselineProvider && turnSpeedState.baselineProvider !== nextProvider || samplerProvider && samplerProvider !== nextProvider)
    );
    if (!(stats?.ok && stats.isRunning) || providerChanged) {
      if (providerChanged || turnSpeedState.active || liveStreamTps != null || streamSampler.samples.length > 0) {
        clearActiveStreamSamples();
      }
      const idleSnapshot = getAssistantStreamSnapshot(document.querySelector("[data-chat-column]"));
      turnSpeedState.baselineMessageId = String(idleSnapshot?.messageId || "");
      turnSpeedState.baselineCaptured = true;
      turnSpeedState.baselineProvider = nextProvider;
      lastIdleMessageId = String(idleSnapshot?.messageId || "");
      lastIdleTextLen = idleSnapshot?.text.length || 0;
    } else if (!turnSpeedState.baselineProvider && nextProvider) {
      turnSpeedState.baselineProvider = nextProvider;
    }
    const samplerMessageId = streamSampler?.messageId ? String(streamSampler.messageId) : "";
    const baselineMessageId = turnSpeedState.baselineMessageId ? String(turnSpeedState.baselineMessageId) : "";
    const baselineProvider = turnSpeedState.baselineProvider ? String(turnSpeedState.baselineProvider) : "";
    const statsProvider = nextProvider;
    const activeSamplerProvider = streamSampler?.provider ? String(streamSampler.provider) : "";
    const liveSampleConfirmedNewTurn = Boolean(
      turnSpeedState.baselineCaptured === true && samplerMessageId !== "" && samplerMessageId !== baselineMessageId && streamSampler.liveTps != null && streamSampler.messageId === samplerMessageId && (!baselineProvider || !statsProvider || baselineProvider === statsProvider) && (!activeSamplerProvider || !statsProvider || activeSamplerProvider === statsProvider)
    );
    const speedView = resolveHudTurnSpeed(turnSpeedState, stats, liveStreamTps, currentPathHint, {
      messageId: samplerMessageId,
      liveSampleConfirmedNewTurn
    });
    if (speedView.routeChanged) {
      resetLiveStreamSampler(currentPathHint);
    } else if (speedView.started && stats?.isRunning) {
      if (liveStreamTps != null && !liveSampleConfirmedNewTurn) {
        clearActiveStreamSamples();
      } else if (liveStreamTps == null) {
        clearActiveStreamSamples();
      }
    }
    const qInfo = computeQuotaAndContext(stats);
    const baseSessionSpeed = resolveHudSessionSpeed(sessionSpeedState, stats, currentPathHint);
    renderQuotaRing(qInfo.providerQuotas, qInfo.activeQuotaRingId, qInfo.runningQuotaRingIds);
    refreshExternalQuotas();
    refreshRemoteExternalQuotas();
    let nextDotClass;
    let nextSpeed;
    let nextCache;
    let nextCacheLabel = t("cache");
    let nextCacheTitle = "";
    let nextCacheColor = "var(--hud-fg)";
    let nextTokens;
    let nextCost;
    const ctxPctNum = qInfo.ctxPct != null ? Math.round(qInfo.ctxPct) : null;
    const nextCtxTxt = ctxPctNum != null ? `${ctxPctNum}%` : "--";
    const nextRingOffset = (RING_CIRC * (1 - Math.max(0, Math.min(100, qInfo.ctxPct || 0)) / 100)).toFixed(2);
    const nextRingColor = contextColor(qInfo.ctxPct);
    const nextBranch = t(window.innerWidth < 640 ? "graph" : "gitGraph");
    let hideDirty = false;
    const validTps = (value) => typeof value === "number" && Number.isFinite(value) && value > 0;
    const lastTurnTps = stats?.ok && stats.nonThreadRoute !== "new" ? validTps(stats.speed?.prevDecodeTps) ? stats.speed.prevDecodeTps : validTps(stats.speed?.lastDecodeTps) ? stats.speed.lastDecodeTps : null : null;
    const sessionSpeed = lastTurnTps != null ? { kind: "last", value: lastTurnTps } : baseSessionSpeed;
    const speedLabel = sessionSpeed.kind === "last" ? "" : sessionSpeed.kind === "average" ? hudLang === "zh" ? "均速 " : "Avg " : "";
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
      stats?.environmentId || typeof lastRemotePayload === "object" && lastRemotePayload?.environmentId || (typeof readLiveT3State === "function" ? readLiveT3State()?.environmentId : "") || ""
    ).trim();
    const runtimeDetail = {
      threadId: stats?.threadId || null,
      ok: Boolean(stats?.ok),
      routeReset: Boolean(stats?.routeReset),
      nonThreadRoute: stats?.nonThreadRoute || null,
      taskRuntime: tr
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
      tr ? tr.startedAtMs ?? null : null,
      tr ? tr.completedAtMs ?? null : null
    ]);
    if (runtimeSig !== lastTaskRuntimeSig) {
      if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
      lastTaskRuntimeSig = runtimeSig;
      try {
        window.__t3HudLastTaskRuntime = runtimeDetail;
      } catch {
      }
      try {
        window.dispatchEvent(new CustomEvent("t3-hud-task-runtime", { detail: runtimeDetail }));
      } catch {
      }
    }
    updateLayoutPosition();
    if (popover.classList.contains("visible") && currentPopoverMode === "quota" && currentPopoverProvider) {
      renderQuotaRingPopover(currentPopoverProvider);
    } else {
      refreshHudStatsPopover(popover, currentPopoverMode, document.activeElement, renderStatsPopover);
    }
  }

  // src/renderer/git-graph.ts
  function graphLaneCount(maxLanes) {
    return Math.max(1, Math.min(64, Math.floor(Number(maxLanes) || 1)));
  }
  function graphColumnWidth(maxLanes) {
    return Math.max(52, Math.min(130, graphLaneCount(maxLanes) * 16 + 28));
  }
  function buildRowSvg(commit, maxLanes) {
    const lanesShown = graphLaneCount(maxLanes);
    const width = graphColumnWidth(maxLanes) - 1;
    const laneStep = Math.min(16, (width - 28) / Math.max(1, lanesShown - 1));
    const laneIndex = (value) => Math.max(0, Math.min(lanesShown - 1, Math.floor(Number(value) || 0)));
    const xFor = (value) => 14 + laneIndex(value) * laneStep;
    const rowH = 38;
    const midY = rowH / 2;
    const lane = laneIndex(commit.lane);
    const cx = xFor(lane);
    let paths = "";
    for (const l of commit.passThroughLanes || []) {
      const x = xFor(l);
      paths += `<line x1="${x}" y1="0" x2="${x}" y2="${rowH}" stroke="${laneColor(laneIndex(l))}" stroke-width="1.6" stroke-opacity="0.6" />`;
    }
    for (const inLane of commit.incomingLanes || []) {
      const ix = xFor(inLane);
      const col = laneColor(laneIndex(inLane));
      paths += ix === cx ? `<line x1="${cx}" y1="0" x2="${cx}" y2="${midY}" stroke="${col}" stroke-width="1.6" stroke-opacity="0.6" />` : `<path d="M ${ix} 0 C ${ix} 10, ${cx} 9, ${cx} ${midY}" fill="none" stroke="${col}" stroke-width="1.6" stroke-opacity="0.75" />`;
    }
    for (const conn of commit.parentConnections || []) {
      const tx = xFor(conn.toLane);
      const col = laneColor(conn.type === "branch-parent" ? laneIndex(conn.toLane) : lane);
      paths += tx === cx ? `<line x1="${cx}" y1="${midY}" x2="${cx}" y2="${rowH}" stroke="${col}" stroke-width="1.6" stroke-opacity="0.6" />` : `<path d="M ${cx} ${midY} C ${cx} 29, ${tx} 28, ${tx} ${rowH}" fill="none" stroke="${col}" stroke-width="1.6" stroke-opacity="0.75" />`;
    }
    const isHead = (commit.refs || []).some((r) => r.isHead || r.kind === "head");
    const nodeSvg = isHead ? `<circle cx="${cx}" cy="${midY}" r="5.5" fill="var(--git-lane-bg)" stroke="#5d5d5d" stroke-width="1.5" /><circle cx="${cx}" cy="${midY}" r="2.6" fill="#5d5d5d" />` : `<circle cx="${cx}" cy="${midY}" r="3.2" fill="${laneColor(lane)}" />`;
    return `<svg width="${width}" height="${rowH}" viewBox="0 0 ${width} ${rowH}" style="display:block" aria-hidden="true">${paths}${nodeSvg}</svg>`;
  }
  function displayCommitRefs(refs) {
    const expanded = [];
    for (const ref of refs || []) {
      const label = String(ref.label || "");
      if (ref.isHead || ref.kind === "head" || label.startsWith("HEAD -> ")) {
        expanded.push({ kind: "head", label: "HEAD", isHead: true });
        const branch = label.replace(/^HEAD\s*(?:->|→)\s*/, "");
        if (branch && branch !== "HEAD") expanded.push({ kind: "branch", label: branch, isHead: false });
      } else {
        const kind = ref.kind === "branch" || ref.kind === "remote" || ref.kind === "tag" ? ref.kind : "branch";
        expanded.push({ kind, label, isHead: false });
      }
    }
    const seen = new Set();
    return expanded.filter((ref) => {
      if (!ref.label || seen.has(ref.label)) return false;
      seen.add(ref.label);
      return true;
    });
  }
  function formatCommitDate(commit) {
    if (Number(commit.timestamp) > 0) {
      const date = new Date(Number(commit.timestamp) * 1e3);
      if (Number.isFinite(date.getTime())) {
        const two = (n) => String(n).padStart(2, "0");
        return `${two(date.getMonth() + 1)}/${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}`;
      }
    }
    return commit.relTime || "--";
  }
  function isTestFilePath(filePath) {
    let p = String(filePath || "").trim();
    if (p.length >= 2 && p.startsWith('"') && p.endsWith('"')) p = p.slice(1, -1);
    p = p.replace(/\\/g, "/");
    if (!p) return false;
    if (/\{[^{}]*? => ([^{}]*)\}/.test(p)) {
      p = p.replace(/\{[^{}]*? => ([^{}]*)\}/g, "$1");
    } else if (p.includes(" => ")) {
      p = p.slice(p.lastIndexOf(" => ") + 4);
    }
    p = p.replace(/\/+/g, "/").replace(/^\/+/, "");
    if (!p) return false;
    return /(?:^|\/)(?:__tests__|__mocks__|__fixtures__|tests?|specs?|e2e|cypress|playwright)\//i.test(p) || /(?:^|\/)(?:test|spec)\.[a-z0-9]+$/i.test(p) || /(?:^|\/)test_[^/]+\.[a-z0-9]+$/i.test(p) || /(?:\.|_|-)(?:test|spec|tests|specs|e2e)\.[a-z0-9]+$/i.test(p) || /(?:Test|Tests|Spec|Specs)\.(?:java|kt|swift|cs|go|rb|php)$/i.test(p);
  }
  function normalizeDiffBucket(bucket) {
    return {
      added: Math.max(0, Number(bucket?.added) || 0),
      deleted: Math.max(0, Number(bucket?.deleted) || 0),
      files: Math.max(0, Number(bucket?.files) || 0)
    };
  }
  function hasValidDiffStats(stats) {
    return !!(stats && typeof stats === "object" && stats.total && typeof stats.total === "object" && (stats.total.added != null || stats.total.deleted != null || stats.total.files != null));
  }
  function computeDiffStatsFromFiles(files) {
    const list = Array.isArray(files) ? files : [];
    const code = { added: 0, deleted: 0, files: 0 };
    const test = { added: 0, deleted: 0, files: 0 };
    for (const f of list) {
      if (!f || typeof f !== "object") continue;
      const isTest = f.category === "test" || f.category !== "code" && isTestFilePath(f.path);
      const bucket = isTest ? test : code;
      bucket.added += Math.max(0, Number(f.added) || 0);
      bucket.deleted += Math.max(0, Number(f.deleted) || 0);
      bucket.files += 1;
    }
    return {
      code,
      test,
      total: {
        added: code.added + test.added,
        deleted: code.deleted + test.deleted,
        files: code.files + test.files
      }
    };
  }
  function resolveDiffStats(rawStats, files) {
    if (hasValidDiffStats(rawStats)) {
      return {
        code: normalizeDiffBucket(rawStats.code),
        test: normalizeDiffBucket(rawStats.test),
        total: normalizeDiffBucket(rawStats.total)
      };
    }
    if (Array.isArray(files) && files.length > 0) {
      return computeDiffStatsFromFiles(files);
    }
    return null;
  }
  function computeGitStatPopoverPos(triggerRect, popSize, viewport) {
    const vw = Math.max(1, Number(viewport?.width) || 1024);
    const vh = Math.max(1, Number(viewport?.height) || 768);
    const pw = Math.max(0, Number(popSize?.width) || 200);
    const ph = Math.max(0, Number(popSize?.height) || 100);
    const gap = 6;
    const margin = 8;
    const rawLeft = triggerRect.left + (triggerRect.width - pw) / 2;
    const maxLeft = Math.max(margin, vw - pw - margin);
    const left = Math.min(maxLeft, Math.max(margin, Math.round(rawLeft)));
    let top = Math.round(triggerRect.bottom + gap);
    let flipped = false;
    if (top + ph > vh - margin) {
      const above = Math.round(triggerRect.top - ph - gap);
      if (above >= margin || triggerRect.top > vh - triggerRect.bottom) {
        top = Math.max(margin, above);
        flipped = true;
      } else {
        top = Math.max(margin, vh - ph - margin);
      }
    }
    return { left, top, flipped };
  }
  function buildGitStatPopoverHtml(stats) {
    const resolved = resolveDiffStats(stats, null);
    if (!resolved) return "";
    const { code, test, total } = resolved;
    return `<div class="t3-git-stat-pop-grid">
      <span class="t3-git-stat-pop-lbl">${escapeHtml(t("diffCode"))}</span>
      <span class="t3-git-stat-pop-num t3-diff-add">+${code.added}</span>
      <span class="t3-git-stat-pop-num t3-diff-del">-${code.deleted}</span>
      <span class="t3-git-stat-pop-lbl">${escapeHtml(t("diffTest"))}</span>
      <span class="t3-git-stat-pop-num t3-diff-add">+${test.added}</span>
      <span class="t3-git-stat-pop-num t3-diff-del">-${test.deleted}</span>
      <div class="t3-git-stat-pop-sep"></div>
      <span class="t3-git-stat-pop-total-lbl">${escapeHtml(t("diffTotal"))}</span>
      <span class="t3-git-stat-pop-num t3-git-stat-pop-total-num t3-diff-add">+${total.added}</span>
      <span class="t3-git-stat-pop-num t3-git-stat-pop-total-num t3-diff-del">-${total.deleted}</span>
    </div>`;
  }
  function hideGitStatPopover() {
    activeStatPopoverTrigger = null;
    if (!gitStatPopoverEl) return;
    gitStatPopoverEl.classList.remove("visible");
    gitStatPopoverEl.setAttribute("aria-hidden", "true");
  }
  function showGitStatPopover(triggerEl, stats) {
    if (!gitStatPopoverEl || !triggerEl) return;
    const html = buildGitStatPopoverHtml(stats);
    if (!html) {
      hideGitStatPopover();
      return;
    }
    activeStatPopoverTrigger = triggerEl;
    gitStatPopoverEl.innerHTML = html;
    gitStatPopoverEl.classList.add("visible");
    gitStatPopoverEl.setAttribute("aria-hidden", "false");
    const rect = triggerEl.getBoundingClientRect();
    const popRect = gitStatPopoverEl.getBoundingClientRect();
    const pos = computeGitStatPopoverPos(
      rect,
      { width: popRect.width || gitStatPopoverEl.offsetWidth || 200, height: popRect.height || gitStatPopoverEl.offsetHeight || 100 },
      { width: window.innerWidth, height: window.innerHeight }
    );
    gitStatPopoverEl.style.left = `${pos.left}px`;
    gitStatPopoverEl.style.top = `${pos.top}px`;
  }
  function renderBranchDiffBar() {
    if (!branchDiffBarEl) return;
    const bd = latestGraph?.ok && !latestGraph.isRemoteGit && !latestGraph.remoteOnly ? latestGraph.branchDiff : null;
    const stats = bd?.diffStats ? resolveDiffStats(bd.diffStats, null) : null;
    if (!bd || !stats || !String(bd.baseRef || "").trim()) {
      branchDiffBarEl.classList.add("hidden");
      branchDiffBarEl.innerHTML = "";
      return;
    }
    const isWorktree = bd.kind === "worktree";
    const label = isWorktree ? t("worktreeChanges") : t("branchChanges");
    const baseRef = String(bd.baseRef || "").trim();
    const baseHtml = baseRef ? `<span class="t3-git-branch-diff-base" title="${escapeHtml(baseRef)}">${escapeHtml(t("compareVs"))} ${escapeHtml(baseRef)}</span>` : "";
    const active = selectedCommitHash === BRANCH_DIFF_SELECTION_KEY && !commitPane.classList.contains("hidden");
    branchDiffBarEl.classList.remove("hidden");
    branchDiffBarEl.innerHTML = `
      <button type="button" class="t3-git-branch-diff-pill${active ? " active" : ""}" data-git-stat-trigger="branch-diff" aria-pressed="${active}">
        <span class="t3-git-branch-diff-sym" aria-hidden="true">±</span>
        <span class="t3-git-branch-diff-label">${escapeHtml(label)}</span>
        ${baseHtml}
        <span class="t3-git-branch-diff-nums">
          <span class="t3-diff-add">+${stats.total.added}</span>
          <span class="t3-diff-del">-${stats.total.deleted}</span>
        </span>
      </button>
      <span class="t3-git-branch-diff-hint">${escapeHtml(t("clickToInspect"))}</span>
    `;
  }
  async function openBranchDiffDetail() {
    if (!latestGraph?.ok || latestGraph.isRemoteGit || latestGraph.remoteOnly || !String(latestGraph.branchDiff?.baseRef || "").trim()) {
      return;
    }
    const bd = latestGraph.branchDiff;
    if (!bd || !bd.diffStats) return;
    hideGitStatPopover();
    if (selectedCommitHash === BRANCH_DIFF_SELECTION_KEY && !commitPane.classList.contains("hidden")) {
      clearCommitPaneDom();
      renderGitGraphList();
      return;
    }
    const reqSeq = detailReqSeq + 1;
    detailReqSeq = reqSeq;
    const branchReqSeq = branchDiffReqSeq + 1;
    branchDiffReqSeq = branchReqSeq;
    selectedCommitHash = BRANCH_DIFF_SELECTION_KEY;
    selectedCommitDetail = null;
    activeDetailJumpKey = null;
    commitPane.classList.remove("hidden");
    renderGitGraphList();
    const isWorktree = bd.kind === "worktree";
    const baseRef = String(bd.baseRef || "").trim();
    commitMsgEl.textContent = t("loadingBranchDiff");
    commitMetaEl.textContent = baseRef ? `${t("compareVs")} ${baseRef}` : isWorktree ? t("worktreeChanges") : t("branchChanges");
    commitBodyEl.textContent = "";
    const hintSnap = getRouteHint();
    const fallbackSnap = typeof getFallbackCwd === "function" ? getFallbackCwd() : null;
    const envSnap = fallbackSnap?.environmentId || lastRemotePayload?.environmentId || "";
    const threadSnap = lastRemotePayload?.threadId || null;
    let res;
    try {
      res = await callBackend("getGitGraph", "__HUB_RPC__", "git:branchDiffDetail", {
        threadHint: hintSnap,
        baseRef: bd.baseRef,
        fallbackCwd: fallbackSnap,
        ...envSnap ? { environmentId: envSnap } : {}
      });
    } catch (err) {
      const errMsg = err instanceof Error ? err.message : String(err || t("readFail"));
      res = { ok: false, error: errMsg };
    }
    const curFallback = typeof getFallbackCwd === "function" ? getFallbackCwd() : null;
    const curEnv = curFallback?.environmentId || lastRemotePayload?.environmentId || "";
    if (branchReqSeq !== branchDiffReqSeq || reqSeq !== detailReqSeq || selectedCommitHash !== BRANCH_DIFF_SELECTION_KEY || !drawerOpen || getRouteHint() !== hintSnap || curEnv !== envSnap || (lastRemotePayload?.threadId || null) !== threadSnap) {
      return;
    }
    if (!res || !res.ok) {
      commitMsgEl.textContent = res?.error || t("readFail");
      return;
    }
    const detail = {
      ...res,
      isBranchDiff: true,
      kind: res.kind || bd.kind || "branch",
      baseRef: res.baseRef || bd.baseRef || "",
      diffStats: resolveDiffStats(res.diffStats, res.files) || resolveDiffStats(bd.diffStats, null) || void 0
    };
    selectedCommitDetail = detail;
    renderCommitDetail(detail);
  }
  function gitTableHeader() {
    return `<div class="t3-git-table-head" role="row">
      <div role="columnheader">${escapeHtml(t("graphColumn"))}</div>
      <div role="columnheader">${escapeHtml(t("descriptionColumn"))}</div>
      <div class="t3-git-date" role="columnheader">${escapeHtml(t("dateColumn"))}</div>
      <div class="t3-git-author" role="columnheader">${escapeHtml(t("authorColumn"))}</div>
      <div class="t3-git-sha" role="columnheader">${escapeHtml(t("commitColumn"))}</div>
    </div>`;
  }
  function renderGitGraphList() {
    if (!latestGraph) return;
    hideGitStatPopover();
    repoTitleEl.textContent = t("gitGraph");
    const header = gitTableHeader();
    if (!latestGraph.ok) {
      renderBranchDiffBar();
      branchPillEl.textContent = "--";
      branchPillEl.title = "";
      statusBadgeEl.textContent = "";
      statusBadgeEl.title = "";
      dirtyBadge.style.display = "none";
      if (latestGraph.remoteOnly) {
        const remoteCwd = latestGraph.remoteCwd || "";
        const msg = hudLang === "en" ? `This thread runs on a remote server (${remoteCwd}); its Git repo is not mounted locally` : `当前会话运行在远程服务器 (${remoteCwd})，本地无法直接读取远端 Git 仓库`;
        gitListEl.innerHTML = header + `<div class="t3-empty-msg">${escapeHtml(msg)}</div>`;
        return;
      }
      gitListEl.innerHTML = header + `<div class="t3-empty-msg">${escapeHtml(latestGraph.error || t("noCommits"))}</div>`;
      return;
    }
    drawer.style.setProperty("--git-graph-width", `${graphColumnWidth(latestGraph.maxLanes)}px`);
    branchPillEl.textContent = latestGraph.projectTitle || latestGraph.currentBranch || "HEAD";
    branchPillEl.title = [latestGraph.repoPath, latestGraph.currentBranch].filter(Boolean).join(" · ");
    branchBtnText.textContent = t(window.innerWidth < 640 ? "graph" : "gitGraph");
    renderBranchDiffBar();
    const wt = latestGraph.workingTree;
    if (wt && !wt.clean) {
      statusBadgeEl.textContent = `${wt.total} ${t("uncommitted")}`;
      statusBadgeEl.title = `${t("uncommitted")}: ${wt.total} (${wt.modified} ${t("modified")} / ${wt.untracked} ${t("newFiles")})`;
      dirtyBadge.textContent = `*${wt.total}`;
      dirtyBadge.style.display = "inline-block";
    } else if (wt) {
      statusBadgeEl.textContent = t("cleanStatus");
      statusBadgeEl.title = t("workingClean");
      dirtyBadge.style.display = "none";
    } else {
      statusBadgeEl.textContent = "--";
      statusBadgeEl.title = "";
      dirtyBadge.style.display = "none";
    }
    scheduleLayoutSync();
    const q = (searchInput.value || "").trim().toLowerCase();
    const commits = (latestGraph.commits || []).filter((c) => {
      if (!q) return true;
      return [c.subject, c.shortHash, c.hash, c.author, ...displayCommitRefs(c.refs).map((r) => r.label)].some(
        (value) => String(value || "").toLowerCase().includes(q)
      );
    });
    if (commits.length === 0) {
      gitListEl.innerHTML = header + `<div class="t3-empty-msg">${escapeHtml(t(q ? "noMatch" : "noCommits"))}</div>`;
      return;
    }
    const historyText = latestGraph.partialHistory ? latestGraph.historyScope === "repo-activity" ? hudLang === "en" ? "Recent repository activity may include other branches; relationships are unknown." : "最近仓库活动可能包含其他分支；提交关系未知。" : hudLang === "en" ? "Showing available history; commit relationships may be unknown." : "显示当前可用历史；提交之间的关系可能未知。" : latestGraph.firstParentOnly ? hudLang === "en" ? "Remote history follows first parents; merge connections may be incomplete." : "远端提交历史；合并分支的连线可能不完整。" : "";
    const historyNotice = historyText ? `<div class="t3-empty-msg">${escapeHtml(historyText)}</div>` : "";
    const maxLanes = latestGraph.maxLanes;
    gitListEl.innerHTML = header + historyNotice + commits.map((c) => {
      const refs = displayCommitRefs(c.refs);
      const refsHtml = refs.length ? `<span class="t3-git-refs">${refs.map(
        (r) => `<span class="t3-git-ref ${r.kind}${r.label.length <= 18 ? " short" : ""}" title="${escapeHtml(r.label)}">${GIT_BRANCH_ICON}<span class="t3-git-ref-label">${escapeHtml(r.label)}</span></span>`
      ).join("")}</span>` : "";
      const selected = c.hash === selectedCommitHash;
      const shortHash = String(c.shortHash || c.hash || "").slice(0, 7);
      const rowStats = resolveDiffStats(c.diffStats, null);
      const rowStatHtml = rowStats && (rowStats.total.added > 0 || rowStats.total.deleted > 0) ? `<span class="t3-git-row-stat" data-git-stat-trigger="commit" data-stat-hash="${escapeHtml(c.hash)}"><span class="t3-diff-add">+${rowStats.total.added}</span><span class="t3-diff-del">-${rowStats.total.deleted}</span></span>` : "";
      return `<div class="t3-git-row${selected ? " selected" : ""}" role="row" tabindex="0" aria-selected="${selected}" data-hash="${escapeHtml(c.hash)}">
        <div class="t3-git-graph-cell" role="cell">${q ? "" : buildRowSvg(c, maxLanes)}</div>
        <div class="t3-git-main-cell" role="cell">${refsHtml}<span class="t3-git-subj" title="${escapeHtml(c.subject)}">${escapeHtml(c.subject)}</span>${rowStatHtml}</div>
        <div class="t3-git-date" role="cell"><span class="t3-git-cell-text" title="${escapeHtml(c.relTime)}">${escapeHtml(formatCommitDate(c))}</span></div>
        <div class="t3-git-author" role="cell"><span class="t3-git-cell-text" title="${escapeHtml(c.author)}">${escapeHtml(c.author)}</span></div>
        <div class="t3-git-sha" role="cell"><span class="t3-git-cell-text" title="${escapeHtml(c.hash)}">${escapeHtml(shortHash)}</span></div>
      </div>`;
    }).join("");
  }
  function formatColoredPatch(patch) {
    if (!patch) return "";
    const stripDiffPrefix = (raw, prefix) => {
      let s = String(raw || "").trim();
      if (s.startsWith('"') && s.endsWith('"') && s.length >= 2) s = s.slice(1, -1);
      if (s.startsWith(prefix)) s = s.slice(prefix.length);
      return s;
    };
    const sections = [];
    let current = null;
    let newLine = null;
    let inHunk = false;
    let remainingOld = 0;
    let remainingNew = 0;
    const ensureSection = (file) => {
      if (!current) {
        current = { file: file || "", lines: [], sawDiffHeader: false, sawHunk: false };
        sections.push(current);
      }
      return current;
    };
    for (const line of String(patch).split("\n")) {
      if (line.startsWith("diff --git ")) {
        const m = line.match(/^diff --git\s+(?:"a\/([^"]+)"|a\/(\S+))\s+(?:"b\/([^"]+)"|b\/(.+))$/);
        const initialFile = m ? m[3] || m[4] || m[1] || m[2] || "" : "";
        current = { file: initialFile, lines: [], sawDiffHeader: true, sawHunk: false };
        sections.push(current);
        newLine = null;
        inHunk = false;
        remainingOld = 0;
        remainingNew = 0;
        current.lines.push(`<div class="t3-patch-line t3-patch-meta">${escapeHtml(line)}</div>`);
        continue;
      }
      const insideHunk = inHunk && (remainingOld > 0 || remainingNew > 0);
      if (!insideHunk && line.startsWith("--- ")) {
        inHunk = false;
        remainingOld = 0;
        remainingNew = 0;
        const oldPath = stripDiffPrefix(line.slice(4), "a/");
        if (!current || !current.sawDiffHeader && current.sawHunk) {
          current = { file: oldPath && oldPath !== "/dev/null" ? oldPath : "", lines: [], sawDiffHeader: false, sawHunk: false };
          sections.push(current);
          newLine = null;
        } else if (!current.file && oldPath && oldPath !== "/dev/null") {
          current.file = oldPath;
        }
        current.lines.push(`<div class="t3-patch-line t3-patch-meta">${escapeHtml(line)}</div>`);
        continue;
      }
      const sec = ensureSection("");
      const esc = escapeHtml(line);
      if (!insideHunk && line.startsWith("+++ ")) {
        inHunk = false;
        remainingOld = 0;
        remainingNew = 0;
        const newPath = stripDiffPrefix(line.slice(4), "b/");
        if (newPath && newPath !== "/dev/null") sec.file = newPath;
        sec.lines.push(`<div class="t3-patch-line t3-patch-meta">${esc}</div>`);
        continue;
      }
      if (line.startsWith("@@")) {
        const m = line.match(/^@@\s+-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s+@@/);
        if (m) {
          remainingOld = m[2] !== void 0 ? Number(m[2]) : 1;
          newLine = Number(m[3]);
          remainingNew = m[4] !== void 0 ? Number(m[4]) : 1;
          inHunk = remainingOld > 0 || remainingNew > 0;
        } else {
          newLine = null;
          inHunk = false;
          remainingOld = 0;
          remainingNew = 0;
        }
        sec.sawHunk = true;
        sec.lines.push(`<div class="t3-patch-line t3-patch-hunk">${esc}</div>`);
        continue;
      }
      if (line.startsWith("+")) {
        const lineAttr2 = newLine != null ? ` data-patch-line="${newLine}"` : "";
        if (newLine != null) newLine += 1;
        if (inHunk && remainingNew > 0) remainingNew -= 1;
        if (inHunk && remainingOld <= 0 && remainingNew <= 0) inHunk = false;
        sec.lines.push(`<div class="t3-patch-line t3-diff-add"${lineAttr2}>${esc}</div>`);
        continue;
      }
      if (line.startsWith("-")) {
        if (inHunk && remainingOld > 0) remainingOld -= 1;
        if (inHunk && remainingOld <= 0 && remainingNew <= 0) inHunk = false;
        sec.lines.push(`<div class="t3-patch-line t3-diff-del">${esc}</div>`);
        continue;
      }
      if (line.startsWith("\\")) {
        sec.lines.push(`<div class="t3-patch-line t3-patch-meta">${esc}</div>`);
        continue;
      }
      const lineAttr = insideHunk && newLine != null ? ` data-patch-line="${newLine}"` : "";
      if (insideHunk) {
        if (newLine != null) newLine += 1;
        if (remainingOld > 0) remainingOld -= 1;
        if (remainingNew > 0) remainingNew -= 1;
        if (remainingOld <= 0 && remainingNew <= 0) inHunk = false;
      }
      sec.lines.push(`<div class="t3-patch-line"${lineAttr}>${esc || " "}</div>`);
    }
    return sections.map((sec) => {
      const escFile = escapeHtml(sec.file);
      return `<div class="t3-patch-file" data-diff-file="${escFile}" data-patch-file="${escFile}">${sec.lines.join("")}</div>`;
    }).join("");
  }
  function clearCommitPaneDom() {
    detailReqSeq = detailReqSeq + 1;
    if (typeof branchDiffReqSeq === "number") branchDiffReqSeq = branchDiffReqSeq + 1;
    if (typeof hideGitStatPopover === "function") hideGitStatPopover();
    selectedCommitHash = null;
    selectedCommitDetail = null;
    activeDetailJumpKey = null;
    commitPane.classList.add("hidden");
    commitMsgEl.textContent = "";
    commitMetaEl.textContent = "";
    commitBodyEl.textContent = "";
  }
  function clearGitDrawerDom() {
    hideGitStatPopover();
    clearCommitPaneDom();
    latestGraph = null;
    lastLoadedGraphThreadId = null;
    if (branchDiffBarEl) {
      branchDiffBarEl.classList.add("hidden");
      branchDiffBarEl.innerHTML = "";
    }
    gitListEl.textContent = "";
  }
  function getFallbackCwd() {
    if (!lastRemotePayload) return null;
    const cwd = lastRemotePayload.gitCwd || lastRemotePayload.repoPath || null;
    const environmentId = lastRemotePayload.environmentId || "";
    if (!cwd && !environmentId) return null;
    return { cwd, environmentId };
  }

  // src/renderer/git-detail.ts
  async function fetchRemoteGitBundle(envId, cwd, branch, options = {}) {
    if (typeof window.__t3HudRemoteRpc !== "function" || !envId || !cwd) return null;
    const self = fetchRemoteGitBundle;
    const identity = JSON.stringify([envId, cwd, branch || "", options.threadId || ""]);
    const inFlight = self.inFlight ||= new Map();
    if (inFlight.has(identity)) return inFlight.get(identity) ?? null;
    const work = (async () => {
      const rpc = (tag, payload) => window.__t3HudRemoteRpc(envId, tag, payload, 4500).then((result2) => result2?.ok ? result2.value : null).catch(() => null);
      const readFile = (relativePath) => rpc("projects.readFile", { cwd, relativePath, allowMissing: true });
      const toText = (value) => {
        if (typeof value === "string") return value;
        const rec = value && typeof value === "object" ? value : null;
        if (rec && !rec.truncated && rec.exists !== false) {
          const candidate = rec.contents ?? rec.content ?? rec.text ?? rec.fileContent ?? null;
          return typeof candidate === "string" ? candidate : null;
        }
        return null;
      };
      const [headRaw, packedRaw, logRaw, configRaw, refs, status, branchResult] = await Promise.all([
        readFile(".git/HEAD"),
        readFile(".git/packed-refs"),
        readFile(".git/logs/HEAD"),
        readFile(".git/config"),
        rpc("vcs.listRefs", { cwd, limit: 50 }),
        rpc("vcs.refreshStatus", { cwd }),
        rpc("review.getBranchCommits", { cwd })
      ]);
      let branchCommits = branchResult;
      if (!toText(logRaw) && (!Array.isArray(branchResult?.commits) || !branchResult.commits.length)) {
        for (const baseRef of ["HEAD~30", "HEAD~1"]) {
          const range = await rpc("review.getBranchCommits", { cwd, baseRef });
          if (Array.isArray(range?.commits) && range.commits.length) {
            branchCommits = range;
            break;
          }
        }
      }
      const bundle = {
        environmentId: envId,
        cwd,
        branch: branch || null,
        gitConfig: null,
        gitHead: toText(headRaw),
        packedRefs: toText(packedRaw),
        headLog: toText(logRaw),
        vcsRefs: refs ?? null,
        vcsStatus: status ?? null,
        branchCommits: branchCommits ?? null,
        nativeCommits: [],
        nativeHistoryTruncated: true
      };
      const headText = String(bundle.gitHead || "").trim();
      const refMatch = headText.match(/^ref:\s*(refs\/heads\/[A-Za-z0-9_./-]+)$/);
      const headRef = refMatch && refMatch[1] && !refMatch[1].split("/").some((part) => part === "." || part === "..") ? refMatch[1] : null;
      const headBranch = headRef ? headRef.slice("refs/heads/".length) : null;
      const looseRaw = headRef ? await readFile(`.git/${headRef}`) : null;
      const loose = toText(looseRaw)?.trim() || "";
      const packed = headRef && looseRaw?.exists === false ? String(bundle.packedRefs || "").split("\n").find((line) => line.endsWith(` ${headRef}`))?.split(/\s+/)[0] || null : null;
      const headSha = (/^[a-f0-9]{40}$/i.test(headText) ? headText : /^[a-f0-9]{40}$/i.test(loose) ? loose : packed || "").toLowerCase();
      const verifiedHead = /^[a-f0-9]{40}$/.test(headSha) && !/^0{40}$/.test(headSha) ? headSha : null;
      bundle.resolvedHeadSha = verifiedHead;
      const origin = toText(configRaw)?.match(/\[remote\s+"origin"\]\s*\n([\s\S]*?)(?:\n\s*\[[^\]\n]+\]\s*\n|$)/i)?.[1]?.match(/^\s*url\s*=\s*(.+?)\s*$/im)?.[1]?.trim();
      const github = origin?.match(/^(?:https:\/\/github\.com\/|git@github\.com:)([A-Za-z0-9_.-]+)\/([A-Za-z0-9_.-]+?)(?:\.git)?$/i);
      const githubRepo = github ? `${github[1]}/${github[2]}` : null;
      const cache = self.cache ||= new Map();
      const now = Date.now();
      for (const [k, value] of cache) if (now - value.at > 12e4) cache.delete(k);
      const key = JSON.stringify([identity, bundle.gitHead, bundle.packedRefs, bundle.headLog, verifiedHead, githubRepo, refs, status, branchCommits]);
      const safeToCache = key.length <= 65536 && headRaw != null && (!headRef || looseRaw != null) && packedRaw != null && logRaw != null && configRaw != null && refs != null && status != null && branchCommits != null;
      const hit = safeToCache && cache.get(key);
      if (hit) return JSON.parse(hit.value);
      let result = await callBackend("getRemoteGitGraph", bundle) || null;
      if (result?.ok && Array.isArray(result.commits)) {
        const historyScope = String(bundle.headLog || "").split("\n").some((line) => /\t(?:commit|merge\b)/i.test(line)) ? "repo-activity" : "branch-range";
        const resultBranch = result.branch;
        result = {
          ...result,
          githubRepo,
          historyScope,
          commits: result.commits.map((commit) => {
            const commitRefs = Array.isArray(commit.refs) ? commit.refs : [];
            const falselyMarked = commitRefs.some((ref) => ref?.isHead === true || ref?.kind === "head");
            const cleanRefs = commitRefs.filter(
              (ref) => ref?.isHead !== true && ref?.kind !== "head" && !(headBranch && ref?.kind === "branch" && ref?.label === headBranch) && !(falselyMarked && ref?.kind === "branch" && ref?.label === resultBranch)
            );
            if (verifiedHead && String(commit.hash || "").toLowerCase() === verifiedHead) {
              cleanRefs.unshift({ kind: "head", label: "HEAD", isHead: true });
              if (headBranch && !cleanRefs.some((ref) => ref?.kind === "branch" && ref.label === headBranch)) {
                cleanRefs.splice(1, 0, { kind: "branch", label: headBranch, isHead: false });
              }
            }
            return { ...commit, refs: cleanRefs };
          })
        };
      }
      if (safeToCache && result?.ok) {
        const value = JSON.stringify(result);
        if (value.length <= 512 * 1024) {
          cache.set(key, { at: Date.now(), value });
          while (cache.size > 8) {
            const firstKey = cache.keys().next().value;
            if (firstKey !== void 0) cache.delete(firstKey);
            else break;
          }
        }
      }
      return result;
    })();
    if (inFlight.size < 8) inFlight.set(identity, work);
    try {
      return await work;
    } finally {
      if (inFlight.get(identity) === work) inFlight.delete(identity);
    }
  }
  async function fetchRemoteCommitPreview(envId, cwd, branch, threadId, hash) {
    if (!envId || !cwd || !/^[a-f0-9]{6,40}$/i.test(hash || "") || typeof window.__t3HudRemoteRpc !== "function") return null;
    const self = fetchRemoteCommitPreview;
    const identity = JSON.stringify([envId, cwd, branch || "", threadId || "", hash.toLowerCase()]);
    const cache = self.cache ||= new Map();
    const inFlight = self.inFlight ||= new Map();
    const now = Date.now();
    for (const [k, value] of cache) if (now - value.at > 3e4) cache.delete(k);
    const hit = cache.get(identity);
    if (hit) return JSON.parse(hit.value);
    if (inFlight.has(identity)) return inFlight.get(identity) ?? null;
    const work = (async () => {
      const result = await window.__t3HudRemoteRpc(envId, "review.getDiffPreview", { cwd, commitSha: hash }, 4500).catch(
        () => null
      );
      const valObj = result?.value;
      const sources = Array.isArray(valObj?.sources) ? valObj.sources : [];
      const source = sources.find((item) => item?.kind === "commit" && typeof item.headRef === "string" && item.headRef.toLowerCase() === hash.toLowerCase());
      if (result?.ok && source) {
        const value = JSON.stringify(result);
        if (value.length <= 512 * 1024) {
          cache.set(identity, { at: Date.now(), value });
          while (cache.size > 8) {
            const firstKey = cache.keys().next().value;
            if (firstKey !== void 0) cache.delete(firstKey);
            else break;
          }
        }
      }
      return result;
    })();
    if (inFlight.size < 8) inFlight.set(identity, work);
    try {
      return await work;
    } finally {
      if (inFlight.get(identity) === work) inFlight.delete(identity);
    }
  }
  async function openCommitDetail(hash) {
    hideGitStatPopover();
    if (selectedCommitHash === hash && !commitPane.classList.contains("hidden")) {
      clearCommitPaneDom();
      renderGitGraphList();
      return;
    }
    const reqSeq = detailReqSeq + 1;
    detailReqSeq = reqSeq;
    if (typeof branchDiffReqSeq === "number") branchDiffReqSeq = branchDiffReqSeq + 1;
    selectedCommitHash = hash;
    selectedCommitDetail = null;
    activeDetailJumpKey = null;
    commitPane.classList.remove("hidden");
    renderGitGraphList();
    commitMsgEl.textContent = t("loadingDetail");
    commitMetaEl.textContent = hash.slice(0, 10);
    commitBodyEl.textContent = "";
    let res;
    const hintSnap = getRouteHint();
    const graphSnap = latestGraph;
    const threadSnap = lastRemotePayload?.threadId || graphSnap?.isRemoteGit && graphSnap.threadId || null;
    const branchSnap = lastRemotePayload?.branch || null;
    if (graphSnap?.isRemoteGit) {
      const fb = getFallbackCwd();
      const cwd = fb?.cwd || graphSnap.repoPath || "";
      const envId = fb?.environmentId || graphSnap.environmentId || "";
      const entry = (graphSnap.commits || []).find((c) => c.hash === hash);
      const previewResult = await fetchRemoteCommitPreview(envId, cwd, branchSnap, threadSnap, hash);
      const current = getFallbackCwd();
      if (reqSeq !== detailReqSeq || selectedCommitHash !== hash || !drawerOpen || getRouteHint() !== hintSnap || latestGraph !== graphSnap || (fb?.environmentId || current?.environmentId) && getFallbackCwd()?.environmentId !== envId || (fb?.cwd || current?.cwd) && getFallbackCwd()?.cwd !== cwd || (lastRemotePayload?.threadId || graphSnap.threadId || null) !== threadSnap || (fb || branchSnap) && (lastRemotePayload?.branch || null) !== branchSnap) {
        return;
      }
      const valObj = previewResult?.value;
      const sources = Array.isArray(valObj?.sources) ? valObj.sources : [];
      const source = previewResult?.ok ? sources.find((item) => item?.kind === "commit" && typeof item.headRef === "string" && item.headRef.toLowerCase() === hash.toLowerCase()) || null : null;
      if (source) {
        const rawFiles = Array.isArray(source.files) ? source.files : [];
        res = {
          ok: true,
          hash,
          authorName: entry?.author || "",
          authorEmail: "",
          message: (typeof source.commitSubject === "string" ? source.commitSubject : "") || entry?.subject || "",
          files: rawFiles.map((f) => ({
            path: String(f.path || ""),
            added: typeof f.additions === "number" ? f.additions : null,
            deleted: typeof f.deletions === "number" ? f.deletions : null
          })),
          patch: typeof source.diff === "string" ? source.diff : "",
          diffUnavailable: !!(source.truncated || source.patchesDeferred || valObj?.incomplete),
          remoteUnanalyzed: true
        };
      } else {
        res = await callBackend("getRemoteCommitDetail", {
          githubRepo: graphSnap.githubRepo || null,
          hash,
          cwd,
          environmentId: envId,
          commitMeta: { author: entry?.author || "", subject: entry?.subject || "", relTime: entry?.relTime || "" }
        });
      }
    } else {
      res = await callBackend("getCommitDetail", getRouteHint(), hash, getFallbackCwd());
    }
    if (reqSeq !== detailReqSeq || selectedCommitHash !== hash || !drawerOpen || getRouteHint() !== hintSnap || (lastRemotePayload?.threadId || latestGraph?.isRemoteGit && latestGraph.threadId || null) !== threadSnap) {
      return;
    }
    if (!res || !res.ok) {
      commitMsgEl.textContent = res?.error || t("readFail");
      return;
    }
    selectedCommitDetail = res;
    renderCommitDetail(res);
  }
  function renderCommitDetail(res) {
    const isEn = hudLang === "en";
    const label = (key, zh, en) => {
      const val = typeof t === "function" ? t(key) : key;
      return val && val !== key ? val : isEn ? en : zh;
    };
    const isTestPath = (filePath) => {
      if (typeof isTestFilePath === "function") return isTestFilePath(filePath);
      let p = String(filePath || "").trim();
      if (p.length >= 2 && p.startsWith('"') && p.endsWith('"')) p = p.slice(1, -1);
      p = p.replace(/\\/g, "/");
      if (!p) return false;
      if (/\{[^{}]*? => ([^{}]*)\}/.test(p)) {
        p = p.replace(/\{[^{}]*? => ([^{}]*)\}/g, "$1");
      } else if (p.includes(" => ")) {
        p = p.slice(p.lastIndexOf(" => ") + 4);
      }
      p = p.replace(/\/+/g, "/").replace(/^\/+/, "");
      if (!p) return false;
      return /(?:^|\/)(?:__tests__|__mocks__|__fixtures__|tests?|specs?|e2e|cypress|playwright)\//i.test(p) || /(?:^|\/)(?:test|spec)\.[a-z0-9]+$/i.test(p) || /(?:^|\/)test_[^/]+\.[a-z0-9]+$/i.test(p) || /(?:\.|_|-)(?:test|spec|tests|specs|e2e)\.[a-z0-9]+$/i.test(p) || /(?:Test|Tests|Spec|Specs)\.(?:java|kt|swift|cs|go|rb|php)$/i.test(p);
    };
    const files = Array.isArray(res?.files) ? res.files : [];
    const resolveStats = () => {
      if (typeof resolveDiffStats === "function") return resolveDiffStats(res?.diffStats, files);
      const raw = res?.diffStats;
      if (raw && typeof raw === "object" && raw.total && typeof raw.total === "object") {
        const norm = (b) => ({
          added: Math.max(0, Number(b?.added) || 0),
          deleted: Math.max(0, Number(b?.deleted) || 0),
          files: Math.max(0, Number(b?.files) || 0)
        });
        return { code: norm(raw.code), test: norm(raw.test), total: norm(raw.total) };
      }
      if (!files.length) return null;
      const code = { added: 0, deleted: 0, files: 0 };
      const test = { added: 0, deleted: 0, files: 0 };
      for (const f of files) {
        if (!f || typeof f !== "object") continue;
        const b = f.category === "test" || f.category !== "code" && isTestPath(f.path) ? test : code;
        b.added += Math.max(0, Number(f.added) || 0);
        b.deleted += Math.max(0, Number(f.deleted) || 0);
        b.files += 1;
      }
      return {
        code,
        test,
        total: { added: code.added + test.added, deleted: code.deleted + test.deleted, files: code.files + test.files }
      };
    };
    if (res?.isBranchDiff) {
      const isWorktree = res.kind === "worktree";
      const baseRef = String(res.baseRef || "").trim();
      const baseText = baseRef ? `${label("compareVs", "对比", "vs")} ${baseRef}` : "";
      const fallbackTitle = isWorktree ? label("worktreeChanges", "工作区改动", "Working tree") : [label("branchChanges", "改动", "Changes"), baseText].filter(Boolean).join(" ");
      commitMsgEl.textContent = res.message || fallbackTitle || t("noMessage");
      const metaParts = [];
      if (baseText) metaParts.push(baseText);
      if (!res.diffUnavailable) metaParts.push(`${files.length} ${t("filesCount")}`);
      commitMetaEl.textContent = metaParts.join(" · ");
    } else {
      commitMsgEl.textContent = res.message || t("noMessage");
      const countSuffix = res.diffUnavailable ? "" : ` · ${files.length} ${t("filesCount")}`;
      const emailPart = res.authorEmail ? ` <${res.authorEmail}>` : "";
      commitMetaEl.textContent = `${res.authorName || ""}${emailPart} · ${String(res.hash || "").slice(0, 10)}${countSuffix}`;
    }
    const stats = resolveStats();
    let summaryHtml = "";
    if (stats && (stats.total.added > 0 || stats.total.deleted > 0 || stats.total.files > 0)) {
      const codeLines = stats.code.added + stats.code.deleted;
      const testLines = stats.test.added + stats.test.deleted;
      const totalLines = codeLines + testLines;
      const codePct = totalLines > 0 ? Math.round(codeLines / totalLines * 100) : stats.total.files > 0 ? Math.round(stats.code.files / stats.total.files * 100) : 0;
      const testPct = totalLines > 0 || stats.total.files > 0 ? Math.max(0, 100 - codePct) : 0;
      const codeLbl = label("diffCode", "代码", "Code");
      const testLbl = label("diffTest", "测试", "Tests");
      const totalLbl = label("diffTotal", "总计", "Total");
      summaryHtml = `
        <div class="t3-commit-summary-card">
          <div class="t3-commit-summary-row">
            <span class="t3-commit-summary-item">
              <span class="t3-commit-summary-lbl">${escapeHtml(codeLbl)}</span>
              <span class="t3-commit-summary-nums"><span class="t3-diff-add">+${stats.code.added}</span><span class="t3-diff-del">-${stats.code.deleted}</span></span>
            </span>
            <span class="t3-commit-summary-item">
              <span class="t3-commit-summary-lbl">${escapeHtml(testLbl)}</span>
              <span class="t3-commit-summary-nums"><span class="t3-diff-add">+${stats.test.added}</span><span class="t3-diff-del">-${stats.test.deleted}</span></span>
            </span>
            <span class="t3-commit-summary-item is-total">
              <span class="t3-commit-summary-lbl">${escapeHtml(totalLbl)}</span>
              <span class="t3-commit-summary-nums"><span class="t3-diff-add">+${stats.total.added}</span><span class="t3-diff-del">-${stats.total.deleted}</span></span>
            </span>
          </div>
          <div class="t3-commit-ratio-wrap">
            <div class="t3-commit-ratio-bar" aria-hidden="true">
              <div class="t3-commit-ratio-code" style="width:${codePct}%"></div>
              <div class="t3-commit-ratio-test" style="width:${testPct}%"></div>
            </div>
            <span class="t3-commit-ratio-meta">${escapeHtml(codeLbl)} ${codePct}% · ${escapeHtml(testLbl)} ${testPct}%</span>
          </div>
        </div>`;
    }
    const rawInsights = Array.isArray(res?.insights) ? res.insights : null;
    const insightHitsByFile = new Map();
    if (rawInsights) {
      for (const item of rawInsights) {
        const locs = Array.isArray(item?.locations) ? item.locations : [];
        for (const loc of locs) {
          const fp = String(loc?.file || "").trim();
          if (!fp) continue;
          insightHitsByFile.set(fp, (insightHitsByFile.get(fp) || 0) + 1);
        }
      }
    }
    let insightsHtml = "";
    const panelTitle = label("codeHealth", "代码体检", "Code Health");
    if (res?.insightsUnavailable || res?.diffUnavailable) {
      const unavailableLbl = label(
        "insightUnavailable",
        "补丁未加载或已截断，代码体检不可用",
        "Patch unavailable or truncated — code health check skipped"
      );
      insightsHtml = `
        <div class="t3-insights-panel is-unavailable">
          <div class="t3-insights-hdr">
            <span class="t3-insights-title">${escapeHtml(panelTitle)}</span>
          </div>
          <div class="t3-insight-unavailable">${escapeHtml(unavailableLbl)}</div>
        </div>`;
    } else if (!res?.remoteUnanalyzed && (rawInsights !== null || res?.isBranchDiff)) {
      const list = (rawInsights || []).filter((item) => item && typeof item === "object");
      const sorted = list.slice().sort((a, b) => {
        const rank = (x) => x.category === "over_defensive" ? 0 : 1;
        return rank(a) - rank(b);
      });
      const overLbl = label("insightOverDefensive", "过度防御", "Over-defensive");
      const optLbl = label("insightOptimizable", "可优化", "Optimizable");
      const cleanLbl = label("insightClean", "未检出明显过度防御或冗余信号", "No obvious over-defensive or redundant patterns");
      const hitsUnit = label("insightHits", "项", "hits");
      if (sorted.length === 0) {
        insightsHtml = `
          <div class="t3-insights-panel">
            <div class="t3-insights-hdr">
              <span class="t3-insights-title">${escapeHtml(panelTitle)}</span>
              <span class="t3-insights-clean">✓ ${escapeHtml(cleanLbl)}</span>
            </div>
          </div>`;
      } else {
        const itemsHtml = sorted.map((item) => {
          const isOver = item.category === "over_defensive";
          const catClass = isOver ? "over-defensive" : "optimizable";
          const catText = isOver ? overLbl : optLbl;
          const titleText = isEn ? item.titleEn || item.titleZh || item.id || "" : item.titleZh || item.titleEn || item.id || "";
          const detailText = isEn ? item.detailEn || item.detailZh || "" : item.detailZh || item.detailEn || "";
          const locs = Array.isArray(item.locations) ? item.locations : [];
          const cnt = Math.max(0, Number(item.count) || locs.length);
          const locsHtml = locs.length ? `<div class="t3-insight-locs">${locs.map((loc) => {
            const lf = String(loc?.file || "").trim();
            const ll = loc?.line != null && String(loc.line).trim() !== "" ? String(loc.line).trim() : "";
            const refText = ll ? `${lf}:${ll}` : lf;
            const snippet = String(loc?.snippet || "").trim();
            const tip = snippet ? `${refText} — ${snippet}` : refText;
            return `<button type="button" class="t3-insight-loc-btn" data-jump-file="${escapeHtml(lf)}" data-jump-line="${escapeHtml(ll)}" title="${escapeHtml(tip)}"><span class="t3-insight-loc-ref">${escapeHtml(refText)}</span>${snippet ? `<span class="t3-insight-loc-snippet">${escapeHtml(snippet)}</span>` : ""}</button>`;
          }).join("")}</div>` : "";
          return `
            <div class="t3-insight-item">
              <div class="t3-insight-item-hdr">
                <span class="t3-insight-tag ${catClass}">${escapeHtml(catText)}</span>
                <span class="t3-insight-item-title" title="${escapeHtml(titleText)}">${escapeHtml(titleText)}</span>
                ${cnt > 0 ? `<span class="t3-insight-item-cnt">×${cnt}</span>` : ""}
              </div>
              ${detailText ? `<div class="t3-insight-detail">${escapeHtml(detailText)}</div>` : ""}
              ${locsHtml}
            </div>`;
        }).join("");
        insightsHtml = `
          <div class="t3-insights-panel">
            <div class="t3-insights-hdr">
              <span class="t3-insights-title">${escapeHtml(panelTitle)} · ${escapeHtml(overLbl)} / ${escapeHtml(optLbl)}</span>
              <span class="t3-insights-count">${sorted.length} ${escapeHtml(hitsUnit)}</span>
            </div>
            <div class="t3-insights-list">${itemsHtml}</div>
          </div>`;
      }
    }
    const codeBadgeLbl = label("diffCode", "代码", "Code");
    const testBadgeLbl = label("diffTest", "测试", "Tests");
    const fileHitsUnit = label("insightHits", "项", "hits");
    const filesHtml = files.length ? `<div class="t3-commit-files">${files.map((f) => {
      const cat = f.category === "test" || f.category === "code" ? f.category : isTestPath(f.path) ? "test" : "code";
      const catLbl = cat === "test" ? testBadgeLbl : codeBadgeLbl;
      const hits = f.insightCount != null ? Math.max(0, Number(f.insightCount) || 0) : insightHitsByFile.get(String(f.path || "")) || 0;
      return `
              <div class="t3-commit-file" role="button" tabindex="0" data-file-path="${escapeHtml(f.path)}">
                <span class="t3-commit-file-left">
                  <span class="t3-file-cat-badge ${cat}">${escapeHtml(catLbl)}</span>
                  <span class="t3-commit-file-path" title="${escapeHtml(f.path)}">${escapeHtml(f.path)}</span>
                </span>
                <span class="t3-commit-file-right">
                  ${hits > 0 ? `<span class="t3-file-insight-badge">${hits} ${escapeHtml(fileHitsUnit)}</span>` : ""}
                  ${f.added != null ? `<span class="t3-diff-add">+${escapeHtml(f.added)}</span>` : ""}
                  ${f.deleted != null ? `<span class="t3-diff-del">-${escapeHtml(f.deleted)}</span>` : ""}
                </span>
              </div>`;
    }).join("")}</div>` : "";
    const patchHtml = res.patch ? `<div class="t3-patch-box">${formatColoredPatch(res.patch)}</div>` : "";
    const notice = res.diffUnavailable ? `<div class="t3-empty-msg">${escapeHtml(isEn ? "Diff unavailable or incomplete." : "变更详情不可用或不完整。")}</div>` : "";
    commitBodyEl.innerHTML = notice + summaryHtml + insightsHtml + filesHtml + patchHtml;
  }
  gitListEl.addEventListener("click", (e) => {
    const row = e.target?.closest(".t3-git-row");
    if (!row) return;
    const hash = row.getAttribute("data-hash");
    if (hash) void openCommitDetail(hash);
  });
  gitListEl.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" && e.key !== " ") return;
    const row = e.target?.closest(".t3-git-row");
    if (!row) return;
    e.preventDefault();
    const hash = row.getAttribute("data-hash");
    if (hash) void openCommitDetail(hash);
  });
  gitListEl.addEventListener("mouseover", (e) => {
    const trigger = e.target?.closest?.('[data-git-stat-trigger="commit"]');
    if (!trigger) return;
    if (trigger === activeStatPopoverTrigger) return;
    const hash = trigger.getAttribute("data-stat-hash");
    const entry = (latestGraph?.commits || []).find((c) => c.hash === hash);
    if (entry?.diffStats) showGitStatPopover(trigger, entry.diffStats);
  });
  gitListEl.addEventListener("mouseout", (e) => {
    if (!activeStatPopoverTrigger || !gitListEl.contains(activeStatPopoverTrigger)) return;
    const related = e.relatedTarget;
    if (!related || !activeStatPopoverTrigger.contains(related)) hideGitStatPopover();
  });
  gitListEl.addEventListener("mouseleave", hideGitStatPopover);
  gitListEl.addEventListener("scroll", hideGitStatPopover, { passive: true });
  if (branchDiffBarEl) {
    branchDiffBarEl.addEventListener("click", (e) => {
      const pill = e.target?.closest?.(".t3-git-branch-diff-pill");
      if (pill) void openBranchDiffDetail();
    });
    branchDiffBarEl.addEventListener("mouseover", (e) => {
      const trigger = e.target?.closest?.('[data-git-stat-trigger="branch-diff"]');
      if (!trigger || trigger === activeStatPopoverTrigger) return;
      if (latestGraph?.ok && !latestGraph.isRemoteGit && !latestGraph.remoteOnly && latestGraph.branchDiff?.diffStats) {
        showGitStatPopover(trigger, latestGraph.branchDiff.diffStats);
      }
    });
    branchDiffBarEl.addEventListener("mouseout", (e) => {
      if (!activeStatPopoverTrigger || !branchDiffBarEl.contains(activeStatPopoverTrigger)) return;
      const related = e.relatedTarget;
      if (!related || !activeStatPopoverTrigger.contains(related)) hideGitStatPopover();
    });
    branchDiffBarEl.addEventListener("mouseleave", hideGitStatPopover);
    branchDiffBarEl.addEventListener("focusin", (e) => {
      const trigger = e.target?.closest?.('[data-git-stat-trigger="branch-diff"]');
      if (!trigger) return;
      if (latestGraph?.ok && !latestGraph.isRemoteGit && !latestGraph.remoteOnly && latestGraph.branchDiff?.diffStats) {
        showGitStatPopover(trigger, latestGraph.branchDiff.diffStats);
      }
    });
    branchDiffBarEl.addEventListener("focusout", (e) => {
      if (!activeStatPopoverTrigger || !branchDiffBarEl.contains(activeStatPopoverTrigger)) return;
      const related = e.relatedTarget;
      if (!related || !activeStatPopoverTrigger.contains(related)) hideGitStatPopover();
    });
  }
  drawer.addEventListener("mouseleave", hideGitStatPopover);
  function clearPatchJumpHighlight() {
    activeDetailJumpKey = null;
    commitBodyEl.querySelectorAll(".is-active").forEach((el) => el.classList.remove("is-active"));
    commitBodyEl.querySelectorAll(".is-highlighted").forEach((el) => el.classList.remove("is-highlighted"));
    commitBodyEl.querySelectorAll(".is-line-highlighted").forEach((el) => el.classList.remove("is-line-highlighted"));
  }
  function jumpToPatchLocation(filePath, lineNum, clickedEl) {
    const targetFile = String(filePath || "").trim();
    const targetLine = lineNum != null && String(lineNum).trim() !== "" ? String(lineNum).trim() : "";
    if (!targetFile) return;
    const key = `${targetFile}:${targetLine}`;
    if (activeDetailJumpKey === key) {
      clearPatchJumpHighlight();
      return;
    }
    clearPatchJumpHighlight();
    activeDetailJumpKey = key;
    const norm = (p) => String(p || "").replace(/\\/g, "/").replace(/^(?:\.\/|[ab]\/)/, "");
    const targetNorm = norm(targetFile);
    if (clickedEl) clickedEl.classList.add("is-active");
    commitBodyEl.querySelectorAll(".t3-commit-file").forEach((el) => {
      const fp = el.getAttribute("data-file-path") || "";
      if (fp === targetFile || norm(fp) === targetNorm) el.classList.add("is-active");
    });
    let matchedSection = null;
    for (const sec of commitBodyEl.querySelectorAll(".t3-patch-file")) {
      const pf = sec.getAttribute("data-diff-file") || sec.getAttribute("data-patch-file") || "";
      if (pf === targetFile || targetNorm && norm(pf) === targetNorm) {
        matchedSection = sec;
        break;
      }
    }
    if (!matchedSection) return;
    matchedSection.classList.add("is-highlighted");
    let matchedLine = null;
    if (targetLine) {
      for (const ln of matchedSection.querySelectorAll(".t3-patch-line")) {
        if (ln.getAttribute("data-patch-line") === targetLine) {
          matchedLine = ln;
          break;
        }
      }
    }
    if (matchedLine) {
      matchedLine.classList.add("is-line-highlighted");
      if (typeof matchedLine.scrollIntoView === "function") matchedLine.scrollIntoView({ block: "nearest" });
    } else if (typeof matchedSection.scrollIntoView === "function") {
      matchedSection.scrollIntoView({ block: "nearest" });
    }
  }
  commitBodyEl.addEventListener("click", (e) => {
    const target = e.target;
    const locBtn = target?.closest?.(".t3-insight-loc-btn");
    if (locBtn) {
      jumpToPatchLocation(locBtn.getAttribute("data-jump-file"), locBtn.getAttribute("data-jump-line"), locBtn);
      return;
    }
    const fileRow = target?.closest?.(".t3-commit-file");
    if (fileRow) {
      jumpToPatchLocation(fileRow.getAttribute("data-file-path"), "", fileRow);
    }
  });
  commitBodyEl.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" && e.key !== " ") return;
    const fileRow = e.target?.closest?.(".t3-commit-file");
    if (!fileRow) return;
    e.preventDefault();
    jumpToPatchLocation(fileRow.getAttribute("data-file-path"), "", fileRow);
  });
  document.getElementById("t3-commit-close")?.addEventListener("click", () => {
    clearCommitPaneDom();
    renderGitGraphList();
  });
  searchInput.addEventListener("input", () => {
    if (drawerOpen) renderGitGraphList();
  });
  var gitGraphReqSeq = 0;
  async function refreshGitGraph(force = false) {
    if (!drawerOpen && !force) return;
    const reqSeq = ++gitGraphReqSeq;
    const hint = getRouteHint();
    const fbSnap = getFallbackCwd();
    const branchSnap = lastRemotePayload?.branch || null;
    const threadSnap = lastRemotePayload?.threadId || null;
    const initialRouteEnv = extractEnvironmentIdFromRouteHint(hint);
    const localEnv = typeof hudLocalQuotaEnvironmentId === "string" ? hudLocalQuotaEnvironmentId : "";
    const isForeignEnv = (env) => Boolean(env && localEnv && typeof isConfirmedLocalQuotaEnv === "function" && !isConfirmedLocalQuotaEnv(env));
    const knownRemoteEnv = isForeignEnv(fbSnap?.environmentId || "") ? fbSnap.environmentId : isForeignEnv(initialRouteEnv) ? initialRouteEnv : typeof isRemoteMainSession === "function" && isRemoteMainSession() ? fbSnap?.environmentId || initialRouteEnv : "";
    let graph = knownRemoteEnv ? { ok: false, remoteOnly: true, environmentId: knownRemoteEnv, remoteCwd: fbSnap?.cwd || "(remote)", error: "Remote workspace" } : await callBackend("getGitGraph", hint, 120, fbSnap);
    if (reqSeq !== gitGraphReqSeq || !drawerOpen || getRouteHint() !== hint) return;
    if (graph && !graph.ok && graph.remoteOnly) {
      const routeEnv = extractEnvironmentIdFromRouteHint(hint);
      const envId = fbSnap?.environmentId || graph.environmentId || routeEnv;
      const target = routeEnv && !/^\/?_t3_env_\//.test(hint) ? "/_t3_env_/" + hint.replace(/^\//, "") : hint;
      const routeThread = extractLastThreadIdFromHint(target);
      if (routeEnv && routeEnv !== envId || routeThread && threadSnap && threadSnap !== routeThread) return;
      const threadId = threadSnap || routeThread || "";
      const projectedCwd = () => getHudRemoteProject({ environmentId: envId, threadId })?.projectRoot || readFiberThreadProjection(target)?.gitCwd || "";
      const directCwd = fbSnap?.cwd || (graph.remoteCwd && graph.remoteCwd !== "(remote)" ? graph.remoteCwd : "");
      const cwd = directCwd || projectedCwd();
      if (envId && cwd) {
        try {
          const remote = await fetchRemoteGitBundle(envId, cwd, branchSnap, { threadId });
          const current = getFallbackCwd();
          if (reqSeq !== gitGraphReqSeq || !drawerOpen || getRouteHint() !== hint || (fbSnap?.environmentId || current?.environmentId) && getFallbackCwd()?.environmentId !== envId || (fbSnap?.cwd || current?.cwd) && current?.cwd !== cwd || !directCwd && !current?.cwd && projectedCwd() !== cwd || (threadSnap || lastRemotePayload?.threadId) && lastRemotePayload?.threadId !== threadId || (threadSnap || branchSnap) && (lastRemotePayload?.branch || null) !== branchSnap) {
            return;
          }
          if (remote) {
            graph = { ...remote, threadId: remote.threadId || threadId || null, environmentId: envId, repoPath: remote.repoPath || cwd };
          }
        } catch {
        }
        if (reqSeq !== gitGraphReqSeq || !drawerOpen || getRouteHint() !== hint) return;
      }
    }
    latestGraph = graph;
    lastLoadedGraphThreadId = graph?.threadId || threadSnap || null;
    renderGitGraphList();
  }

  // src/renderer/sse-events.ts
  function createSseFrameParser(onEvent) {
    let lineBuf = "";
    let lastEventId = "";
    let pendingId = null;
    let pendingEvent = "";
    let dataLines = [];
    const dispatch = () => {
      if (!pendingEvent && dataLines.length === 0) {
        pendingId = null;
        return;
      }
      if (pendingId != null) lastEventId = pendingId;
      pendingId = null;
      const rawData = dataLines.join("\n");
      let data = rawData;
      if (rawData) {
        try {
          data = JSON.parse(rawData);
        } catch {
          data = rawData;
        }
      }
      const ev = {
        id: lastEventId,
        event: pendingEvent || "message",
        data,
        rawData
      };
      pendingEvent = "";
      dataLines = [];
      onEvent(ev);
    };
    const processLine = (line) => {
      if (line === "") {
        dispatch();
        return;
      }
      if (line.startsWith(":")) return;
      const colon = line.indexOf(":");
      const field = colon >= 0 ? line.slice(0, colon) : line;
      let value = colon >= 0 ? line.slice(colon + 1) : "";
      if (value.startsWith(" ")) value = value.slice(1);
      if (field === "id") {
        if (!value.includes("\0")) pendingId = value;
      } else if (field === "event") {
        pendingEvent = value;
      } else if (field === "data") {
        dataLines.push(value);
      }
    };
    const feed = (chunk) => {
      let text = lineBuf + chunk;
      lineBuf = "";
      for (; ; ) {
        let idx = -1;
        let termLen = 0;
        for (let i = 0; i < text.length; i++) {
          const ch = text[i];
          if (ch === "\n") {
            idx = i;
            termLen = 1;
            break;
          }
          if (ch === "\r") {
            if (i === text.length - 1) {
              idx = -1;
              break;
            }
            idx = i;
            termLen = text[i + 1] === "\n" ? 2 : 1;
            break;
          }
        }
        if (idx < 0) break;
        const line = text.slice(0, idx);
        text = text.slice(idx + termLen);
        processLine(line);
      }
      lineBuf = text;
    };
    const reset = () => {
      lineBuf = "";
      pendingId = null;
      pendingEvent = "";
      dataLines = [];
    };
    const flush = () => {
      reset();
    };
    return {
      feed,
      flush,
      reset,
      getLastEventId: () => lastEventId,
      setLastEventId: (id) => {
        lastEventId = String(id || "");
      }
    };
  }
  function defaultHudBridgeConfig() {
    try {
      const w = window;
      return w.__t3HubSidecarBridge || w.__t3HudHttpConfig || w.__t3HudOverrideRpc || null;
    } catch {
      return null;
    }
  }
  function startHudSseClient(opts) {
    const fetchFn = opts.fetchFn || (typeof fetch === "function" ? fetch : null);
    const throttleMs = opts.throttleMs != null && opts.throttleMs >= 0 ? opts.throttleMs : 200;
    const retryBaseMs = opts.retryBaseMs != null && opts.retryBaseMs > 0 ? opts.retryBaseMs : 1e3;
    const retryMaxMs = opts.retryMaxMs != null && opts.retryMaxMs >= retryBaseMs ? opts.retryMaxMs : 3e4;
    let disposed2 = false;
    let stopped = false;
    let connected = false;
    let controller = null;
    let reader = null;
    let sleepTimer = null;
    let sleepResolve = null;
    let throttleTimer = null;
    let pendingKinds = new Set();
    let lastEventId = "";
    const isGone = () => disposed2 || stopped || (opts.isDisposed ? opts.isDisposed() : false);
    const isHiddenNow = () => {
      try {
        return opts.isHidden ? opts.isHidden() : typeof document !== "undefined" && document.hidden;
      } catch {
        return false;
      }
    };
    const flushPending = () => {
      throttleTimer = null;
      const kinds = pendingKinds;
      pendingKinds = new Set();
      if (isGone()) return;
      if (kinds.has("telemetry") || kinds.has("resync")) {
        try {
          opts.onTelemetryChanged();
        } catch {
        }
      }
      if (isGone()) return;
      if (kinds.has("quota") || kinds.has("resync")) {
        try {
          opts.onQuotaUpdated();
        } catch {
        }
      }
    };
    const schedule = (kind) => {
      if (isGone()) return;
      pendingKinds.add(kind);
      if (!throttleTimer) throttleTimer = setTimeout(flushPending, throttleMs);
    };
    const handleEvent = (ev) => {
      if (isGone()) return;
      lastEventId = ev.id;
      try {
        opts.onEvent?.(ev);
      } catch {
      }
      if (isGone()) return;
      try {
        if (typeof window !== "undefined" && typeof CustomEvent === "function") {
          window.dispatchEvent(new CustomEvent("t3-hub-sse-event", { detail: ev }));
        }
      } catch {
      }
      if (isGone()) return;
      if (ev.event === "telemetry:changed") schedule("telemetry");
      else if (ev.event === "quota:updated") schedule("quota");
      else if (ev.event === "resync") schedule("resync");
    };
    const wakeSleep = () => {
      if (sleepTimer) {
        clearTimeout(sleepTimer);
        sleepTimer = null;
      }
      const resolve = sleepResolve;
      sleepResolve = null;
      resolve?.();
    };
    const sleep = (ms) => new Promise((resolve) => {
      sleepResolve = resolve;
      sleepTimer = setTimeout(() => {
        sleepTimer = null;
        sleepResolve = null;
        resolve();
      }, ms);
    });
    const run = async () => {
      let attempt = 0;
      while (!isGone()) {
        const cfg = opts.getConfig ? opts.getConfig() : defaultHudBridgeConfig();
        if (!fetchFn || !cfg?.url || !cfg.token) {
          stopped = true;
          break;
        }
        let connParser = null;
        controller = typeof AbortController === "function" ? new AbortController() : null;
        try {
          const headers = {
            Accept: "text/event-stream",
            "X-T3-Hud-Token": cfg.token
          };
          if (lastEventId) headers["Last-Event-ID"] = lastEventId;
          const res = await fetchFn(cfg.url.replace(/\/+$/, "") + "/events", {
            headers,
            ...controller ? { signal: controller.signal } : {}
          });
          if (isGone()) break;
          if (res.status === 404 || res.status === 403) {
            stopped = true;
            break;
          }
          if (!res.ok) throw new Error(`HUD SSE /events HTTP ${res.status}`);
          const body = res.body;
          if (!body || typeof body.getReader !== "function") throw new Error("HUD SSE /events body unavailable");
          connected = true;
          attempt = 0;
          connParser = createSseFrameParser(handleEvent);
          connParser.setLastEventId(lastEventId);
          reader = body.getReader();
          const decoder = typeof TextDecoder === "function" ? new TextDecoder() : null;
          for (; ; ) {
            const part = await reader.read();
            if (isGone()) break;
            if (part.done) break;
            const chunk = decoder ? decoder.decode(part.value, { stream: true }) : String(part.value ?? "");
            if (chunk && !isGone()) connParser.feed(chunk);
            if (isGone()) break;
          }
        } catch {
          if (isGone()) break;
        } finally {
          connParser?.reset();
          connParser = null;
          connected = false;
          try {
            reader?.releaseLock();
          } catch {
          }
          reader = null;
          controller = null;
        }
        if (isGone()) break;
        const backoff = Math.min(retryMaxMs, retryBaseMs * 2 ** attempt);
        attempt++;
        const jitter = Math.floor(Math.random() * 250);
        const delay = isHiddenNow() ? Math.max(backoff + jitter, 5e3) : backoff + jitter;
        await sleep(delay);
      }
    };
    void run();
    return {
      isConnected: () => connected && !isGone(),
      onVisible: () => {
        if (!isGone()) wakeSleep();
      },
      dispose: () => {
        if (disposed2) return;
        disposed2 = true;
        connected = false;
        if (throttleTimer) {
          clearTimeout(throttleTimer);
          throttleTimer = null;
        }
        pendingKinds.clear();
        wakeSleep();
        try {
          controller?.abort();
        } catch {
        }
        controller = null;
        try {
          void reader?.cancel()?.catch(() => {
          });
        } catch {
        }
        reader = null;
      }
    };
  }

  // src/renderer/lifecycle.ts
  let statsInFlight = false;
  var statsRequestSeq = 0;
  async function refreshStats(routeChanged = false) {
    if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
    if (onRouteMaybeChanged()) return;
    const self = refreshStats;
    const readLive = () => typeof readLiveT3State === "function" ? readLiveT3State() : null;
    const observeSelection = (live) => {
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
      latestStats = null;
      lastRemotePayload = null;
      lastTopbarSig = "";
      if (typeof hideGitStatPopover === "function") hideGitStatPopover();
      if (typeof clearCommitPaneDom === "function") clearCommitPaneDom();
      if (typeof resetSubagentPaneState === "function") resetSubagentPaneState(true);
      if (typeof branchDiffReqSeq === "number") branchDiffReqSeq = branchDiffReqSeq + 1;
      if (typeof latestGraph !== "undefined") latestGraph = null;
      if (typeof branchDiffBarEl !== "undefined" && branchDiffBarEl) {
        branchDiffBarEl.classList.add("hidden");
        branchDiffBarEl.innerHTML = "";
      }
      renderTopbarStats({ ok: false, routeReset: true });
    }
    try {
      let stats = null;
      const routeEnv = typeof extractEnvironmentIdFromRouteHint === "function" ? extractEnvironmentIdFromRouteHint(hint) : "";
      try {
        stats = routeEnv && hudLocalQuotaEnvironmentId && !isConfirmedLocalQuotaEnv(routeEnv) ? { ok: false, isRemote: true } : await callBackend("getThreadStats", hint);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err || "rpc_failed");
        stats = { ok: false, error: msg };
      }
      if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
      if (!isCurrentStatsSnapshot(requestId, statsRequestSeq, hint, getRouteHint())) return;
      let remotePayloadCandidate = null;
      if (!stats?.ok && !stats?.nonThreadRoute) {
        try {
          const target = routeEnv && !/^\/?_t3_env_\//.test(hint) ? "/_t3_env_/" + hint.replace(/^\//, "") : hint;
          const candidate = readFiberThreadProjection(target);
          let proj = routeEnv && candidate?.environmentId !== routeEnv ? null : candidate;
          const remote = routeEnv && (hudLocalQuotaEnvironmentId ? !isConfirmedLocalQuotaEnv(routeEnv) : stats?.isRemote === true);
          if (remote && (!proj || !proj.turns.length && !proj.contextUsage) && typeof window.__t3HudRemoteRpc === "function") {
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
            if (proj.isServerThread === false || !proj.isRunning && !(proj.contextUsage && proj.contextUsage.usedTokens > 0) && Array.isArray(proj.turns) && proj.turns.length === 0) {
              stats = { ok: false, nonThreadRoute: "new", isDraftThread: true };
            } else {
              let priced = null;
              try {
                priced = await callBackend("priceRemoteProjection", proj);
              } catch {
                priced = null;
              }
              if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
              if (priced && priced.ok) {
                const needsRuntime = !priced.taskRuntime || priced.taskRuntime.startedAtMs == null && priced.taskRuntime.elapsedMs == null;
                const needsDescendants = !Array.isArray(priced.descendantChildThreadIds);
                const fb = needsRuntime || needsDescendants ? buildLocalProjectionFallback(proj) : null;
                stats = fb?.ok ? {
                  ...priced,
                  taskRuntime: needsRuntime ? fb.taskRuntime : priced.taskRuntime,
                  descendantChildThreadIds: needsDescendants ? fb.descendantChildThreadIds : priced.descendantChildThreadIds,
                  subagents: Array.isArray(priced.subagents) && priced.subagents.length ? priced.subagents : fb.subagents
                } : priced;
              } else {
                stats = buildLocalProjectionFallback(proj);
              }
            }
          }
        } catch {
        }
      }
      if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
      if (!isCurrentStatsSnapshot(requestId, statsRequestSeq, hint, getRouteHint())) return;
      const liveAfter = readLive();
      const afterSelectionSig = observeSelection(liveAfter);
      const currentSelectedProvider = String(liveAfter?.selectedProvider || "");
      if (self._selectionSeq !== requestedSelectionSeq || afterSelectionSig && requestedSelectionSig !== afterSelectionSig || currentSelectedProvider && requestedProvider !== currentSelectedProvider) {
        pendingFastRefresh = true;
        return;
      }
      const hudProvidersCompat = (a, b) => {
        const la = String(a || "").trim().toLowerCase();
        const lb = String(b || "").trim().toLowerCase();
        if (!la || !lb) return false;
        if (la === lb) return true;
        return la === "acpregistry" && lb.startsWith("acpregistry_") || lb === "acpregistry" && la.startsWith("acpregistry_");
      };
      if (currentSelectedProvider && stats?.ok && stats?.provider && !hudProvidersCompat(stats.provider, currentSelectedProvider)) {
        const mismatchKey = `${hint}:${currentSelectedProvider}`;
        if (self._mismatchKey !== mismatchKey) {
          self._mismatchKey = mismatchKey;
          pendingFastRefresh = true;
          return;
        }
        const selModel = liveAfter?.selectedModel || null;
        const estMax = currentSelectedProvider === "antigravity" ? /opus|sonnet|haiku|claude/i.test(String(selModel || "")) ? 1e6 : 1048576 : currentSelectedProvider === "muse" ? 1007997 : null;
        stats = {
          ...stats,
          provider: currentSelectedProvider,
          model: selModel,
          isRunning: false,
          activeTurnIds: [],
          speed: { ...stats.speed, lastDecodeTps: null, prevDecodeTps: null, currentTurnEstimateTps: null, durationSec: null },
          cache: { ...stats.cache, turnRate: null, lastTurnRate: null, prevTurnRate: null, lastCallRate: null, displayRate: stats.cache?.sessionRate ?? null },
          tokens: { ...stats.tokens, contextUsed: null, contextCleared: false, contextUpdatedMs: null, contextMax: estMax, contextMaxSource: estMax != null ? "estimated" : null }
        };
      } else {
        self._mismatchKey = "";
      }
      if (typeof isActiveHudInstance === "function" && !isActiveHudInstance()) return;
      lastRemotePayload = remotePayloadCandidate;
      renderTopbarStats(stats || { ok: false });
      if (routeChanged || stats?.ok && lastLoadedGraphThreadId && stats.threadId !== lastLoadedGraphThreadId) {
        if (drawerOpen) {
          if (typeof hideGitStatPopover === "function") hideGitStatPopover();
          clearCommitPaneDom();
          latestGraph = null;
          if (branchDiffBarEl) {
            branchDiffBarEl.classList.add("hidden");
            branchDiffBarEl.innerHTML = "";
          }
          void refreshGitGraph(true);
        } else if (latestGraph || gitListEl.childElementCount > 0 || branchDiffBarEl && !branchDiffBarEl.classList.contains("hidden")) {
          clearGitDrawerDom();
        }
      }
    } catch {
    } finally {
      if (requestId === statsRequestSeq) {
        statsInFlight = false;
        if (pendingFastRefresh && (typeof isActiveHudInstance === "function" ? isActiveHudInstance() : !disposed) && !document.hidden && typeof scheduleTrailingFastRefresh === "function") {
          scheduleTrailingFastRefresh();
        }
      }
    }
  }
  function installHudSelectionObservers() {
    const events = ["click", "keydown", "input", "change"];
    const self = refreshStats;
    const observe = () => {
      if (disposed) return;
      self._observeSelection?.(readLiveT3State());
    };
    const onSelectionEvent = () => {
      observe();
      if (typeof queueMicrotask === "function") queueMicrotask(observe);
    };
    for (const event of events) document.addEventListener(event, onSelectionEvent, true);
    return () => {
      for (const event of events) document.removeEventListener(event, onSelectionEvent, true);
    };
  }
  function toggleDrawer(forceState) {
    const nextOpen = typeof forceState === "boolean" ? forceState : !drawerOpen;
    if (nextOpen && !isChatComposerVisibleAndUncovered(findComposerShell())) return;
    drawerOpen = nextOpen;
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
  function onKeyDown(e) {
    if (e.altKey && !e.metaKey && !e.ctrlKey && e.code === "KeyG") {
      e.preventDefault();
      toggleDrawer();
    } else if (e.key === "Escape") {
      if (subPanePlanOpen) setSubagentPlanOpen(false, false);
      if (drawerOpen) toggleDrawer(false);
    }
  }
  window.addEventListener("keydown", onKeyDown);
  var sseClient = null;
  var sseTelemetryDirtyWhileHidden = false;
  function onHudVisibilityChange() {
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
  let layoutSyncTimer = null;
  var layoutRafId = 0;
  function runLayoutSync() {
    layoutRafId = 0;
    if (disposed || document.hidden) return;
    updateLayoutPosition();
  }
  function scheduleLayoutSync() {
    if (disposed || document.hidden || layoutSyncTimer || layoutRafId) return;
    layoutSyncTimer = setTimeout(() => {
      layoutSyncTimer = null;
      if (!disposed && !document.hidden && !layoutRafId) {
        layoutRafId = requestAnimationFrame(runLayoutSync);
      }
    }, 160);
  }
  var cachedChatCol = null;
  var streamDomDirty = true;
  var domMutationRafId = 0;
  var domMutationPending = false;
  function getChatColumn() {
    if (cachedChatCol && cachedChatCol.isConnected) return cachedChatCol;
    cachedChatCol = document.querySelector("[data-chat-column]");
    return cachedChatCol;
  }
  function removeStalePromptGhost() {
    if (typeof document.querySelectorAll !== "function") return;
    document.querySelectorAll("#t3-hud-prompt-ghost").forEach((el) => {
      const ph = el.parentElement?.querySelector(
        '[data-placeholder],[data-lexical-placeholder],[data-slot="composer-placeholder"]'
      );
      if (ph && ph.style.visibility === "hidden") ph.style.visibility = "";
      el.remove();
    });
  }
  if (!popoutScope) removeStalePromptGhost();
  function onRouteMaybeChanged() {
    const next = getRouteHint();
    if (next !== currentPathHint) {
      currentPathHint = next;
      void refreshStats(true);
      scheduleLayoutSync();
      return true;
    }
    scheduleLayoutSync();
    return false;
  }
  var origPushState = history.pushState;
  var hudPushState = function(...args) {
    origPushState.apply(this, args);
    if (!disposed) onRouteMaybeChanged();
  };
  var origReplaceState = history.replaceState;
  var hudReplaceState = function(...args) {
    origReplaceState.apply(this, args);
    if (!disposed) onRouteMaybeChanged();
  };
  history.pushState = hudPushState;
  history.replaceState = hudReplaceState;
  function restoreHistory() {
    if (history.pushState === hudPushState) history.pushState = origPushState;
    if (history.replaceState === hudReplaceState) history.replaceState = origReplaceState;
  }
  window.addEventListener("hashchange", onRouteMaybeChanged);
  window.addEventListener("popstate", onRouteMaybeChanged);
  window.addEventListener("storage", onRouteMaybeChanged);
  window.addEventListener("resize", scheduleLayoutSync);
  window.addEventListener("resize", hideGitStatPopover);
  window.addEventListener("blur", hideGitStatPopover);
  var lastPickerSig = "";
  var lastPickerModelSig = "";
  var lastQuotaInput = null;
  var stopSelectionObservers = installHudSelectionObservers();
  function runRouteWatch() {
    if (disposed || document.hidden) return;
    if (!unsubscribeRouter) ensureRouterSubscription();
    const next = getRouteHint();
    if (next !== currentPathHint) {
      currentPathHint = next;
      void refreshStats(true);
      return;
    }
    const live = readLiveT3State();
    refreshStats._observeSelection?.(live);
    const mSig = `${live.selectedProvider || ""}:${live.selectedModel || ""}`;
    const pSig = `${mSig}:${live.usage?.contextWindow?.usedTokens ?? ""}`;
    const quotaInput = [live.environmentId, live.usage?.providers, live.usage?.sources, live.usage?.usageLimitSources];
    const quotaChanged = !lastQuotaInput || quotaInput.some((value, index) => value !== lastQuotaInput[index]);
    lastQuotaInput = quotaInput;
    if (pSig !== lastPickerSig || quotaChanged) {
      const pickerChanged = mSig !== lastPickerModelSig;
      lastPickerSig = pSig;
      lastPickerModelSig = mSig;
      if (latestStats) {
        const pickerCompat = (a, b) => {
          const la = String(a || "").trim().toLowerCase();
          const lb = String(b || "").trim().toLowerCase();
          if (!la || !lb) return false;
          if (la === lb) return true;
          return la === "acpregistry" && lb.startsWith("acpregistry_") || lb === "acpregistry" && la.startsWith("acpregistry_");
        };
        if (latestStats.ok && pickerChanged && live.selectedProvider && latestStats.provider && !pickerCompat(latestStats.provider, live.selectedProvider)) {
          latestStats = {
            ...latestStats,
            provider: String(live.selectedProvider),
            model: live.selectedModel || null,
            isRunning: false,
            speed: { ...latestStats.speed, lastDecodeTps: null, prevDecodeTps: null, currentTurnEstimateTps: null, durationSec: null },
            cache: { ...latestStats.cache, turnRate: null, lastTurnRate: null, prevTurnRate: null, lastCallRate: null, displayRate: latestStats.cache?.sessionRate ?? null },
            tokens: { ...latestStats.tokens, contextUsed: null, contextMax: null, contextMaxSource: null }
          };
        } else if (latestStats.ok && pickerChanged && live.selectedModel && (!live.selectedProvider || String(latestStats.provider || "") === String(live.selectedProvider))) {
          latestStats = { ...latestStats, model: live.selectedModel };
        }
        if (latestStats) renderTopbarStats(latestStats);
      }
      if (pickerChanged) void refreshStats(false);
    }
  }
  function isHudOwnNode(node) {
    if (!node) return false;
    const el = node.nodeType === 1 ? node : node.parentElement;
    if (!el) return false;
    return root.contains(el);
  }
  function flushDomMutationFrame() {
    domMutationRafId = 0;
    if (disposed || document.hidden) {
      domMutationPending = false;
      return;
    }
    const relevant = domMutationPending;
    domMutationPending = false;
    if (relevant || statsInFlight) refreshStats._observeSelection?.(readLiveT3State());
    if (!relevant) return;
    const next = getRouteHint();
    if (next !== currentPathHint) {
      currentPathHint = next;
      void refreshStats(true);
    }
    scheduleLayoutSync();
  }
  var domObserver = new MutationObserver((records) => {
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
    subtree: true
  });
  var streamRouteSnap = currentPathHint;
  var lastFastRefreshAt = 0;
  var pendingFastRefresh = false;
  var trailingFastRefreshTimer = null;
  function clearActiveStreamSamples() {
    streamSampler = createHudStreamSampler();
    liveStreamTps = null;
  }
  function resetLiveStreamSampler(route = currentPathHint) {
    if (route === streamRouteSnap) return;
    clearActiveStreamSamples();
    streamRouteSnap = route;
    lastIdleMessageId = "";
    lastIdleTextLen = 0;
    lastFastRefreshAt = 0;
  }
  function scheduleTrailingFastRefresh() {
    if (typeof setTimeout !== "function") {
      pendingFastRefresh = true;
      return;
    }
    if (statsInFlight) {
      pendingFastRefresh = true;
      return;
    }
    if (trailingFastRefreshTimer) return;
    const now = () => typeof performance === "object" && performance !== null && typeof performance.now === "function" ? performance.now() : Date.now();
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
  function estimateRenderedTokens(str) {
    if (!str) return 0;
    let cjk = 0;
    const len = str.length;
    for (let i = 0; i < len; i++) {
      if (str.charCodeAt(i) > 11904) cjk++;
    }
    return cjk * 0.72 + (len - cjk) * 0.27;
  }
  function runStreamWatch() {
    if (disposed || document.hidden) return;
    const routeNow = getRouteHint();
    if (routeNow !== streamRouteSnap) {
      currentPathHint = routeNow;
      resetLiveStreamSampler(routeNow);
      latestStats = null;
      lastTopbarSig = "";
      renderTopbarStats({ ok: false });
      streamDomDirty = true;
      void refreshStats(true);
      return;
    }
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
      lastIdleMessageId = String(assistantSnapshot?.messageId || "");
      lastIdleTextLen = assistantSnapshot?.text.length || 0;
      if (latestStats && assistantSnapshot && (isNewMessage || isGrowing)) {
        pendingFastRefresh = true;
        scheduleTrailingFastRefresh();
      }
    }
    if (latestStats?.isRunning === true && assistantSnapshot) {
      lastIdleMessageId = assistantSnapshot.messageId;
      lastIdleTextLen = Math.max(lastIdleTextLen, assistantSnapshot.text.length);
    }
    const isUnboundedUntrusted = Boolean(assistantSnapshot?.unboundedNoUser);
    const isBaselineMessage = Boolean(
      turnSpeedState.baselineCaptured && turnSpeedState.baselineMessageId && assistantSnapshot?.messageId === turnSpeedState.baselineMessageId
    );
    const sample = advanceHudStreamSampler(
      streamSampler,
      assistantSnapshot,
      now,
      canSampleHudStream(latestStats, assistantSnapshot) && !isUnboundedUntrusted && !isBaselineMessage,
      estimateRenderedTokens
    );
    if (streamSampler.samples.length > 0 && latestStats?.provider) {
      streamSampler.provider = String(latestStats.provider);
    }
    liveStreamTps = sample.liveTps;
    if (sample.changed && latestStats) renderTopbarStats(latestStats);
    if (sample.stalled) void refreshStats(false);
  }
  var unifiedTickCount = 0;
  var unifiedTicker = setInterval(() => {
    if (disposed || document.hidden) return;
    runStreamWatch();
    unifiedTickCount++;
    if (unifiedTickCount % 2 === 0) runRouteWatch();
  }, 260);
  var pollTimer = null;
  async function pollLoop() {
    if (disposed) return;
    if (!document.hidden) {
      await refreshStats(false);
    }
    if (disposed) return;
    const delay = latestStats?.isRunning || latestStats?.taskRuntime?.isRunning || liveStreamTps != null ? 850 : sseClient?.isConnected() ? 15e3 : 3500;
    pollTimer = setTimeout(() => void pollLoop(), delay);
  }
  var stopThreadPortals = popoutScope ? null : watchThreadPortals(previousDrawers);
  window.__t3HudCleanup = () => {
    disposed = true;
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
    }
    unsubscribeRouter = null;
    cachedRouter = null;
    clearInterval(unifiedTicker);
    try {
      sseClient?.dispose();
    } catch {
    }
    sseClient = null;
    if (domMutationRafId) {
      cancelAnimationFrame(domMutationRafId);
      domMutationRafId = 0;
    }
    domMutationPending = false;
    streamDomDirty = false;
    cachedChatCol = null;
    clearExternalQuotaPendingTimer();
    externalQuotaPendingRetries = 0;
    invalidateAgyManualProbe();
    cleanupSubagentPane();
    observedSubComposer = null;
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
  // Boot: load language config, resolve language, then start polling
  void (async () => {
    void (async () => {
      try {
        if (disposed || window.__t3SidecarHub) return;
        if (!window.__t3HubDrawerEmbedded && typeof window.__t3HubRpc === "function") {
          const res = await window.__t3HubRpc("hub:getDrawerScript", {});
          if (disposed || window.__t3SidecarHub || window.__t3HubDrawerEmbedded) return;
          if (res?.ok && typeof res.code === "string" && res.code) {
            const hadMountFn = typeof window.__t3MountSidecarHub === "function";
            const prevMountFn = window.__t3MountSidecarHub;
            window.__t3HubDrawerLoading = true;
            try {
              const hostInject = window.__t3HubInjectDrawerScript ?? window.__t3HudBridge?.injectDrawerScript;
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
            const mountReady = typeof window.__t3MountSidecarHub === "function" && (!hadMountFn || window.__t3MountSidecarHub !== prevMountFn);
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
    hudLang = resolveLang();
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
          onQuotaUpdated: () => refreshExternalQuotas(false, false, false, true)
        });
      } catch {
        sseClient = null;
      }
    }
    pollTimer = setTimeout(() => void pollLoop(), 1200);
  })();
})();

})(window, document, typeof history === "undefined" ? window.history : history, null);
