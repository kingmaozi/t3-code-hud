"use strict";
// B6: restored generic WebSocket lifecycle contracts formerly in
// hud-prompt-suggestion.test.cjs (HEAD L158-269), adapted to the v8 transport
// (prompt-suggestion interception retired), plus B5 v7 -> v8 hot-reload tests.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { execFileSync } = require("node:child_process");
const { getEventListeners } = require("node:events");

const bundle = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");
function section(start, end, src = bundle) {
  const a = src.indexOf(start);
  const b = src.indexOf(end, a);
  assert.ok(a >= 0 && b > a, start);
  return src.slice(a, b);
}
const socketCode = section("// src/renderer/ws-rpc.ts", "var previousDrawers;");
const ENV = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const flush = () => new Promise((resolve) => setImmediate(resolve));

function responderSocketClass(onRequest) {
  return class Socket extends EventTarget {
    readyState = 1;
    sent = [];
    send(data) {
      const parsed = JSON.parse(data);
      this.sent.push(parsed);
      queueMicrotask(() => onRequest(this, parsed));
    }
    receive(frame) {
      this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) }));
    }
    receiveText(text) {
      this.dispatchEvent(new MessageEvent("message", { data: text }));
    }
  };
}

function exitFrame(req, value) {
  return { _tag: "Exit", requestId: req.id, exit: { _tag: "Success", value } };
}

function fixture(overrides = {}) {
  const Socket = overrides.SocketClass || responderSocketClass(() => {});
  const originalSend = Socket.prototype.send;
  const timers = new Map();
  const window = overrides.window || { WebSocket: Socket };
  const ctx = vm.createContext({
    window,
    MessageEvent,
    TextDecoder,
    ArrayBuffer,
    Blob,
    ...(overrides.popoutScope !== undefined ? { popoutScope: overrides.popoutScope } : {}),
    setTimeout(fn, ms) {
      timers.set(fn, ms);
      return fn;
    },
    clearTimeout(fn) {
      timers.delete(fn);
    },
  });
  function loadWsRpc() {
    return vm.runInContext("(() => {\n" + socketCode + "\nreturn disposeWsRpc;\n})()", ctx);
  }
  const dispose = loadWsRpc();
  const socket = overrides.skipSocket ? null : new window.WebSocket("wss://t3.example.test/ws");
  return { ctx, window, Socket, originalSend, timers, dispose, loadWsRpc, socket };
}

test("idle sockets skip JSON decoding and resume it only for a pending RPC", async () => {
  const f = fixture();
  const { ctx, socket, window } = f;
  let parses = 0;
  ctx.JSON = { ...JSON, stringify: JSON.stringify, parse(text) { parses++; return JSON.parse(text); } };
  socket.receive({ _tag: "Chunk", requestId: 17, values: [{ runId: "r1", text: "idle" }] });
  assert.equal(parses, 0, "idle socket must not pay JSON.parse");
  const rpc = window.__t3HudRemoteRpc(ENV, "test", {});
  parses = 0;
  socket.receive({ _tag: "Exit", requestId: socket.sent.at(-1).id, exit: { _tag: "Failure" } });
  await rpc;
  socket.receive({ _tag: "Chunk", requestId: 17, values: [{ runId: "r1", text: "idle again" }] });
  assert.equal(parses, 1, "only the pending-RPC frame was parsed");
});

