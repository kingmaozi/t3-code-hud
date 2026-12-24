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

const fleetTypes = loadTs("hud-ui/src/fleet/fleet-types.ts");
const { createFleetClient } = loadTs("hud-ui/src/fleet/fleet-client.ts");
const { createSidebarRecedeController, FLEET_RECEDE_STORAGE_KEY } = loadTs("hud-ui/src/fleet/sidebar-recede.ts");

const uiSource = fs.readFileSync(UI_PATH, "utf8");
const sleep = (ms = 25) => new Promise((r) => setTimeout(r, ms));
const deferred = () => Promise.withResolvers();
const { equal: eq, deepEqual: deep, ok } = assert;

const EVIL_IMG = '<img src=x onerror=alert(1)>';
const EVIL_SCRIPT = '<script>alert("xss")</script>';
const EVIL_ATTR = `" onclick="alert('attr')`;

function makeCard(overrides = {}) {
  return {
    cardId: "ny_1",
    projectId: "proj-1",
    scopeKey: "local|proj-1|wt-1|t-alert",
    threadId: "t-alert",
    priority: 0,
    cardKind: "circuit_break",
    dedupeKey: "dk_1",
    status: "open",
    line1State: "已连续空转 3 次，自动巡航已暂停",
    line2Blocker: "测试基线反复在同一断言失败",
    line3Options: [
      { id: "opt-fix", label: "交回人工排查", tradeoff: "立刻止损", recommended: true },
      { id: "opt-retry", label: "放宽阈值再跑一轮", tradeoff: "多耗一次额度" },
    ],
    evidence: { seq: 12 },
    resolution: null,
    createdAtMs: 1700000000000,
    updatedAtMs: 1700000005000,
    ...overrides,
  };
}

function makeThreadRow(threadId, overrides = {}) {
  return {
    scopeKey: `local|proj-1|wt-1|${threadId}`,
    projectId: "proj-1",
    threadId,
    watched: false,
    autopilotMode: "off",
    modelTier: "unknown",
    fleetState: "quiet",
    holdReason: null,
    lastSeq: 1,
    lastDiffHash: "abc",
    lastTestSig: "def",
    idleStallCount: 0,
    grillCommitDelta: 0,
    boostReworkCount: 0,
    updatedAtMs: 1700000001000,
    ...overrides,
  };
}

function makeSnapshot(overrides = {}) {
  const cards = overrides.cards ?? [makeCard()];
  const threads = overrides.threads ?? [
    makeThreadRow("t1", { watched: true, fleetState: "cruising", autopilotMode: "bounded" }),
    makeThreadRow("t-quiet", { fleetState: "quiet" }),
    makeThreadRow("t-alert", { fleetState: "needs_you" }),
  ];
  return {
    ok: true,
    globalPaused: false,
    needsYouCount: cards.filter((c) => c.status === "open").length,
    cards,
    threads,
    stats: {
      total: threads.length,
      quiet: threads.filter((t) => t.fleetState === "quiet").length,
      cruising: threads.filter((t) => t.fleetState === "cruising").length,
      needsYou: threads.filter((t) => t.fleetState === "needs_you").length,
      heldQuota: threads.filter((t) => t.fleetState === "held_quota").length,
      pausedCircuit: threads.filter((t) => t.fleetState === "paused_circuit").length,
    },
    ...overrides,
  };
}

function createStorageDouble(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => { map.set(String(k), String(v)); },
    removeItem: (k) => { map.delete(k); },
    _map: map,
  };
}

