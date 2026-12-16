"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const bundle = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");
function section(start, end, src = bundle) {
  const a = src.indexOf(start);
  const b = src.indexOf(end, a);
  assert.ok(a >= 0 && b > a, start);
  return src.slice(a, b);
}
const socketCode = section("// src/renderer/ws-rpc.ts", "var previousDrawers;");
const prompts = section("// src/renderer/prompt-suggestion.ts", "// src/renderer/lifecycle.ts");
const projection = ["getHudReactRoot", "extractEnvironmentIdFromRouteHint", "extractLastThreadIdFromHint", "toEpochMs", "readFiberThreadProjection"]
  .map(name => bundle.match(new RegExp("  function " + name + "\\([^]*?\\n  \\}"))[0]).join("\n");
const flush = () => new Promise(resolve => setImmediate(resolve));
const request = { _tag: "Request", tag: "orchestration.subscribePromptSuggestion", id: 17, payload: { threadId: "thread:main" } };
const ack = { _tag: "Ack", requestId: 17 };
const chunk = text => ({ _tag: "Chunk", requestId: 17, values: [{ runId: "r1", text }] });

function fixture() {
  class Socket extends EventTarget {
    readyState = 1;
    sent = [];
    send(data) { this.sent.push(JSON.parse(data)); }
    receive(frame) { this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) })); }
  }
  const originalSend = Socket.prototype.send;
  const p = {
    thread: { id: "thread:main", modelSelection: { provider: "antigravity" }, parentThreadId: null },
    latestRun: { id: "r1", status: "completed", completedAt: Date.now() },
    messages: [{ role: "user", text: "请检查测试" }, { role: "assistant", text: "还要继续吗？" }],
    providerTurns: [],
  };
  const fiber = { memoizedState: { memoizedState: { projection: p } } };
  const timers = new Map(), listeners = new Map(), calls = [], inputs = [];
  const fire = (name, event) => { for (const fn of listeners.get(name) || []) fn(event); };
  const window = {
    WebSocket: Socket,
    addEventListener(name, fn) {
      if (!listeners.has(name)) listeners.set(name, new Set());
      listeners.get(name).add(fn);
    },
    removeEventListener(name, fn) { listeners.get(name)?.delete(fn); },
    __t3HubRpc: async (action, data) => { calls.push({ action, data }); return { ok: true, suggestion: "继续验证功能" }; },
  };
  const rect = () => ({ top: 10, left: 20 });
  const host = { style: {}, getBoundingClientRect: rect, querySelector: () => null, appendChild(node) { this.hint = node; } };
  const editor = {
    tagName: "TEXTAREA", value: "", isConnected: true, parentElement: host, matches: () => false,
    getClientRects: () => [rect()], getBoundingClientRect: rect, getAttribute: () => null,
    closest: () => null, contains(node) { return node === this; }, querySelector: () => null,
    setRangeText(text) { this.value = text; }, dispatchEvent(event) { inputs.push(event.type); },
  };
  const ctx = vm.createContext({
    window, MessageEvent, InputEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    document: {
      addEventListener: window.addEventListener, removeEventListener: window.removeEventListener,
      getElementById: () => ({ __reactContainer$test: { stateNode: { current: fiber } } }),
      querySelector: () => null, createElement: () => ({ style: {}, setAttribute() {}, remove() { delete host.hint; } }),
    },
    getComputedStyle: () => ({ paddingTop: "0px", paddingLeft: "0px", position: "static" }),
    getRouteHint: () => "/thread:main",
    findComposerShell: () => ({ querySelectorAll: () => [editor], querySelector: () => null }),
    setTimeout(fn, ms) { timers.set(fn, ms); return fn; }, clearTimeout(fn) { timers.delete(fn); },
  });
  vm.runInContext(socketCode + projection + prompts, ctx);
  const socket = new window.WebSocket();
  const ws = window.__t3HudWsRpcState;
  function tick(ms = 300) {
    for (const [fn, delay] of timers) if (ms === delay) { timers.delete(fn); fn(); }
  }
  function key(key) {
    const event = { key, target: editor, preventDefault() { this.prevented = true; }, stopImmediatePropagation() {} };
    fire("keydown", event);
    return event.prevented;
  }
  const controller = ctx.installPromptSuggestions();
  fire("t3-hub-prompt-suggestion-config", { detail: { enabled: true } });
  // Configure now schedules an immediate check. Each test sets its own initial turn first.
  controller.cancel();
  return { ctx, window, ws, socket, Socket, originalSend, p, fiber, calls, host, editor, inputs, tick, key, fire, timers, listeners, controller };
}

