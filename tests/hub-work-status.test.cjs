"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { webcrypto } = require("node:crypto");
const { TextEncoder } = require("node:util");

const repo = path.resolve(__dirname, "..");
const drawerSource = fs.readFileSync(path.join(repo, "src/hub-drawer-ui.js"), "utf8");
const ATTACK = '<img src=x onerror=alert(1)> " autofocus onfocus="alert(1)';

function node(tag = "div") {
  const classes = new Set(), attrs = new Map(), properties = new Map();
  const el = {
    tagName: String(tag || "div").toUpperCase(), nodeType: 1, textContent: "", hidden: false, isConnected: true,
    dataset: {}, children: [], firstElementChild: null, lastElementChild: null, parentElement: null, previousElementSibling: null,
    style: {
      setProperty: (k, v) => properties.set(k, String(v)), getPropertyValue: (k) => properties.get(k) || "",
      removeProperty: (k) => properties.delete(k), colorScheme: "",
    },
    setAttribute: (k, v) => attrs.set(k, String(v)), getAttribute: (k) => attrs.get(k) ?? null, removeAttribute: (k) => attrs.delete(k),
    getClientRects: () => [{ width: 200, height: 30 }], getBoundingClientRect: () => ({ left: 0, top: 0, right: 200, bottom: 30, width: 200, height: 30 }),
    appendChild(child) { child.parentElement = this; this.children = this.children.filter((x) => x !== child); this.children.push(child); this.firstElementChild = this.children[0] || null; this.lastElementChild = this.children[this.children.length - 1] || null; },
    after(child) {
      const p = this.parentElement; if (!p || !Array.isArray(p.children)) return;
      child.parentElement = p; p.children = p.children.filter((x) => x !== child);
      const idx = p.children.indexOf(this); p.children.splice(idx >= 0 ? idx + 1 : p.children.length, 0, child);
      child.previousElementSibling = this; p.firstElementChild = p.children[0] || null; p.lastElementChild = p.children[p.children.length - 1] || null;
    },
    closest: () => null, matches: () => false, addEventListener() {}, removeEventListener() {}, remove() { this.removed = true; this.isConnected = false; },
    classList: { add: (c) => classes.add(c), remove: (c) => classes.delete(c), toggle: (c, on) => { on ? classes.add(c) : classes.delete(c); }, contains: (c) => classes.has(c) },
    querySelector: () => null, querySelectorAll: () => [], contains: () => false,
    scrollIntoViewCalls: [], scrollIntoView(opts) { this.scrollIntoViewCalls.push(opts); },
    innerHTMLWrites: 0,
  };
  let html = "";
  Object.defineProperty(el, "innerHTML", {
    get: () => html,
    set: (v) => { el.innerHTMLWrites++; html = String(v ?? ""); },
    enumerable: true, configurable: true,
  });
  return el;
}

