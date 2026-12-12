"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const src = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");
function getFunction(name) {
  const code = src.match(new RegExp(`  function ${name}\\([^]*?\\n  \\}`));
  assert.ok(code, name);
  return code[0];
}
const owner = "11111111-1111-4111-8111-111111111111";
const remote = "22222222-2222-4222-8222-222222222222";
const tid = "thread:delegated-task:command%3A7";
const route = env => "/_t3_env_/" + env + "/" + encodeURIComponent(tid);

test("native and explicit environment routes agree, including imported environment aliases", () => {
  const env = vm.runInNewContext(getFunction("extractEnvironmentIdFromRouteHint") + "\nextractEnvironmentIdFromRouteHint");
  for (const id of [owner, remote, "remote:west"]) {
    assert.equal(env("/" + encodeURIComponent(id) + "/legacy-thread"), id);
    assert.equal(env(route(encodeURIComponent(id))), id);
  }
  for (const prefix of ["draft", "threads", "_chat", "projects", "settings"]) {
    assert.equal(env("/" + prefix + "/legacy-thread"), "");
  }
});

function fixture() {
  const host = {}, doc = {};
  const child = Object.assign(new EventTarget(), { opener: host, document: doc, location: { href: "about:blank" } });
  const chat = { ownerDocument: doc, isConnected: true };
  const popout = { name: "t3-thread-popout:1", chat, popups: {ownerDocument: doc}, window: child,
    threadRef: {environmentId: owner, threadId: tid} };
  const current = { memoizedProps: {popout}, child: {stateNode: {containerInfo: chat}, child: {}} };
  const root = { __reactContainer$test: {stateNode: {current}} };
  return {host, doc, child, popout, current, root};
}

test("0.1.16 only recognizes a connected, committed T3 portal owned by its opener", () => {
  const find = vm.runInNewContext(getFunction("threadPortals") + "\nthreadPortals");
  const f = fixture();
  assert.equal(find(f.host, f.root).get(f.child).pathname, route(owner));
  for (const reject of [
    f => { f.child.opener = {}; }, f => { f.popout.chat.isConnected = false; },
    f => { f.child.location.href = "https://example.invalid"; }, f => { f.child.closed = true; },
    f => { f.popout.name = "preview"; }, f => { f.popout.threadRef.environmentId = ""; },
    f => { f.current.child.stateNode.containerInfo = {}; }, f => { f.child.document = {}; },
    f => { f.popout.popups.ownerDocument = {}; },
    f => { f.root.__reactContainer$test.stateNode.current = {}; },
  ]) {
    const bad = fixture(); reject(bad);
    assert.equal(find(bad.host, bad.root).size, 0, String(reject));
  }
});

test("0.1.16 portal lifecycle follows the committed environment, disposes once and blocks stale RPC", async () => {
  const {host, root, child, popout} = fixture();
  let tick, cleanups = 0, destroys = 0, requests = 0, stopped = false;
  const scopes = [];
  host.__t3SidecarHub = {installThreadDrawer(w) { w.__t3SidecarHub = {destroy: () => destroys++}; }};
  host.__t3HudRemoteRpc = () => { requests++; return {ok:true}; };
  const stop = vm.runInNewContext(getFunction("threadPortals") + "\n" + getFunction("watchThreadPortals") +
    "\nwatchThreadPortals()", {
      window: host, document: {getElementById: () => root}, disposed: false,
      setInterval: fn => {tick=fn;return 12;}, clearInterval: id => {stopped=id===12;},
      mountT3Hud(w, _d, _h, scope) {scopes.push(scope);w.__t3HudCleanup=()=>cleanups++;},
      callBackend() {requests++;return {ok:true};},
    });
  tick();tick();
  assert.equal(scopes.length,1);
  assert.equal((await child.__t3HudRemoteRpc(remote)).ok,false);
  assert.equal((await child.__t3HudRemoteRpc(owner)).ok,true);
  popout.threadRef.environmentId=remote;
  tick();
  assert.equal(scopes[1].router.state.location.pathname,route(remote));
  assert.equal(scopes[0].callBackend("getThreadStats").ok,false);
  assert.equal(requests,1);
  child.dispatchEvent(new Event("pagehide"));
  stop();
  assert.deepEqual([cleanups,destroys,stopped],[2,2,true]);
});

test("remote projection rejects a different environment even if thread ids coincide", () => {
  const fiber = environmentId => ({memoizedState:{memoizedState:{environmentId,projection:{
    thread:{id:tid,title:environmentId},providerTurns:[]}}}});
  const first=fiber(owner);
  const read=vm.runInNewContext(["getHudReactRoot","extractEnvironmentIdFromRouteHint","toEpochMs","extractLastThreadIdFromHint","buildProjectionPayload","readFiberThreadProjection"]
    .map(getFunction).join("\n")+"\nreadFiberThreadProjection",{document:{getElementById:()=>({__reactContainer$fixture:first})}});
  assert.equal(read(route(remote)),null);
  first.sibling=fiber(remote);
  assert.equal(read(route(remote)).title,remote);
  assert.equal(read(route(owner)).title,owner);
});

