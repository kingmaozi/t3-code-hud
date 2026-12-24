"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { webcrypto } = require("node:crypto");
const { TextEncoder } = require("node:util");

const REPO = path.resolve(__dirname, "..");
const UI_PATH = path.join(REPO, "plugins/t3-hub-companion/ui.js");
const esbuild = require(path.join(REPO, "hud-ui/node_modules/esbuild"));
const dom = require("../hud-ui/src/companion/contract-dom.ts");
const { defaultRpc, makeHarness } = require("../hud-ui/src/companion/contract-fixtures.ts");

function loadTs(relPath) {
  const built = esbuild.buildSync({
    entryPoints: [path.join(REPO, relPath)],
    bundle: true,
    format: "cjs",
    platform: "node",
    target: "es2022",
    write: false,
  });
  const mod = { exports: {} };
  const fn = new Function("exports", "require", "module", "__filename", "__dirname", built.outputFiles[0].text);
  fn(mod.exports, require, mod, path.join(REPO, relPath), path.dirname(path.join(REPO, relPath)));
  return mod.exports;
}

const busTypes = loadTs("hud-ui/src/fleet/bus-types.ts");
const { createHeadlessDispatcher, isExplicitPreSendRejection, hasProjectionMessage, resolveDispatchEnvId } = loadTs("hud-ui/src/fleet/headless-dispatch.ts");
const { createFleetClient } = loadTs("hud-ui/src/fleet/fleet-client.ts");
const { renderFleetDrawerHtml } = loadTs("hud-ui/src/fleet/drawer-render.ts");
const { mountFleetTower } = loadTs("hud-ui/src/fleet/index.ts");

const uiSource = fs.readFileSync(UI_PATH, "utf8");
const sleep = (ms = 25) => new Promise((r) => setTimeout(r, ms));
const deferred = () => Promise.withResolvers();
const { equal: eq, deepEqual: deep, ok } = assert;

const HOST_UUID = "11111111-2222-3333-4444-555555555555";
const EVIL_IMG = '<img src=x onerror=alert(1)>';
const EVIL_SCRIPT = '<script>alert("xss")</script>';

function makePermit(overrides = {}) {
  return {
    attemptId: "att_1",
    projectId: "proj-1",
    scopeKey: "local|proj-1|wt-1|t1",
    threadId: "t1",
    commandId: "cmd_abc_1",
    messageId: "msg_xyz_1",
    authGeneration: 2,
    draftDigest: "sha256_deadbeef",
    promptText: "Run targeted check and report result.",
    workItemId: "wi_99",
    initiatorKind: "fleet_scheduler",
    status: "claimed",
    wsSequence: null,
    errorText: null,
    createdAtMs: 1700000000000,
    updatedAtMs: 1700000001000,
    ...overrides,
  };
}

function makeWorkItem(overrides = {}) {
  return {
    id: "wi_1",
    projectId: "proj-1",
    kind: "bug_issue",
    dedupeKey: "bug:null-check",
    priority: 10,
    status: "open",
    sourceThreadId: "t-red",
    assigneeThreadId: null,
    leaseOwner: null,
    leaseExpiresAtMs: null,
    hopDepth: 1,
    payload: { title: "Fix nil deref in parser", redReproCmd: "node --test", redExitCode: 1 },
    result: null,
    failCount: 0,
    createdAtMs: 1700000000000,
    updatedAtMs: 1700000005000,
    ...overrides,
  };
}

function makeWorkBus(overrides = {}) {
  const items = overrides.items ?? [makeWorkItem()];
  return {
    items,
    stats: overrides.stats ?? { open: 2, leased: 1, prReady: 3, deferredHuman: 0, closed: 4 },
  };
}

function makeSnapshot(overrides = {}) {
  const threads = overrides.threads ?? [
    {
      scopeKey: "local|proj-1|wt-1|t1",
      projectId: "proj-1",
      threadId: "t1",
      watched: true,
      autopilotMode: "bounded",
      modelTier: "unlimited",
      fleetState: "cruising",
      holdReason: null,
      lastSeq: 5,
      lastDiffHash: "h1",
      lastTestSig: "s1",
      idleStallCount: 0,
      grillCommitDelta: 0,
      boostReworkCount: 0,
      updatedAtMs: 1700000001000,
    },
  ];
  return {
    ok: true,
    globalPaused: false,
    needsYouCount: 0,
    cards: [],
    threads,
    stats: { total: threads.length, quiet: 0, cruising: 1, needsYou: 0, heldQuota: 0, pausedCircuit: 0 },
    ...overrides,
  };
}

function makeScope(overrides = {}) {
  return {
    environmentId: HOST_UUID,
    projectId: "proj-1",
    worktreeId: "wt-1",
    threadId: "t1",
    projectRoot: "/tmp/proj",
    remote: false,
    ...overrides,
  };
}

function createV9Harness({ rpcHandler, features = { fleet: true, whipEngine: true, workBus: true }, context } = {}) {
  const docListeners = new Map();
  const wsCalls = [];
  let h;

  const baseRpc = (action, payload) => {
    if (action === "companion:status") {
      const base = defaultRpc(action, payload);
      return { ...base, features: { ...base.features, ...features } };
    }
    if (action === "companion:fleet:snapshot") return makeSnapshot();
    if (action === "companion:fleet:watched") return { ok: true, watched: payload.watched };
    if (action === "companion:fleet:setMode") return { ok: true, autopilotMode: payload.autopilotMode, globalPaused: Boolean(payload.globalPaused) };
    if (action === "companion:fleet:claimDispatch") return { ok: true, claimed: false, permit: null, authGeneration: 1 };
    if (action === "companion:fleet:reportDispatch") return { ok: true, permit: makePermit({ status: payload.status }) };
    if (action === "companion:bus:list") return makeWorkBus();
    return defaultRpc(action, payload);
  };

  h = makeHarness(
    dom,
    (sandbox) => {
      vm.runInNewContext(
        uiSource,
        Object.assign(sandbox, { crypto: webcrypto, TextEncoder }),
        { filename: "ui.js" },
      );
    },
    {
      context: context || {
        threadId: "t1",
        projectId: "proj-1",
        worktreeId: "wt-1",
        projectRoot: "/tmp/proj",
        environmentId: HOST_UUID,
        remote: false,
      },
      rpcHandler: (action, payload) => (rpcHandler ? rpcHandler(action, payload, baseRpc) : baseRpc(action, payload)),
    },
  );

  h.document.hidden = false;
  h.document.visibilityState = "visible";
  h.document.addEventListener = (ev, cb) => {
    if (!docListeners.has(ev)) docListeners.set(ev, new Set());
    docListeners.get(ev).add(cb);
  };
  h.document.removeEventListener = (ev, cb) => { docListeners.get(ev)?.delete(cb); };
  h.fireDoc = (ev, event = {}) => { for (const cb of [...(docListeners.get(ev) || [])]) cb(event); };

  h.wsCalls = wsCalls;
  h.setRemoteRpc = (impl) => {
    h.window.__t3HudRemoteRpc = async (envId, tag, payload, timeoutMs) => {
      wsCalls.push({ envId, tag, payload, timeoutMs });
      return impl(envId, tag, payload, timeoutMs);
    };
  };
  h.mountPlugin = async () => {
    h.instance = h.pendingFactory(h.ctx);
    await sleep(45);
    return h.instance;
  };
  h.fleetCalls = (suffix) =>
    h.calls.filter((c) => (suffix ? c.action === `companion:fleet:${suffix}` : c.action.startsWith("companion:fleet:")));
  h.busCalls = () => h.calls.filter((c) => c.action.startsWith("companion:bus:"));
  h.badgeBtn = () => h.ctx.titleSlot.querySelector(".t3-fleet-needs-btn");
  h.drawerEl = () => h.document.getElementById("t3-fleet-drawer");
  return h;
}