function createFleetHarness({ rpcHandler, fleetEnabled = true, initialStorage = {}, context } = {}) {
  const observers = [];
  const storage = createStorageDouble(initialStorage);
  const docListeners = new Map();
  let h;

  const baseRpc = (action, payload) => {
    if (action === "companion:status") {
      const base = defaultRpc(action, payload);
      return {
        ...base,
        features: { ...base.features, ...(fleetEnabled ? { fleet: true } : {}) },
      };
    }
    if (action === "companion:fleet:snapshot") return makeSnapshot();
    if (action === "companion:fleet:watched") return { ok: true, watched: payload.watched };
    if (action === "companion:fleet:resolveCard") return { ok: true, card: makeCard({ status: "resolved" }) };
    if (action === "companion:fleet:setMode") return { ok: true, globalPaused: Boolean(payload.globalPaused) };
    return defaultRpc(action, payload);
  };

  h = makeHarness(
    dom,
    (sandbox) => {
      sandbox.localStorage = storage;
      sandbox.MutationObserver = class {
        constructor(cb) {
          this.cb = cb;
          this.disconnected = false;
          this.observed = [];
          observers.push(this);
        }
        observe(target, opts) { this.observed.push({ target, opts }); }
        disconnect() { this.disconnected = true; }
        trigger() { if (!this.disconnected) this.cb([]); }
      };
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
        environmentId: "local",
      },
      rpcHandler: (action, payload) => (rpcHandler ? rpcHandler(action, payload, baseRpc) : baseRpc(action, payload)),
    },
  );

  // Patch MiniEl.removeAttribute so data-* removals also clear dataset (matching real DOM).
  const origCreateEl = h.document.createElement.bind(h.document);
  h.document.createElement = (tag) => {
    const el = origCreateEl(tag);
    const origRemoveAttr = el.removeAttribute.bind(el);
    el.removeAttribute = (k) => {
      origRemoveAttr(k);
      if (k.startsWith("data-")) {
        const key = k.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase());
        delete el.dataset[key];
      }
    };
    return el;
  };

  // Add document-level event listener support missing from MiniDoc.
  h.document.hidden = false;
  h.document.visibilityState = "visible";
  h.document.addEventListener = (ev, cb) => {
    if (!docListeners.has(ev)) docListeners.set(ev, new Set());
    docListeners.get(ev).add(cb);
  };
  h.document.removeEventListener = (ev, cb) => {
    docListeners.get(ev)?.delete(cb);
  };
  h.fireDoc = (ev, event = {}) => {
    for (const cb of [...(docListeners.get(ev) || [])]) cb(event);
  };

  // Keep h.ctx.state.context aligned with route switches.
  h.switchContext = (nextCtx, projectRoot) => {
    h.ctx.state.context = nextCtx;
    h.ctx.state.projectRoot = projectRoot ?? null;
    h.ctx.state.threadId = nextCtx?.threadId ?? null;
    h.ctx.currentThreadId = () => nextCtx?.threadId || "";
    for (const fn of h.eventHandlers.route || []) fn({});
  };

  h.storage = storage;
  h.observers = observers;
  h.mountPlugin = async () => {
    ok(typeof h.pendingFactory === "function");
    h.instance = h.pendingFactory(h.ctx);
    await sleep(40);
    return h.instance;
  };
  h.fleetCalls = (suffix) =>
    h.calls.filter((c) => (suffix ? c.action === `companion:fleet:${suffix}` : c.action.startsWith("companion:fleet:")));
  h.badgeBtn = () => h.ctx.titleSlot.querySelector(".t3-fleet-needs-btn");
  h.drawerEl = () => h.document.getElementById("t3-fleet-drawer");
  return h;
}

function mountSidebarFixture(document) {
  const aside = document.createElement("aside");
  const makeRow = (tag, attrs = {}, extraProps = {}) => {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    for (const [k, v] of Object.entries(extraProps)) Object.defineProperty(el, k, { value: v, enumerable: true });
    aside.appendChild(el);
    return el;
  };
  const rowCurrent = makeRow("a", { href: "/chat/t1" });
  const rowQuiet = makeRow("div", { "data-thread-id": "t-quiet" });
  const rowAlert = makeRow("button", {}, { __reactProps$test: { threadId: "t-alert" } });
  const rowUnrelated = makeRow("div", { "data-thread-id": "t-unknown" });
  document.body.appendChild(aside);
  return { aside, rowCurrent, rowQuiet, rowAlert, rowUnrelated };
}

test("fleet dormant when features.fleet is not true (zero badge, zero fleet RPCs)", async (t) => {
  const h = createFleetHarness({ fleetEnabled: false });
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  eq(h.badgeBtn(), null);
  eq(h.drawerEl(), null);
  eq(h.document.getElementById("t3-fleet-style"), null);
  eq(h.fleetCalls().length, 0);
});

