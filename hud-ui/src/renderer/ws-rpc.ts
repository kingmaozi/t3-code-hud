import type { ThreadSnapshots } from "./window-scope";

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

// Install in the main world on every UI injection, including hot reloads of
// windows whose preload was created by an older HUD version.
(function installT3HudWsRpc(): void {
  if (typeof popoutScope !== "undefined" && popoutScope) return;
  if (window.__t3HudWsRpcState?.version === 6) return;
  // v4 keeps its already-open sockets private until their next send.
  const previousState = window.__t3HudWsRpcState;
  const previousRpc = previousState && window.__t3HudRemoteRpc;
  let NativeWS: TrackedWebSocketCtor | null = window.WebSocket as unknown as TrackedWebSocketCtor;
  while (typeof NativeWS === "function" && Object.prototype.hasOwnProperty.call(NativeWS, "__t3HudTracked")) {
    NativeWS = NativeWS.__t3HudOriginal || (Object.getPrototypeOf(NativeWS) as TrackedWebSocketCtor | null);
  }
  if (typeof NativeWS !== "function" || typeof NativeWS.prototype?.send !== "function") return;
  type Subscription = {
    socket: WebSocket;
    requestId: string;
    rawRequestId: string | number;
    nativeRunIds: Set<string>;
    pendingSyntheticAcks: number;
    timers: Set<ReturnType<typeof setTimeout>>;
  };
  const promptSubByThread = new Map<string, Subscription>();
  const nativePromptListeners = new Set<(threadId: string, runId: string) => void>();
  let isInjectingSyntheticChunk = false;

  function forget(thread: string): void {
    const sub = promptSubByThread.get(thread);
    if (sub) for (const timer of sub.timers) clearTimeout(timer);
    promptSubByThread.delete(thread);
  }

  function outgoing(socket: WebSocket, frame: Record<string, unknown>): boolean {
    if (frame?._tag === "Request" && frame.tag === "orchestration.subscribePromptSuggestion" && frame.id != null) {
      const thread = (frame.payload as Record<string, unknown>)?.threadId;
      if (typeof thread === "string" && thread && (typeof frame.id === "number" || typeof frame.id === "string")) {
        forget(thread);
        promptSubByThread.set(thread, { socket, requestId: String(frame.id), rawRequestId: frame.id, nativeRunIds: new Set(), pendingSyntheticAcks: 0, timers: new Set() });
      }
    } else if (frame?._tag === "Interrupt" || frame?._tag === "Ack") {
      for (const [thread, sub] of promptSubByThread) {
        if (sub.socket !== socket || sub.requestId !== String(frame.requestId)) continue;
        if (frame._tag === "Interrupt") forget(thread);
        else if (sub.pendingSyntheticAcks > 0) {
          sub.pendingSyntheticAcks--;
          const timer = sub.timers.values().next().value;
          if (timer !== undefined) {
            clearTimeout(timer);
            sub.timers.delete(timer);
          }
          return false;
        }
        break;
      }
    }
    return true;
  }

  const sockets = new Set<WebSocket>();
  const tracked = new WeakSet<WebSocket>();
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
          if (frame._tag === "Exit") forget(thread);
          else if (Array.isArray(frame.values)) {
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
    if (!socket || tracked.has(socket)) return;
    tracked.add(socket);
    sockets.add(socket);
    const notify = (): void => {
      if (socket.readyState === 1) for (const fn of socketWaiters) fn();
    };
    socket.addEventListener("open", notify, { once: true });
    socket.addEventListener(
      "close",
      () => {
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
      },
      { once: true },
    );
    let incoming: Promise<void> | null = null;
    socket.addEventListener("message", (event: MessageEvent) => {
      // dispatchEvent is synchronous but the decoding queue below isn't.
      if (isInjectingSyntheticChunk) return;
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
    });
    notify();
  }

  NativeWS.prototype.send = function (this: WebSocket, ...args: [string | ArrayBufferLike | Blob | ArrayBufferView]): void {
    track(this);
    if (typeof args[0] === "string" && /subscribePromptSuggestion|Interrupt|Ack/.test(args[0])) {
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

  const BaseWS = NativeWS;
  class T3HudTrackedWebSocket extends BaseWS {
    constructor(url: string | URL, protocols?: string | string[]) {
      super(url, protocols);
      track(this);
    }
  }
  (T3HudTrackedWebSocket as TrackedWebSocketCtor).__t3HudTracked = true;
  (T3HudTrackedWebSocket as TrackedWebSocketCtor).__t3HudOriginal = BaseWS;
  window.WebSocket = T3HudTrackedWebSocket as unknown as typeof WebSocket;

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

  window.__t3HudRemoteRpc = async (environmentId, tag, payload, timeoutMs = 4500) => {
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

  window.__t3HudWsRpcInstalled = true;
  window.__t3HudWsRpcState = {
    version: 6,
    hasPromptSubscription: thread => promptSubByThread.get(thread)?.socket.readyState === 1,
    hasNativePromptSuggestion: (thread, run) => promptSubByThread.get(thread)?.nativeRunIds.has(run) === true,
    onNativePromptSuggestion(listener) {
      nativePromptListeners.add(listener);
      return () => nativePromptListeners.delete(listener);
    },
    injectPromptSuggestion(thread, runId, text) {
      const sub = promptSubByThread.get(thread);
      if (!sub || sub.socket.readyState !== 1 || !runId || !text.trim() || sub.nativeRunIds.has(runId) || isInjectingSyntheticChunk) return false;
      const timer = setTimeout(() => {
        if (sub.timers.delete(timer)) sub.pendingSyntheticAcks--;
      }, 1500);
      sub.timers.add(timer);
      sub.pendingSyntheticAcks++;
      isInjectingSyntheticChunk = true;
      try {
        sub.socket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({
          _tag: "Chunk", requestId: sub.rawRequestId, values: [{ runId, text }],
        }) }));
        return true;
      } catch {
        clearTimeout(timer);
        if (sub.timers.delete(timer)) sub.pendingSyntheticAcks--;
        return false;
      } finally {
        isInjectingSyntheticChunk = false;
      }
    },
    snapshot: () => ({
      version: 6,
      openSockets: Math.max(previousState?.snapshot().openSockets || 0, [...sockets].filter((value) => value.readyState === 1).length),
      environments: [...new Set([...(previousState?.snapshot().environments || []), ...byEnvironment.keys()])],
    }),
  };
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
