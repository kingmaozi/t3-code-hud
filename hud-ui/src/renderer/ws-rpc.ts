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
  if (window.__t3HudWsRpcState?.version === 4) return;
  let NativeWS: TrackedWebSocketCtor | null = window.WebSocket as unknown as TrackedWebSocketCtor;
  while (typeof NativeWS === "function" && Object.prototype.hasOwnProperty.call(NativeWS, "__t3HudTracked")) {
    NativeWS = NativeWS.__t3HudOriginal || (Object.getPrototypeOf(NativeWS) as TrackedWebSocketCtor | null);
  }
  if (typeof NativeWS !== "function" || typeof NativeWS.prototype?.send !== "function") return;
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
    let incoming = Promise.resolve();
    socket.addEventListener("message", (event: MessageEvent) => {
      const data: unknown = event?.data;
      incoming = incoming
        .then(async () => {
          if (typeof data === "string") receive(socket, data);
          else if (typeof ArrayBuffer !== "undefined" && data instanceof ArrayBuffer) {
            receive(socket, new TextDecoder().decode(data));
          } else if (data && typeof (data as Blob).arrayBuffer === "function") {
            receive(socket, new TextDecoder().decode(await (data as Blob).arrayBuffer()));
          }
        })
        .catch(() => {});
    });
    notify();
  }

  NativeWS.prototype.send = function (this: WebSocket, ...args: [string | ArrayBufferLike | Blob | ArrayBufferView]): void {
    track(this);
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
    version: 4,
    snapshot: () => ({
      version: 4,
      openSockets: [...sockets].filter((value) => value.readyState === 1).length,
      environments: [...byEnvironment.keys()],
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