test("badge mounts after title button, caps count at 99, preserves 6 role=tab invariant", async (t) => {
  const h = createFleetHarness({
    rpcHandler: (a, p, base) => {
      if (a === "companion:fleet:snapshot") return makeSnapshot({ needsYouCount: 150 });
      return base(a, p);
    },
  });
  h.mountComposer();
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  const titleBtn = h.ctx.titleSlot.querySelector("button");
  const badge = h.badgeBtn();
  ok(badge, "badge button mounted");
  eq(titleBtn.className, "t3-comp-title-btn", "titleBtn must remain first button in titleSlot");
  eq(badge.getAttribute("role"), null, "badge must not use role=tab");
  eq(badge.textContent, "Needs You 99", "count must be capped at 99");
  ok(h.document.getElementById("t3-fleet-style"), "#t3-fleet-style injected");

  let drawerOpened = 0;
  h.ctx.openDrawer = () => { drawerOpened += 1; };
  badge.dispatch("click", { target: badge, stopPropagation() {} });
  await sleep(10);
  eq(drawerOpened, 0, "clicking badge toggles fleet drawer without opening main drawer");
  eq(h.drawerEl().hidden, false);
  eq(h.drawerEl().querySelectorAll('[role="tab"]').length, 0, "fleet drawer must not declare role=tab");

  // Open companion bubble and assert total role="tab" stays strictly 4.
  h.ctx.titleSlot.querySelector(".t3-comp-title-btn").dispatch("click", { target: titleBtn, stopPropagation() {} });
  await sleep(20);
  const bubbleHost = h.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-bubble-host");
  eq(bubbleHost.querySelectorAll('[role="tab"]').length, 4, "companion bubble keeps exactly 4 role=tab");
  eq(h.document.querySelectorAll('[role="tab"]').length, 4, "global document role=tab count remains 4");

  // Calm dot when 0 pending cards.
  h.fireWindow("t3-hub-sse-event", { event: "companion:fleet-changed" });
  const emptyH = createFleetHarness({
    rpcHandler: (a, p, base) =>
      a === "companion:fleet:snapshot" ? makeSnapshot({ cards: [], needsYouCount: 0 }) : base(a, p),
  });
  await emptyH.mountPlugin();
  t.after(() => emptyH.instance.dispose());
  eq(emptyH.badgeBtn().textContent, "●");
  ok(emptyH.badgeBtn().classList.contains("is-calm"));
});

test("4-row card escapes XSS payloads and locks resolve actions against double-click", async (t) => {
  const gate = deferred();
  let resolveCount = 0;
  const evilCard = makeCard({
    cardId: "ny_safe_id",
    line1State: `状态 ${EVIL_IMG}`,
    line2Blocker: `阻塞 ${EVIL_SCRIPT}`,
    line3Options: [
      { id: "o1", label: `同意 ${EVIL_IMG}`, tradeoff: `代价 ${EVIL_SCRIPT}`, recommended: true },
    ],
  });
  const evilAttrCard = makeCard({
    cardId: `ny_${EVIL_ATTR}`,
    dedupeKey: "dk_evil_attr",
    line1State: "属性逃逸检测",
  });

  const h = createFleetHarness({
    rpcHandler: async (a, p, base) => {
      if (a === "companion:fleet:snapshot") return makeSnapshot({ cards: [evilCard, evilAttrCard], needsYouCount: 2 });
      if (a === "companion:fleet:resolveCard") {
        resolveCount += 1;
        await gate.promise;
        return { ok: true, card: { ...evilCard, status: "resolved" } };
      }
      return base(a, p);
    },
  });
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(10);
  const html = h.drawerEl().innerHTML;
  for (const marker of ["①态", "②卡", "③选", "④拍板", "延后", "以后这类你自定", "忽略"]) {
    ok(html.includes(marker), `expected ${marker}`);
  }
  ok(html.includes("&lt;img"), "image tag escaped");
  ok(html.includes("&lt;script&gt;"), "script tag escaped");
  ok(!html.includes(EVIL_IMG), "raw img payload must never appear");
  ok(!html.includes(EVIL_SCRIPT), "raw script payload must never appear");
  ok(!html.includes('onclick="alert'), "raw attribute breakout must never appear");

  const recBtn = h.drawerEl().querySelector('[data-fleet-action="resolve"]');
  ok(recBtn, "resolve option button rendered");
  h.drawerEl().dispatch("click", { target: recBtn, stopPropagation() {} });
  h.drawerEl().dispatch("click", { target: recBtn, stopPropagation() {} });
  await sleep(15);
  eq(resolveCount, 1, "double-click must only dispatch 1 resolveCard RPC");
  eq(h.fleetCalls("resolveCard")[0].payload.optionId, "o1");
  eq(h.fleetCalls("resolveCard")[0].payload.action, "resolve");
  ok(h.drawerEl().querySelector('[data-fleet-action="resolve"]').disabled, "resolve button disabled while in flight");

  gate.resolve();
  await sleep(40);
  for (const action of ["defer_digest", "less_noise", "dismiss"]) {
    const btn = h.drawerEl().querySelector(`[data-fleet-action="${action}"]`);
    ok(btn, `missing ${action} button`);
    h.drawerEl().dispatch("click", { target: btn, stopPropagation() {} });
    await sleep(30);
  }
  deep(
    h.fleetCalls("resolveCard").map((c) => c.payload.action),
    ["resolve", "defer_digest", "less_noise", "dismiss"],
  );
});