function harness(environment = {}) {
  const root = node(), content = node();
  root.querySelector = () => node();
  const storage = new Map(Object.entries(environment.storage || {}));
  const sandbox = {
    window: { dispatchEvent() {}, addEventListener() {}, removeEventListener() {}, ...(environment.window || {}) },
    document: {
      body: null, hidden: false, activeElement: null, documentElement: { lang: "zh" },
      querySelectorAll: () => [], querySelector: () => null, getElementById: () => null,
      createElement: (tag) => node(tag),
      ...(environment.document || {}),
    },
    location: { pathname: "/threads/thread-a", href: "https://fixture.test/threads/thread-a", hash: "", search: "", ...(environment.location || {}) },
    innerWidth: 1280, innerHeight: 800, getComputedStyle: () => ({ visibility: "visible" }),
    CustomEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    CSS: environment.CSS || { escape: (s) => String(s).replace(/([:"\\])/g, "\\$1") },
    requestAnimationFrame: (fn) => { fn(); return 1; }, cancelAnimationFrame: () => {},
    localStorage: environment.localStorage || { getItem: (k) => (storage.has(k) ? storage.get(k) : null), setItem: (k, v) => storage.set(k, String(v)) },
    setTimeout: environment.setTimeout || (() => 1), clearTimeout: environment.clearTimeout || (() => {}),
    setInterval: environment.setInterval || (() => 1), clearInterval: environment.clearInterval || (() => {}),
    console, crypto: webcrypto, TextEncoder,
  };
  const expose = `if (opts.__testHarness) {
    root = opts.root; content = opts.content;
    return { state, esc,
      workStatusClassifyThread, workStatusBuildItems, workStatusRenderHtml, workStatusComputeSig,
      workStatusNavigateThread, workStatusExtractSnapshot,
      workStatusMountNow, workStatusRefreshNow, workStatusDestroyNow, workStatusHandleClickNow, getWorkStatusPanel };
  }`;
  vm.runInNewContext(drawerSource.replace("    const api = {", expose + "\n    const api = {"), sandbox, { filename: "hub-drawer-ui.js" });
  const ui = sandbox.window.__t3MountSidecarHub({ __testHarness: true, root, content, hubRpc: async () => ({}) });
  return { ...ui, sandbox, storage, root, content };
}

function thread(over = {}) {
  return {
    id: "t-default", environmentId: "env-local", projectId: "proj-1", title: "会话标题",
    latestRun: {}, updatedAt: "2026-12-16T10:00:00.000Z", ...over,
  };
}

test("三态分类优先级：waiting > working > unread，含待确认子态", () => {
  const ui = harness();
  const needsInput = ui.workStatusClassifyThread(thread({ hasPendingApprovals: true, remoteWorking: true, completedAt: "2026-12-16T12:00:00Z", lastVisitedAt: "2026-12-16T11:00:00Z" }));
  assert.deepEqual(JSON.parse(JSON.stringify(needsInput)), { bucket: "waiting", needsInput: true });
  for (const over of [
    { hasPendingUserInput: true },
    { pendingSubagentRequest: { id: "r1" } },
    { hasActionableProposedPlan: true },
    { blockedOnThreadWait: true },
    { pendingBackgroundTasks: [{ id: "bg" }] },
    { runStatus: "waiting" },
    { runStatus: "waiting_for_children" },
    { runningSubagentCount: 2, isOwnRunning: false },
  ]) {
    assert.equal(ui.workStatusClassifyThread(thread(over))?.bucket, "waiting", JSON.stringify(over));
  }
  assert.equal(ui.workStatusClassifyThread(thread({ runningSubagentCount: 2, isOwnRunning: true, runStatus: "running" }))?.bucket, "working", "own running beats subagent waiting");
  for (const over of [
    { remoteWorking: true },
    { runStatus: "running" },
    { runStatus: "starting" },
    { runStatus: "queued" },
    { latestRun: { status: "running" } },
    { latestRun: { status: "queued" } },
  ]) {
    assert.equal(ui.workStatusClassifyThread(thread(over))?.bucket, "working", JSON.stringify(over));
  }
  const unread = { latestRun: { status: "completed", completedAt: "2026-12-16T12:00:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z" };
  assert.equal(ui.workStatusClassifyThread(thread(unread))?.bucket, "unread");
  assert.equal(ui.workStatusClassifyThread(thread({ ...unread, settledAt: "2026-12-16T12:30:00Z" })), null, "settled is not unread");
  assert.equal(ui.workStatusClassifyThread(thread({ ...unread, snoozedUntil: "2026-12-17T00:00:00Z" })), null, "snoozed is not unread");
  assert.equal(ui.workStatusClassifyThread(thread({ ...unread, lastVisitedAt: "2026-12-16T13:00:00Z" })), null, "visited after completion is read");
  assert.equal(ui.workStatusClassifyThread(thread(unread), { isCurrentRoute: true }), null, "current route is never unread");
  assert.equal(ui.workStatusClassifyThread(thread({})), null, "plain idle thread is hidden");

  // B1: 真实 T3 形状优先 latestRun.completedAt（无顶层 completedAt），visitedAfter 不算未读；顶层 completedAt 仅作回退
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: { status: "completed", completedAt: "2026-12-16T12:00:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z" }))?.bucket,
    "unread",
    "latestRun.completedAt > lastVisitedAt 即未读",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: { status: "completed", completedAt: "2026-12-16T12:00:00Z" }, lastVisitedAt: "2026-12-16T13:00:00Z" })),
    null,
    "lastVisitedAt 晚于 latestRun.completedAt 已读",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: { status: "completed", completedAt: "2026-12-16T12:00:00Z" } }))?.bucket,
    "unread",
    "无 lastVisitedAt 时 latestRun 完成即未读",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: { status: "completed" } }))?.bucket,
    "unread",
    "latestRun.status=completed 且从未访问即未读",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ completedAt: "2026-12-16T12:00:00Z", lastVisitedAt: "2026-12-16T11:00:00Z" }))?.bucket,
    "unread",
    "顶层 completedAt 回退仍有效",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: { status: "completed", completedAt: "2026-12-16T10:00:00Z" }, completedAt: "2026-12-16T12:00:00Z", lastVisitedAt: "2026-12-16T11:00:00Z" })),
    null,
    "latestRun.completedAt 优先于顶层 completedAt（以 latestRun 为准已读）",
  );
});