test("headless WS message.dispatch delivers while document.hidden=true, confirms userMessageId, preserves thread defaults", async (t) => {
  const permit = makePermit();
  const reports = [];
  const pendingQueue = [];
  const h = createV9Harness({
    rpcHandler: (a, p, base) => {
      if (a === "companion:fleet:claimDispatch") {
        if (pendingQueue.length > 0) return { ok: true, claimed: true, permit: pendingQueue.shift(), authGeneration: 2 };
        return { ok: true, claimed: false, permit: null, authGeneration: 2 };
      }
      if (a === "companion:fleet:reportDispatch") { reports.push(p); return { ok: true, permit: { ...permit, status: p.status } }; }
      return base(a, p);
    },
  });
  let projPolls = 0;
  h.setRemoteRpc(async (envId, tag) => {
    if (tag === "orchestration.dispatchCommand") {
      return { ok: true, value: { sequence: 42 } };
    }
    if (tag === "orchestration.getThreadProjection") {
      projPolls += 1;
      return projPolls < 2
        ? { ok: true, value: { runs: [], messages: [] } }
        : { ok: true, value: { runs: [{ userMessageId: permit.messageId }], messages: [] } };
    }
    return { ok: false };
  });

  h.mountComposer();
  await h.mountPlugin();
  t.after(() => h.instance.dispose());
  await sleep(220);
  const claimsBeforeSse = h.fleetCalls("claimDispatch").length;

  // Switch document to hidden, enqueue a permit, and fire SSE companion:fleet-changed burst.
  pendingQueue.push(permit);
  h.document.hidden = true;
  h.document.visibilityState = "hidden";
  h.fireWindow("t3-hub-sse-event", { event: "companion:fleet-changed" });
  h.fireWindow("t3-hub-sse-event", { event: "companion:fleet-changed" });
  await sleep(420);

  const sseClaims = h.fleetCalls("claimDispatch").slice(claimsBeforeSse);
  ok(sseClaims.length >= 1, "SSE burst triggers projectWide claim while hidden");
  eq(sseClaims[0].payload.projectWide, true, "SSE claims project-wide");
  eq(sseClaims[0].payload.environmentId, HOST_UUID, "claimDispatch forwards exact real host UUID");
  eq(Object.hasOwn(sseClaims[0].payload, "remote"), false, "local claimDispatch omits remote flag");

  const dispatches = h.wsCalls.filter((c) => c.tag === "orchestration.dispatchCommand");
  eq(dispatches.length, 1, "exactly 1 WS message.dispatch sent");
  eq(dispatches[0].envId, HOST_UUID);
  eq(dispatches[0].timeoutMs, 60000);
  deep(JSON.parse(JSON.stringify(dispatches[0].payload)), {
    type: "message.dispatch",
    commandId: permit.commandId,
    threadId: permit.threadId,
    messageId: permit.messageId,
    text: permit.promptText,
    attachments: [],
    dispatchMode: { type: "start_immediately" },
    deliveryIntent: "auto",
    createdBy: "user",
    creationSource: "web",
  });
  for (const forbidden of ["modelSelection", "runtimeMode", "interactionMode"]) {
    eq(Object.hasOwn(dispatches[0].payload, forbidden), false, `must never send ${forbidden}`);
  }
  eq(projPolls, 2, "projection poll stopped immediately once userMessageId appeared");
  eq(reports.length, 1);
  eq(reports[0].environmentId, HOST_UUID, "reportDispatch forwards exact real host UUID");
  eq(reports[0].attemptId, permit.attemptId);
  eq(reports[0].status, "sent");
  eq(reports[0].wsSequence, 42);
});

test("timeout, socket disconnect, Defect, and missing sequence report outcome_unknown without new commandId", async () => {
  const cases = [
    { name: "timeout throw", rpc: async () => { throw new Error("Request timeout after 60000ms"); } },
    { name: "socket disconnect", rpc: async () => ({ ok: false, error: "waiting for an active T3 Connect WebSocket" }) },
    { name: "Defect envelope", rpc: async () => ({ ok: true, value: { _tag: "Defect", message: "boom" } }) },
    {
      name: "missing sequence and unconfirmed projection",
      rpc: async (_env, tag) =>
        tag === "orchestration.dispatchCommand"
          ? { ok: true, value: {} }
          : { ok: true, value: { runs: [], messages: [] } },
    },
  ];

  for (const tc of cases) {
    const reports = [];
    const dispatches = [];
    const permit = makePermit({ commandId: `cmd_fixed_${tc.name}`, messageId: `msg_fixed_${tc.name}` });
    const d = createHeadlessDispatcher({
      claimDispatch: async () => ({ claimed: true, permit, authGeneration: 2 }),
      reportDispatch: async (_scope, input) => { reports.push(input); return true; },
      isGlobalPaused: () => false,
      getRemoteRpc: () => async (env, tag, payload, timeoutMs) => {
        if (tag === "orchestration.dispatchCommand") dispatches.push({ env, payload, timeoutMs });
        return tc.rpc(env, tag, payload, timeoutMs);
      },
      pollDelayMs: 0,
    });

    const outcome = await d.drain(makeScope());
    eq(outcome.state, "outcome_unknown", tc.name);
    eq(dispatches.length, 1, `${tc.name}: must never re-send`);
    eq(dispatches[0].payload.commandId, permit.commandId, `${tc.name}: must keep original commandId`);
    eq(reports.length, 1, `${tc.name}: reports once`);
    eq(reports[0].status, "outcome_unknown", tc.name);
    d.dispose();
  }
});