test("Pause All Autopilot prevents double-click and syncs paused state", async (t) => {
  const gate = deferred();
  let paused = false;
  let setModeCount = 0;

  const h = createFleetHarness({
    rpcHandler: async (a, p, base) => {
      if (a === "companion:fleet:snapshot") return makeSnapshot({ globalPaused: paused });
      if (a === "companion:fleet:setMode") {
        setModeCount += 1;
        await gate.promise;
        paused = Boolean(p.globalPaused);
        return { ok: true, globalPaused: paused };
      }
      return base(a, p);
    },
  });
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(10);
  const pauseBtn = h.drawerEl().querySelector('[data-fleet-action="pause-all"]');
  eq(pauseBtn.getAttribute("aria-pressed"), "false");

  h.drawerEl().dispatch("click", { target: pauseBtn, stopPropagation() {} });
  h.drawerEl().dispatch("click", { target: pauseBtn, stopPropagation() {} });
  await sleep(15);
  eq(setModeCount, 1, "rapid double click on Pause All must send exactly 1 RPC");
  eq(h.fleetCalls("setMode")[0].payload.globalPaused, true);
  ok(h.drawerEl().querySelector('[data-fleet-action="pause-all"]').disabled, "pause button disabled while in flight");

  gate.resolve();
  await sleep(50);
  const updatedBtn = h.drawerEl().querySelector('[data-fleet-action="pause-all"]');
  eq(updatedBtn.getAttribute("aria-pressed"), "true");
  ok(h.drawerEl().innerHTML.includes("Resume Autopilot"), "pause button label flips to Resume Autopilot");
  ok(h.drawerEl().innerHTML.includes("已全局急停"));
  eq(updatedBtn.disabled, false);
});