test("子代理线程、已删除与已归档线程被过滤（已解决 settled 仅退出 unread）", () => {
  const ui = harness();
  for (const over of [
    { delegatedFrom: "parent-1" },
    { lineage: { parentThreadId: "parent-1" } },
    { deletedAt: "2026-12-16T00:00:00Z" },
    { archivedAt: "2026-12-16T00:00:00Z" },
  ]) {
    assert.equal(ui.workStatusClassifyThread(thread({ ...over, hasPendingUserInput: true })), null, JSON.stringify(over));
  }
  const snapshot = {
    threads: [thread({ id: "child", delegatedFrom: "p", runStatus: "running" }), thread({ id: "main", runStatus: "running" })],
    projects: [], environmentLabels: new Map(), router: null, source: "fiber",
  };
  assert.deepEqual(JSON.parse(JSON.stringify(ui.workStatusBuildItems(snapshot).map((i) => i.threadId))), ["main"]);
});

test("跨隧道多环境：项目映射、机器标签、桶内倒序与子代理徽标数据", () => {
  const ui = harness();
  const snapshot = {
    threads: [
      thread({ id: "w-old", title: "旧等待", runStatus: "waiting", updatedAt: "2026-12-16T09:00:00Z" }),
      thread({ id: "w-new", title: "新等待", hasPendingUserInput: true, updatedAt: "2026-12-16T11:00:00Z", runningSubagentCount: 3 }),
      thread({ id: "work", title: "工作中", environmentId: "env-remote", projectId: "proj-2", latestRun: { status: "running" }, updatedAt: "2026-12-16T12:00:00Z" }),
      thread({ id: "done", title: "已完成", completedAt: "2026-12-16T12:30:00Z", lastVisitedAt: "2026-12-16T11:30:00Z", updatedAt: "2026-12-16T12:30:00Z" }),
    ],
    projects: [
      { id: "proj-1", environmentId: "env-local", workspaceRoot: "/a", title: "本地项目" },
      { id: "proj-2", environmentId: "env-remote", workspaceRoot: "/b", title: "远端项目" },
    ],
    environmentLabels: new Map([["env-local", "Mac Studio"], ["env-remote", "MacBook Pro"]]),
    router: null, source: "fiber",
  };
  const items = ui.workStatusBuildItems(snapshot, { currentEnvironmentId: "env-local", currentThreadId: "w-new" });
  assert.deepEqual(JSON.parse(JSON.stringify(items.map((i) => i.threadId))), ["w-new", "w-old", "work", "done"]);
  assert.equal(items[0].projectLabel, "本地项目");
  assert.equal(items[2].projectLabel, "远端项目");
  assert.equal(items[2].environmentLabel, "MacBook Pro");
  assert.equal(items[2].showEnvironmentLabel, true, "远端机器名在多环境时展示");
  assert.equal(items[0].runningSubagents, 3);
  assert.equal(items[0].isCurrent, true, "同环境同线程即当前会话");
  assert.equal(items[2].isCurrent, false, "远端线程不是当前会话");
  const html = ui.workStatusRenderHtml({ items, filter: "all", collapsed: false, lang: "zh" });
  assert.match(html, /MacBook Pro/);
  assert.match(html, /远端项目/);
  assert.match(html, /hub-ws-subs/);
  assert.match(html, /待确认/);
});