test("same-version reload claims the live transport; only the current owner releases it", async () => {
  const f = fixture();
  const { window, socket, Socket, originalSend, timers } = f;
  const ws = window.__t3HudWsRpcState;
  assert.equal(ws.version, 8);
  const ctor = window.WebSocket;
  const send = Socket.prototype.send;
  const rpc = window.__t3HudRemoteRpc(ENV, "test", {}, 4500);
  assert.equal(timers.size, 1, "discovery request is pending");
  const dispose2 = f.loadWsRpc();
  assert.equal(window.__t3HudWsRpcState, ws, "same state object reused across hot reload");
  assert.equal(window.WebSocket, ctor);
  assert.equal(Socket.prototype.send, send);
  f.dispose();
  f.dispose();
  assert.equal(timers.size, 1, "stale owner dispose must be a no-op");
  assert.equal(window.__t3HudWsRpcState, ws);
  dispose2();
  dispose2();
  assert.equal(timers.size, 0, "current owner release clears pending timers");
  assert.equal((await rpc).ok, false);
  assert.equal(window.WebSocket, Socket);
  assert.equal(Socket.prototype.send, originalSend);
  assert.equal(window.__t3HudWsRpcState, undefined);
  assert.equal(window.__t3HudRemoteRpc, undefined);
  assert.equal(window.__t3HudWsRpc, undefined);
  socket.send(JSON.stringify({ _tag: "Ping" }));
  assert.deepEqual(socket.sent.at(-1), { _tag: "Ping" }, "native send works after final dispose");
});

test("dispose preserves later WebSocket wrappers and leaves retained HUD wrappers inert", () => {
  const f = fixture();
  const { window, Socket } = f;
  const laterCtor = class extends window.WebSocket {};
  const send = Socket.prototype.send;
  const laterSend = function (data) { return send.call(this, data); };
  window.WebSocket = laterCtor;
  Socket.prototype.send = laterSend;
  f.dispose();
  assert.equal(window.WebSocket, laterCtor);
  assert.equal(Socket.prototype.send, laterSend);
  assert.equal(window.__t3HudWsRpcState, undefined);
  const socket = new window.WebSocket("wss://t3.example.test/ws");
  socket.send(JSON.stringify({ _tag: "Ping" }));
  assert.deepEqual(socket.sent, [{ _tag: "Ping" }]);
});

test("B6 v8 delegates to a live v6 transport and restores it on dispose", async () => {
  const f = fixture();
  f.dispose();
  const previous = { version: 6, snapshot: () => ({ version: 6, openSockets: 1, environments: [ENV] }) };
  const rpc = async (id, tag) => ({ ok: true, value: [id, tag] });
  Object.assign(f.window, { __t3HudRemoteRpc: rpc, __t3HudWsRpcState: previous, __t3HudWsRpcInstalled: true });
  const dispose = f.loadWsRpc();
  assert.equal(f.window.__t3HudWsRpcState.version, 8);
  assert.ok(f.window.__t3HudWsRpcState.snapshot().environments.includes(ENV));
  assert.deepEqual((await f.window.__t3HudRemoteRpc(ENV, "test", {})).value, [ENV, "test"]);
  dispose();
  assert.equal(f.window.__t3HudWsRpcState, previous);
  assert.equal(f.window.__t3HudRemoteRpc, rpc);
  assert.equal(f.window.__t3HudWsRpcInstalled, true);
  assert.equal(f.window.WebSocket, f.Socket);
});

test("dispose releases connection waiters before their timeout", async () => {
  const f = fixture();
  f.socket.readyState = 0;
  const rpc = f.window.__t3HudRemoteRpc(ENV, "test", {});
  assert.deepEqual([...f.timers.values()], [1800]);
  f.dispose();
  assert.equal(f.timers.size, 0);
  assert.equal((await rpc).ok, false);
});

test("chunked text frames reassemble before resolving a pending RPC", async () => {
  const Socket = responderSocketClass((sock, req) => {
    if (!req.id) return;
    const value = req.tag === "server.getConfig" ? { environment: { environmentId: ENV } } : { pong: req.payload?.x ?? 1 };
    const wire = JSON.stringify(exitFrame(req, value));
    sock.receiveText("\u001e" + wire.slice(0, 20));
    sock.receiveText(wire.slice(20));
  });
  const f = fixture({ SocketClass: Socket });
  const res = await f.window.__t3HudRemoteRpc(ENV, "demo.chunk", { x: 5 }, 300);
  assert.deepEqual(JSON.parse(JSON.stringify(res)), { ok: true, value: { pong: 5 } });
  f.dispose();
});

test("popout scope skips installing the WS RPC transport", () => {
  const f = fixture({ popoutScope: { pathname: "/popout" }, skipSocket: true });
  assert.equal(f.window.__t3HudWsRpcState, undefined);
  assert.equal(f.window.WebSocket, f.Socket);
});