test("remote scope is strictly read-only: disables write buttons and blocks write RPCs", async (t) => {
  const h = createFleetHarness({
    context: {
      threadId: "t-remote",
      projectId: "proj-r",
      worktreeId: "wt-r",
      environmentId: "env-remote-9",
      remote: true,
    },
  });
  h.ctx.currentThreadId = () => "t-remote";
  h.ctx.routeKey = () => "/_t3_env_/env-remote-9/t-remote";
  h.hooks.readRemoteProjection = () => ({
    threadId: "t-remote",
    environmentId: "env-remote-9",
    projectId: "proj-r",
    worktreeId: "wt-r",
    sequence: 1,
    messages: [],
  });
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  const snaps = h.fleetCalls("snapshot");
  ok(snaps.length >= 1, "remote snapshot read is allowed");
  eq(snaps[0].payload.remote, true);
  eq(Object.hasOwn(snaps[0].payload, "projectRoot"), false, "remote snapshot must never leak projectRoot");
  eq(h.fleetCalls("watched").length, 0, "remote scope must never report watched");

  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(10);
  ok(h.drawerEl().innerHTML.includes("远端只读"), "remote read-only banner shown");

  const buttons = h.drawerEl().querySelectorAll("button");
  const writeBtns = buttons.filter((b) =>
    ["pause-all", "resolve", "defer_digest", "less_noise", "dismiss"].includes(b.getAttribute("data-fleet-action")),
  );
  ok(writeBtns.length >= 4, "write buttons present to verify disabled state");
  for (const btn of writeBtns) {
    eq(btn.disabled, true, `${btn.getAttribute("data-fleet-action")} must be disabled in remote mode`);
    h.drawerEl().dispatch("click", { target: btn, stopPropagation() {} });
  }
  await sleep(20);
  eq(h.fleetCalls("setMode").length, 0);
  eq(h.fleetCalls("resolveCard").length, 0);

  // Direct client fail-closed guard test.
  const directCalls = [];
  const client = createFleetClient({
    ctx: {
      request: async (action, payload) => { directCalls.push({ action, payload }); return { ok: true }; },
      hubRpc: async (action, payload) => { directCalls.push({ action, payload }); return { ok: true }; },
      later: setTimeout,
      cancelTimer: clearTimeout,
      listen: () => () => {},
      isDisposed: () => false,
    },
    doc: h.document,
    win: null,
    getScope: () => ({
      ok: true,
      remote: true,
      scope: { environmentId: "env-remote-9", projectId: "proj-r", worktreeId: "wt-r", threadId: "t-remote" },
    }),
    isDisposed: () => false,
    isEnabled: () => true,
    onSnapshot: () => {},
  });
  client.syncScope();
  await sleep(15);
  eq(await client.reportWatched(true), false);
  eq(await client.resolveCard("ny_1", "dismiss"), false);
  eq(await client.setMode({ globalPaused: true }), false);
  eq(directCalls.filter((c) => c.action !== "companion:fleet:snapshot").length, 0);
  client.dispose();
});

test("sidebar recede defaults on, respects alerts/toggle/localStorage/MutationObserver, and cleans up on dispose", async (t) => {
  const h = createFleetHarness();
  const { aside, rowCurrent, rowQuiet, rowAlert, rowUnrelated } = mountSidebarFixture(h.document);
  await h.mountPlugin();

  ok(!rowCurrent.classList.contains("t3-fleet-recede"), "focused thread never recedes");
  ok(rowQuiet.classList.contains("t3-fleet-recede"), "quiet unfocused thread recedes by default");
  ok(!rowAlert.classList.contains("t3-fleet-recede"), "thread with open card never recedes");
  eq(rowAlert.getAttribute("data-t3-fleet-alert"), "p0", "open p0 card annotates alert level");
  ok(!rowUnrelated.classList.contains("t3-fleet-recede"), "unknown thread is untouched");

  // Virtual list inserts a new quiet row after mount; MutationObserver re-annotates it.
  const rowDynamic = h.document.createElement("div");
  rowDynamic.setAttribute("data-thread-id", "t-quiet");
  aside.appendChild(rowDynamic);
  for (const obs of h.observers) obs.trigger();
  await sleep(170);
  ok(rowDynamic.classList.contains("t3-fleet-recede"), "observer annotates newly mounted quiet row");

  // Toggle recede off via drawer button -> persists localStorage and clears all marks.
  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(10);
  const toggleBtn = h.drawerEl().querySelector('[data-fleet-action="toggle-recede"]');
  h.drawerEl().dispatch("click", { target: toggleBtn, stopPropagation() {} });
  await sleep(15);
  eq(h.storage.getItem(FLEET_RECEDE_STORAGE_KEY), "0");
  ok(!rowQuiet.classList.contains("t3-fleet-recede"));
  ok(!rowDynamic.classList.contains("t3-fleet-recede"));
  eq(rowAlert.getAttribute("data-t3-fleet-alert"), null);

  // Re-enable and verify dispose cleans 100% of DOM marks, style, badge, drawer, and observer.
  const toggleOnBtn = h.drawerEl().querySelector('[data-fleet-action="toggle-recede"]');
  h.drawerEl().dispatch("click", { target: toggleOnBtn, stopPropagation() {} });
  await sleep(15);
  eq(h.storage.getItem(FLEET_RECEDE_STORAGE_KEY), "1");
  ok(rowQuiet.classList.contains("t3-fleet-recede"));
  eq(rowAlert.getAttribute("data-t3-fleet-alert"), "p0");

  h.instance.dispose();
  ok(!rowQuiet.classList.contains("t3-fleet-recede"));
  ok(!rowDynamic.classList.contains("t3-fleet-recede"));
  eq(rowAlert.getAttribute("data-t3-fleet-alert"), null);
  eq(h.badgeBtn(), null);
  eq(h.drawerEl(), null);
  eq(h.document.getElementById("t3-fleet-style"), null);
  ok(h.observers.every((o) => o.disconnected), "MutationObserver must disconnect on dispose");

  // Direct test: persisted "0" starts disabled.
  const recede = createSidebarRecedeController({
    doc: h.document,
    schedule: setTimeout,
    cancelSchedule: clearTimeout,
    initialEnabled: false,
  });
  t.after(() => recede.dispose());
  recede.update(makeSnapshot(), "t1");
  ok(!rowQuiet.classList.contains("t3-fleet-recede"));
});