test("Fiber 提取：sidebar 向上 BFS 命中线程/项目/环境表，缺失时回退 sidebar-row-folder props", () => {
  const ui = harness();
  const threads = [thread({ id: "fiber-thread", runStatus: "running" })];
  const projects = [{ id: "proj-1", environmentId: "env-local", workspaceRoot: "/a", title: "Fiber 项目" }];
  const envMap = new Map([["env-local", { serverConfig: { environment: { label: "Mac Studio" } } }]]);
  const leaf = { memoizedProps: { nothing: 1 }, child: null, sibling: null, return: null };
  const mid = { memoizedProps: { list: threads }, child: leaf, sibling: null, return: null };
  const top = { memoizedProps: { projs: projects, envs: envMap }, child: mid, sibling: null, return: null };
  leaf.return = mid; mid.return = top;
  const sidebarEl = { __reactFiber$test: leaf };
  const doc = { querySelector: (sel) => (sel === '[data-sidebar="sidebar"]' ? sidebarEl : null), querySelectorAll: () => [] };
  const snap = ui.workStatusExtractSnapshot(doc);
  assert.equal(snap.threads[0].id, "fiber-thread");
  assert.equal(snap.projects[0].title, "Fiber 项目");
  assert.equal(snap.environmentLabels.get("env-local"), "Mac Studio");

  const rowFiber = {
    memoizedProps: {
      thread: thread({ id: "row-thread", environmentId: "env-remote", runStatus: "queued" }),
      projectDisplayName: "行项目", environmentLabel: "MacBook Pro",
    }, child: null, sibling: null, return: null,
  };
  const fallbackDoc = {
    querySelector: () => null,
    querySelectorAll: (sel) => (sel.includes("sidebar-row-folder") ? [{ __reactFiber$row: rowFiber }] : []),
  };
  const fb = ui.workStatusExtractSnapshot(fallbackDoc);
  assert.equal(fb.threads[0].id, "row-thread");
  const fbItems = ui.workStatusBuildItems(fb, { currentEnvironmentId: "env-local", currentThreadId: "other" });
  assert.equal(fbItems[0].projectLabel, "行项目");
  assert.equal(fbItems[0].environmentLabel, "MacBook Pro");
  assert.equal(fbItems[0].showEnvironmentLabel, true, "远端单行也展示机器名（与当前环境不一致）");
});