test("cleanup restores only HUD-owned history hooks and disables retained wrappers", () => {
  const ghost = section("function removeStalePromptGhost() {", "if (!popoutScope) removeStalePromptGhost();");
  const hooks = section("var origPushState =", 'window.addEventListener("hashchange", onRouteMaybeChanged)');
  const cleanup = section("window.__t3HudCleanup = () => {", "const snapshots = stopThreadPortals");
  for (const later of ["pushState", "replaceState"]) {
    let routes = 0, calls = 0, disposedWs = 0;
    const original = { pushState() { calls++; }, replaceState() { calls++; } };
    const history = { ...original };
    const ctx = vm.createContext({ history, window: {}, prompts: null, disposed: false,
      document: { querySelectorAll: () => [] },
      onRouteMaybeChanged() { routes++; }, disposeWsRpc() { disposedWs++; } });
    vm.runInContext(ghost + hooks + cleanup + "};", ctx);
    const hud = history[later];
    history[later] = function (...args) { return hud.apply(this, args); };
    const external = history[later];
    history[later]();
    ctx.window.__t3HudCleanup();
    const other = later === "pushState" ? "replaceState" : "pushState";
    assert.equal(history[later], external);
    assert.equal(history[other], original[other]);
    history[later]();
    assert.equal(routes, 1);
    assert.equal(calls, 2);
    assert.equal(disposedWs, 1);
  }
});

test("B5 v7->v8 (state carries orig/sockets/byEnvironment): native reuse, connection migration, harmless old cleanup, native final dispose", async () => {
  let getConfigCalls = 0;
  const NativeSocket = responderSocketClass((sock, req) => {
    if (!req.id) return;
    if (req.tag === "server.getConfig") getConfigCalls++;
    const value = req.tag === "server.getConfig" ? { environment: { environmentId: ENV } } : { pong: req.payload?.x ?? 1 };
    sock.receive(exitFrame(req, value));
  });
  const nativeSend = NativeSocket.prototype.send;
  let v7SendCalls = 0;
  const v7Send = function (...args) { v7SendCalls++; return nativeSend.apply(this, args); };
  v7Send.__t3HudTrackedSend = true;
  v7Send.__t3HudOriginalSend = nativeSend;
  NativeSocket.prototype.send = v7Send;
  class V7Tracked extends NativeSocket {}
  V7Tracked.__t3HudTracked = true;
  V7Tracked.__t3HudOriginal = NativeSocket;

  const existing = new NativeSocket("wss://t3.example.test/ws");
  const v7Sockets = new Set([existing]);
  const v7ByEnv = new Map([[ENV, existing]]);
  const v7Rpc = async () => ({ ok: false, error: "HUD disposed" });
  const v7State = {
    version: 7,
    origWebSocket: NativeSocket,
    origSend: nativeSend,
    sockets: v7Sockets,
    byEnvironment: v7ByEnv,
    snapshot: () => ({ version: 7, openSockets: 1, environments: [ENV] }),
  };
  const window = {
    WebSocket: V7Tracked,
    __t3HudRemoteRpc: v7Rpc,
    __t3HudWsRpcInstalled: true,
    __t3HudWsRpcState: v7State,
    __t3HudWsRpc: v7State,
  };
  // Real v7 claim-release: every restore is equality-guarded against its own wrappers.
  const v7Dispose = () => {
    if (window.WebSocket === V7Tracked) window.WebSocket = NativeSocket;
    if (NativeSocket.prototype.send === v7Send) NativeSocket.prototype.send = nativeSend;
    if (window.__t3HudRemoteRpc === v7Rpc) delete window.__t3HudRemoteRpc;
    if (window.__t3HudWsRpcState === v7State) delete window.__t3HudWsRpcState;
    if (window.__t3HudWsRpc === v7State) delete window.__t3HudWsRpc;
  };
  const f = fixture({ SocketClass: NativeSocket, window, skipSocket: true });
  const dispose8 = f.dispose;
  assert.equal(window.__t3HudWsRpcState.version, 8);
  assert.equal(window.__t3HudWsRpcState.origWebSocket, NativeSocket, "v8 state must record the true native ctor");
  assert.equal(window.__t3HudWsRpcState.origSend, nativeSend, "v8 state must record the true native send");
  assert.equal(window.WebSocket.__t3HudOriginal, NativeSocket, "v8 must wrap the true native ctor, never the v7 wrapper");

  v7Dispose();
  assert.equal(window.__t3HudWsRpcState.version, 8, "old v7 cleanup must not destroy v8 ownership");
  assert.equal(typeof window.__t3HudRemoteRpc, "function");

  const rpcRef = window.__t3HudRemoteRpc;
  const res = await rpcRef(ENV, "demo.ping", { x: 42 }, 200);
  assert.deepEqual(JSON.parse(JSON.stringify(res)), { ok: true, value: { pong: 42 } }, "migrated connection serves RPC immediately");
  assert.equal(getConfigCalls, 0, "migrated byEnvironment skips server.getConfig rediscovery");
  assert.equal(v7SendCalls, 0, "v8 must invoke the true native send, never the old v7 wrapper");

  dispose8();
  assert.equal(window.WebSocket, NativeSocket);
  assert.equal(NativeSocket.prototype.send, nativeSend);
  assert.equal(window.__t3HudWsRpcState, undefined);
  assert.equal(window.__t3HudWsRpc, undefined);
  assert.equal(window.__t3HudWsRpcInstalled, undefined);
  assert.equal(window.__t3HudRemoteRpc, undefined, "final dispose must not resurrect v7 RPC/state");
});