test("watched reports on thread switch & visibilityState; SSE events debounce snapshot refresh", async (t) => {
  const h = createFleetHarness();
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  // Initial local visible mount reports watched: true and fetches snapshot.
  const initWatched = h.fleetCalls("watched");
  eq(initWatched.length, 1);
  eq(initWatched[0].payload.threadId, "t1");
  eq(initWatched[0].payload.watched, true);
  const snapsAfterInit = h.fleetCalls("snapshot").length;
  ok(snapsAfterInit >= 1);

  // Switch thread to t2 -> reports watched: true for t2.
  h.switchContext(
    { threadId: "t2", projectId: "proj-1", worktreeId: "wt-1", projectRoot: "/tmp/proj", environmentId: "local" },
    "/tmp/proj",
  );
  await sleep(40);
  eq(h.fleetCalls("watched").at(-1).payload.threadId, "t2");
  eq(h.fleetCalls("watched").at(-1).payload.watched, true);

  // visibilitychange hidden -> reports watched: false; visible -> watched: true + refresh.
  const snapsBeforeVis = h.fleetCalls("snapshot").length;
  h.document.hidden = true;
  h.document.visibilityState = "hidden";
  h.fireDoc("visibilitychange");
  await sleep(30);
  eq(h.fleetCalls("watched").at(-1).payload.watched, false);

  h.document.hidden = false;
  h.document.visibilityState = "visible";
  h.fireDoc("visibilitychange");
  await sleep(40);
  eq(h.fleetCalls("watched").at(-1).payload.watched, true);
  ok(h.fleetCalls("snapshot").length > snapsBeforeVis, "returning visible refreshes snapshot");

  // SSE burst coalesces to 1 refresh; unrelated SSE events are ignored.
  const snapsBeforeNoise = h.fleetCalls("snapshot").length;
  h.fireWindow("t3-hub-sse-event", { event: "plan:changed" });
  await sleep(220);
  eq(h.fleetCalls("snapshot").length, snapsBeforeNoise, "unrelated SSE event must not refresh fleet");

  h.fireWindow("t3-hub-sse-event", { event: "companion:fleet-changed" });
  h.fireWindow("t3-hub-sse-event", { event: "companion:fleet-changed" });
  h.fireWindow("t3-hub-sse-event", { event: "resync" });
  await sleep(260);
  eq(h.fleetCalls("snapshot").length, snapsBeforeNoise + 1, "SSE burst coalesces to 1 snapshot refresh");
});