test("v7 tracks batch subscriptions, preserves numeric requestId, only synthetic Ack is swallowed", async () => {
  const { ws, socket, tick, window } = fixture();
  assert.equal(ws.version, 7);
  socket.send(JSON.stringify([request]));
  assert.ok(ws.hasPromptSubscription("thread:main"));
  const received = [], native = [];
  const stop = ws.onNativePromptSuggestion((thread, run) => native.push([thread, run]));
  socket.addEventListener("message", event => received.push(JSON.parse(event.data)));
  assert.equal(ws.injectPromptSuggestion("thread:main", "r1", "hello"), true);
  await flush();
  assert.deepEqual(received, [chunk("hello")]);
  assert.deepEqual(native, []);
  assert.equal(ws.hasNativePromptSuggestion("thread:main", "r1"), false);
  const other = new window.WebSocket();
  other.send(JSON.stringify(ack));
  assert.deepEqual(other.sent, [ack]);
  socket.send(JSON.stringify([ack, { _tag: "Ping" }]));
  assert.deepEqual(socket.sent[1], [{ _tag: "Ping" }]);
  socket.send(JSON.stringify(ack));
  assert.deepEqual(socket.sent[2], ack);
  ws.injectPromptSuggestion("thread:main", "r1", "again");
  tick(1500);
  socket.send(JSON.stringify(ack));
  assert.equal(socket.sent.length, 4);
  socket.receive([chunk("  "), chunk("native")]);
  await flush();
  assert.deepEqual(native, [["thread:main", "r1"]]);
  assert.equal(ws.injectPromptSuggestion("thread:main", "r1", "blocked"), false);
  stop();
  socket.send(JSON.stringify({ ...ack, _tag: "Interrupt" }));
  assert.equal(ws.hasPromptSubscription("thread:main"), false);
  socket.send(JSON.stringify(request));
  socket.dispatchEvent(new Event("close"));
  assert.equal(ws.hasPromptSubscription("thread:main"), false);
});

test("real chunks get Ack priority during the synthetic timeout, including batches and empty suggestions", () => {
  for (const nativeFirst of [true, false]) {
    const { socket, ws, timers } = fixture();
    socket.send(JSON.stringify(request));
    const native = () => socket.receive([chunk("native"), chunk("")]);
    if (nativeFirst) native();
    assert.ok(ws.injectPromptSuggestion("thread:main", "r2", "local"));
    if (!nativeFirst) native();
    socket.send(JSON.stringify(ack));
    assert.deepEqual(socket.sent[1], ack);
    assert.equal(timers.size, 1);
    const unrelated = { _tag: "Ping", payload: { ...ack, tag: request.tag } };
    socket.send(JSON.stringify([unrelated, ack, ack, { ...ack, requestId: 18 }]));
    assert.deepEqual(socket.sent[2], [unrelated, ack, { ...ack, requestId: 18 }]);
    assert.equal(timers.size, 0);
    socket.send(JSON.stringify(ack));
    assert.deepEqual(socket.sent[3], ack);
  }
});

test("synthetic timeout only expires its own frame and escaped JSON tags are recognized", () => {
  const { socket, ws, timers } = fixture();
  socket.send(JSON.stringify(request));
  for (const id of ["a", "b"]) assert.ok(ws.injectPromptSuggestion("thread:main", id, "next"));
  const [first, second] = timers.keys();
  socket.send(String.raw`{"_tag":"\u0041ck","requestId":17}`);
  assert.equal(socket.sent.length, 1);
  assert.deepEqual([...timers.keys()], [second]);
  first(); // An already-queued timeout cannot consume the second frame.
  socket.send(JSON.stringify(ack));
  assert.equal(socket.sent.length, 1);
  assert.equal(timers.size, 0);
});