test("B5 legacy shim with no-op claim: host send still adopts an untracked socket", async () => {
  const NativeSocket = responderSocketClass((sock, req) => {
    if (!req.id) return;
    const value = req.tag === "server.getConfig" ? { environment: { environmentId: ENV } } : { pong: req.payload?.x ?? 1 };
    sock.receive(exitFrame(req, value));
  });
  const nativeSend = NativeSocket.prototype.send;
  // This shim has neither the real release hook nor an original-send marker.
  const v7Send = function (...args) { return nativeSend.apply(this, args); };
  NativeSocket.prototype.send = v7Send;
  class V7Tracked extends NativeSocket {}
  V7Tracked.__t3HudTracked = true;
  V7Tracked.__t3HudOriginal = NativeSocket;

  const existing = new NativeSocket("wss://t3.example.test/ws");
  let v7Stopped = false;
  const v7Rpc = async () => (v7Stopped ? { ok: false, error: "HUD disposed" } : { ok: false, error: "v7-owned" });
  const v7State = {
    version: 7,
    claim: () => () => {},
    snapshot: () => ({ version: 7, openSockets: 1, environments: [ENV] }),
  };
  const window = {
    WebSocket: V7Tracked,
    __t3HudRemoteRpc: v7Rpc,
    __t3HudWsRpcInstalled: true,
    __t3HudWsRpcState: v7State,
  };
  const v7Cleanup = () => {
    v7Stopped = true;
    if (window.WebSocket === V7Tracked) window.WebSocket = NativeSocket;
    if (NativeSocket.prototype.send === v7Send) NativeSocket.prototype.send = nativeSend;
    if (window.__t3HudRemoteRpc === v7Rpc) delete window.__t3HudRemoteRpc;
    if (window.__t3HudWsRpcState === v7State) delete window.__t3HudWsRpcState;
  };
  const f = fixture({ SocketClass: NativeSocket, window, skipSocket: true });
  assert.equal(window.__t3HudWsRpcState.version, 8);
  assert.equal(window.__t3HudWsRpcState.origWebSocket, NativeSocket, "ctor unwraps to true native even for bare v7");
  assert.equal(window.WebSocket.__t3HudOriginal, NativeSocket);

  v7Cleanup();
  assert.equal(window.__t3HudWsRpcState.version, 8, "bare v7 cleanup must not destroy v8 ownership");

  // Host traffic on the pre-existing socket traverses the v8 wrapper, which re-tracks it.
  existing.send(JSON.stringify({ _tag: "Ping" }));
  const res = await window.__t3HudRemoteRpc(ENV, "demo.ping", { x: 7 }, 200);
  assert.deepEqual(JSON.parse(JSON.stringify(res)), { ok: true, value: { pong: 7 } }, "RPC recovers over the retained connection instead of surfacing stale v7 HUD disposed");

  const rpcRef = window.__t3HudRemoteRpc;
  f.dispose();
  assert.equal(window.WebSocket, NativeSocket);
  assert.equal(window.__t3HudRemoteRpc, undefined, "final dispose must not resurrect bare v7 RPC");
  assert.equal(window.__t3HudWsRpcState, undefined);
  assert.equal((await rpcRef(ENV, "demo.ping", {}, 100)).ok, false);
  // The shim only forwards sends. The full bundle test below checks native identity.
  existing.send(JSON.stringify({ _tag: "Ping2" }));
  assert.ok(existing.sent.some((frame) => frame._tag === "Ping2"), "native send still delivers after final dispose");
  await flush();
});