test("explicit pre-send rejections and /logout report failed; server command errors conservatively report outcome_unknown", async () => {
  const cases = [
    {
      name: "EnvironmentAuthorizationError",
      permit: makePermit(),
      rpc: async () => ({ ok: false, error: { _tag: "EnvironmentAuthorizationError", message: "not authorized" } }),
      expectWs: 1,
      expectState: "failed",
    },
    {
      name: "requested environment is not connected",
      permit: makePermit(),
      rpc: async () => ({ ok: false, error: "requested environment is not connected" }),
      expectWs: 1,
      expectState: "failed",
    },
    {
      name: "OrchestrationV2DispatchCommandError",
      permit: makePermit(),
      rpc: async () => { throw Object.assign(new Error("OrchestrationV2DispatchCommandError: invalid"), { name: "OrchestrationV2DispatchCommandError" }); },
      expectWs: 1,
      expectState: "outcome_unknown",
    },
    {
      name: "archived thread",
      permit: makePermit(),
      rpc: async () => ({ ok: false, error: "thread is archived" }),
      expectWs: 1,
      expectState: "outcome_unknown",
    },
    {
      name: "deleted thread",
      permit: makePermit(),
      rpc: async () => ({ ok: false, error: "thread deleted" }),
      expectWs: 1,
      expectState: "outcome_unknown",
    },
    {
      name: "readonly thread",
      permit: makePermit(),
      rpc: async () => ({ ok: false, error: "readonly thread" }),
      expectWs: 1,
      expectState: "outcome_unknown",
    },
    {
      name: "defensive /logout guard",
      permit: makePermit({ promptText: "  /logout  " }),
      rpc: async () => ({ ok: true, value: { sequence: 99 } }),
      expectWs: 0,
      expectState: "failed",
    },
  ];

  for (const tc of cases) {
    const reports = [];
    let wsCount = 0;
    const d = createHeadlessDispatcher({
      claimDispatch: async () => ({ claimed: true, permit: tc.permit, authGeneration: 2 }),
      reportDispatch: async (_scope, input) => { reports.push(input); return true; },
      isGlobalPaused: () => false,
      getRemoteRpc: () => async () => { wsCount += 1; return tc.rpc(); },
      pollDelayMs: 0,
    });
    const outcome = await d.drain(makeScope());
    eq(outcome.state, tc.expectState, tc.name);
    eq(wsCount, tc.expectWs, `${tc.name}: wsCount`);
    eq(reports.length, 1, tc.name);
    eq(reports[0].status, tc.expectState, tc.name);
    ok(reports[0].errorText, `${tc.name}: errorText required`);
    d.dispose();
  }

  eq(isExplicitPreSendRejection("EnvironmentAuthorizationError"), true);
  eq(isExplicitPreSendRejection("Socket disconnected: EnvironmentAuthorizationError"), false);
  eq(isExplicitPreSendRejection("Defect: timeout"), false);
});

test("valid wsSequence still reports sent even when projection poll misses; confirms messages[] too", async () => {
  const permit = makePermit({ messageId: "msg_in_list" });
  const reports = [];
  let polls = 0;
  const d = createHeadlessDispatcher({
    claimDispatch: async () => ({ claimed: true, permit, authGeneration: 2 }),
    reportDispatch: async (_scope, input) => { reports.push(input); return true; },
    isGlobalPaused: () => false,
    getRemoteRpc: () => async (_env, tag) => {
      if (tag === "orchestration.dispatchCommand") return { ok: true, value: { sequence: 77 } };
      polls += 1;
      return { ok: true, value: { runs: [], messages: [] } };
    },
    pollDelayMs: 0,
  });
  const outcome = await d.drain(makeScope());
  eq(polls, 3, "bounded 3 projection polls");
  eq(outcome.state, "sent");
  eq(outcome.confirmed, false);
  eq(outcome.wsSequence, 77);
  eq(reports[0].status, "sent");
  eq(reports[0].wsSequence, 77);
  d.dispose();

  eq(hasProjectionMessage({ ok: true, value: { messages: [{ id: "msg_in_list" }] } }, "msg_in_list"), true);
  eq(hasProjectionMessage({ ok: true, value: { runs: [{ userMessageId: "msg_in_list" }] } }, "msg_in_list"), true);
  eq(hasProjectionMessage({ ok: true, value: { messages: [{ id: "other" }] } }, "msg_in_list"), false);
});

test("globalPaused, remote, REVISION_CONFLICT, single-flight lock, and missing RPC cause zero extra WS calls", async () => {
  let wsCount = 0;
  const remoteRpc = async () => { wsCount += 1; return { ok: true, value: { sequence: 1 } }; };

  const pausedD = createHeadlessDispatcher({
    claimDispatch: async () => { throw new Error("should not claim when paused"); },
    reportDispatch: async () => true,
    isGlobalPaused: () => true,
    getRemoteRpc: () => remoteRpc,
  });
  eq((await pausedD.drain(makeScope())).state, "skipped");
  eq(wsCount, 0);

  const remoteD = createHeadlessDispatcher({
    claimDispatch: async () => { throw new Error("should not claim remote"); },
    reportDispatch: async () => true,
    isGlobalPaused: () => false,
    getRemoteRpc: () => remoteRpc,
  });
  eq((await remoteD.drain(makeScope({ remote: true }))).state, "skipped");
  eq(wsCount, 0);

  const conflictD = createHeadlessDispatcher({
    claimDispatch: async () => { throw Object.assign(new Error("conflict"), { code: "REVISION_CONFLICT" }); },
    reportDispatch: async () => true,
    isGlobalPaused: () => false,
    getRemoteRpc: () => remoteRpc,
  });
  eq((await conflictD.drain(makeScope())).state, "conflict");
  eq(wsCount, 0);

  const noRpcD = createHeadlessDispatcher({
    claimDispatch: async () => { throw new Error("must not claim without WS RPC"); },
    reportDispatch: async () => true,
    isGlobalPaused: () => false,
    getRemoteRpc: () => null,
  });
  eq((await noRpcD.drain(makeScope())).state, "unavailable");
  eq(wsCount, 0);

  // Single-flight lock: overlapping drains invoke claimDispatch and WS once.
  const gate = deferred();
  let claims = 0;
  const lockD = createHeadlessDispatcher({
    claimDispatch: async () => { claims += 1; await gate.promise; return { claimed: true, permit: makePermit(), authGeneration: 2 }; },
    reportDispatch: async () => true,
    isGlobalPaused: () => false,
    getRemoteRpc: () => async (_e, tag) => {
      if (tag === "orchestration.dispatchCommand") { wsCount += 1; return { ok: true, value: { sequence: 9 } }; }
      return { ok: true, value: { runs: [{ userMessageId: "msg_xyz_1" }] } };
    },
    pollDelayMs: 0,
  });
  const p1 = lockD.drain(makeScope());
  const p2 = lockD.drain(makeScope());
  eq((await p2).state, "busy");
  gate.resolve();
  eq((await p1).state, "sent");
  eq(claims, 1);
  eq(wsCount, 1);
  lockD.dispose();

  // resolveDispatchEnvId rejects remote and fake 'local'.
  eq(resolveDispatchEnvId(makeScope({ remote: true })), "");
  eq(resolveDispatchEnvId(makeScope({ environmentId: "local" }), () => "", () => ""), "");
  eq(resolveDispatchEnvId(makeScope({ environmentId: "" }), () => "", () => HOST_UUID), HOST_UUID);
});

test("old daemon without whipEngine/workBus sends zero bus:list and zero claimDispatch RPCs", async (t) => {
  const h = createV9Harness({ features: { fleet: true } });
  h.setRemoteRpc(async () => ({ ok: true, value: { sequence: 1 } }));
  h.mountComposer();
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  h.fireWindow("t3-hub-sse-event", { event: "companion:fleet-changed" });
  await sleep(260);

  eq(h.busCalls().length, 0, "no companion:bus:list on old daemon");
  eq(h.fleetCalls("claimDispatch").length, 0, "no claimDispatch on old daemon");
  eq(h.wsCalls.length, 0, "zero WS calls on old daemon");
  ok(!h.drawerEl().innerHTML.includes("红蓝总线"), "Work Bus bar hidden when workBus flag is false");
});

