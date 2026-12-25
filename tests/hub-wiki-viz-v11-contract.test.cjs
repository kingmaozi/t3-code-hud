"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const REPO = path.resolve(__dirname, "..");
const UI_PATH = path.join(REPO, "plugins/t3-hub-companion/ui.js");
const WIKI_VIZ_DIR = path.join(REPO, "hud-ui/src/wiki-viz");
const COMPANION_DIR = path.join(REPO, "hud-ui/src/companion");

const dom = require("../hud-ui/src/companion/contract-dom.ts");
const { makeDoc } = dom;
const { defaultRpc, makeHarness, fakeRemotePayload } = require("../hud-ui/src/companion/contract-fixtures.ts");

const { equal: eq, deepEqual: deep, ok } = assert;
const sleep = (ms = 12) => new Promise((r) => setTimeout(r, ms));
const flushRpc = () => new Promise((resolve) => setImmediate(resolve));
const includes = (html, ...parts) => { for (const p of parts) ok(html.includes(p), `expected ${p}`); };
const excludes = (html, ...parts) => { for (const p of parts) ok(!html.includes(p), `unexpected ${p}`); };

function loadUiSource() {
  return fs.readFileSync(UI_PATH, "utf8");
}

function createUiHarness(opts) {
  const uiSource = loadUiSource();
  return makeHarness(dom, (sandbox) =>
    vm.runInNewContext(uiSource, Object.assign(sandbox, { crypto: require("node:crypto").webcrypto, TextEncoder }), { filename: "ui.js" }),
  opts);
}

async function mountWithWiki(t, rpcHandler, opts = {}) {
  const h = createUiHarness({
    context: opts.context,
    rpcHandler(action, payload) {
      if (action === "companion:status") {
        return {
          ...defaultRpc(action, payload),
          protocolVersion: 3,
          schemaVersion: 3,
          features: {
            privateMemory: true,
            grill: true,
            executionPermit: true,
            promptEnrich: true,
            fleet: opts.fleet === true,
            whipEngine: opts.whipEngine === true,
            workBus: opts.workBus === true,
          },
        };
      }
      const custom = rpcHandler?.(action, payload);
      if (custom !== undefined && custom !== null) return custom;
      return defaultRpc(action, payload);
    },
  });
  const m = h.mountComposer(opts.editorOpts ? { editorOpts: opts.editorOpts } : undefined);
  if (opts.copyText) h.ctx.copyText = opts.copyText;
  if (opts.localStorageMap) {
    h.window.localStorage = {
      getItem: (k) => (opts.localStorageMap.has(k) ? opts.localStorageMap.get(k) : null),
      setItem: (k, v) => { opts.localStorageMap.set(k, String(v)); },
      removeItem: (k) => { opts.localStorageMap.delete(k); },
    };
  }
  h.window.innerWidth = 1440;
  h.window.innerHeight = 900;
  h.document.defaultView = h.window;
  h.instance = h.pendingFactory(h.ctx);
  t.after(() => { try { h.instance.dispose(); } catch {} try { m.shell.remove(); } catch {} });
  await sleep(30);
  await flushRpc();
  return { h, m };
}

const bubble = (h) => h.document.getElementById("t3-comp-mascot-host").querySelector(".t3-comp-bubble-host");
const openBubble = (h) => {
  const host = h.document.getElementById("t3-comp-mascot-host");
  if (h.hooks.findMainComposerShell(h.document)) host.hidden = false;
  const btn = host.querySelector(".t3-comp-mascot-btn");
  ok(btn, "mascot button missing");
  btn.dispatch("click", { target: btn });
};
const navTo = (h, page) => {
  const btn = bubble(h).querySelectorAll('[data-bubble-action="nav-page"]').find((el) => el.getAttribute("data-page") === page);
  ok(btn, `missing nav-page button for ${page}`);
  bubble(h).dispatch("click", { target: btn });
};
const clickAction = (h, root, action, attrFilter) => {
  const list = root.querySelectorAll(`[data-bubble-action="${action}"]`);
  const target = attrFilter ? list.find((el) => Object.entries(attrFilter).every(([k, v]) => el.getAttribute(k) === v)) : list[0];
  ok(target, `missing action=${action} ${attrFilter ? JSON.stringify(attrFilter) : ""}`);
  bubble(h).dispatch("click", { target });
  return target;
};
const rpcCalls = (h, action) => h.calls.filter((c) => c.action === action).map((c) => c.payload);