test("runtime narrowers reject malformed snapshots, cards, and thread rows", () => {
  eq(fleetTypes.narrowFleetSnapshot(null), null);
  eq(fleetTypes.narrowFleetSnapshot({ ok: false, globalPaused: false, cards: [], threads: [] }), null);
  eq(fleetTypes.narrowFleetSnapshot({ globalPaused: "no", cards: [], threads: [] }), null);
  eq(fleetTypes.narrowNeedsYouCard(makeCard({ priority: 9 })), null);
  eq(fleetTypes.narrowNeedsYouCard(makeCard({ cardKind: "bogus" })), null);
  eq(fleetTypes.narrowFleetThreadRow(makeThreadRow("t1", { fleetState: "invalid" })), null);
  eq(fleetTypes.narrowFleetThreadRow(makeThreadRow("t1", { autopilotMode: "yolo" })), null);
  eq(fleetTypes.narrowFleetThreadRow(makeThreadRow("t1", { modelTier: "free" })), null);

  const snap = fleetTypes.narrowFleetSnapshot({
    globalPaused: true,
    needsYouCount: 2,
    cards: [
      makeCard({
        line3Options: [
          { id: "dup", label: "First" },
          { id: "dup", label: "Duplicate dropped" },
        ],
      }),
      makeCard({ priority: 5 }),
    ],
    threads: [makeThreadRow("t1"), makeThreadRow("t2", { fleetState: "bad" })],
  });
  ok(snap);
  eq(snap.globalPaused, true);
  eq(snap.cards.length, 1);
  eq(snap.cards[0].line3Options.length, 1);
  eq(snap.threads.length, 1);
});

test("B1/B2-a: local session with real host UUID is writable and forwards exact environmentId without remote:true", async (t) => {
  const hostUuid = "env-host-uuid-9f2a";
  const scope = fleetTypes.fleetScopeFromCompanion({
    ok: true,
    remote: false,
    scope: {
      environmentId: hostUuid,
      projectId: "proj-1",
      worktreeId: "wt-1",
      threadId: "t1",
      projectRoot: "/tmp/proj",
    },
  });
  ok(scope);
  eq(fleetTypes.isFleetScopeRemote(scope), false, "real local host UUID must not be treated as remote");
  const directPayload = fleetTypes.fleetScopePayload(scope);
  eq(directPayload.environmentId, hostUuid, "fleetScopePayload must preserve real host UUID");
  eq(Object.hasOwn(directPayload, "remote"), false, "local payload must not carry remote:true");

  const h = createFleetHarness({
    context: {
      threadId: "t1",
      projectId: "proj-1",
      worktreeId: "wt-1",
      projectRoot: "/tmp/proj",
      environmentId: hostUuid,
      remote: false,
    },
  });
  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(20);
  ok(!h.drawerEl().innerHTML.includes("远端只读"), "local host UUID must not display 远端只读");

  const pauseBtn = h.drawerEl().querySelector('[data-fleet-action="pause-all"]');
  const resolveBtn = h.drawerEl().querySelector('[data-fleet-action="resolve"]');
  const deferBtn = h.drawerEl().querySelector('[data-fleet-action="defer_digest"]');
  const lessNoiseBtn = h.drawerEl().querySelector('[data-fleet-action="less_noise"]');
  const dismissBtn = h.drawerEl().querySelector('[data-fleet-action="dismiss"]');
  for (const [name, btn] of [
    ["pause-all", pauseBtn],
    ["resolve", resolveBtn],
    ["defer_digest", deferBtn],
    ["less_noise", lessNoiseBtn],
    ["dismiss", dismissBtn],
  ]) {
    ok(btn, `expected ${name} button`);
    eq(btn.disabled, false, `${name} button must stay enabled on real local host UUID`);
  }

  h.drawerEl().dispatch("click", { target: resolveBtn, stopPropagation() {} });
  await sleep(30);
  h.drawerEl().dispatch("click", { target: pauseBtn, stopPropagation() {} });
  await sleep(40);

  for (const action of ["snapshot", "watched", "resolveCard", "setMode"]) {
    const calls = h.fleetCalls(action);
    ok(calls.length >= 1, `expected at least 1 ${action} call`);
    const p = calls[0].payload;
    eq(p.environmentId, hostUuid, `${action} must forward exact real host UUID`);
    eq(Object.hasOwn(p, "remote"), false, `${action} local payload must not carry remote flag`);
  }
});