test("drawer renders mode bar & Work Bus micro-bar with XSS escaping and 0 role=tab", async (t) => {
  const evilBus = makeWorkBus({
    items: [makeWorkItem({ payload: { title: `Bug ${EVIL_IMG} ${EVIL_SCRIPT}` }, dedupeKey: `dk_${EVIL_IMG}` })],
    stats: { open: 4, leased: 2, prReady: 1, deferredHuman: 1, closed: 7 },
  });
  const h = createV9Harness({
    rpcHandler: (a, p, base) => {
      if (a === "companion:bus:list") return evilBus;
      return base(a, p);
    },
  });
  h.mountComposer();
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(25);
  const html = h.drawerEl().innerHTML;
  for (const label of ["关闭", "边界托管", "红方找Bug", "蓝方修Issue"]) {
    ok(html.includes(label), `expected mode button ${label}`);
  }
  ok(html.includes("红蓝总线 · 待领 4 · 进行中 2 · 待合并PR 1 · 待人工 1"), "Work Bus micro-bar counts shown");
  ok(html.includes("&lt;img"), "WorkItem XSS img escaped");
  ok(html.includes("&lt;script&gt;"), "WorkItem XSS script escaped");
  ok(!html.includes(EVIL_IMG), "raw img payload absent");
  ok(!html.includes(EVIL_SCRIPT), "raw script payload absent");
  eq(h.drawerEl().querySelectorAll('[role="tab"]').length, 0, "0 role=tab inside fleet drawer");

  // Click red_hunter mode button -> dispatches setMode with real host UUID and no remote flag.
  const redBtn = h.drawerEl().querySelector('[data-fleet-mode="red_hunter"]');
  ok(redBtn, "red_hunter button exists");
  h.drawerEl().dispatch("click", { target: redBtn, stopPropagation() {} });
  await sleep(30);
  const modeCalls = h.fleetCalls("setMode");
  eq(modeCalls.length, 1);
  eq(modeCalls[0].payload.autopilotMode, "red_hunter");
  eq(modeCalls[0].payload.environmentId, HOST_UUID);
  eq(Object.hasOwn(modeCalls[0].payload, "remote"), false);

  // Open companion bubble and verify global role="tab" stays strictly 4.
  h.ctx.titleSlot.querySelector(".t3-comp-title-btn").dispatch("click", { target: h.ctx.titleSlot.querySelector(".t3-comp-title-btn"), stopPropagation() {} });
  await sleep(20);
  eq(h.document.querySelectorAll('[role="tab"]').length, 4, "global role=tab count remains 4");
});

test("mode buttons disable under remote read-only, unbound scope, and globalPaused", () => {
  const base = { snapshot: makeSnapshot(), recedeEnabled: true, busyKeys: new Set(), errorText: "", dark: false, workBusEnabled: true, workBus: makeWorkBus() };
  const pausedHtml = renderFleetDrawerHtml({ ...base, scope: makeScope(), snapshot: makeSnapshot({ globalPaused: true }) });
  const remoteHtml = renderFleetDrawerHtml({ ...base, scope: makeScope({ remote: true }) });
  const unboundHtml = renderFleetDrawerHtml({ ...base, scope: null });

  for (const [name, html] of [["paused", pausedHtml], ["remote", remoteHtml], ["unbound", unboundHtml]]) {
    const modeBtns = html.match(/<button[^>]*data-fleet-action="set-mode"[^>]*>/g) || [];
    eq(modeBtns.length, 4, `${name}: 4 mode buttons`);
    for (const tag of modeBtns) ok(tag.includes(" disabled"), `${name}: mode button must be disabled`);
  }
});

test("local scope with empty environmentId omits environmentId in hub RPCs while client supports remote read-only bus", async () => {
  const calls = [];
  const client = createFleetClient({
    ctx: {
      request: async (action, payload) => { calls.push({ action, payload }); return action === "companion:bus:list" ? makeWorkBus() : makeSnapshot(); },
      hubRpc: async () => ({ ok: true }),
      later: setTimeout,
      cancelTimer: clearTimeout,
      listen: () => () => {},
      isDisposed: () => false,
    },
    doc: null,
    win: null,
    getScope: () => ({ ok: true, remote: false, scope: { threadId: "t1", projectId: "proj-1", worktreeId: "wt-1", projectRoot: "/tmp/proj" } }),
    isDisposed: () => false,
    isEnabled: () => true,
    isWhipEngineEnabled: () => true,
    isWorkBusEnabled: () => true,
    onSnapshot: () => {},
  });
  client.syncScope();
  await sleep(30);
  await client.fetchWorkBus(20);
  const busCalls = calls.filter((c) => c.action === "companion:bus:list");
  ok(busCalls.length >= 2, "expected initial and explicit bus:list calls");
  const busCall = busCalls.at(-1);
  ok(busCall);
  eq(Object.hasOwn(busCall.payload, "environmentId"), false, "omits empty environmentId");
  eq(Object.hasOwn(busCall.payload, "remote"), false);
  eq(busCall.payload.limit, 20);
  client.dispose();

  // Remote read-only bus:list forwards remote:true and omits projectRoot.
  const remoteCalls = [];
  const remoteClient = createFleetClient({
    ctx: {
      request: async (action, payload) => { remoteCalls.push({ action, payload }); return action === "companion:bus:list" ? { items: [], stats: { open: 0, leased: 0, prReady: 0, deferredHuman: 0, closed: 0 } } : makeSnapshot(); },
      hubRpc: async () => ({ ok: true }),
      later: setTimeout,
      cancelTimer: clearTimeout,
      listen: () => () => {},
      isDisposed: () => false,
    },
    doc: null,
    win: null,
    getScope: () => ({ ok: true, remote: true, scope: { environmentId: "env-remote-2", threadId: "t-r", projectId: "proj-r", worktreeId: "wt-r" } }),
    isDisposed: () => false,
    isEnabled: () => true,
    isWhipEngineEnabled: () => true,
    isWorkBusEnabled: () => true,
    onSnapshot: () => {},
  });
  remoteClient.syncScope();
  await sleep(30);
  const remoteBusCall = remoteCalls.find((c) => c.action === "companion:bus:list");
  ok(remoteBusCall, "remote read-only bus:list allowed");
  eq(remoteBusCall.payload.remote, true);
  eq(Object.hasOwn(remoteBusCall.payload, "projectRoot"), false);
  eq(remoteCalls.filter((c) => c.action === "companion:fleet:claimDispatch").length, 0, "remote never claims dispatch");
  remoteClient.dispose();
});