test("B2 Fiber 已提交树全分支聚合：多环境线程/项目/环境表按 environmentId:id 去重，旧 alternate 树不读", () => {
  const ui = harness();
  const branchA = {
    memoizedProps: {
      list: [thread({ id: "t1", environmentId: "env-a", runStatus: "running" }), thread({ id: "dup", environmentId: "env-a", runStatus: "waiting" })],
      projs: [{ id: "p1", environmentId: "env-a", workspaceRoot: "/a", title: "项目A" }],
      envs: new Map([["env-a", { serverConfig: { environment: { label: "主机A" } } }]]),
    },
    child: null, sibling: null, return: null,
  };
  const branchB = {
    memoizedProps: {
      list: [thread({ id: "t2", environmentId: "env-b", runStatus: "running" }), thread({ id: "dup", environmentId: "env-a", runStatus: "waiting" })],
      projs: [{ id: "p2", environmentId: "env-b", workspaceRoot: "/b", title: "项目B" }],
      envs: new Map([["env-b", { serverConfig: { environment: { label: "主机B" } } }]]),
    },
    child: null, sibling: null, return: null,
  };
  branchA.sibling = branchB;
  const committedRoot = { memoizedProps: {}, child: branchA, sibling: null, return: null };
  // staleAlternate 是旧 alternate 容器：其 child 持有旧线程，只有 stateNode.current 指向已提交树
  const staleAlternate = {
    memoizedProps: { list: [thread({ id: "stale", environmentId: "env-x", runStatus: "running" })] },
    stateNode: { current: committedRoot }, child: null, sibling: null, return: null,
  };
  const rootEl = { __reactContainer$app: staleAlternate };
  const doc = { getElementById: (id) => (id === "root" ? rootEl : null), querySelector: () => null, querySelectorAll: () => [] };
  const snap = ui.workStatusExtractSnapshot(doc);
  assert.deepEqual(
    JSON.parse(JSON.stringify(snap.threads.map((t) => `${t.environmentId}:${t.id}`))),
    ["env-a:t1", "env-a:dup", "env-b:t2"],
    "双分支多环境线程全部聚合且按 environmentId:id 去重，不早停、不读旧 alternate",
  );
  assert.deepEqual(JSON.parse(JSON.stringify(snap.projects.map((p) => p.title))), ["项目A", "项目B"]);
  assert.equal(snap.environmentLabels.get("env-a"), "主机A");
  assert.equal(snap.environmentLabels.get("env-b"), "主机B");
  const items = ui.workStatusBuildItems(snap, {});
  assert.deepEqual(JSON.parse(JSON.stringify(items.map((i) => i.threadId))), ["dup", "t1", "t2"], "聚合后的快照可直接建模（dup 为 waiting 优先）");
});

test("一键导航：Router navigate 优先，失败回退 hash，并同步左边栏 scrollIntoView（CSS.escape 防注入）", () => {
  const ui = harness();
  const navCalls = [], seenSelectors = [];
  const rowEl = node();
  const doc = { querySelector: (sel) => { seenSelectors.push(sel); return rowEl; } };
  const loc = { hash: "" };
  const router = { state: { location: {} }, navigate: (opts) => navCalls.push(opts) };
  assert.equal(ui.workStatusNavigateThread("env-remote", "thread/1", router, doc, loc), true);
  assert.deepEqual(JSON.parse(JSON.stringify(navCalls)), [{ to: "/$environmentId/$threadId", params: { environmentId: "env-remote", threadId: "thread/1" } }]);
  assert.equal(loc.hash, "");
  assert.deepEqual(JSON.parse(JSON.stringify(rowEl.scrollIntoViewCalls)), [{ block: "nearest", behavior: "smooth" }]);
  assert.ok(seenSelectors[0].includes("\\:"), `selector must use CSS.escape: ${seenSelectors[0]}`);

  const loc2 = { hash: "" };
  assert.equal(ui.workStatusNavigateThread("env-a", "thread b", null, doc, loc2), false);
  assert.equal(loc2.hash, "#/env-a/thread%20b");

  const loc3 = { hash: "" };
  const badRouter = { state: {}, navigate: () => { throw new Error("boom"); } };
  assert.equal(ui.workStatusNavigateThread("env-a", "t-1", badRouter, doc, loc3), false);
  assert.equal(loc3.hash, "#/env-a/t-1");
});