// Run both complete entry points, including their own cleanup order. Keep the
// unrelated boot sequence suspended at getConfig and never touch the network.
function rendererContext(Socket) {
  const noop = () => {};
  const events = { addEventListener: noop, removeEventListener: noop };
  const element = () => ({
    ...events, style: { setProperty: noop, removeProperty: noop }, dataset: {},
    classList: { add: noop, remove: noop, toggle: noop, contains: () => false },
    appendChild: noop, append: noop, remove: noop, setAttribute: noop, removeAttribute: noop,
    getAttribute: () => null, querySelector: element, querySelectorAll: () => [],
  });
  const document = {
    ...events, hidden: true, body: element(), head: element(), documentElement: element(),
    createElement: element, getElementById: element, querySelector: () => null, querySelectorAll: () => [],
  };
  const window = {
    ...events, document, location: { hash: "", pathname: "/" }, WebSocket: Socket, history: { pushState: noop, replaceState: noop },
    __t3HudBridge: { getConfig: () => new Promise(noop) },
  };
  return vm.createContext({
    window, document, location: window.location, performance, MessageEvent, TextDecoder,
    setTimeout: (fn, ms) => ms <= 100 ? setTimeout(fn, ms) : undefined, clearTimeout, setInterval: noop, clearInterval: noop,
    requestAnimationFrame: noop, cancelAnimationFrame: noop,
    MutationObserver: class { observe() {} disconnect() {} },
  });
}

function releasedV7Bundle(t) {
  const readBundle = ref => execFileSync("git", ["show", ref + ":src/renderer-ui.js"],
    { cwd: path.join(__dirname, ".."), encoding: "utf8", maxBuffer: 4 * 1024 * 1024 });
  let v7 = readBundle("HEAD");
  if (!v7.includes("previousState?.version === 7")) {
    // Once v8 lands, keep exercising the same released v7 in full clones.
    try { v7 = readBundle("84e26d0813a45f34d26a394587c0335332abfd5e"); }
    catch (error) {
      if (execFileSync("git", ["rev-parse", "--is-shallow-repository"], { cwd: __dirname, encoding: "utf8" }).trim() === "true") {
        return t.skip("v7 bundle unavailable in shallow history");
      }
      throw error;
    }
  }
  return v7;
}