test("BLOCK #4a: foreground T_fg autopilotMode='off' resolving T_bg card immediately dispatches to T_bg", async (t) => {
  const bgPermit = makePermit({
    attemptId: "att_bg_card",
    scopeKey: "local|proj-1|wt-1|t-bg",
    threadId: "t-bg",
    commandId: "cmd_bg_card",
    messageId: "msg_bg_card",
  });
  let bgDelivered = false;
  const h = createV9Harness({
    rpcHandler: (a, p, base) => {
      if (a === "companion:fleet:snapshot") {
        return makeSnapshot({
          needsYouCount: 1,
          threads: [
            {
              scopeKey: "local|proj-1|wt-1|t1",
              projectId: "proj-1",
              threadId: "t1",
              watched: true,
              autopilotMode: "off",
              modelTier: "unlimited",
              fleetState: "quiet",
              holdReason: null,
              lastSeq: 1,
              lastDiffHash: "",
              lastTestSig: "",
              idleStallCount: 0,
              grillCommitDelta: 0,
              boostReworkCount: 0,
              updatedAtMs: 1700000001000,
            },
          ],
          cards: [
            {
              cardId: "card_bg_1",
              projectId: "proj-1",
              scopeKey: "local|proj-1|wt-1|t-bg",
              threadId: "t-bg",
              priority: 0,
              cardKind: "defer_redline",
              dedupeKey: "dk_bg_1",
              status: "open",
              line1State: "后台任务待拍板",
              line2Blocker: "需确认后派发",
              line3Options: [{ id: "go", label: "继续执行", recommended: true }],
              evidence: {},
              resolution: null,
              createdAtMs: 1700000000000,
              updatedAtMs: 1700000001000,
            },
          ],
        });
      }
      if (a === "companion:fleet:resolveCard") {
        return { ok: true, card: { cardId: p.cardId, status: "resolved" }, dispatchPermit: bgPermit };
      }
      if (a === "companion:fleet:claimDispatch") {
        if (p.attemptId === bgPermit.attemptId && !bgDelivered) {
          bgDelivered = true;
          return { ok: true, claimed: true, permit: bgPermit, authGeneration: 2 };
        }
        return { ok: true, claimed: false, permit: null, authGeneration: 2 };
      }
      return base(a, p);
    },
  });
  h.setRemoteRpc(async (_env, tag) => {
    if (tag === "orchestration.dispatchCommand") return { ok: true, value: { sequence: 108 } };
    if (tag === "orchestration.getThreadProjection") return { ok: true, value: { runs: [{ userMessageId: bgPermit.messageId }] } };
    return { ok: false };
  });

  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(20);
  const recBtn = h.drawerEl().querySelector('[data-fleet-action="resolve"]');
  ok(recBtn, "resolve button for background card exists");
  h.drawerEl().dispatch("click", { target: recBtn, stopPropagation() {} });
  await sleep(120);

  const targetedClaims = h.fleetCalls("claimDispatch").filter((c) => c.payload.attemptId === bgPermit.attemptId);
  eq(targetedClaims.length, 1, "resolveCard immediately claims returned dispatchPermit by attemptId");
  const dispatches = h.wsCalls.filter((c) => c.tag === "orchestration.dispatchCommand");
  eq(dispatches.length, 1, "dispatches immediately to background thread");
  eq(dispatches[0].payload.threadId, "t-bg", "targets permit.threadId instead of foreground T_fg");
  const projChecks = h.wsCalls.filter((c) => c.tag === "orchestration.getThreadProjection");
  ok(projChecks.some((c) => c.payload.threadId === "t-bg"), "verifies projection on background threadId");
});

test("BLOCK #4b: SSE triggers projectWide=true and drains background permit even when foreground autopilotMode='off'", async (t) => {
  const bgPermit = makePermit({
    attemptId: "att_bg_sse",
    scopeKey: "local|proj-1|wt-1|t-bg-2",
    threadId: "t-bg-2",
    commandId: "cmd_bg_sse",
    messageId: "msg_bg_sse",
  });
  let queue = [];
  const h = createV9Harness({
    rpcHandler: (a, p, base) => {
      if (a === "companion:fleet:snapshot") {
        return makeSnapshot({
          threads: [{
            scopeKey: "local|proj-1|wt-1|t1", projectId: "proj-1", threadId: "t1", watched: true,
            autopilotMode: "off", modelTier: "unlimited", fleetState: "quiet", holdReason: null,
            lastSeq: 1, lastDiffHash: "", lastTestSig: "", idleStallCount: 0, grillCommitDelta: 0, boostReworkCount: 0, updatedAtMs: 1,
          }],
        });
      }
      if (a === "companion:fleet:claimDispatch") {
        if (p.projectWide === true && queue.length > 0) {
          return { ok: true, claimed: true, permit: queue.shift(), authGeneration: 2 };
        }
        return { ok: true, claimed: false, permit: null, authGeneration: 2 };
      }
      return base(a, p);
    },
  });
  h.setRemoteRpc(async (_env, tag) => {
    if (tag === "orchestration.dispatchCommand") return { ok: true, value: { sequence: 202 } };
    if (tag === "orchestration.getThreadProjection") return { ok: true, value: { runs: [{ userMessageId: bgPermit.messageId }] } };
    return { ok: false };
  });

  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  queue.push(bgPermit);
  h.fireWindow("t3-hub-sse-event", { event: "companion:fleet-changed" });
  await sleep(320);

  const pwClaims = h.fleetCalls("claimDispatch").filter((c) => c.payload.projectWide === true);
  ok(pwClaims.length >= 1, "SSE must claim with projectWide: true");
  const dispatches = h.wsCalls.filter((c) => c.tag === "orchestration.dispatchCommand");
  eq(dispatches.length, 1, "drains background permit via projectWide claim");
  eq(dispatches[0].payload.threadId, "t-bg-2");
});