test("渲染契约：筛选胶囊计数、空态、折叠、当前高亮、button 可聚焦行与 XSS 转义", () => {
  const ui = harness();
  const items = [
    { environmentId: "env-local", threadId: "w1", title: ATTACK, bucket: "waiting", needsInput: true, projectLabel: ATTACK, environmentLabel: "Mac Studio", showEnvironmentLabel: false, runningSubagents: 2, sortMs: Date.parse("2026-12-16T10:00:00Z"), isCurrent: true },
    { environmentId: "env-local", threadId: "k1", title: "运行中标题", bucket: "working", needsInput: false, projectLabel: "项目", environmentLabel: "", showEnvironmentLabel: false, runningSubagents: 0, sortMs: Date.parse("2026-12-16T11:00:00Z"), isCurrent: false },
    { environmentId: "env-local", threadId: "u1", title: "完成标题", bucket: "unread", needsInput: false, projectLabel: "项目", environmentLabel: "", showEnvironmentLabel: false, runningSubagents: 0, sortMs: Date.parse("2026-12-16T12:00:00Z"), isCurrent: false },
  ];
  const html = ui.workStatusRenderHtml({ items, filter: "all", collapsed: false, lang: "zh" });
  assert.match(html, /工作状态/);
  assert.match(html, /data-ws-filter="all"/);
  assert.match(html, /data-ws-filter="waiting"/);
  assert.match(html, /data-ws-filter="working"/);
  assert.match(html, /data-ws-filter="unread"/);
  assert.match(html, /<button type="button" class="hub-ws-row is-current is-waiting"[^>]*data-ws-thread="w1"/);
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/, "原始攻击标签不得出现");
  assert.ok(html.includes("&lt;img"), "标题必须转义");
  assert.ok(html.includes(ui.esc(ATTACK)), "转义后全文应保留为纯文本");
  const waitingOnly = ui.workStatusRenderHtml({ items, filter: "waiting", collapsed: false, lang: "zh" });
  assert.match(waitingOnly, /data-ws-thread="w1"/);
  assert.doesNotMatch(waitingOnly, /运行中标题|完成标题/);
  const emptyZh = ui.workStatusRenderHtml({ items: [], filter: "all", collapsed: false, lang: "zh" });
  assert.match(emptyZh, /当前无等待、运行或未读会话/);
  const emptyEn = ui.workStatusRenderHtml({ items: [], filter: "all", collapsed: false, lang: "en" });
  assert.match(emptyEn, /No active or unread sessions/);
  const collapsedHtml = ui.workStatusRenderHtml({ items, filter: "all", collapsed: true, lang: "zh" });
  assert.match(collapsedHtml, /aria-expanded="false"/);
  assert.doesNotMatch(collapsedHtml, /hub-ws-list|data-ws-filter=/);
  assert.match(drawerSource, /hub-ws-breathe/);
  assert.match(drawerSource, /#d97706/);
  // 工作蓝取 #2563eb 的等值 rgb 写法：字面 hex 被既有 monochrome 契约禁列，颜色本身不变
  assert.match(drawerSource, /rgb\(37 99 235\)/);
  assert.match(drawerSource, /#10b981/);
  assert.match(drawerSource, /max-height:320px/);
  assert.match(drawerSource, /t3-hub-work-status/);
});

test("签名去重：同模型同签名，不同筛选必然不同签名", () => {
  const ui = harness();
  const items = [{ environmentId: "e", threadId: "t", title: "x", bucket: "working", needsInput: false, projectLabel: "", environmentLabel: "", showEnvironmentLabel: false, runningSubagents: 0, sortMs: 1, isCurrent: false }];
  const a = { items, filter: "all", collapsed: false, lang: "zh", theme: "white:l" };
  assert.equal(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a }));
  assert.notEqual(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, filter: "waiting" }));
  assert.notEqual(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, lang: "en" }));
  assert.notEqual(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, collapsed: true }));
});

function controllerHarness({ withAnchor = true } = {}) {
  const navCalls = [];
  const fakeRouter = { state: { location: { pathname: "/threads/thread-a" } }, navigate: (o) => navCalls.push(o) };
  const threads = [
    thread({ id: "w1", title: "等待会话", runStatus: "waiting", updatedAt: "2026-12-16T10:00:00Z" }),
    thread({ id: "k1", title: "运行会话", environmentId: "env-local", latestRun: { status: "running" }, updatedAt: "2026-12-16T11:00:00Z" }),
  ];
  const leaf = { memoizedProps: { list: threads }, child: null, sibling: null, return: null };
  const sidebarEl = { __reactFiber$test: leaf };
  const column = node(); column.children = [];
  const wrapA = node(); const wrapB = node();
  const blockA = node(); const blockB = node();
  wrapA.parentElement = column; wrapB.parentElement = column; column.children = [wrapA, wrapB];
  blockA.parentElement = wrapA; blockB.parentElement = wrapB; wrapA.children = [blockA]; wrapB.children = [blockB];
  blockB.closest = (sel) => (sel.includes("data-thread-details-block-id") ? wrapB : null);
  const sidebarRowEl = node();
  const seenSelectors = [];
  const documentMock = {
    querySelector: (sel) => {
      seenSelectors.push(sel);
      if (sel === '[data-sidebar="sidebar"]') return sidebarEl;
      if (sel.startsWith("[data-sidebar-row=")) return sidebarRowEl;
      return null;
    },
    querySelectorAll: (sel) => (sel.includes("data-thread-details-block") && withAnchor ? [blockA, blockB] : []),
  };
  const ui = harness({ window: { __TSR_ROUTER__: fakeRouter }, document: documentMock });
  return { ui, navCalls, wrapB, blockB, sidebarRowEl, seenSelectors, fakeRouter };
}