test("idle sockets skip JSON decoding and resume it only for a subscription or pending RPC", async () => {
  const { ctx, socket, window } = fixture();
  let parses = 0;
  ctx.JSON = { ...JSON, stringify: JSON.stringify, parse(text) { parses++; return JSON.parse(text); } };
  socket.receive(chunk("idle"));
  assert.equal(parses, 0);
  socket.send(JSON.stringify(request));
  parses = 0;
  socket.receive({ _tag: "Exit", requestId: 17 });
  socket.receive(chunk("idle"));
  assert.equal(parses, 1);
  const rpc = window.__t3HudRemoteRpc("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "test", {});
  parses = 0;
  socket.receive({ _tag: "Exit", requestId: socket.sent.at(-1).id, exit: { _tag: "Failure" } });
  await rpc;
  socket.receive(chunk("idle"));
  assert.equal(parses, 1);
});

test("v7 reload transfers live subscriptions and only the current owner can release sockets and pending timers", async () => {
  const f = fixture();
  const { window, socket, ws, Socket, originalSend, timers } = f;
  socket.send(JSON.stringify(request));
  const ctor = window.WebSocket, send = Socket.prototype.send;
  const dispose = vm.runInContext("(() => {" + socketCode + "\nreturn disposeWsRpc; })()", f.ctx);
  f.ctx.disposeWsRpc();
  assert.equal(window.WebSocket, ctor);
  assert.equal(Socket.prototype.send, send);
  assert.equal(window.__t3HudWsRpcState, ws);
  assert.ok(ws.injectPromptSuggestion("thread:main", "r1", "local"));
  const rpc = window.__t3HudRemoteRpc("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "test", {});
  assert.equal(timers.size, 2);
  dispose();
  dispose();
  assert.equal(timers.size, 0);
  assert.equal((await rpc).ok, false);
  assert.equal(window.WebSocket, Socket);
  assert.equal(Socket.prototype.send, originalSend);
  assert.equal(window.__t3HudWsRpcState, undefined);
  assert.equal(window.__t3HudRemoteRpc, undefined);
  assert.equal(ws.hasPromptSubscription("thread:main"), false);
  socket.send(JSON.stringify(ack));
  assert.deepEqual(socket.sent.at(-1), ack);
});

test("dispose preserves later WebSocket wrappers and leaves retained HUD wrappers inert", () => {
  const { window, ctx, Socket, ws } = fixture();
  const laterCtor = class extends window.WebSocket {};
  const send = Socket.prototype.send;
  const laterSend = function (data) { return send.call(this, data); };
  window.WebSocket = laterCtor;
  Socket.prototype.send = laterSend;
  ctx.disposeWsRpc();
  assert.equal(window.WebSocket, laterCtor);
  assert.equal(Socket.prototype.send, laterSend);
  const socket = new window.WebSocket();
  socket.send(JSON.stringify(request));
  assert.deepEqual(socket.sent, [request]);
  assert.equal(ws.hasPromptSubscription("thread:main"), false);
});

test("v7 delegates legacy environments to the previous RPC and restores it on disposal", async () => {
  const f = fixture();
  f.ctx.disposeWsRpc();
  const env = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
  const previous = { version: 6, snapshot: () => ({ version: 6, openSockets: 1, environments: [env] }) };
  const rpc = async (id, tag) => ({ ok: true, value: [id, tag] });
  Object.assign(f.window, { __t3HudRemoteRpc: rpc, __t3HudWsRpcState: previous, __t3HudWsRpcInstalled: true });
  vm.runInContext(socketCode, f.ctx);
  assert.equal(f.window.__t3HudWsRpcState.version, 7);
  assert.deepEqual([...f.window.__t3HudWsRpcState.snapshot().environments], [env]);
  assert.deepEqual((await f.window.__t3HudRemoteRpc(env, "test", {})).value, [env, "test"]);
  f.ctx.disposeWsRpc();
  assert.equal(f.window.__t3HudWsRpcState, previous);
  assert.equal(f.window.__t3HudRemoteRpc, rpc);
  assert.equal(f.window.__t3HudWsRpcInstalled, true);
});

test("dispose releases connection waiters before their timeout", async () => {
  const f = fixture();
  f.socket.readyState = 0;
  const rpc = f.window.__t3HudRemoteRpc("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "test", {});
  assert.deepEqual([...f.timers.values()], [1800]);
  f.ctx.disposeWsRpc();
  assert.equal(f.timers.size, 0);
  assert.equal((await rpc).ok, false);
});

test("cleanup restores only HUD-owned history hooks and disables retained wrappers", () => {
  const hooks = section("var origPushState =", 'window.addEventListener("hashchange", onRouteMaybeChanged)');
  const cleanup = section("window.__t3HudCleanup = () => {", "const snapshots = stopThreadPortals");
  for (const later of ["pushState", "replaceState"]) {
    let routes = 0, calls = 0, disposedWs = 0;
    const original = { pushState() { calls++; }, replaceState() { calls++; } };
    const history = { ...original };
    const ctx = vm.createContext({ history, window: {}, prompts: null, disposed: false,
      onRouteMaybeChanged() { routes++; }, disposeWsRpc() { disposedWs++; } });
    vm.runInContext(hooks + cleanup + "};", ctx);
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

test("only confirmed AGY main threads with recent completion or running→completed qualify", async () => {
  for (const change of [
    f => { f.p.thread.modelSelection.provider = "claude"; },
    f => { f.p.thread.modelSelection.provider = "codex"; },
    f => { f.p.thread.parentThreadId = "parent"; },
    f => { delete f.p.thread.parentThreadId; },
    f => { delete f.p.thread.parentThreadId; f.p.thread.lineage = { parentThreadId: "parent", relationshipToParent: "subagent" }; },
    f => { delete f.p.thread.parentThreadId; f.p.thread.lineage = { parentThreadId: null, relationshipToParent: "subagent" }; },
    f => { f.p.latestRun.driver = "codex"; },
    f => { f.p.latestRun.completedAt -= 1801000; },
    f => { f.p.latestRun.status = "failed"; },
    f => { f.editor.value = "draft"; },
    f => { f.fiber.memoizedProps = { popout: { threadRef: {} } }; },
    f => { f.fiber.memoizedProps = { "data-side-chat-pane": true }; },
  ]) {
    const f = fixture();
    change(f);
    f.controller.check();
    f.tick();
    assert.equal(f.calls.length, 0);
  }
  const f = fixture();
  delete f.p.latestRun.completedAt;
  f.p.latestRun.status = "running";
  f.controller.check();
  f.p.latestRun.status = "completed";
  f.socket.send(JSON.stringify(request));
  let received;
  f.socket.addEventListener("message", e => { received = JSON.parse(e.data); f.socket.send(JSON.stringify(ack)); });
  f.controller.check();
  assert.equal(f.calls.length, 0);
  f.tick();
  await flush();
  assert.deepEqual(received, chunk("继续验证功能"));
  assert.equal(f.socket.sent.length, 1);
  assert.equal(f.host.hint, undefined);
  f.controller.check();
  f.tick();
  assert.equal(f.calls.length, 1);
  // Switching away mid-flight and coming back delivers the cached prediction in 0ms without re-calling.
  const ret = fixture();
  let finishRet;
  ret.window.__t3HubRpc = () => new Promise(resolve => { finishRet = resolve; });
  ret.controller.check();
  ret.tick();
  ret.ctx.getRouteHint = () => "/other";
  ret.controller.check();
  finishRet({ ok: true, suggestion: "切回立即恢复" });
  await flush();
  assert.equal(ret.host.hint, undefined);
  ret.ctx.getRouteHint = () => "/thread:main";
  ret.controller.check();
  assert.match(ret.host.hint.textContent, /切回立即恢复/);
  ret.controller.dispose();
  // T3 v2 lineage.parentThreadId === null without top-level parentThreadId qualifies as a main thread.
  const v2 = fixture();
  delete v2.p.thread.parentThreadId;
  v2.p.thread.lineage = { parentThreadId: null, relationshipToParent: null, rootThreadId: "thread:main" };
  v2.controller.check();
  v2.tick();
  await flush();
  assert.equal(v2.calls.length, 1);
  v2.controller.dispose();
});

test("native during grace suppresses RPC, native in flight invalidates late reply", async () => {
  for (const inFlight of [false, true]) {
    const f = fixture();
    f.socket.send(JSON.stringify(request));
    const seen = [];
    f.socket.addEventListener("message", e => seen.push(JSON.parse(e.data)));
    let finish;
    f.window.__t3HubRpc = () => new Promise(resolve => { finish = resolve; });
    f.controller.check();
    if (inFlight) f.tick();
    f.socket.receive(chunk("native"));
    await flush();
    f.tick();
    assert.equal(Boolean(finish), inFlight);
    finish?.({ ok: true, suggestion: "late" });
    await flush();
    assert.deepEqual(seen, [chunk("native")]);
    assert.equal(f.host.hint, undefined);
  }
});

test("thread changes, new runs, edits, settings changes and disposal invalidate pending callbacks", async () => {
  for (const change of [
    f => { f.ctx.getRouteHint = () => "/other"; },
    f => { f.p.latestRun = { id: "r2", status: "running" }; },
    f => f.fire("beforeinput", { target: f.editor }),
    f => f.fire("t3-hub-prompt-suggestion-config", { detail: { enabled: false } }),
    f => f.controller.dispose(),
  ]) {
    const f = fixture();
    let finish;
    f.window.__t3HubRpc = () => new Promise(resolve => { finish = resolve; });
    f.controller.check();
    f.tick();
    change(f);
    finish({ ok: true, suggestion: "late" });
    await flush();
    assert.equal(f.host.hint, undefined);
    f.controller.dispose();
    for (const handlers of f.listeners.values()) assert.equal(handlers.size, 0);
  }
});

test("rejected native injection immediately mounts one usable ghost and caches it across route changes", async () => {
  const f = fixture();
  f.socket.send(JSON.stringify(request));
  let attempts = 0;
  f.ws.injectPromptSuggestion = () => { attempts++; return false; };
  f.controller.check();
  f.tick();
  await flush();
  assert.match(f.host.hint.textContent, /继续验证功能/);
  f.controller.check();
  assert.equal(attempts, 1);
  f.ctx.getRouteHint = () => "/other";
  f.controller.check();
  f.ctx.getRouteHint = () => "/thread:main";
  f.controller.check();
  assert.equal(attempts, 2);
  assert.equal(f.calls.length, 1);
  f.key("Tab");
  assert.equal(f.editor.value, "继续验证功能");
  assert.equal(f.host.hint, undefined);
});

test("failed ghost mount does not consume delivery and can recover from cache", async () => {
  const f = fixture();
  const append = f.host.appendChild;
  f.host.appendChild = () => { throw new Error("detached"); };
  f.controller.check();
  f.tick();
  await flush();
  f.controller.check();
  assert.equal(f.host.style.position, undefined);
  f.host.appendChild = append;
  f.controller.check();
  assert.match(f.host.hint.textContent, /继续验证功能/);
  assert.equal(f.calls.length, 1);
});

test("failure counters evict only the oldest of 257 distinct turns", async () => {
  const f = fixture();
  let attempts = 0;
  f.window.__t3HubRpc = async () => { attempts++; return { ok: false }; };
  async function fail(id) {
    f.p.latestRun.id = "r" + id;
    f.controller.check();
    f.tick();
    await flush();
  }
  for (let i = 0; i <= 256; i++) await fail(i);
  assert.equal(attempts, 257);
  await fail(1);
  await fail(1);
  assert.equal(attempts, 258);
  await fail(0);
  await fail(0);
  await fail(0);
  assert.equal(attempts, 260);
});

test("hot reload fallback Tab inserts without sending, Escape and typing dismiss", async () => {
  for (const key of ["Escape", "Tab", "a"]) {
    const f = fixture();
    f.controller.check();
    f.tick();
    await flush();
    assert.match(f.host.hint.textContent, /继续验证功能.*Tab/);
    assert.equal(f.key(key), key === "Tab" ? true : undefined);
    assert.equal(f.editor.value, key === "Tab" ? "继续验证功能" : "");
    assert.deepEqual(f.inputs, key === "Tab" ? ["input"] : []);
    assert.equal(f.host.hint, undefined);
  }
});

test("context keeps latest five user turns and final choice, omits tools, delegated prompts and long code", () => {
  const { ctx, p } = fixture();
  p.messages = [];
  for (let i = 0; i < 8; i++) {
    p.messages.push({ role: "user", text: "请检查 " + i }, { role: "assistant", text: "x".repeat(1600) });
  }
  p.messages.push({ role: "assistant", text: "```ts\n" + "x".repeat(401) + "\n```\n方案一还是二？" },
    { role: "tool", text: "omit" }, { role: "user", text: "Delegated task ignored" },
    { role: "user", text: "ignored", createdBy: "agent" }, { threadId: "other", role: "user", text: "ignored" });
  p.plans = [{ steps: [{ status: "completed", text: "done" }, { status: "pending", text: "test" }] }];
  const result = ctx.promptContext(p, "thread:main");
  assert.equal(result.messages.filter(m => m.role === "user").length, 5);
  assert.equal(result.originalRequest, "请检查 0");
  assert.equal(result.messages[0].text, "请检查 3");
  assert.equal(result.messages.at(-1).text, "[code omitted]\n方案一还是二？");
  assert.equal(result.language, "zh");
  assert.equal(result.planSteps.length, 1);
  assert.equal(result.planSteps[0].text, "test");
  assert.ok(result.messages.reduce((sum, m) => sum + m.text.length, 0) <= 5200);
});

test("prediction RPC anchors the first human request and keeps both ends within a shared budget", async () => {
  const f = fixture();
  const long = (head, tail) => head + "字".repeat(2000) + tail;
  f.p.thread.title = long("标题", "末尾");
  f.p.thread.branch = long("release/", "v1.5.1");
  f.p.messages = [
    { threadId: "other", role: "user", text: "wrong thread" },
    { role: "user", createdBy: "agent", text: "ignore" },
    { item: { kind: "user_message", payload: { delegatedCompletion: true, text: "skip" } } },
    { role: "user", text: "Delegated task x" },
    { role: "user", text: "[T3 Code: the agent in T3 thread x]" },
    { item: { kind: "user_message", payload: { text: long("修复预测", "保留旧配置") } } },
  ];
  for (let i = 0; i < 6; i++) {
    f.p.messages.push({ role: "user", text: long("用户" + i, "目标" + i) },
      { role: "assistant", text: long("文件" + i, "方案" + i) });
  }
  f.p.planSteps = Array.from({ length: 5 }, () => ({ text: long("跑", "测试"), status: "pending" }));
  f.controller.check();
  f.tick();
  await flush();
  const { action, data } = f.calls[0];
  assert.equal(action, "promptSuggestion:predict");
  assert.equal(data.originalRequest.length, 450);
  assert.match(data.originalRequest, /^修复预测字+\n\.\.\.\n字+保留旧配置$/);
  assert.equal(data.threadTitle.length, 80);
  assert.equal(data.branch.length, 60);
  assert.match(data.threadTitle, /^标题.*末尾$/s);
  assert.match(data.branch, /^release\/.*v1\.5\.1$/s);
  assert.equal(data.messages.length, 10);
  assert.equal(data.messages.at(-1).text.length, 1400);
  assert.equal(data.messages.at(-2).text.length, 800);
  assert.ok(data.messages.slice(0, -2).every(m => m.text.length <= 350));
  for (const [i, m] of data.messages.entries()) {
    const n = Math.floor(i / 2) + 1;
    assert.ok(m.text.startsWith((i % 2 ? "文件" : "用户") + n));
    assert.ok(m.text.includes("\n...\n"));
    assert.ok(m.text.endsWith((i % 2 ? "方案" : "目标") + n));
  }
  const total = [...data.messages, ...data.planSteps].reduce((n, m) => n + m.text.length, 0)
    + data.originalRequest.length + data.threadTitle.length + data.branch.length;
  assert.equal(total, 5200);
  f.controller.dispose();
});

test("DOM fallback finds the human anchor and five recent turns despite long progress sequences", () => {
  const { ctx, p } = fixture();
  p.messages = [];
  const el = (messageRole, textContent, createdBy) => ({
    dataset: { messageRole, createdBy }, closest: () => null, getClientRects: () => [{}],
    cloneNode: () => ({ textContent, querySelectorAll: () => [] }),
  });
  const elements = [el("user", "ignore", "agent"), el("user", "原始请求")];
  for (let i = 0; i < 6; i++) {
    elements.push(el("user", "要求" + i), ...Array.from({ length: 8 }, () => el("assistant", "进度")), el("assistant", "结论" + i));
  }
  ctx.document.querySelector = () => ({ querySelectorAll: () => elements });
  const result = ctx.promptContext(p, "thread:main");
  assert.equal(result.originalRequest, "原始请求");
  assert.equal(result.messages.length, 10);
  assert.equal(result.messages[0].text, "要求1");
  assert.equal(result.messages.at(-1).text, "结论5");
});

test("General settings previews sources, refreshes local models and emits only saved configurations", async () => {
  const drawer = fs.readFileSync(path.join(__dirname, "../src/hub-drawer-ui.js"), "utf8");
  const controls = section("let prompt=", "function resolveSettingsTab(", drawer);
  const calls = [], events = [], errors = [];
  let config = { enabled: true, source: "claude_code", model: "a", thinking: "on" };
  let thinkingLevels;
  let offline = true, recovered = false, failSave = false;
  const option = id => ({ id, labelZh: id, labelEn: id });
  const ctx = vm.createContext({
    rt: {}, state: {}, esc: s => s.replaceAll("<", "&lt;").replaceAll('"', "&quot;"), tr: zh => zh, renderHubSettingsPanel() {},
    toast: text => errors.push(text),
    CustomEvent: class { constructor(type, init) { this.type = type; this.detail = init.detail; } },
    window: { dispatchEvent: e => events.push(e) },
    request: async (action, data) => {
      calls.push([action, { ...data }]);
      if (action === "promptSuggestion:config:get") {
        const local = (data.source || config.source) === "ollama";
        return { config, sources: ["claude_code", "ollama"].map(option), recovered, thinkingLevels,
          models: ["auto", ...(local ? offline ? [] : ["local:9b"] : ["a", "b", '<x"y>'])].map(option),
          gatewayReachable: !local || !offline, resolvedModel: local ? offline ? null : "local:9b" : "a" };
      }
      assert.equal(action, "promptSuggestion:config:set");
      if (failSave) throw new Error("save failed");
      config = { ...data };
      recovered = false;
      return { config };
    },
  });
  vm.runInContext(controls, ctx);
  await ctx.loadPromptSettings();
  const html = ctx.renderPromptSettings();
  for (const text of ["AGY 建议下一条提示词", "自动选择（当前：a）", "预测来源（Agent）", "预测模型", "深度思考",
    "关闭 · 最快", "Low · 低", "Medium · 中", "High · 高", "XHigh · 超高", "Max · 最大",
    "refresh-prompt-models", "promptSuggestionSource", "promptSuggestionModel", "promptSuggestionThinking"]) {
    assert.ok(html.includes(text), text);
  }
  assert.doesNotMatch(html, /magpie|<x"y>/i);
  assert.match(html, /最近对话.*本机回环网关（127\.0\.0\.1）.*不消耗 AGY 额度.*Tab/);
  ctx.tr = (_, en) => en;
  assert.match(ctx.renderPromptSettings(), /recent messages.*local loopback gateway \(127\.0\.0\.1\).*no AGY quota.*Tab/);
  ctx.tr = zh => zh;
  assert.match(html, /value="high" selected/);
  assert.doesNotMatch(html, /value="on"/);
  assert.match(html, /&lt;x&quot;y>/);
  await ctx.updatePromptSettings("model", "bad");
  await ctx.updatePromptSettings("source", "antigravity");
  await ctx.updatePromptSettings("thinking", "bad");
  assert.equal(calls.length, 1);
  ctx.settingsMod = ctx;
  vm.runInContext(section("function onChange(event)", "function onKeydown(event)", drawer), ctx);
  for (const [name, value] of [["promptSuggestionModel", "b"], ["promptSuggestionThinking", "off"], ["promptSuggestionSource", "ollama"]]) {
    ctx.onChange({ target: { name, value } });
    await flush();
  }
  assert.deepEqual(calls.slice(-2), [
    ["promptSuggestion:config:get", { source: "ollama" }],
    ["promptSuggestion:config:set", { enabled: true, source: "ollama", model: "auto", thinking: "off" }],
  ]);
  assert.equal(events[0].type, "t3-hub-prompt-suggestion-config");
  assert.equal(events[0].detail.model, "b");
  assert.equal(events[1].detail.thinking, "off");
  assert.equal(events[2].detail.source, "ollama");
  assert.match(ctx.renderPromptSettings(), /自动选择（未检测到可用本地模型）[\s\S]*暂时无法连接网关/);
  assert.doesNotMatch(ctx.renderPromptSettings(), /disabled|value="b"/);
  offline = false;
  await ctx.loadPromptSettings();
  assert.match(ctx.renderPromptSettings(), /自动选择（当前：local:9b）/);
  assert.equal(events.length, 3);
  await ctx.updatePromptSettings("model", "local:9b");
  await ctx.updatePromptSettings("enabled");
  assert.equal(events[4].detail.enabled, false);
  failSave = true;
  await ctx.updatePromptSettings("source", "claude_code");
  assert.equal(events.length, 5);
  assert.equal(errors.length, 1);
  assert.match(ctx.renderPromptSettings(), /value="local:9b" selected/);
  failSave = false;
  recovered = true;
  await ctx.loadPromptSettings();
  assert.match(ctx.renderPromptSettings(), /保存默认值/);
  await ctx.updatePromptSettings("recover");
  assert.doesNotMatch(ctx.renderPromptSettings(), /保存默认值/);
  assert.equal(events.length, 6);
  const levels = ["auto", "off", "low", "medium", "high", "xhigh", "max"];
  thinkingLevels = levels.map(id => ({ ...option(id), labelZh: "后端-" + id }));
  await ctx.loadPromptSettings();
  for (const value of levels) {
    ctx.onChange({ target: { name: "promptSuggestionThinking", value } });
    await flush();
    assert.equal(config.thinking, value);
    assert.equal(events.at(-1).detail.thinking, value);
    await ctx.loadPromptSettings();
    assert.ok(ctx.renderPromptSettings().includes(`value="${value}" selected>后端-${value}</option>`));
  }
});

test("reconfiguring after Escape lets the new prediction be cached for the same turn", async () => {
  const f = fixture();
  f.controller.check();
  f.tick();
  await flush();
  f.key("Escape");
  assert.equal(f.host.hint, undefined);
  f.fire("t3-hub-prompt-suggestion-config", { detail: { enabled: true, thinking: "max" } });
  f.tick();
  await flush();
  assert.equal(f.calls.length, 2);
  assert.ok(f.host.hint);
  f.ctx.getRouteHint = () => "/other";
  f.controller.check();
  assert.equal(f.host.hint, undefined);
  f.ctx.getRouteHint = () => "/thread:main";
  f.controller.check();
  assert.match(f.host.hint.textContent, /继续验证功能/);
  f.tick();
  assert.equal(f.calls.length, 2);
  f.controller.dispose();
});

test("cold config failures stop at two attempts per turn and settings changes allow a retry", async () => {
  for (const reply of [{ ok: false }, undefined, { ok: true, config: {} }]) {
    const f = fixture();
    f.controller.dispose();
    const controller = f.ctx.installPromptSuggestions();
    const calls = [];
    f.window.__t3HubRpc = async action => {
      calls.push(action);
      return action.endsWith(":get") ? reply : { ok: true, suggestion: "recovered" };
    };
    for (let i = 0; i < 5; i++) {
      controller.check();
      f.tick();
      await flush();
    }
    assert.deepEqual(calls, ["promptSuggestion:config:get", "promptSuggestion:config:get"]);
    f.fire("t3-hub-prompt-suggestion-config", { detail: { enabled: true } });
    f.tick();
    await flush();
    assert.match(f.host.hint.textContent, /recovered/);
    controller.dispose();
  }
});

test("switching models discards old in-flight responses and immediately recomputes the same turn", async () => {
  for (const oldFirst of [true, false]) {
    const f = fixture();
    const pending = [];
    f.window.__t3HubRpc = () => new Promise(resolve => pending.push(resolve));
    f.controller.check();
    f.tick();
    f.fire("t3-hub-prompt-suggestion-config", { detail: { enabled: true, model: "new" } });
    if (oldFirst) {
      pending[0]({ ok: true, suggestion: "stale" });
      await flush();
      assert.equal(f.host.hint, undefined);
    }
    f.tick();
    assert.equal(pending.length, 2);
    pending[1]({ ok: true, suggestion: "fresh" });
    await flush();
    if (!oldFirst) {
      pending[0]({ ok: true, suggestion: "stale" });
      await flush();
    }
    assert.match(f.host.hint.textContent, /fresh/);
    f.ctx.getRouteHint = () => "/other";
    f.controller.check();
    f.ctx.getRouteHint = () => "/thread:main";
    f.controller.check();
    assert.match(f.host.hint.textContent, /fresh/);
    assert.equal(pending.length, 2);
    f.controller.dispose();
  }
});

test("cold disabled setting prevents context delivery, and config changes take effect without a reload", async () => {
  const f = fixture();
  f.controller.dispose();
  const controller = f.ctx.installPromptSuggestions();
  const actions = [];
  f.window.__t3HubRpc = async action => {
    actions.push(action);
    return action.endsWith(":get") ? { ok: true, config: { enabled: false } } : { ok: true, suggestion: "next" };
  };
  controller.check();
  f.tick();
  await flush();
  assert.deepEqual(actions, ["promptSuggestion:config:get"]);
  f.fire("t3-hub-prompt-suggestion-config", { detail: { enabled: true } });
  f.p.latestRun.id = "r2";
  controller.check();
  f.tick();
  await flush();
  assert.deepEqual(actions, ["promptSuggestion:config:get", "promptSuggestion:predict"]);
  assert.match(f.host.hint.textContent, /next/);
  f.fire("t3-hub-prompt-suggestion-config", { detail: { enabled: false } });
  assert.equal(f.host.hint, undefined);
});

test("actual renderer transport uses 14s for predictions and 8s for other reads", async () => {
  const delays = [];
  const ctx = vm.createContext({
    window: { __t3HudBridge: { getGitGraph: async () => ({ ok: true }) } },
    setTimeout(_fn, ms) { delays.push(ms); return 1; }, clearTimeout() {},
  });
  vm.runInContext(section("// src/renderer/backend-rpc.ts", "// src/renderer/i18n-format.ts"), ctx);
  await ctx.window.__t3HubRpc("promptSuggestion:predict", {});
  await ctx.window.__t3HubRpc("promptSuggestion:config:get", {});
  assert.deepEqual(delays, [14000, 8000]);
});

test("native wins even in the same turn as a resolved side request, and after a fallback appeared", async () => {
  for (const preSubscribed of [true, false]) {
    const f = fixture();
    const seen = [];
    f.socket.addEventListener("message", e => seen.push(JSON.parse(e.data)));
    if (preSubscribed) f.socket.send(JSON.stringify(request));
    f.controller.check();
    f.tick();
    if (!preSubscribed) {
      await flush();
      assert.ok(f.host.hint);
      f.socket.send(JSON.stringify(request));
    }
    f.socket.receive(chunk("native"));
    assert.equal(f.host.hint, undefined);
    await flush();
    assert.deepEqual(seen, [chunk("native")]);
  }
});

test("contenteditable acceptance inserts only at a composer-owned selection", async () => {
  for (const inside of [true, false]) {
    const f = fixture();
    const commands = [];
    f.editor.tagName = "DIV";
    f.editor.textContent = "";
    f.ctx.document.getSelection = () => ({ anchorNode: f.editor, focusNode: inside ? f.editor : {} });
    f.ctx.document.execCommand = (...args) => commands.push(args);
    f.controller.check();
    f.tick();
    await flush();
    f.key("Tab");
    assert.deepEqual(commands, inside ? [["insertText", false, "继续验证功能"]] : []);
    assert.equal(Boolean(f.host.hint), !inside);
  }
});

test("contenteditable Tab retains the ghost on failed insertion, then inserts plain text and collapses the caret", async () => {
  const f = fixture();
  const { editor, ctx, host } = f;
  Object.assign(editor, { tagName: "DIV", textContent: "", isContentEditable: true });
  const actions = [];
  const range = {
    startContainer: editor, endContainer: {},
    insertNode(node) { actions.push("insert"); editor.textContent = node.data; },
    setStartAfter(node) { actions.push(["after", node.data]); },
    collapse(toStart) { actions.push(["collapse", toStart]); },
  };
  const selection = {
    anchorNode: editor, focusNode: editor, rangeCount: 1, getRangeAt: () => range,
    removeAllRanges() { actions.push("remove"); },
    addRange(value) { assert.equal(value, range); actions.push("add"); },
  };
  ctx.document.getSelection = () => selection;
  ctx.document.execCommand = () => { f.fire("beforeinput", { target: editor }); return false; };
  ctx.document.createTextNode = data => ({ data });
  editor.dispatchEvent = event => {
    actions.push([event.type, event.bubbles, event.inputType, event.data]);
    f.fire("input", { target: editor });
  };
  f.controller.check();
  f.tick();
  await flush();
  const hint = host.hint;
  assert.ok(hint);
  f.key("Tab");
  assert.equal(host.hint, hint);
  assert.deepEqual(actions, []);
  range.endContainer = editor;
  const insert = range.insertNode;
  range.insertNode = () => { throw new Error("invalid range"); };
  f.key("Tab");
  assert.equal(host.hint, hint);
  range.insertNode = insert;
  f.key("Tab");
  assert.equal(editor.textContent, "继续验证功能");
  assert.equal(host.hint, undefined);
  assert.deepEqual(actions, ["insert", ["after", "继续验证功能"], ["collapse", true], "remove", "add",
    ["input", true, "insertText", "继续验证功能"]]);
});