test("BLOCK #3-frontend: never drops claimed permit on dispose/switch and persists+retries failed reportDispatch", async () => {
  const storageMap = new Map();
  const storage = {
    getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
    setItem: (k, v) => { storageMap.set(String(k), String(v)); },
    removeItem: (k) => { storageMap.delete(k); },
  };
  const PENDING_KEY = "t3-fleet-pending-reports-v1";

  // Case 1: disposed right after claimDispatch returns, BEFORE WS send -> reports client_disposed_before_send.
  const claimGate = deferred();
  const disposedReports = [];
  let wsBeforeSend = 0;
  const d1 = createHeadlessDispatcher({
    claimDispatch: async () => { await claimGate.promise; return { claimed: true, permit: makePermit({ attemptId: "att_disp" }), authGeneration: 2 }; },
    reportDispatch: async (_s, input) => { disposedReports.push(input); return true; },
    isGlobalPaused: () => false,
    getRemoteRpc: () => async () => { wsBeforeSend += 1; return { ok: true, value: { sequence: 1 } }; },
    storage,
    reportRetryDelaysMs: [0, 0, 0],
    pollDelayMs: 0,
  });
  const drainP1 = d1.drain(makeScope());
  await sleep(10);
  d1.dispose();
  claimGate.resolve();
  const out1 = await drainP1;
  eq(wsBeforeSend, 0, "must not call WS after dispose before send");
  eq(disposedReports.length, 1, "must report disposed claimed permit");
  eq(disposedReports[0].status, "failed");
  eq(disposedReports[0].errorText, "client_disposed_before_send");
  eq(out1.state, "failed");

  // Case 2: reportDispatch transiently fails all 3 attempts -> stays persisted in localStorage, then flushes cleanly later.
  let reportCalls = 0;
  let failReports = true;
  const d2 = createHeadlessDispatcher({
    claimDispatch: async () => ({ claimed: true, permit: makePermit({ attemptId: "att_retry", messageId: "msg_retry" }), authGeneration: 2 }),
    reportDispatch: async () => {
      reportCalls += 1;
      if (failReports) throw Object.assign(new Error("daemon temporarily busy"), { code: "COMPANION_UNAVAILABLE" });
      return true;
    },
    isGlobalPaused: () => false,
    getRemoteRpc: () => async (_e, tag) =>
      tag === "orchestration.dispatchCommand"
        ? { ok: true, value: { sequence: 55 } }
        : { ok: true, value: { runs: [{ userMessageId: "msg_retry" }] } },
    storage,
    reportRetryDelaysMs: [0, 0, 0],
    pollDelayMs: 0,
  });
  const out2 = await d2.drain(makeScope());
  eq(out2.state, "sent");
  eq(reportCalls, 3, "must retry reportDispatch 3 times on transient error");
  const persistedRaw = storage.getItem(PENDING_KEY);
  ok(persistedRaw, "pending report persisted in t3-fleet-pending-reports-v1");
  const persisted = JSON.parse(persistedRaw);
  eq(persisted.length, 1);
  eq(persisted[0].attemptId, "att_retry");
  eq(persisted[0].status, "sent");
  eq(persisted[0].wsSequence, 55);

  failReports = false;
  await d2.flushPendingReports(makeScope());
  eq(reportCalls, 4, "flushPendingReports reconciles persisted report");
  eq(JSON.parse(storage.getItem(PENDING_KEY) || "[]").length, 0, "clears persisted entry after confirmation");
  d2.dispose();

  // Case 3: mid-flight WS send during dispose() MUST still finish and call reportDispatch.
  const wsGate = deferred();
  const midFlightReports = [];
  const d3 = createHeadlessDispatcher({
    claimDispatch: async () => ({ claimed: true, permit: makePermit({ attemptId: "att_mid", messageId: "msg_mid" }), authGeneration: 2 }),
    reportDispatch: async (_s, input) => { midFlightReports.push(input); return true; },
    isGlobalPaused: () => false,
    getRemoteRpc: () => async (_e, tag) => {
      if (tag === "orchestration.dispatchCommand") { await wsGate.promise; return { ok: true, value: { sequence: 88 } }; }
      return { ok: true, value: { runs: [{ userMessageId: "msg_mid" }] } };
    },
    storage,
    reportRetryDelaysMs: [0, 0, 0],
    pollDelayMs: 0,
  });
  const p3 = d3.drain(makeScope());
  await sleep(10);
  d3.dispose();
  wsGate.resolve();
  const out3 = await p3;
  eq(out3.state, "sent");
  eq(midFlightReports.length, 1, "mid-flight WS send must still report after dispose()");
  eq(midFlightReports[0].status, "sent");
  eq(midFlightReports[0].wsSequence, 88);

  // Case 4: terminal NOT_FOUND removes entry; REVISION_CONFLICT keeps entry persisted.
  let codeToThrow = "REVISION_CONFLICT";
  const d4 = createHeadlessDispatcher({
    claimDispatch: async () => ({ claimed: true, permit: makePermit({ attemptId: "att_term", messageId: "msg_term" }), authGeneration: 2 }),
    reportDispatch: async () => { throw Object.assign(new Error(codeToThrow), { code: codeToThrow }); },
    isGlobalPaused: () => false,
    getRemoteRpc: () => async (_e, tag) =>
      tag === "orchestration.dispatchCommand"
        ? { ok: true, value: { sequence: 91 } }
        : { ok: true, value: { runs: [{ userMessageId: "msg_term" }] } },
    storage,
    reportRetryDelaysMs: [0, 0, 0],
    pollDelayMs: 0,
  });
  await d4.drain(makeScope());
  eq(JSON.parse(storage.getItem(PENDING_KEY) || "[]").length, 1, "REVISION_CONFLICT keeps entry persisted");
  codeToThrow = "NOT_FOUND";
  await d4.flushPendingReports(makeScope());
  eq(JSON.parse(storage.getItem(PENDING_KEY) || "[]").length, 0, "terminal NOT_FOUND removes entry");
  d4.dispose();
});

test("NOTE: tightens isExplicitPreSendRejection so OrchestrationV2DispatchCommandError and substrings are outcome_unknown", () => {
  eq(isExplicitPreSendRejection("EnvironmentAuthorizationError"), true);
  eq(isExplicitPreSendRejection({ _tag: "EnvironmentAuthorizationError", message: "denied" }), true);
  eq(isExplicitPreSendRejection("requested environment is not connected"), true);
  eq(isExplicitPreSendRejection("client_disposed_before_send"), true);
  eq(isExplicitPreSendRejection("environment id missing or invalid"), true);

  eq(isExplicitPreSendRejection("OrchestrationV2DispatchCommandError: invalid"), false);
  eq(isExplicitPreSendRejection("thread is archived"), false);
  eq(isExplicitPreSendRejection("thread deleted"), false);
  eq(isExplicitPreSendRejection("readonly thread"), false);
  eq(isExplicitPreSendRejection("forbidden"), false);
  eq(isExplicitPreSendRejection("Socket disconnected: EnvironmentAuthorizationError"), false);
  eq(isExplicitPreSendRejection("Defect: timeout"), false);
});

test("bus-types narrowers validate permits, claim results, work items, and feature flags", () => {
  eq(busTypes.narrowDispatchPermit(null), null);
  eq(busTypes.narrowDispatchPermit(makePermit({ status: "bogus" })), null);
  eq(busTypes.narrowDispatchPermit(makePermit({ authGeneration: 0 })), null);
  eq(busTypes.narrowClaimDispatchResult({ claimed: true, permit: { bad: true } }), null);
  eq(busTypes.narrowClaimDispatchResult({ ok: false, code: "REVISION_CONFLICT" }), null);
  deep(busTypes.narrowClaimDispatchResult({ claimed: false, permit: null, authGeneration: 3 }), { claimed: false, permit: null, authGeneration: 3 });

  eq(busTypes.narrowWorkBusSnapshot({ ok: false, items: [] }), null);
  const bus = busTypes.narrowWorkBusSnapshot({ items: [makeWorkItem(), { id: "bad", kind: "unknown" }] });
  ok(bus);
  eq(bus.items.length, 1);
  deep(bus.stats, { open: 1, leased: 0, prReady: 0, deferredHuman: 0, closed: 0 });
  deep(busTypes.resolveFleetFeatures({ ok: true, features: { fleet: true, whipEngine: true } }), { fleet: true, whipEngine: true, workBus: false });
});

function makeMemStorage() {
  const m = new Map();
  return {
    getItem: (k) => (m.has(k) ? m.get(k) : null),
    setItem: (k, v) => { m.set(String(k), String(v)); },
    removeItem: (k) => { m.delete(k); },
  };
}