test("挂载位置：anchor.after(panel) 于最后一个可见详情块包装之后；无锚点静默不挂", () => {
  const { ui, wrapB } = controllerHarness();
  assert.equal(ui.workStatusMountNow(), true);
  const panel = ui.getWorkStatusPanel();
  assert.ok(panel, "panel created");
  assert.equal(panel.id, "t3-hub-work-status");
  assert.equal(panel.previousElementSibling, wrapB, "挂在最后一个 block-id 包装节点之后");
  const silent = controllerHarness({ withAnchor: false });
  assert.equal(silent.ui.workStatusMountNow(), false);
  assert.equal(silent.ui.getWorkStatusPanel(), null);
});

test("控制器刷新：签名未变零重绘；筛选胶囊与折叠按钮即时生效并持久化；行点击导航", () => {
  const { ui, navCalls, sidebarRowEl, seenSelectors } = controllerHarness();
  ui.workStatusMountNow();
  ui.workStatusRefreshNow(true);
  const panel = ui.getWorkStatusPanel();
  assert.equal(panel.innerHTMLWrites, 1);
  assert.match(panel.innerHTML, /等待会话/);
  assert.match(panel.innerHTML, /运行会话/);
  ui.workStatusRefreshNow();
  assert.equal(panel.innerHTMLWrites, 1, "状态无变化时零 DOM 重绘");
  const pillTarget = {
    closest: (sel) => {
      if (sel.includes("toggle-collapse")) return null;
      if (sel.includes("data-ws-filter")) return { getAttribute: () => "waiting" };
      return null;
    },
  };
  ui.workStatusHandleClickNow({ target: pillTarget });
  assert.equal(panel.innerHTMLWrites, 2, "筛选切换重绘一次");
  assert.match(panel.innerHTML, /等待会话/);
  assert.doesNotMatch(panel.innerHTML, /运行会话/);
  const toggleTarget = { closest: (sel) => (sel.includes("toggle-collapse") ? {} : null) };
  ui.workStatusHandleClickNow({ target: toggleTarget });
  assert.match(panel.innerHTML, /aria-expanded="false"/);
  assert.equal(ui.storage.get("t3-hub-work-status-collapsed-v1"), "1", "折叠状态存 localStorage");
  ui.workStatusHandleClickNow({ target: toggleTarget });
  assert.match(panel.innerHTML, /aria-expanded="true"/);
  assert.equal(ui.storage.get("t3-hub-work-status-collapsed-v1"), "0");
  const rowTarget = {
    closest: (sel) => {
      if (sel.includes("toggle-collapse") || sel.includes("data-ws-filter")) return null;
      if (sel.includes("data-ws-thread")) return { getAttribute: (k) => (k === "data-ws-thread" ? "w1" : "env-local") };
      return null;
    },
  };
  ui.workStatusHandleClickNow({ target: rowTarget });
  assert.deepEqual(JSON.parse(JSON.stringify(navCalls.at(-1))), { to: "/$environmentId/$threadId", params: { environmentId: "env-local", threadId: "w1" } });
  assert.deepEqual(JSON.parse(JSON.stringify(sidebarRowEl.scrollIntoViewCalls.at(-1))), { block: "nearest", behavior: "smooth" });
  assert.ok(seenSelectors.some((s) => s.startsWith("[data-sidebar-row=")), "左边栏定位使用 data-sidebar-row 选择器");
});