test("B5 real HEAD v7 -> v8 reuses live sockets without host traffic and restores native send", async (t) => {
  const v7 = releasedV7Bundle(t);
  if (!v7) return;
  const Socket = responderSocketClass((socket, req) => {
    if (req.tag === "server.getConfig") socket.receive(exitFrame(req, { environment: { environmentId: ENV } }));
    if (req.tag === "orchestration.getThreadProjection") socket.receive(exitFrame(req, req.payload));
  });
  const nativeSend = Socket.prototype.send;
  const nativeRemove = Socket.prototype.removeEventListener;
  const ctx = rendererContext(Socket);
  const { window } = ctx;
  vm.runInContext(v7, ctx);
  const oldState = window.__t3HudWsRpcState;
  const oldRpc = window.__t3HudRemoteRpc;
  const oldCleanup = window.__t3HudCleanup;
  assert.equal(oldState.version, 7);
  const socket = new window.WebSocket("wss://t3.example.test/ws");
  const rpc = threadId => window.__t3HudRemoteRpc(ENV, "orchestration.getThreadProjection", { threadId }, 100);
  assert.equal((await rpc("before")).value.threadId, "before");
  assert.equal(oldState.snapshot().openSockets, 1);
  const subscribe = () => socket.send(JSON.stringify({
    _tag: "Request", tag: "orchestration.subscribePromptSuggestion", id: 10, payload: { threadId: "before" },
  }));
  subscribe();
  assert.equal(oldState.hasPromptSubscription("before"), true);
  let cleanups = 0;
  window.__t3HudCleanup = () => { cleanups++; return oldCleanup(); };
  vm.runInContext(bundle, ctx);
  assert.equal(cleanups, 1);
  assert.equal(window.__t3HudWsRpcState.version, 8);
  const after = await rpc("after");
  assert.equal(after.ok, true, after.error);
  assert.equal(after.value.threadId, "after");
  assert.equal(window.__t3HudWsRpcState.snapshot().openSockets, 1);
  assert.equal(getEventListeners(socket, "message").length, 1, "only v8 listens on the migrated socket");
  assert.equal(Socket.prototype.removeEventListener, nativeRemove);
  assert.equal(Object.hasOwn(Socket.prototype, "removeEventListener"), false);
  subscribe();
  assert.equal(oldState.hasPromptSubscription("before"), false);
  assert.equal((await oldRpc(ENV, "server.getConfig", {})).error, "HUD disposed");
  window.__t3HudCleanup();
  for (const event of ["message", "open", "close"]) assert.equal(getEventListeners(socket, event).length, 0);
  assert.equal(Socket.prototype.send, nativeSend);
  assert.equal(window.WebSocket, Socket);
  assert.equal(window.__t3HudRemoteRpc, undefined);
  assert.equal(window.__t3HudWsRpcState, undefined);
  assert.equal(window.__t3HudWsRpcInstalled, undefined);
});

test("B5 real v7 migrates both native and wrapped sockets and preserves an underlying v6 owner", async (t) => {
  const v7 = releasedV7Bundle(t);
  if (!v7) return;
  const envB = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
  const Socket = responderSocketClass((socket, req) => {
    const environmentId = socket === first ? ENV : envB;
    socket.receive(exitFrame(req, { environment: { environmentId } }));
  });
  const first = new Socket();
  const ctx = rendererContext(Socket);
  const { window } = ctx;
  const v6 = { version: 6, snapshot: () => ({ version: 6, openSockets: 0, environments: [] }) };
  const rpc6 = async () => ({ ok: true });
  Object.assign(window, { __t3HudWsRpcState: v6, __t3HudRemoteRpc: rpc6, __t3HudWsRpcInstalled: true });
  vm.runInContext(v7, ctx);
  first.send(JSON.stringify({ _tag: "Request", tag: "server.getConfig", id: "host", payload: {} }));
  const second = new window.WebSocket("wss://t3.example.test/other");
  const call = id => window.__t3HudRemoteRpc(id, "server.getConfig", {}, 100);
  assert.equal((await call(ENV)).value.environment.environmentId, ENV);
  assert.equal(window.__t3HudWsRpcState.snapshot().openSockets, 2);
  vm.runInContext(bundle, ctx);
  assert.equal(window.__t3HudWsRpcState.snapshot().openSockets, 2);
  const results = await Promise.all([call(envB), call(ENV)]);
  assert.deepEqual(results.map(r => r.value.environment.environmentId), [envB, ENV]);
  second.dispatchEvent(new Event("close"));
  assert.equal(window.__t3HudWsRpcState.snapshot().openSockets, 1);
  assert.deepEqual(Array.from(window.__t3HudWsRpcState.snapshot().environments), [ENV]);
  window.__t3HudCleanup();
  assert.equal(window.__t3HudWsRpcState, v6);
  assert.equal(window.__t3HudRemoteRpc, rpc6);
  assert.equal(window.__t3HudWsRpcInstalled, true);
});