test("R2 BLOCK #1: headless-dispatch blocks high-risk redline prompts (rm -rf, git reset --hard, install.sh, /logout args) before WS send", async () => {
  const dangerousPrompts = [
    "Please run rm -rf /tmp/cache && cargo test",
    "Execute git push --force origin feat/x",
    "Run git reset --hard HEAD~2",
    "Apply ./install.sh and t3-hud restart",
    "/logout now",
    "DROP TABLE companion_work_items;",
    "sudo rm -rf /var/tmp/cache",
  ];
  for (let i = 0; i < dangerousPrompts.length; i += 1) {
    const promptText = dangerousPrompts[i];
    let wsCalls = 0;
    const reports = [];
    let pending = makePermit({
      attemptId: `fd_red_${i}`,
      commandId: `cmd_red_${i}`,
      messageId: `msg_red_${i}`,
      promptText,
    });
    const d = createHeadlessDispatcher({
      claimDispatch: async () => {
        if (!pending) return { claimed: false, permit: null, authGeneration: 1 };
        const p = pending;
        pending = null;
        return { claimed: true, permit: p, authGeneration: 1 };
      },
      reportDispatch: async (_s, r) => { reports.push(r); return true; },
      isGlobalPaused: () => false,
      getRemoteRpc: () => async () => { wsCalls += 1; return { ok: true, value: { sequence: 1 } }; },
      storage: makeMemStorage(),
      reportRetryDelaysMs: [0],
      pollDelayMs: 0,
    });
    const out = await d.drain(makeScope());
    eq(wsCalls, 0, `WS must NOT be invoked for redline prompt: ${promptText}`);
    eq(out.state, "failed", `Expected pre-send failed for redline prompt: ${promptText}`);
    eq(reports.length, 1);
    eq(reports[0].status, "failed");
    ok((reports[0].errorText || "").includes("redline_blocked:"), `Expected redline_blocked errorText, got ${reports[0].errorText}`);
    d.dispose();
  }
});

test("R2 BLOCK #2: pending-reports preserves projectId === '' local FleetScope across reload and flushes on same threadId", async () => {
  const { createPendingReportStore, PENDING_REPORTS_STORAGE_KEY } = loadTs("hud-ui/src/fleet/pending-reports.ts");
  const storage = makeMemStorage();
  const emptyProjScope = makeScope({ projectId: "", threadId: "t_empty_proj" });
  const hydratedScope = makeScope({ projectId: "proj-hydrated", threadId: "t_empty_proj" });
  const otherProjScope = makeScope({ projectId: "proj-other", threadId: "t_other" });
  let allowReport = false;
  const reported = [];
  let pending = makePermit({
    attemptId: "fd_empty_proj",
    scopeKey: "local||wt-1|t_empty_proj",
    threadId: "t_empty_proj",
    commandId: "cmd_empty_proj",
    messageId: "msg_empty_proj",
  });
  const d1 = createHeadlessDispatcher({
    claimDispatch: async () => {
      if (!pending) return { claimed: false, permit: null, authGeneration: 1 };
      const p = pending;
      pending = null;
      return { claimed: true, permit: p, authGeneration: 1 };
    },
    reportDispatch: async (s, r) => {
      if (!allowReport) throw new Error("daemon transient down");
      reported.push({ scope: s, r });
      return true;
    },
    isGlobalPaused: () => false,
    getRemoteRpc: () => async (_e, tag) =>
      tag === "orchestration.dispatchCommand"
        ? { ok: true, value: { sequence: 109 } }
        : { ok: true, value: { runs: [{ userMessageId: "msg_empty_proj" }] } },
    storage,
    reportRetryDelaysMs: [0, 0, 0],
    pollDelayMs: 0,
  });
  await d1.drain(emptyProjScope);
  const storeAfterFail = createPendingReportStore(storage);
  eq(storeAfterFail.load().length, 1, "local scope with projectId === '' must survive localStorage load()");
  eq(JSON.parse(storage.getItem(PENDING_REPORTS_STORAGE_KEY) || "[]").length, 1);
  d1.dispose();

  // Simulate reload on a new dispatcher instance using the same localStorage.
  allowReport = true;
  const d2 = createHeadlessDispatcher({
    claimDispatch: async () => ({ claimed: false, permit: null, authGeneration: 1 }),
    reportDispatch: async (s, r) => { reported.push({ scope: s, r }); return true; },
    isGlobalPaused: () => false,
    getRemoteRpc: () => async () => ({ ok: true }),
    storage,
    reportRetryDelaysMs: [0],
    pollDelayMs: 0,
  });
  eq(createPendingReportStore(storage).load().length, 1, "reloaded store must still retain projectId === '' entry");
  // Different project & different thread must NOT flush it.
  eq(await d2.flushPendingReports(otherProjScope), 0);
  eq(createPendingReportStore(storage).load().length, 1);
  // Same threadId after project hydration MUST flush it!
  eq(await d2.flushPendingReports(hydratedScope), 1);
  eq(createPendingReportStore(storage).load().length, 0);
  eq(reported.length, 1);
  eq(reported[0].r.attemptId, "fd_empty_proj");
  eq(reported[0].r.status, "sent");
  eq(reported[0].r.wsSequence, 109);
  d2.dispose();
});

test("R3 NOTE: isInflight returns true during targeted attemptId drain for both foreground and background permit scopes", async () => {
  const wsGate = deferred();
  const fgScope = makeScope({ threadId: "t-fg" });
  const bgScope = makeScope({ threadId: "t-bg" });
  const bgPermit = makePermit({
    attemptId: "att_targeted_inflight",
    scopeKey: JSON.stringify(["local", "proj-1", "wt-1", "t-bg"]),
    threadId: "t-bg",
    commandId: "cmd_targeted_inflight",
    messageId: "msg_targeted_inflight",
  });
  const d = createHeadlessDispatcher({
    claimDispatch: async () => ({ claimed: true, permit: bgPermit, authGeneration: 2 }),
    reportDispatch: async () => true,
    isGlobalPaused: () => false,
    getRemoteRpc: () => async (_e, tag) => {
      if (tag === "orchestration.dispatchCommand") {
        await wsGate.promise;
        return { ok: true, value: { sequence: 303 } };
      }
      return { ok: true, value: { runs: [{ userMessageId: bgPermit.messageId }] } };
    },
    storage: makeMemStorage(),
    reportRetryDelaysMs: [0],
    pollDelayMs: 0,
  });

  eq(d.isInflight(fgScope), false);
  eq(d.isInflight(bgScope), false);
  const drainP = d.drain(fgScope, { attemptId: "att_targeted_inflight", authGeneration: 2 });
  await sleep(15);
  eq(d.isInflight(fgScope), true, "isInflight(fgScope) must be true during targeted attemptId drain");
  eq(d.isInflight(bgScope), true, "isInflight(bgScope) must be true during targeted permit delivery");
  wsGate.resolve();
  const out = await drainP;
  eq(out.state, "sent");
  eq(d.isInflight(fgScope), false, "isInflight(fgScope) resets to false after completion");
  eq(d.isInflight(bgScope), false, "isInflight(bgScope) resets to false after completion");
  d.dispose();
});