test("B2-b: local scope with empty, missing, or fake 'local' environmentId omits environmentId key", () => {
  const missingScope = fleetTypes.fleetScopeFromCompanion({
    ok: true,
    remote: false,
    scope: { threadId: "t1", projectId: "proj-1", worktreeId: "wt-1", projectRoot: "/tmp/proj" },
  });
  ok(missingScope);
  eq(fleetTypes.isFleetScopeRemote(missingScope), false);
  eq(missingScope.environmentId, "", "missing environmentId must not coerce to 'local'");
  const missingPayload = fleetTypes.fleetScopePayload(missingScope);
  eq(Object.hasOwn(missingPayload, "environmentId"), false, "missing environmentId must be omitted");
  eq(Object.hasOwn(missingPayload, "remote"), false);

  const emptyPayload = fleetTypes.fleetScopePayload({
    environmentId: "",
    projectId: "proj-1",
    worktreeId: "wt-1",
    threadId: "t1",
    remote: false,
  });
  eq(Object.hasOwn(emptyPayload, "environmentId"), false, "empty environmentId must be omitted");

  const fakeLocalPayload = fleetTypes.fleetScopePayload({
    environmentId: "local",
    projectId: "proj-1",
    worktreeId: "wt-1",
    threadId: "t1",
    remote: false,
  });
  eq(Object.hasOwn(fakeLocalPayload, "environmentId"), false, "fake 'local' environmentId must be omitted");
  eq(fleetTypes.isFleetScopeRemote(null), false, "null scope is unbound, not remote");
});

test("N2-c: remote session initially incomplete syncs fleet snapshot once async remoteFallback resolves", async (t) => {
  const remoteGate = deferred();
  const h = createFleetHarness({
    context: {
      threadId: "t-r-async",
      environmentId: "env-remote-7",
      remote: true,
    },
  });
  h.ctx.currentThreadId = () => "t-r-async";
  h.ctx.routeKey = () => "/_t3_env_/env-remote-7/t-r-async";
  h.hooks.readRemoteProjection = () => null;
  h.window.__t3HudRemoteRpc = async (envId, tag) => {
    if (tag === "orchestration.getThreadProjection") {
      await remoteGate.promise;
      return {
        ok: true,
        value: {
          thread: { id: "t-r-async", projectId: "proj-r", worktreeId: "wt-r" },
          environmentId: envId,
          projectId: "proj-r",
          worktreeId: "wt-r",
          sequence: 3,
          messages: [],
        },
      };
    }
    return { ok: false };
  };

  await h.mountPlugin();
  t.after(() => h.instance.dispose());

  // Initially scope is incomplete -> zero snapshot calls and unbound banner (not 远端只读).
  eq(h.fleetCalls("snapshot").length, 0, "no snapshot while remote scope is still incomplete");
  h.badgeBtn().dispatch("click", { target: h.badgeBtn(), stopPropagation() {} });
  await sleep(15);
  ok(h.drawerEl().innerHTML.includes("未绑定作用域"), "null scope renders unbound hint");
  ok(!h.drawerEl().innerHTML.includes("远端只读"), "null scope must not mislabel as 远端只读");

  // Resolve async remoteFallback RPC -> onThreadLoaded triggers fleet.syncScope() -> snapshot fetched.
  remoteGate.resolve();
  await sleep(80);
  const snaps = h.fleetCalls("snapshot");
  ok(snaps.length >= 1, "fleet snapshot must be fetched after async remoteFallback resolves");
  eq(snaps[0].payload.environmentId, "env-remote-7");
  eq(snaps[0].payload.projectId, "proj-r");
  eq(snaps[0].payload.worktreeId, "wt-r");
  eq(snaps[0].payload.threadId, "t-r-async");
  eq(snaps[0].payload.remote, true);
  eq(Object.hasOwn(snaps[0].payload, "projectRoot"), false);
  eq(h.fleetCalls("watched").length, 0, "remote scope must never report watched");
  ok(h.drawerEl().innerHTML.includes("远端只读"), "resolved remote scope displays 远端只读");
});