function sampleWikiPayload(overrides = {}) {
  return {
    projectKey: "proj-v11",
    isolated: true,
    wikiDir: "/tmp/wiki",
    compiledByLlm: true,
    docs: [
      { slug: "requirements", title: "需求", bodyMd: "### 核心目标\n- 让订单对账全自动\n- [已实现] 订单拉取\n- [进行中] 异常复核", revision: 1, updatedAtMs: 1700000000000 },
      { slug: "overview", title: "概览", bodyMd: "电商对账工作台", revision: 1, updatedAtMs: 1700000000000 },
      { slug: "boundaries", title: "边界", bodyMd: "- 禁改历史账本表", revision: 1, updatedAtMs: 1700000000000 },
      { slug: "progress", title: "进度", bodyMd: "- 推进异常自动重跑", revision: 1, updatedAtMs: 1700000000000 },
      { slug: "log", title: "日志", bodyMd: "已自动梳理基线", revision: 1, updatedAtMs: 1700000000000 },
    ],
    hubMemory: { available: true, readonly: true, boundaryCount: 1, boundaries: [{ id: "h1", category: "safety", summary: "禁推未审核代码" }] },
    riskAlert: null,
    projectScan: {
      overallCompletionPct: 76,
      scannedModulesCount: 4,
      scannedFilesCount: 28,
      scannedAtMs: 1700000000000,
      statusSummary: "主链路就绪，异常复核推进中",
      modules: [
        { step: "01", name: "接单入口", summary: "汇总渠道订单", completionPct: 95, role: "接收各平台订单", cooperation: "送往核对引擎", nextStep: "保持巡检" },
        { step: "02", name: "核对引擎", summary: "金额与账期比对", completionPct: 80, role: "核心对账逻辑", cooperation: "回写账本与告警", nextStep: "补齐异常单" },
        { step: "03", name: "账本存储", summary: "SQLite 持久化", completionPct: 90, role: "本地可审计账本", cooperation: "供复核台读取", nextStep: "定期快照" },
        { step: "04", name: "异常复核台", summary: "人工拍板差异单", completionPct: 45, role: "处理差异与申诉", cooperation: "确认后回流引擎", nextStep: "上线一键申诉" },
      ],
    },
    boundaries: [
      { boundaryId: "b1", level: "red", plainText: "绝对不能修改历史账本表", triggerText: "触发：DDL 修改 → 拒绝", techText: "DDL=0 <script>alert(1)</script>", sourceKind: "locked", status: "confirmed", updatedAtMs: 1700000001000 },
      { boundaryId: "b2", level: "amber", plainText: "大额差异单先人工拍板", triggerText: "触发：差异>500 → 人工确认", techText: "threshold=500 <img src=x onerror=boom>", sourceKind: "hub", status: "pending", updatedAtMs: 1700000001000 },
    ],
    architectureGraph: {
      source: "llm",
      summary: "围绕接单、核对、落盘与异常回流的一体化对账动线",
      layers: [
        { id: "L1", label: "入口与交互", order: 0 },
        { id: "L2", label: "核心核对引擎", order: 1 },
        { id: "L3", label: "账本与外部存储", order: 2 },
      ],
      nodes: [
        { id: "n_in", title: "接单入口", subtitle: "多渠道汇总", layerId: "L1", column: 0, status: "done", completionPct: 95, idea: "把各店铺订单统一清洗为标准单据。", redlines: ["禁止跳过签名校验"], anchors: [{ path: "src/ingest/orders.ts", role: "订单清洗" }, { path: "../secret/.env", role: "非法路径必须过滤" }] },
        { id: "n_eng", title: "核对引擎", subtitle: "差异判定", layerId: "L2", column: 1, status: "wip", completionPct: 80, idea: "按订单号逐笔对账，异常分流人工复核。", redlines: ["严禁自动改金额"], anchors: [{ path: "src/engine/reconcile.ts", role: "对账核心" }] },
        { id: "n_db", title: "账本存储", subtitle: "只追加记录", layerId: "L3", column: 2, status: "done", completionPct: 90, idea: "使用只追加账本保存每笔审计流水。", redlines: ["绝对不能修改历史账本表"], anchors: [{ path: "src/store/ledger.sql", role: "账本表结构" }] },
        { id: "n_rev", title: "异常复核台", subtitle: "人工拍板", layerId: "L1", column: 2, status: "risk", completionPct: 45, idea: "老板在复核台 3 选 1 处理差异订单。", redlines: ["大额差异单先人工拍板"], anchors: [{ path: "src/ui/review.tsx", role: "复核界面" }] },
      ],
      edges: [
        { id: "e1", from: "n_in", to: "n_eng", verb: "推送标准单", flowIds: ["f_main"], feedback: false },
        { id: "e2", from: "n_eng", to: "n_db", verb: "写入审计", flowIds: ["f_main"], feedback: false },
        { id: "e3", from: "n_eng", to: "n_rev", verb: "提交差异", flowIds: ["f_risk"], feedback: false },
        { id: "e4", from: "n_rev", to: "n_eng", verb: "拍板回流", flowIds: ["f_risk"], feedback: true },
        { id: "e_bad", from: "n_missing", to: "n_eng", verb: "悬空边", flowIds: ["f_main"], feedback: false },
        { id: "e_self", from: "n_eng", to: "n_eng", verb: "自环边", flowIds: ["f_main"], feedback: false },
      ],
      flows: [
        { id: "f_main", label: "主对账链路", summary: "订单入站到账本归档全流程" },
        { id: "f_risk", label: "异常回流链路", summary: "差异单送复核台并回流重算" },
      ],
    },
    handoffBrief: {
      source: "llm",
      oneLiner: "多渠道电商订单自动对账与差异拍板工作台",
      branch: "feat/reconcile-v11",
      overallCompletionPct: 76,
      mainFlows: ["主对账链路：接单到审计归档", "异常回流链路：差异单拍板重算"],
      doneSummary: ["多渠道接单清洗上线", "只追加账本表结构完成"],
      nextSteps: ["补齐复核台批量导出", "完善异常单自动通知"],
      redlines: ["绝对不能修改历史账本表", "大额差异单先人工拍板"],
      aiHandoffMd: "# 对账工作台交接包\n- 分支：feat/reconcile-v11\n- 严禁改写历史账本 <script>alert(9)</script>",
    },
    ...overrides,
  };
}

function sampleFleetSnapshot(overrides = {}) {
  return {
    ok: true,
    globalPaused: false,
    needsYouCount: 2,
    cards: [
      {
        cardId: "c1", projectId: "p1", scopeKey: "s1", threadId: "t1", priority: 1, cardKind: "defer_redline",
        dedupeKey: "d1", status: "open", line1State: "等待拍板", line2Blocker: "涉及历史账本", line3Options: [{ id: "a", label: "暂缓", recommended: true }],
        evidence: null, resolution: null, createdAtMs: 1, updatedAtMs: 2,
      },
    ],
    threads: [
      {
        scopeKey: "s1", projectId: "p1", threadId: "t1", watched: true, autopilotMode: "bounded",
        modelTier: "unlimited", fleetState: "cruising", holdReason: null, lastSeq: 3, lastDiffHash: "h1",
        lastTestSig: "ok", idleStallCount: 1, grillCommitDelta: 0, boostReworkCount: 2, updatedAtMs: 2,
      },
    ],
    stats: { total: 3, quiet: 1, cruising: 1, needsYou: 1, heldQuota: 0, pausedCircuit: 0 },
    ...overrides,
  };
}