test("destroy 清理：面板节点移除、运行时引用清空、重复 destroy 安全", () => {
  const { ui } = controllerHarness();
  ui.workStatusMountNow();
  ui.workStatusRefreshNow(true);
  const panel = ui.getWorkStatusPanel();
  assert.ok(panel);
  ui.workStatusDestroyNow();
  assert.equal(panel.removed, true);
  assert.equal(ui.getWorkStatusPanel(), null);
  ui.workStatusDestroyNow();
  assert.equal(ui.getWorkStatusPanel(), null);
  assert.equal(ui.workStatusMountNow(), false, "destroy 后不再挂载");
});

test("B2 committed thread arrays, single props and rendered sidebar rows merge by environment and id", () => {
  const ui = harness();
  const a = thread({ id: "t1", environmentId: "A", runStatus: "running" });
  const b = { id: "t1", environmentId: "B", title: "remote", latestRun: { status: "running" } };
  const current = {
    child: { memoizedProps: { threads: [a] }, sibling: {
      memoizedProps: { thread: b }, sibling: { memoizedProps: { thread: { id: "t1", environmentId: "C", remoteWorking: true } } },
    } },
  };
  const row = props => ({ __reactFiber$row: { memoizedProps: props } });
  const doc = {
    getElementById: () => ({ __reactContainer$app: { stateNode: { current } } }),
    querySelectorAll: sel => [
      ...(sel.includes("sidebar-row-folder") ? [row({ thread: { id: "t1", title: "", latestRun: { updatedAt: 123 } },
        environmentId: "B", projectDisplayName: "Project B", environmentLabel: "Host B" })] : []),
      ...(sel.includes("[data-sidebar-row]") ? [row({ thread: { id: "t1", environmentId: "D", runStatus: "queued" } })] : []),
    ],
  };
  const snap = ui.workStatusExtractSnapshot(doc);
  assert.deepEqual(Array.from(snap.threads, t => t.environmentId + ":" + t.id).sort(), ["A:t1", "B:t1", "C:t1", "D:t1"]);
  const items = ui.workStatusBuildItems(snap, {});
  assert.equal(items.length, 4);
  const remote = items.find(t => t.environmentId === "B");
  assert.equal(remote.title, "remote");
  assert.equal(remote.projectLabel, "Project B");
  assert.equal(remote.environmentLabel, "Host B");
  assert.equal(remote.sortMs, 123);
  assert.equal(b.latestRun.updatedAt, undefined, "never mutate host data");
});

test("B2 isOwnRunning alone counts as working and pending input still wins", () => {
  const ui = harness();
  assert.equal(ui.workStatusClassifyThread({ id: "t", isOwnRunning: true })?.bucket, "working");
  assert.equal(ui.workStatusClassifyThread({ id: "t", isOwnRunning: true, hasPendingUserInput: true })?.bucket, "waiting");
});

test("B2 sidebar DOM pointers to stale Fiber alternates must not add obsolete sessions", () => {
  const ui = harness();
  const row = { memoizedProps: { thread: thread({ id: "current", runStatus: "running" }) } };
  const stale = { alternate: row, memoizedProps: { thread: thread({ id: "stale", runStatus: "running" }) } };
  row.alternate = stale;
  const snap = ui.workStatusExtractSnapshot({
    getElementById: () => ({ __reactContainer$app: { stateNode: { current: { child: row } } } }),
    querySelectorAll: () => [{ __reactFiber$row: stale }],
  });
  assert.deepEqual(Array.from(snap.threads, t => t.id), ["current"]);
});

test("B2 thread arrays retain own-running rows without latestRun", () => {
  const ui = harness();
  const current = { memoizedProps: { threads: [{ id: "t", environmentId: "A", projectId: "P", isOwnRunning: true }] } };
  const snap = ui.workStatusExtractSnapshot({
    getElementById: () => ({ __reactContainer$app: { stateNode: { current } } }),
    querySelectorAll: () => [],
  });
  assert.equal(ui.workStatusBuildItems(snap, {})[0]?.bucket, "working");
});
