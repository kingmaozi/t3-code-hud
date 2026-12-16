import type { ThreadSnapshots } from "./window-scope";
import type { HudWsRpcState } from "./types";

interface TrackedWebSocketCtor {
  new (url: string | URL, protocols?: string | string[]): WebSocket;
  prototype: WebSocket;
  __t3HudTracked?: boolean;
  __t3HudOriginal?: TrackedWebSocketCtor;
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

// Install in the main world on every UI injection, including hot reloads of
// windows whose preload was created by an older HUD version.
(function installT3HudWsRpc(): void {
  if (typeof popoutScope !== "undefined" && popoutScope) return;
  const previousState = window.__t3HudWsRpcState;
  // Claim the live transport before the previous HUD cleanup runs below.
  if (previousState?.version === 7 && previousState.claim) {
    releaseWsRpc = previousState.claim();
    return;
  }
  const previousRpc = window.__t3HudRemoteRpc;
  const previousInstalled = window.__t3HudWsRpcInstalled;
  const previousCtor = window.WebSocket;
  let NativeWS: TrackedWebSocketCtor | null = previousCtor as unknown as TrackedWebSocketCtor;
  while (typeof NativeWS === "function" && Object.prototype.hasOwnProperty.call(NativeWS, "__t3HudTracked")) {
    NativeWS = NativeWS.__t3HudOriginal || (Object.getPrototypeOf(NativeWS) as TrackedWebSocketCtor | null);
  }
  if (typeof NativeWS !== "function" || typeof NativeWS.prototype?.send !== "function") return;
  type Subscription = {
    socket: WebSocket;
    requestId: string;
    rawRequestId: string | number;
    nativeRunIds: Set<string>;
    unackedNative: number;
    synthetic: Map<number, ReturnType<typeof setTimeout>>;
  };
  const promptSubByThread = new Map<string, Subscription>();
  const nativePromptListeners = new Set<(threadId: string, runId: string) => void>();
  let syntheticEvent: MessageEvent | undefined;
  let syntheticSequence = 0;
  let stopped = false;

  function forget(thread: string): void {
    const sub = promptSubByThread.get(thread);
    if (sub) for (const timer of sub.synthetic.values()) clearTimeout(timer);
    promptSubByThread.delete(thread);
  }

  function outgoing(socket: WebSocket, frame: Record<string, unknown>): boolean {
    if (frame?._tag === "Request" && frame.tag === "orchestration.subscribePromptSuggestion" && frame.id != null) {
      const thread = (frame.payload as Record<string, unknown>)?.threadId;
      if (typeof thread === "string" && thread && (typeof frame.id === "number" || typeof frame.id === "string")) {
        forget(thread);
        promptSubByThread.set(thread, { socket, requestId: String(frame.id), rawRequestId: frame.id, nativeRunIds: new Set(), unackedNative: 0, synthetic: new Map() });
      }
    } else if (frame?._tag === "Interrupt" || frame?._tag === "Ack") {
      for (const [thread, sub] of promptSubByThread) {
        if (sub.socket !== socket || sub.requestId !== String(frame.requestId)) continue;
        if (frame._tag === "Interrupt") forget(thread);
        // Ack carries only requestId. Always give the server its outstanding
        // credits first, then consume the oldest unexpired local frame.
        else if (sub.unackedNative > 0) sub.unackedNative--;
        else if (sub.synthetic.size) {
          const [id, timer] = sub.synthetic.entries().next().value!;
          clearTimeout(timer);
          sub.synthetic.delete(id);
          return false;
        }
        break;
      }
    }
    return true;
  }

  const sockets = new Set<WebSocket>();
  const detach = new WeakMap<WebSocket, () => void>();
  const byEnvironment = new Map<string, WebSocket>();
  const pending = new Map<string, PendingRpcEntry>();
  const socketWaiters = new Set<() => void>();
  const frameParts = new WeakMap<WebSocket, string>();
  const originalSend = NativeWS.prototype.send;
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
    if (stopped || (pending.size === 0 && promptSubByThread.size === 0)) {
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
      if (frame?._tag === "Chunk" || frame?._tag === "Exit") {
        for (const [thread, sub] of promptSubByThread) {
          if (sub.socket !== socket || sub.requestId !== String(frame.requestId)) continue;
          if (frame._tag === "Exit") {
            forget(thread);
            break;
          }
          sub.unackedNative++;
          if (Array.isArray(frame.values)) {
            for (const item of frame.values) {
              if (typeof item?.runId !== "string" || !item.runId || typeof item.text !== "string" || !item.text.trim()) continue;
              sub.nativeRunIds.add(item.runId);
              for (const listener of nativePromptListeners) {
                try { listener(thread, item.runId); } catch { /* Isolate observers from the RPC transport. */ }
              }
            }
          }
          break;
        }
      }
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
      socket.removeEventListener("message", message, true);
      socket.removeEventListener("close", close);
      sockets.delete(socket);
      for (const [thread, sub] of promptSubByThread) if (sub.socket === socket) forget(thread);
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
      // dispatchEvent is synchronous but the decoding queue below isn't.
      if (event === syntheticEvent) return;
      const data: unknown = event?.data;
      if (typeof data === "string" && !incoming) {
        // Update native ownership before an already-resolved prediction can commit.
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
    // On sockets adopted during reload, observe text chunks before existing
    // non-capturing host listeners can synchronously acknowledge them.
    socket.addEventListener("message", message, true);
    notify();
  }

  const trackedSend = function (this: WebSocket, ...args: [string | ArrayBufferLike | Blob | ArrayBufferView]): void {
    if (stopped) return originalSend.apply(this, args);
    track(this);
    if (typeof args[0] === "string") {
      try {
        const parsed = JSON.parse(args[0]);
        if (Array.isArray(parsed)) {
          const kept = parsed.filter(frame => outgoing(this, frame));
          if (!kept.length && parsed.length) return;
          if (kept.length !== parsed.length) args[0] = JSON.stringify(kept);
        } else if (!outgoing(this, parsed)) return;
      } catch {
        // Pass non-JSON and partial frames through untouched.
      }
    }
    return originalSend.apply(this, args);
  };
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
    if (previousRpc && previousState && !byEnvironment.has(env)) {
      const old = previousState.snapshot();
      if (old.environments.includes(env) || (old.openSockets && !sockets.size)) return previousRpc(env, tag, payload, timeoutMs);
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
      nativePromptListeners.clear();
      for (const socket of sockets) detach.get(socket)?.();
      for (const finish of socketWaiters) finish();
      if (window.WebSocket === trackedCtor) window.WebSocket = previousCtor;
      if (BaseWS.prototype.send === trackedSend) BaseWS.prototype.send = originalSend;
      if (window.__t3HudRemoteRpc === remoteRpc) window.__t3HudRemoteRpc = previousRpc;
      if (window.__t3HudWsRpcState === state) {
        window.__t3HudWsRpcState = previousState;
        window.__t3HudWsRpcInstalled = previousInstalled;
      }
    };
  }
  const state: HudWsRpcState = {
    version: 7,
    claim,
    hasPromptSubscription: thread => promptSubByThread.get(thread)?.socket.readyState === 1,
    hasNativePromptSuggestion: (thread, run) => promptSubByThread.get(thread)?.nativeRunIds.has(run) === true,
    onNativePromptSuggestion(listener) {
      if (!stopped) nativePromptListeners.add(listener);
      return () => nativePromptListeners.delete(listener);
    },
    injectPromptSuggestion(thread, runId, text) {
      const sub = promptSubByThread.get(thread);
      if (!sub || sub.socket.readyState !== 1 || !runId || !text.trim() || sub.nativeRunIds.has(runId) || syntheticEvent) return false;
      const id = ++syntheticSequence;
      const timer = setTimeout(() => sub.synthetic.delete(id), 1500);
      sub.synthetic.set(id, timer);
      try {
        syntheticEvent = new MessageEvent("message", { data: JSON.stringify({
          _tag: "Chunk", requestId: sub.rawRequestId, values: [{ runId, text }],
        }) });
        sub.socket.dispatchEvent(syntheticEvent);
        return true;
      } catch {
        clearTimeout(timer);
        sub.synthetic.delete(id);
        return false;
      } finally {
        syntheticEvent = undefined;
      }
    },
    snapshot: () => ({
      version: 7,
      openSockets: Math.max(previousState?.snapshot().openSockets || 0, [...sockets].filter((value) => value.readyState === 1).length),
      environments: [...new Set([...(previousState?.snapshot().environments || []), ...byEnvironment.keys()])],
    }),
  };
  window.__t3HudRemoteRpc = remoteRpc;
  window.__t3HudWsRpcInstalled = true;
  window.__t3HudWsRpcState = state;
  releaseWsRpc = claim();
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