function sampleWorkBus() {
  return {
    ok: true,
    items: [
      {
        id: "w1", projectId: "p1", kind: "bug_issue", dedupeKey: "k1", priority: 10, status: "open",
        sourceThreadId: "t1", assigneeThreadId: null, leaseOwner: null, leaseExpiresAtMs: null,
        hopDepth: 0, payload: { title: "核对尾差Rounding缺陷" }, result: null, failCount: 0, createdAtMs: 1, updatedAtMs: 2,
      },
    ],
    stats: { open: 3, leased: 2, prReady: 1, deferredHuman: 1, closed: 5 },
  };
}

test("V11-01: wiki-viz directory structure, 31-file companion gate, line caps, and zero banned patterns", () => {
  ok(fs.existsSync(WIKI_VIZ_DIR), "hud-ui/src/wiki-viz/ must exist");
  const wvFiles = fs.readdirSync(WIKI_VIZ_DIR).filter((f) => f.endsWith(".ts")).sort();
  for (const name of ["types.ts", "controller.ts", "arch-svg.ts", "handoff-view.ts", "loop-view.ts", "styles.ts"]) {
    ok(wvFiles.includes(name), `missing hud-ui/src/wiki-viz/${name}`);
  }
  const banned = /\bas\s+any\b|\bas\s+unknown\s+as\b|@ts-ignore|\beval\s*\(|new\s+Function\s*\(|document\.write\s*\(|\binsertAdjacentHTML\b/;
  for (const f of wvFiles) {
    const src = fs.readFileSync(path.join(WIKI_VIZ_DIR, f), "utf8");
    const lines = src.split("\n").length;
    ok(lines <= 450, `wiki-viz/${f} has ${lines} lines > 450`);
    assert.doesNotMatch(src, banned, `wiki-viz/${f} contains banned pattern`);
  }
  const compFiles = fs.readdirSync(COMPANION_DIR).filter((f) => f.endsWith(".ts")).sort();
  eq(compFiles.length, 31, "companion/*.ts must stay strictly 31 files");
  for (const f of compFiles) {
    const src = fs.readFileSync(path.join(COMPANION_DIR, f), "utf8");
    const lines = src.split("\n").length;
    const cap = f === "index.ts" ? 320 : f === "wiki-panel.ts" ? 450 : 500;
    ok(lines <= cap, `companion/${f} has ${lines} lines > ${cap}`);
    assert.doesNotMatch(src, banned, `companion/${f} contains banned pattern`);
  }
});

test("V11-02: topbar 4 tabs, 2 layout forms (框/宽) with legacy dual highlight compat, and 3-weapon / menu", async (t) => {
  const store = new Map([["t3-comp-layout-form-v1", "dual"]]);
  const { h } = await mountWithWiki(t, (a) => (a === "companion:wiki:get" ? sampleWikiPayload() : null), { localStorageMap: store });
  openBubble(h);
  await flushRpc();
  await sleep(20);

  const root = bubble(h).querySelector(".t3-comp-bubble");
  ok(root.classList.contains("is-form-dual"), "legacy dual CSS class preserved so stored preference does not break");
  const topSlot = root.querySelector(".t3-comp-topbar-slot");
  const navTabs = topSlot.querySelectorAll('[role="tab"]');
  deep(navTabs.map((el) => el.getAttribute("data-page")), ["chat", "arch", "memory", "loop"]);
  includes(topSlot.innerHTML, "侧聊", "架构动线", "接手与规矩", "监工循环");

  const formSeg = topSlot.querySelector(".t3-comp-form-seg");
  const formBtns = formSeg.querySelectorAll('[data-bubble-action="layout-form"]');
  deep(formBtns.map((el) => el.getAttribute("data-form")), ["suggest", "single"]);
  includes(formSeg.innerHTML, ">框</button>", ">宽</button>");
  eq(formBtns[1].getAttribute("aria-pressed"), "true", "legacy stored dual highlights 宽 button");

  // Slash menu shows strictly 3 core heavy weapons.
  clickAction(h, root, "open-armory");
  await sleep(15);
  const armoryCmds = root.querySelectorAll("[data-armory-command]").map((el) => el.getAttribute("data-armory-command"));
  deep(armoryCmds, ["/grill", "/scout", "/redteam"]);
});

test("V11-03: arch SVG dual views, clear default, node/flow/layer highlight, Boss 30s card, Mermaid, ask/fill, XSS", async (t) => {
  const evil = sampleWikiPayload();
  evil.architectureGraph.nodes[0].title = '接单<script>alert(1)</script>';
  evil.architectureGraph.edges[0].verb = '推送<img src=x onerror=1>';
  const { h, m } = await mountWithWiki(t, (a) => (a === "companion:wiki:get" ? evil : null));
  openBubble(h);
  await flushRpc();
  navTo(h, "arch");
  await flushRpc();
  await sleep(20);

  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  // Default landing: all nodes clear (no .is-dimmed), SVG present, dangling/self edges filtered, unsafe anchor stripped.
  includes(slot.innerHTML, "t3-wv-svg", 'viewBox="0 0 700 330"', "① 业务动线图", "② 分层架构图", "老板 30 秒看懂");
  excludes(slot.innerHTML, "is-dimmed", "悬空边", "自环边", "../secret/.env", "<script>", "<img src=x");
  includes(slot.innerHTML, "&lt;script&gt;alert(1)&lt;/script&gt;", "&lt;img src=x onerror=1&gt;", "src/engine/reconcile.ts");

  // Click node n_eng (via synthetic SVG element for MiniDoc) -> Boss card switches to 核对引擎 with upstream/downstream.
  const fireSvg = (act, attrs = {}) => {
    const el = h.document.createElement("g");
    el.setAttribute("data-bubble-action", act);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    bubble(h).dispatch("click", { target: el });
  };
  includes(slot.innerHTML, 'data-bubble-action="wv-select-node" data-node-id="n_eng"');
  fireSvg("wv-select-node", { "data-node-id": "n_eng" });
  includes(slot.innerHTML, "按订单号逐笔对账", "严禁自动改金额", "上下游动线");
  ok(slot.querySelectorAll('[data-bubble-action="wv-jump-node"]').length >= 3, "upstream/downstream jump buttons present");

  // Jump via downstream button to n_db.
  clickAction(h, slot, "wv-jump-node", { "data-node-id": "n_db" });
  includes(slot.innerHTML, "使用只追加账本保存每笔审计流水", "src/store/ledger.sql");

  // Toggle Mermaid preview & copy.
  clickAction(h, slot, "wv-mermaid-copy");
  await flushRpc();
  includes(slot.innerHTML, "flowchart LR", "t3-wv-mermaid-pre");
  ok(h.copied.some((c) => c.includes("flowchart LR") && c.includes("n_db")), "mermaid copied to clipboard");

  // Clear focus by clicking blank SVG rect.
  includes(slot.innerHTML, 'data-bubble-action="wv-clear-focus"');
  fireSvg("wv-clear-focus");
  excludes(slot.innerHTML, "is-dimmed");

  // Flow chip highlight.
  clickAction(h, slot, "wv-flow-select", { "data-flow-id": "f_risk" });
  includes(slot.innerHTML, "is-active", "异常回流链路", "拍板回流");
  ok(slot.innerHTML.includes("is-dimmed"), "unrelated nodes dimmed under flow filter");

  // Switch to Layers view and filter by L3.
  clickAction(h, slot, "wv-arch-view", { "data-view": "layers" });
  includes(slot.innerHTML, "t3-wv-lane-bg", "入口与交互", "核心核对引擎", "账本与外部存储");
  clickAction(h, slot, "wv-layer-filter", { "data-layer-id": "L3" });
  includes(slot.innerHTML, "is-dimmed");

  // Fill main composer (fill-only, never sends) and ask side-chat.
  const dispBefore = m.calls.dispatch.length;
  clickAction(h, slot, "wv-fill-node");
  await flushRpc();
  eq(m.calls.dispatch.length, dispBefore + 1, "wv-fill-node fills main composer once");
  includes(m.calls.dispatch.at(-1).text, "账本存储", "src/store/ledger.sql");
  clickAction(h, slot, "wv-ask-node");
  await flushRpc();
  ok(rpcCalls(h, "companion:analyze").length >= 1, "wv-ask-node triggers side-chat analyze");
});

test("V11-04: handoff & rules page (human/AI switch, ack, jump-flow, boundary ops, collapsed private memory, XSS)", async (t) => {
  const boundaries = sampleWikiPayload().boundaries.map((b) => ({ ...b }));
  const { h, m } = await mountWithWiki(t, (a, p) => {
    if (a === "companion:wiki:get") return sampleWikiPayload({ boundaries });
    if (a === "companion:wiki:boundarySet") {
      if (p.op === "confirm") {
        const hit = boundaries.find((b) => b.boundaryId === p.boundaryId);
        if (hit) hit.status = "confirmed";
      } else if (p.op === "customAdd") {
        boundaries.unshift({ boundaryId: "b_new", level: "red", plainText: p.plainText, triggerText: "自定义", techText: "", sourceKind: "custom", status: "confirmed", updatedAtMs: Date.now() });
      }
      return { ok: true, boundaries: boundaries.map((b) => ({ ...b })) };
    }
    return null;
  });
  openBubble(h);
  await flushRpc();
  navTo(h, "memory");
  await flushRpc();
  await sleep(20);

  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "多渠道电商订单自动对账与差异拍板工作台", "feat/reconcile-v11", "主对账链路", "已确认 1 / 2");
  excludes(slot.innerHTML, "<script>", "<img src=x onerror");
  // Private memory book is folded by default at bottom.
  excludes(slot.innerHTML, "t3-comp-memory-book");
  ok(slot.querySelector('[data-bubble-action="studio-raw-memory-toggle"]'), "memory fold toggle present");

  // Ack a redline.
  clickAction(h, slot, "wv-redline-ack");
  includes(slot.innerHTML, "1 / 2 已确认");

  // Switch to AI handoff bundle, verify escaped XSS, copy & fill-only.
  clickAction(h, slot, "wv-handoff-audience", { "data-audience": "ai" });
  includes(slot.innerHTML, "t3-wv-handoff-pre", "&lt;script&gt;alert(9)&lt;/script&gt;");
  clickAction(h, slot, "wv-handoff-copy");
  await flushRpc();
  ok(h.copied.some((c) => c.includes("对账工作台交接包")));
  const dispBefore = m.calls.dispatch.length;
  clickAction(h, slot, "wv-handoff-fill");
  await flushRpc();
  eq(m.calls.dispatch.length, dispBefore + 1);
  includes(m.calls.dispatch.at(-1).text, "feat/reconcile-v11");

  // Boundary governance works in-page.
  clickAction(h, slot, "wiki-boundary-set", { "data-boundary-op": "confirm", "data-boundary-id": "b2" });
  await flushRpc();
  eq(rpcCalls(h, "companion:wiki:boundarySet").at(-1).op, "confirm");
  includes(slot.innerHTML, "已确认 2 / 2");

  // Expand private memory book at bottom.
  clickAction(h, slot, "studio-raw-memory-toggle");
  await sleep(15);
  includes(slot.innerHTML, "t3-comp-memory-book");

  // Jump from main flow straight to arch page with flow highlighted.
  clickAction(h, slot, "wv-handoff-audience", { "data-audience": "human" });
  clickAction(h, slot, "wv-jump-flow", { "data-flow-id": "f_risk" });
  await flushRpc();
  const archSlot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(archSlot.innerHTML, "t3-wv-svg", "异常回流链路", "is-active");
});

test("V11-05: loop page integrates live Fleet state, mode switch, global pause, 5 breakers, work bus, and remote readonly", async (t) => {
  let paused = false;
  let mode = "bounded";
  const { h } = await mountWithWiki(
    t,
    (a, p) => {
      if (a === "companion:wiki:get") return sampleWikiPayload();
      if (a === "companion:fleet:snapshot") {
        const snap = sampleFleetSnapshot({ globalPaused: paused });
        snap.threads[0].autopilotMode = mode;
        return snap;
      }
      if (a === "companion:bus:list") return sampleWorkBus();
      if (a === "companion:fleet:setMode") {
        if (typeof p.globalPaused === "boolean") paused = p.globalPaused;
        if (typeof p.autopilotMode === "string") mode = p.autopilotMode;
        return { ok: true, globalPaused: paused, autopilotMode: mode };
      }
      if (a === "companion:fleet:watched") return { ok: true };
      return null;
    },
    { fleet: true, whipEngine: true, workBus: true },
  );
  openBubble(h);
  await flushRpc();
  await sleep(30);
  navTo(h, "loop");
  await flushRpc();
  await sleep(20);

  const slot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(slot.innerHTML, "实时监工", "自动循环与断路器", "空转熔断", "连败熔断", "未知态升级", "高危红线", "周期体检", "/grill", "/scout", "/redteam");
  includes(slot.innerHTML, "待认领", "进行中", "待合并 PR", "已结案", "需拍板");

  // Switch fleet mode to red_hunter.
  clickAction(h, slot, "wv-fleet-mode", { "data-fleet-mode": "red_hunter" });
  await flushRpc();
  await sleep(25);
  eq(rpcCalls(h, "companion:fleet:setMode").at(-1).autopilotMode, "red_hunter");

  // Toggle global pause.
  clickAction(h, slot, "wv-fleet-pause");
  await flushRpc();
  await sleep(25);
  eq(rpcCalls(h, "companion:fleet:setMode").at(-1).globalPaused, true);
  includes(slot.innerHTML, "恢复全部");

  // Trigger /redteam weapon button into side-chat.
  clickAction(h, slot, "wv-weapon", { "data-weapon-cmd": "/redteam" });
  await flushRpc();
  eq(rpcCalls(h, "companion:analyze").at(-1).intent, "armory:redteam");
  eq(rpcCalls(h, "companion:analyze").at(-1).mode, "ask");

  // Switch to remote -> fleet controls become read-only disabled.
  h.hooks.readRemoteProjection = (id) => fakeRemotePayload(id);
  h.ctx.state.context = { remote: true, environmentId: "env-9", projectId: "p1", worktreeId: "w1", threadId: "r-loop" };
  h.ctx.state.projectRoot = null;
  h.ctx.state.threadId = "r-loop";
  h.ctx.currentThreadId = () => "r-loop";
  h.ctx.routeKey = () => "/_t3_env_/env-9/r-loop";
  for (const fn of h.eventHandlers.route || []) fn({});
  await flushRpc();
  await sleep(30);
  if (!bubble(h).querySelector(".t3-comp-topbar")) openBubble(h);
  await flushRpc();
  navTo(h, "loop");
  await flushRpc();
  const rSlot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(rSlot.innerHTML, "只读");
  for (const btn of rSlot.querySelectorAll('[data-bubble-action="wv-fleet-mode"]')) eq(btn.disabled, true);
  eq(rSlot.querySelector('[data-bubble-action="wv-fleet-pause"]').disabled, true);
});

test("V11-06: legacy daemon without architectureGraph/handoffBrief derives deterministic fallback with zero fake demo data", async (t) => {
  const legacy = sampleWikiPayload();
  delete legacy.architectureGraph;
  delete legacy.handoffBrief;
  const { h } = await mountWithWiki(t, (a) => (a === "companion:wiki:get" ? legacy : null));
  openBubble(h);
  await flushRpc();
  navTo(h, "arch");
  await flushRpc();
  const archSlot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(archSlot.innerHTML, "t3-wv-svg", "接单入口", "核对引擎", "账本存储", "异常复核台", "本地自动派生");
  excludes(archSlot.innerHTML, "companion-v2-architecture-wiki-demo", "鞭笞引擎", "红蓝工单总线");

  navTo(h, "memory");
  await flushRpc();
  const memSlot = bubble(h).querySelector(".t3-comp-page-slot");
  includes(memSlot.innerHTML, "让订单对账全自动", "绝对不能修改历史账本表");
  excludes(memSlot.innerHTML, "feat/companion-bunny-bot", "whip_engine.rs");
});

test("V11-07: BLOCK #1 no fake success on non-empty composer fallback, rejected copyText, or stale scope settlement", async (t) => {
  // 1) Non-empty main composer -> arch & memory fill must NOT claim 已填入主输入框; arch renders statusText + draftText.
  {
    const { h, m } = await mountWithWiki(
      t,
      (a) => (a === "companion:wiki:get" ? sampleWikiPayload() : null),
      { editorOpts: { text: "老板正在输入的需求" } },
    );
    openBubble(h);
    await flushRpc();
    navTo(h, "arch");
    await flushRpc();
    await sleep(15);

    const archSlot = bubble(h).querySelector(".t3-comp-page-slot");
    clickAction(h, archSlot, "wv-fill-node");
    excludes(archSlot.innerHTML, "已填入主输入框");
    await flushRpc();
    await sleep(20);
    eq(m.calls.dispatch.length, 0, "non-empty composer must not be overwritten");
    excludes(archSlot.innerHTML, "已填入主输入框");
    includes(archSlot.innerHTML, "t3-comp-bubble-status", "输入框里已经有字了", "t3-comp-draft-strip", "t3-comp-bubble-draft", "核对引擎");

    navTo(h, "memory");
    await flushRpc();
    await sleep(15);
    const memSlot = bubble(h).querySelector(".t3-comp-page-slot");
    clickAction(h, memSlot, "wv-handoff-audience", { "data-audience": "ai" });
    clickAction(h, memSlot, "wv-handoff-fill");
    excludes(memSlot.innerHTML, "已填入主输入框");
    await flushRpc();
    await sleep(20);
    eq(m.calls.dispatch.length, 0, "handoff fill must not overwrite non-empty composer");
    excludes(memSlot.innerHTML, "已填入主输入框");
    includes(memSlot.innerHTML, "t3-comp-bubble-status", "t3-comp-draft-strip");
  }

  // 2) Rejected copyText -> honest failure message, never 已复制 (mermaid source still opens for manual copy).
  {
    const { h } = await mountWithWiki(
      t,
      (a) => (a === "companion:wiki:get" ? sampleWikiPayload() : null),
      { copyText: async () => { throw new Error("clipboard denied"); } },
    );
    openBubble(h);
    await flushRpc();
    navTo(h, "arch");
    await flushRpc();
    const archSlot = bubble(h).querySelector(".t3-comp-page-slot");
    clickAction(h, archSlot, "wv-mermaid-copy");
    includes(archSlot.innerHTML, "t3-wv-mermaid-pre");
    excludes(archSlot.innerHTML, "已复制");
    await flushRpc();
    await sleep(15);
    excludes(archSlot.innerHTML, "已复制");
    includes(archSlot.innerHTML, "复制失败，请手动复制。");

    navTo(h, "memory");
    await flushRpc();
    const memSlot = bubble(h).querySelector(".t3-comp-page-slot");
    clickAction(h, memSlot, "wv-handoff-audience", { "data-audience": "ai" });
    clickAction(h, memSlot, "wv-handoff-copy");
    excludes(memSlot.innerHTML, "已复制");
    await flushRpc();
    await sleep(15);
    excludes(memSlot.innerHTML, "已复制");
    includes(memSlot.innerHTML, "复制失败，请手动复制。");
  }

  // 3) Deferred copyText resolving after scope switch must NOT write stale toastText.
  {
    let resolveCopy;
    const { h } = await mountWithWiki(
      t,
      (a) => (a === "companion:wiki:get" ? sampleWikiPayload() : null),
      { copyText: () => new Promise((r) => { resolveCopy = r; }) },
    );
    openBubble(h);
    await flushRpc();
    navTo(h, "arch");
    await flushRpc();
    const archSlot = bubble(h).querySelector(".t3-comp-page-slot");
    clickAction(h, archSlot, "wv-mermaid-copy");
    excludes(archSlot.innerHTML, "已复制");

    // Switch thread scope (triggers resetForScope) before copy Promise settles.
    h.ctx.state.context = { threadId: "t2", projectRoot: "/tmp/proj2", environmentId: "local" };
    h.ctx.state.projectRoot = "/tmp/proj2";
    h.ctx.state.threadId = "t2";
    h.ctx.currentThreadId = () => "t2";
    h.ctx.routeKey = () => "local/t2";
    for (const fn of h.eventHandlers.route || []) fn({});
    await flushRpc();
    await sleep(20);
    resolveCopy();
    await flushRpc();
    await sleep(15);
    if (!bubble(h).querySelector(".t3-comp-topbar")) openBubble(h);
    navTo(h, "arch");
    await flushRpc();
    excludes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "已复制");
  }
});

test("V11-08: BLOCK #2 askSideChat / runWeapon / fillDraft never hijack activePage when busy or no active scope", async (t) => {
  // 1) Busy state (in-flight companion:analyze).
  {
    let resolveAnalyze;
    const analyzeCalls = [];
    const { h } = await mountWithWiki(
      t,
      (a, p) => {
        if (a === "companion:wiki:get") return sampleWikiPayload();
        if (a === "companion:analyze") {
          analyzeCalls.push(p);
          return new Promise((r) => { resolveAnalyze = () => r(defaultRpc(a, p)); });
        }
        return null;
      },
    );
    openBubble(h);
    await flushRpc();
    // Kick off an in-flight chat request so busy === true.
    navTo(h, "arch");
    await flushRpc();
    clickAction(h, bubble(h).querySelector(".t3-comp-page-slot"), "wv-ask-node");
    await flushRpc();
    eq(analyzeCalls.length, 1);

    // On arch: wv-ask-node disabled (click ignored), race click stays on arch, honest busy toast, no fake success.
    navTo(h, "arch");
    await flushRpc();
    const archSlot = bubble(h).querySelector(".t3-comp-page-slot");
    eq(archSlot.querySelector('[data-bubble-action="wv-ask-node"]').disabled, true);
    clickAction(h, archSlot, "wv-ask-node");
    await flushRpc();
    eq(archSlot.hidden, false);
    excludes(archSlot.innerHTML, "已向侧聊发起");
    eq(analyzeCalls.length, 1);
    const raceAsk = h.document.createElement("button");
    raceAsk.setAttribute("data-bubble-action", "wv-ask-node");
    bubble(h).dispatch("click", { target: raceAsk });
    await flushRpc();
    includes(archSlot.innerHTML, "t3-wv-svg", "小人正忙");
    excludes(archSlot.innerHTML, "已向侧聊发起");
    eq(archSlot.hidden, false);
    eq(analyzeCalls.length, 1);

    clickAction(h, archSlot, "wv-fill-node");
    await flushRpc();
    includes(archSlot.innerHTML, "t3-wv-svg", "小人正忙");
    excludes(archSlot.innerHTML, "已填入主输入框");

    // On loop: wv-weapon disabled (click ignored), race click stays on loop, honest busy toast, no extra analyze call.
    navTo(h, "loop");
    await flushRpc();
    const loopSlot = bubble(h).querySelector(".t3-comp-page-slot");
    for (const btn of loopSlot.querySelectorAll('[data-bubble-action="wv-weapon"]')) eq(btn.disabled, true);
    clickAction(h, loopSlot, "wv-weapon", { "data-weapon-cmd": "/redteam" });
    await flushRpc();
    eq(loopSlot.hidden, false);
    eq(analyzeCalls.length, 1);
    const raceWeapon = h.document.createElement("button");
    raceWeapon.setAttribute("data-bubble-action", "wv-weapon");
    raceWeapon.setAttribute("data-weapon-cmd", "/redteam");
    bubble(h).dispatch("click", { target: raceWeapon });
    await flushRpc();
    includes(loopSlot.innerHTML, "自动循环与断路器", "小人正忙");
    eq(loopSlot.hidden, false);
    eq(analyzeCalls.length, 1);

    // Resolving prior request must NOT unexpectedly jump user from loop back to chat.
    resolveAnalyze();
    await flushRpc();
    await sleep(25);
    eq(loopSlot.hidden, false);
    includes(bubble(h).querySelector(".t3-comp-page-slot").innerHTML, "自动循环与断路器");
  }

  // 2) /settings route with no active session scope.
  {
    const { h } = await mountWithWiki(t, (a) => (a === "companion:wiki:get" ? sampleWikiPayload() : null));
    openBubble(h);
    await flushRpc();
    h.ctx.state.context = null;
    h.ctx.state.projectRoot = null;
    h.ctx.state.threadId = null;
    h.ctx.currentThreadId = () => null;
    h.ctx.routeKey = () => "/settings";
    for (const fn of h.eventHandlers.route || []) fn({});
    await flushRpc();
    await sleep(20);
    if (!bubble(h).querySelector(".t3-comp-topbar")) openBubble(h);
    navTo(h, "arch");
    await flushRpc();
    const archSlot = bubble(h).querySelector(".t3-comp-page-slot");
    clickAction(h, archSlot, "wv-ask-node");
    await flushRpc();
    eq(archSlot.hidden, false);
    includes(archSlot.innerHTML, "t3-wv-svg", "当前不在会话页");
    excludes(archSlot.innerHTML, "已向侧聊发起");

    clickAction(h, archSlot, "wv-fill-node");
    await flushRpc();
    includes(archSlot.innerHTML, "t3-wv-svg", "当前不在会话页");
    excludes(archSlot.innerHTML, "已填入主输入框");

    navTo(h, "loop");
    await flushRpc();
    const loopSlot = bubble(h).querySelector(".t3-comp-page-slot");
    clickAction(h, loopSlot, "wv-weapon", { "data-weapon-cmd": "/grill" });
    await flushRpc();
    eq(loopSlot.hidden, false);
    includes(loopSlot.innerHTML, "自动循环与断路器", "当前不在会话页");
    eq(rpcCalls(h, "companion:analyze").length, 0);
  }
});

test("Phase 2 narrows diagnostic enums, counters, summary and nullable inspection signals", () => {
  const { narrowStallReport, narrowAutoloopBudget } = require("../hud-ui/src/wiki-viz/types.ts");
  for (const bad of [null, undefined, 1, [], "bad"]) {
    eq(narrowStallReport(bad), null);
    eq(narrowAutoloopBudget(bad), null);
  }
  deep(narrowStallReport({ repeatToolCount: 5000, repeatErrorCount: -1, zeroDiffTurns: 7.7,
    spinningOn: "\x00A\n\x7f\x85" + "字".repeat(100), severity: "danger", suggestedAction: "<img src=x onerror=1>" }),
    { repeatToolCount: 999, repeatErrorCount: 0, zeroDiffTurns: 7, spinningOn: "A" + "字".repeat(63),
      severity: "ok", suggestedAction: "continue" });
  for (const bad of [null, undefined, -1, 2.5, Infinity, NaN, "0", false]) {
    deep(narrowAutoloopBudget({ globalDispatchUsed: 10000, globalDispatchCap: -1, openBlockerDefects: bad, codegraphCycles: bad }),
      { globalDispatchUsed: 9999, globalDispatchCap: 0, windowStartMs: 0, openBlockerDefects: null, codegraphCycles: null });
  }
  const budget = { globalDispatchUsed: 2, globalDispatchCap: 8, windowStartMs: 1234567890123, openBlockerDefects: 0, codegraphCycles: 3 };
  deep(narrowAutoloopBudget(budget), budget);
});

for (const severity of ["warn", "stuck"]) {
  test(`Phase 2 ${severity} uses current thread, escapes summaries and fills only, without RPC`, async (t) => {
    const snap = sampleFleetSnapshot({ autoloop: { globalDispatchUsed: 8, globalDispatchCap: 8, openBlockerDefects: null } });
    Object.assign(snap.threads[0], { stallSeverity: severity, repeatToolCount: 4, repeatErrorCount: 3, zeroDiffTurns: 2,
      spinningOn: "测试 <img src=x onerror=1>", suggestedAction: severity === "warn" ? "<img src=x onerror=2>" : "switch_approach" });
    snap.threads.unshift({ ...snap.threads[0], threadId: "other", spinningOn: "其他线程" });
    const { h, m } = await mountWithWiki(t, a => a === "companion:fleet:snapshot" ? snap : null, { fleet: true, whipEngine: true });
    openBubble(h);
    await sleep(30);
    navTo(h, "loop");
    await sleep(20);
    const slot = bubble(h).querySelector(".t3-comp-page-slot");
    includes(slot.innerHTML, severity === "warn" ? "预警" : "疑似打转", "重复工具 4", "重复报错 3", "零变更回合 2",
      "&lt;img src=x onerror=1&gt;", "8 / 8", "24h 预算已达上限", "阻断缺陷：—", "依赖环：—", "填入纠偏草稿");
    excludes(slot.innerHTML, "<img src=x", "onerror=2", "其他线程", "阻断缺陷：0", "依赖环：0");
    const before = h.calls.length, edits = m.calls.dispatch.length;
    clickAction(h, slot, "wv-stall-fill");
    await flushRpc();
    eq(m.calls.dispatch.length, edits + 1);
    includes(m.calls.dispatch.at(-1).text, "测试", severity === "stuck" ? "换一种" : "继续");
    eq(h.calls.length, before);
  });
}

test("Phase 2 disabled or remote correction clicks cannot fill or send, including a stale local button", () => {
  const { buildSync } = require("../hud-ui/node_modules/esbuild");
  const bundle = buildSync({ stdin: { contents: 'export * from "./loop-view"; export * from "./controller";',
    resolveDir: WIKI_VIZ_DIR }, bundle: true, write: false, format: "cjs" });
  const mod = { exports: {} };
  vm.runInNewContext(bundle.outputFiles[0].text, { module: mod });
  const { createWikiVizState, renderLoopControlPageHtml } = mod.exports;
  for (const remote of [true, false]) {
    const fleetState = { enabled: remote, scopeReady: true, stall: { severity: "warn", spinningOn: "test", suggestedAction: "watch" } };
    const html = renderLoopControlPageHtml({ remote, fleetState }, zh => zh, String);
    assert.match(html, /data-bubble-action="wv-stall-fill"[^>]* disabled/);
    assert.match(html, /<button type="button"[^>]*data-bubble-action="wv-stall-fill"[^>]* disabled>填入纠偏草稿<\/button>/);
    assert.match(html, /<h3>防打转诊断 & Autoloop 预算<\/h3>/);
    const ctrl = createWikiVizState({ getHealthScope: () => ({ remote, scope: { threadId: "t1" } }), isDisposed: () => false });
    const target = { disabled: !remote, getAttribute: key => key === "data-stall-thread" ? "t1" : "watch" };
    eq(ctrl.handleAction("wv-stall-fill", target, {}), true);
  }
});

test("Phase 3 narrowers reject malformed permissions, unknown actions and injected selection", () => {
  const { narrowPassBPreview, narrowBoundaryReconcile } = require("../hud-ui/src/wiki-viz/health-types.ts");
  const p = { proposalId:"a", kind:"retire", protected:false, summary:"a", reason:"b", targetIds:["x"] };
  const raw = { previewId:"pv", scopeKey:"scope", expiresAtMs:10, recordGenSnapshot:1, skippedBlocked:0,
    proposals:[p,{...p,proposalId:"b",protected:true},{...p,proposalId:"c",protected:"false"},{...p,proposalId:"d",kind:"delete"}], selectedIds:["b"] };
  const preview = narrowPassBPreview(raw);
  deep(preview.selectedIds,["a"]); eq(preview.proposals.length,2);
  eq(narrowPassBPreview({...raw,previewId:""}),null);
  eq(narrowBoundaryReconcile({dryRun:"true"}),null);
  deep(narrowBoundaryReconcile({dryRun:true,missing:[null,"x",5],stale:[],orphan:[],blocked:[],repaired:0}).missing,["x"]);
  excludes(fs.readFileSync(path.join(REPO,"plugins/t3-hub-memory/ui.js"),"utf8"),"companion:");
});
test("Phase 3 scope changes invalidate previews and reconciliation, including late and remote actions", async () => {
  const { buildSync } = require("../hud-ui/node_modules/esbuild");
  const bundle = buildSync({ stdin:{contents:'export * from "./controller"; export * from "./loop-view";',resolveDir:WIKI_VIZ_DIR},bundle:true,write:false,format:"cjs" });
  const mod = {exports:{}};
  vm.runInNewContext(bundle.outputFiles[0].text,{module:mod});
  let binding = {projectRoot:"/a",scope:{threadId:"t1"},remote:false};
  const calls = [], late = Promise.withResolvers();
  const result = {ok:true,previewId:"old",scopeKey:"s",expiresAtMs:Date.now()+50000,recordGenSnapshot:1,proposals:[],skippedBlocked:0};
  const ctrl = mod.exports.createWikiVizState({getHealthScope:()=>binding,isDisposed:()=>false,repaint(){},hubRpc:async a=>{
    if (a.endsWith("passBPreview")) return calls.push(a)===1 ? result : late.promise;
    if (a.endsWith("reconcile")) {calls.push(a);return {ok:true,dryRun:true,missing:["x"],stale:[],orphan:[],blocked:[],repaired:0};}
    return {ok:true};
  }});
  const act = a => ctrl.handleAction("wv-"+a,{getAttribute:()=>null},{repaint(){}});
  ctrl.ensureHealthLoaded(); await flushRpc();
  act("passb-preview"); await flushRpc(); act("reconcile-dry"); await flushRpc();
  eq(ctrl.snapshot().health.passBPreview.previewId,"old"); ok(ctrl.snapshot().health.reconcileState);
  act("passb-preview"); eq(calls.length,3);
  binding = {...binding,scope:{threadId:"t2"}};
  ctrl.ensureHealthLoaded(); await flushRpc();
  late.resolve(result); await flushRpc();
  ok(!ctrl.snapshot().health.passBPreview); ok(!ctrl.snapshot().health.reconcileState);
  for (binding of [{...binding,remote:true},{...binding,projectRoot:""},null]) {
    ctrl.ensureHealthLoaded();
    const html = mod.exports.renderLoopControlPageHtml({...ctrl.snapshot(),remote:!!binding?.remote},zh=>zh,String);
    for (const action of ["passb-preview","reconcile-dry"]) assert.match(html,new RegExp('data-bubble-action="wv-'+action+'"[^>]* disabled'));
    for (const action of ["passb-preview","passb-apply","passb-toggle","reconcile-dry","reconcile-fix"]) act(action);
    await flushRpc(); eq(calls.length,3);
  }
});

test("Phase 3 empty_preview accepts an empty ID only without proposals and never applies", async t => {
  const raw = { ok: true, previewId: "", expiresAtMs: 0, recordGenSnapshot: 0, scopeKey: "local", proposals: [], skippedBlocked: 2 };
  const { h } = await mountWithWiki(t, a => a === "companion:dream:passBPreview" ? raw : undefined);
  openBubble(h);
  navTo(h, "loop"); await flushRpc();
  const slot = () => bubble(h).querySelector(".t3-comp-page-slot");
  clickAction(h, slot(), "wv-passb-preview"); await flushRpc();
  includes(slot().innerHTML, "当前记忆库无需语义整合。", "跳过 2 条记录");
  excludes(slot().innerHTML, "预览数据无效", "wv-passb-apply");
  const fake = h.document.createElement("button");
  fake.setAttribute("data-bubble-action", "wv-passb-apply");
  bubble(h).dispatch("click", { target: fake }); await flushRpc();
  eq(rpcCalls(h, "companion:dream:passBApply").length, 0);
  const { narrowPassBPreview } = require("../hud-ui/src/wiki-viz/health-types.ts");
  const { ok: _ok, ...fields } = raw;
  deep(narrowPassBPreview(raw), { ...fields, selectedIds: [], lastApplied: null });
  const proposal = { proposalId: "p", kind: "merge", targetIds: ["a","b"], summary: "s", reason: "r", protected: false };
  for (const previewId of ["", undefined, " "]) eq(narrowPassBPreview({ ...raw, previewId, proposals: [proposal] }), null);
});
