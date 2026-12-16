import type { ThreadSnapshots } from "./window-scope";
import type { HudWsRpcState } from "./types";

interface TrackedWebSocketCtor {
  new (url: string | URL, protocols?: string | string[]): WebSocket;
  prototype: WebSocket;
  __t3HudTracked?: boolean;
  __t3HudOriginal?: TrackedWebSocketCtor;
}

interface TrackedSendFn {
  (this: WebSocket, data: string | ArrayBufferLike | Blob | ArrayBufferView): void;
  __t3HudTrackedSend?: boolean;
  __t3HudOriginalSend?: WebSocket["send"];
}

interface InternalWsRpcState extends HudWsRpcState {
  origWebSocket?: TrackedWebSocketCtor;
  origSend?: WebSocket["send"];
  sockets?: Iterable<WebSocket>;
  byEnvironment?: Map<string, WebSocket> | Record<string, WebSocket>;
}

interface PendingRpcEntry {
  socket: WebSocket;
  tag: string;
  resolve: (result: { ok: boolean; value?: Record<string, unknown>; error?: string }) => void;
  timer: ReturnType<typeof setTimeout>;
}

let releaseWsRpc: (() => void) | undefined;
export function disposeWsRpc(): void {
  releaseWsRpc?.();
}

// Released v7 keeps its sockets and native send private. Its newest claim
// detaches every tracked socket synchronously and restores send only while
// v7 still owns the prototype. Observe just that detach, before wrapping it.
function releaseV7(proto: WebSocket, claim: () => () => void, migratedSockets: WebSocket[]): void {
  const descriptor = Object.getOwnPropertyDescriptor(proto, "removeEventListener");
  const remove = proto.removeEventListener;
  const observeDetach = function (this: WebSocket, ...args: Parameters<typeof remove>): void {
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

// Install in the main world on every UI injection, including hot reloads of
// windows whose preload was created by an older HUD version.
(function installT3HudWsRpc(): void {
  if (typeof popoutScope !== "undefined" && popoutScope) return;
  const winRec = window as unknown as Record<string, unknown>;
  const outgoingState = (window.__t3HudWsRpcState || winRec.__t3HudWsRpc) as InternalWsRpcState | undefined;
  // Claim the live transport before the previous HUD cleanup runs below.
  if (outgoingState?.version === 8 && outgoingState.claim) {
    releaseWsRpc = outgoingState.claim();
    return;
  }
  let NativeWS: TrackedWebSocketCtor | null =
    typeof outgoingState?.origWebSocket === "function"
      ? outgoingState.origWebSocket
      : (window.WebSocket as unknown as TrackedWebSocketCtor);
  while (typeof NativeWS === "function" && Object.prototype.hasOwnProperty.call(NativeWS, "__t3HudTracked")) {
    NativeWS = NativeWS.__t3HudOriginal || (Object.getPrototypeOf(NativeWS) as TrackedWebSocketCtor | null);
  }
  if (typeof NativeWS !== "function" || typeof NativeWS.prototype?.send !== "function") return;

  // Snapshot live connections from a prior version (e.g. v7) before ownership transfer.
  const migratedSockets: WebSocket[] = [];
  const migratedByEnv: Array<[string, WebSocket]> = [];
  if (outgoingState?.sockets && typeof (outgoingState.sockets as Iterable<WebSocket>)[Symbol.iterator] === "function") {
    try {
      for (const s of outgoingState.sockets) if (s) migratedSockets.push(s);
    } catch {
      // ignore unreadable prior socket set
    }
  }
  if (outgoingState?.byEnvironment) {
    try {
      const byEnv = outgoingState.byEnvironment as { entries?: () => Iterable<readonly [string, WebSocket]> };
      const entries = (typeof byEnv.entries === "function" ? byEnv.entries() : Object.entries(byEnv)) as Iterable<
        readonly [string, WebSocket]
      >;
      for (const [k, v] of entries) if (k && v) migratedByEnv.push([k, v]);
    } catch {
      // ignore unreadable prior environment map
    }
  }
  if (outgoingState?.version === 7 && outgoingState.claim) {
    releaseV7(NativeWS.prototype, outgoingState.claim, migratedSockets);
  }

  // Read the globals *after* release: v7 can itself have restored a live
  // older transport. Never delegate to, or resurrect, the retired owner.
  const retired = outgoingState?.version === 7 && (window.__t3HudWsRpcState || winRec.__t3HudWsRpc) === outgoingState;
  const previousState = retired ? undefined : window.__t3HudWsRpcState;
  const previousRpc = retired ? undefined : window.__t3HudRemoteRpc;
  const previousInstalled = retired ? undefined : window.__t3HudWsRpcInstalled;
  const previousAlias = outgoingState?.version === 7 && winRec.__t3HudWsRpc === outgoingState ? undefined : winRec.__t3HudWsRpc;
  const legacyState = previousState || (previousAlias as HudWsRpcState | undefined);
  const restoreCtor = retired ? (NativeWS as unknown as typeof WebSocket) : window.WebSocket;

  let originalSend: WebSocket["send"] =
    typeof outgoingState?.origSend === "function" ? outgoingState.origSend : NativeWS.prototype.send;
  while (typeof originalSend === "function" && Object.prototype.hasOwnProperty.call(originalSend, "__t3HudTrackedSend")) {
    const nextSend = (originalSend as TrackedSendFn).__t3HudOriginalSend;
    if (typeof nextSend !== "function" || nextSend === originalSend) break;
    originalSend = nextSend;
  }

  let stopped = false;

  const sockets = new Set<WebSocket>();
  const detach = new WeakMap<WebSocket, () => void>();
  const byEnvironment = new Map<string, WebSocket>();
  const pending = new Map<string, PendingRpcEntry>();
  const socketWaiters = new Set<() => void>();
  const frameParts = new WeakMap<WebSocket, string>();
  const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
  let sequence = 0;
  let discovery: Promise<unknown> | null = null;

  function unwrap(exit: Record<string, unknown> | null | undefined): Record<string, unknown> | undefined {
    const value = exit?.value as Record<string, unknown> | undefined;
    return value?._tag === "Success" && "value" in value ? (value.value as Record<string, unknown> | undefined) : value;
  }

  function failureMessage(node: unknown, depth = 0): string {
    if (!node || depth > 5) return "RPC failure";
    if (typeof node === "string") return node.slice(0, 400);
    const rec = node as Record<string, unknown>;
    if (typeof rec.message === "string") return rec.message.slice(0, 400);
    for (const key of ["error", "cause", "failure", "reasons", "errors"]) {
      const child = rec[key];
      if (child) return failureMessage(Array.isArray(child) ? child[0] : child, depth + 1);
    }
    return "RPC failure";
  }

  function receive(socket: WebSocket, text: string): void {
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
    let frames: Array<Record<string, unknown>>;
    try {
      const parsed: unknown = JSON.parse(text);
      frames = Array.isArray(parsed) ? (parsed as Array<Record<string, unknown>>) : [parsed as Record<string, unknown>];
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
      const exitObj = frame.exit as Record<string, unknown> | undefined;
      if (exitObj?._tag === "Success") {
        const value = unwrap(exitObj);
        const envObj = value?.environment as Record<string, unknown> | undefined;
        const environmentId = typeof envObj?.environmentId === "string" ? envObj.environmentId : "";
        if (entry.tag === "server.getConfig" && uuid.test(environmentId)) byEnvironment.set(environmentId, socket);
        entry.resolve({ ok: true, value });
      } else {
        entry.resolve({ ok: false, error: failureMessage(frame.exit) });
      }
    }
  }

  function track(socket: WebSocket): void {
    if (stopped || !socket || detach.has(socket)) return;
    sockets.add(socket);
    const notify = (): void => {
      if (socket.readyState === 1) for (const fn of socketWaiters) fn();
    };
    socket.addEventListener("open", notify, { once: true });
    const close = (): void => {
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
    let incoming: Promise<void> | null = null;
    const message = (event: MessageEvent): void => {
      const data: unknown = event?.data;
      if (typeof data === "string" && !incoming) {
        receive(socket, data);
        return;
      }
      const queued: Promise<void> = (incoming || Promise.resolve())
        .then(async () => {
          if (typeof data === "string") receive(socket, data);
          else if (typeof ArrayBuffer !== "undefined" && data instanceof ArrayBuffer) {
            receive(socket, new TextDecoder().decode(data));
          } else if (data && typeof (data as Blob).arrayBuffer === "function") {
            receive(socket, new TextDecoder().decode(await (data as Blob).arrayBuffer()));
          }
        })
        .catch(() => {});
      incoming = queued;
      void queued.then(() => { if (incoming === queued) incoming = null; });
    };
    detach.set(socket, close);
    socket.addEventListener("close", close, { once: true });
    socket.addEventListener("message", message, true);
    notify();
  }

  const trackedSend: TrackedSendFn = function (this: WebSocket, ...args: [string | ArrayBufferLike | Blob | ArrayBufferView]): void {
    if (stopped) return originalSend.apply(this, args);
    track(this);
    return originalSend.apply(this, args);
  };
  trackedSend.__t3HudTrackedSend = true;
  trackedSend.__t3HudOriginalSend = originalSend;
  NativeWS.prototype.send = trackedSend;

  const BaseWS = NativeWS;
  class T3HudTrackedWebSocket extends BaseWS {
    constructor(url: string | URL, protocols?: string | string[]) {
      super(url, protocols);
      track(this);
    }
  }
  (T3HudTrackedWebSocket as TrackedWebSocketCtor).__t3HudTracked = true;
  (T3HudTrackedWebSocket as TrackedWebSocketCtor).__t3HudOriginal = BaseWS;
  const trackedCtor = T3HudTrackedWebSocket as unknown as typeof WebSocket;
  window.WebSocket = trackedCtor;

  function request(
    socket: WebSocket,
    tag: string,
    payload: Record<string, unknown>,
    timeoutMs: number,
  ): Promise<{ ok: boolean; value?: Record<string, unknown>; error?: string }> {
    return new Promise((resolve) => {
      const id = String(1000000000000 + Math.floor(Math.random() * 8000000000000) + ++sequence);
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

  const remoteRpc: NonNullable<Window["__t3HudRemoteRpc"]> = async (environmentId, tag, payload, timeoutMs = 4500) => {
    if (stopped) return { ok: false, error: "HUD disposed" };
    const env = String(environmentId || "");
    if (!uuid.test(env)) return { ok: false, error: "environment id missing or invalid" };
    if (previousRpc && legacyState && !byEnvironment.has(env)) {
      let oldEnvironments: string[] = [];
      let oldOpenSockets = 0;
      try {
        const old = legacyState.snapshot();
        oldEnvironments = old.environments || [];
        oldOpenSockets = old.openSockets || 0;
      } catch {
        // fall through to this instance's own transport
      }
      if (oldEnvironments.includes(env) || (oldOpenSockets && !sockets.size)) {
        const delegated = await previousRpc(env, tag, payload, timeoutMs);
        // A legacy owner may have shut down since its last snapshot.
        if (!(delegated && delegated.ok === false && (delegated as { error?: unknown }).error === "HUD disposed")) return delegated;
      }
    }
    let socket = byEnvironment.get(env);
    if (socket?.readyState === 1) return request(socket, tag, payload, timeoutMs);
    if (![...sockets].some((value) => value.readyState === 1)) {
      await new Promise<void>((resolve) => {
        const finish = (): void => {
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
  function claim(): () => void {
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
        if (previousInstalled !== undefined) window.__t3HudWsRpcInstalled = previousInstalled;
        else delete winRec.__t3HudWsRpcInstalled;
      }
      if (winRec.__t3HudWsRpc === state) {
        if (previousAlias !== undefined) winRec.__t3HudWsRpc = previousAlias;
        else delete winRec.__t3HudWsRpc;
      }
    };
  }
  const state: InternalWsRpcState = {
    version: 8,
    claim,
    origWebSocket: BaseWS,
    origSend: originalSend,
    sockets,
    byEnvironment,
    snapshot: () => ({
      version: 8,
      openSockets: Math.max(legacyState?.snapshot?.().openSockets || 0, [...sockets].filter((value) => value.readyState === 1).length),
      environments: [...new Set([...(legacyState?.snapshot?.().environments || []), ...byEnvironment.keys()])],
    }),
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

export let previousDrawers: ThreadSnapshots | undefined;
if (typeof window.__t3HudCleanup === "function") {
  try {
    const snapshots: unknown = window.__t3HudCleanup();
    if (snapshots instanceof WeakMap) previousDrawers = snapshots;
  } catch {
    // ignore cleanup errors from prior HUD instance
  }
}

/*! @hud-root-guard */

export let disposed = false;
export function __set_disposed(value: boolean): void {
  disposed = value;
}

export const hudInstanceId = `hud-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
window.__t3HudActiveInstanceId = hudInstanceId;

export const isActiveHudInstance = (): boolean =>
  !disposed && (!window.__t3HudActiveInstanceId || window.__t3HudActiveInstanceId === hudInstanceId);

window.__t3HudInitialized = true;