test("hot reload restores drafts only in their original chat window and environment", () => {
  const {host, root, popout} = fixture();
  const drafts = { draft: "unsaved fixture" };
  let tick, restored;
  host.__t3SidecarHub = {
    installThreadDrawer(w, _d, _loc, _router, saved) {
      restored = saved;
      w.__t3SidecarHub = {snapshot: () => ({ drafts }), destroy() {}};
    },
  };
  const start = vm.runInNewContext(getFunction("threadPortals") + "\n" + getFunction("watchThreadPortals") +
    "\nwatchThreadPortals", {
      window: host, document: {getElementById: () => root}, disposed: false,
      setInterval: fn => { tick = fn; return 1; }, clearInterval() {}, mountT3Hud() {},
    });
  const first = start();
  tick();
  assert.equal(restored, null);
  const second = start(first());
  tick();
  assert.equal(restored.drafts, drafts);
  const third = start(second());
  popout.threadRef.environmentId = remote;
  tick();
  assert.equal(restored, null);
  third();
});

test("an uncommitted Fiber and a popup navigated between scans cannot grant access", async () => {
  const {host, root, current, child} = fixture();
  let tick, scope, requests = 0;
  const stop = vm.runInNewContext(getFunction("threadPortals") + "\n" + getFunction("watchThreadPortals") +
    "\nwatchThreadPortals()", {
      window: host, document: {getElementById: () => root}, disposed: false,
      setInterval: fn => {tick=fn;return 1;}, clearInterval() {},
      mountT3Hud(w, doc, history, slot) { scope = slot; },
      callBackend() { requests++; return {ok:true}; },
    });
  root.__reactContainer$test = current;
  tick();
  assert.equal(scope, undefined);
  root.__reactContainer$test = {stateNode: {current}};
  tick();
  assert.equal((await scope.callBackend("getThreadStats")).ok, true);
  child.location.href = "https://example.invalid/";
  assert.equal((await scope.callBackend("getThreadStats")).ok, false);
  assert.equal(requests, 1);
  stop();
});

test("drawer routes scope project Memory requests to each window's environment and thread", async () => {
  const drawer = fs.readFileSync(path.join(__dirname, "../src/hub-drawer-ui.js"), "utf8");
  const source = drawer.replace("    const api = {", "    if (opts.__testHarness) return {request, refreshContext};\n    const api = {");
  for (const [env, hint] of [[owner, route(owner)], ["remote:west", "/remote%3Awest/" + encodeURIComponent(tid)]]) {
    const calls = [];
    const win = {__TSR_ROUTER__: {state:{location:{pathname:hint}}}};
    const sandbox = {window:win, document:{body:null,querySelector:()=>null,getElementById:()=>null},
      location:{pathname:"/",hash:"",href:"t3code://app/"}, setTimeout:()=>1,clearTimeout(){}};
    vm.runInNewContext(source, sandbox);
    const ui = win.__t3MountSidecarHub({__testHarness:true, hubRpc: async (action,payload) => {
      calls.push({action,payload});
      return {environmentId:env,threadId:tid,projectRoot:"/fixture"};
    }});
    await ui.refreshContext();
    await ui.request("memory:list",{projectRoot:"/fixture"});
    for (const action of ["hub:getContext","memory:list"]) {
      const payload = calls.find(c=>c.action===action)?.payload;
      assert.equal(payload?.environmentId,env,action);
      assert.equal(payload?.threadId,tid,action);
      assert.equal(payload?.routeHint,hint,action);
    }
  }
});

test("promoted draft lookup stays in the selected window's committed chat tree", () => {
  const props = id => ({draftId:"same", isServerThread:true, threadId:id, environmentId:owner});
  const popup = {memoizedProps:props("popup")};
  const main = {memoizedProps:{popout:{threadRef:{}}},child:popup,sibling:{memoizedProps:props("main")}};
  const sandbox = {
    document:{getElementById:()=>({__reactContainer$test:{stateNode:{current:main}}})},
    popoutScope:null,
  };
  const resolve = vm.runInNewContext(getFunction("getHudReactRoot") + "\n" +
    getFunction("resolvePromotedDraftRoute") + "\nresolvePromotedDraftRoute", sandbox);
  assert.equal(resolve("/draft/same"), "/_t3_env_/"+owner+"/main");
  sandbox.popoutScope = {root:{__reactContainer$portal:{child:popup}}};
  assert.equal(resolve("/draft/same"), "/_t3_env_/"+owner+"/popup");
});