test("v1.7.5 P1 BLOCK: resolveDispatchEnvId and drain never fall back to single remote WS environment", async (t) => {
  const hadWindow = Object.hasOwn(globalThis, "window");
  const prevWindow = globalThis.window;
  const mockWindow = hadWindow && prevWindow && typeof prevWindow === "object" ? prevWindow : {};
  const hadWsState = Object.hasOwn(mockWindow, "__t3HudWsRpcState");
  const prevWsStateDesc = hadWsState ? Object.getOwnPropertyDescriptor(mockWindow, "__t3HudWsRpcState") : undefined;

  if (!hadWindow || !prevWindow || typeof prevWindow !== "object") {
    globalThis.window = mockWindow;
  }
  mockWindow.__t3HudWsRpcState = {
    snapshot: () => ({ environments: ["remote-only-env-uuid-9999"] }),
  };

  t.after(() => {
    if (hadWsState && prevWsStateDesc) {
      Object.defineProperty(mockWindow, "__t3HudWsRpcState", prevWsStateDesc);
    } else {
      delete mockWindow.__t3HudWsRpcState;
    }
    if (!hadWindow) {
      delete globalThis.window;
    } else if (globalThis.window !== prevWindow) {
      globalThis.window = prevWindow;
    }
  });

  eq(resolveDispatchEnvId(makeScope({ environmentId: "" }), () => "", () => ""), "");
  eq(resolveDispatchEnvId(makeScope({ environmentId: "local" }), () => "", () => ""), "");

  let claimCalls = 0;
  let rpcCalls = 0;
  const d = createHeadlessDispatcher({
    claimDispatch: async () => {
      claimCalls += 1;
      return { claimed: true, permit: makePermit({ attemptId: "att_remote_leak" }), authGeneration: 2 };
    },
    reportDispatch: async () => true,
    isGlobalPaused: () => false,
    getRemoteRpc: () => async () => {
      rpcCalls += 1;
      return { ok: true, value: { sequence: 1 } };
    },
    resolveEnvId: () => "",
    getContextEnvId: () => "",
    storage: makeMemStorage(),
    pollDelayMs: 0,
  });
  t.after(() => d.dispose());

  const outcome = await d.drain(makeScope({ environmentId: "" }));
  deep(outcome, { state: "unavailable" });
  eq(claimCalls, 0, "must not claim dispatch when only a remote WS environment is connected");
  eq(rpcCalls, 0, "must not send orchestration.dispatchCommand to remote-only WS environment");
});

test("v1.7.5 R2 P1 BLOCK: mountFleetTower getContextEnvId uses verifiedLocalEnvId and rejects stale/remote context variants", async (t) => {
  const REMOTE_UUID = "99999999-8888-7777-6666-555555555555";
  const hadWindow = Object.hasOwn(globalThis, "window");
  const prevWindow = globalThis.window;
  const mockWindow = hadWindow && prevWindow && typeof prevWindow === "object" ? prevWindow : {};
  const hadRemoteRpc = Object.hasOwn(mockWindow, "__t3HudRemoteRpc");
  const prevRemoteRpcDesc = hadRemoteRpc ? Object.getOwnPropertyDescriptor(mockWindow, "__t3HudRemoteRpc") : undefined;
  if (!hadWindow || !prevWindow || typeof prevWindow !== "object") globalThis.window = mockWindow;

  const wsCalls = [];
  mockWindow.__t3HudRemoteRpc = async (envId, tag, payload) => {
    wsCalls.push({ envId, tag, payload });
    if (tag === "orchestration.dispatchCommand") return { ok: true, value: { sequence: 11 } };
    if (tag === "orchestration.getThreadProjection") return { ok: true, value: { runs: [{ userMessageId: payload?.messageId || "msg_xyz_1" }] } };
    return { ok: true, value: {} };
  };
  t.after(() => {
    if (hadRemoteRpc && prevRemoteRpcDesc) Object.defineProperty(mockWindow, "__t3HudRemoteRpc", prevRemoteRpcDesc);
    else delete mockWindow.__t3HudRemoteRpc;
    if (!hadWindow) delete globalThis.window;
    else if (globalThis.window !== prevWindow) globalThis.window = prevWindow;
  });

  const runVariant = async ({ context, routeKey = `/${HOST_UUID}/t1`, currentTid = "t1" }) => {
    wsCalls.length = 0;
    let claimCalls = 0;
    const timers = new Set();
    const doc = null;
    const ctx = {
      state: { dark: false, threadId: currentTid, context },
      currentThreadId: () => currentTid,
      routeKey: () => routeKey,
      later: (fn, ms) => { const id = setTimeout(fn, ms); timers.add(id); return id; },
      cancelTimer: (id) => { clearTimeout(id); timers.delete(id); },
      listen: () => () => {},
      on: () => () => {},
      isDisposed: () => false,
      toast: () => {},
      mountTitleSlot: () => () => {},
      request: async (action, payload) => {
        if (action === "companion:fleet:snapshot") return makeSnapshot();
        if (action === "companion:fleet:watched") return { ok: true, watched: payload.watched };
        if (action === "companion:fleet:claimDispatch") {
          claimCalls += 1;
          return { ok: true, claimed: true, permit: makePermit({ attemptId: `att_${claimCalls}` }), authGeneration: 2 };
        }
        if (action === "companion:fleet:reportDispatch") return { ok: true, permit: makePermit({ status: payload.status }) };
        if (action === "companion:bus:list") return makeWorkBus();
        return { ok: true };
      },
    };
    const tower = mountFleetTower({
      ctx,
      doc,
      win: null,
      getScope: () => ({ ok: true, remote: false, scope: { environmentId: "", projectId: "proj-1", worktreeId: "wt-1", threadId: "t1", projectRoot: "/tmp/proj" } }),
      isDisposed: () => false,
      isEnabled: () => true,
      isWhipEngineEnabled: () => true,
      isWorkBusEnabled: () => true,
    });
    tower.syncScope();
    await sleep(220);
    tower.dispose();
    for (const id of timers) clearTimeout(id);
    return { claimCalls, wsCalls: [...wsCalls] };
  };

  const blockedCases = [
    ["isRemote=true", { context: { ok: true, threadId: "t1", environmentId: REMOTE_UUID, isRemote: true }, routeKey: `/${REMOTE_UUID}/t1` }],
    ["nested environment.remote=true", { context: { ok: true, threadId: "t1", environmentId: REMOTE_UUID, environment: { id: REMOTE_UUID, remote: true } }, routeKey: `/${REMOTE_UUID}/t1` }],
    ["nested environment.isRemote=true", { context: { ok: true, threadId: "t1", environmentId: REMOTE_UUID, environment: { id: REMOTE_UUID, isRemote: true } }, routeKey: `/${REMOTE_UUID}/t1` }],
    ["stale threadId context", { context: { ok: true, threadId: "other-thread-99", environmentId: REMOTE_UUID }, routeKey: "" }],
    ["invalid context ok=false", { context: { ok: false, threadId: "t1", environmentId: REMOTE_UUID }, routeKey: "" }],
    ["route mismatch", { context: { ok: true, threadId: "t1", environmentId: HOST_UUID }, routeKey: `/${REMOTE_UUID}/t1` }],
  ];
  for (const [label, opts] of blockedCases) {
    const res = await runVariant(opts);
    eq(res.claimCalls, 0, `${label}: must not claimDispatch`);
    eq(res.wsCalls.length, 0, `${label}: must not dispatch over WS`);
  }

  // Positive control: verified local context with matching thread and route dispatches to HOST_UUID.
  const okRes = await runVariant({
    context: { ok: true, threadId: "t1", environmentId: HOST_UUID, localEnvironmentId: HOST_UUID, remote: false },
    routeKey: `/${HOST_UUID}/t1`,
  });
  ok(okRes.claimCalls >= 1, "verified local context must allow claimDispatch");
  ok(okRes.wsCalls.some((c) => c.envId === HOST_UUID && c.tag === "orchestration.dispatchCommand"), "verified local context must dispatch to HOST_UUID");
});
