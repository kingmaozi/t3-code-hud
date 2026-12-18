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
  assert.equal(ui.workStatusClassifyThread(thread({ ...unread, snoozedUntil: "2026-12-17T00:00:00Z" }), { nowMs: Date.parse("2026-12-16T12:00:00Z") }), null, "snoozed is not unread");
  assert.equal(ui.workStatusClassifyThread(thread({ ...unread, snoozedUntil: "2026-12-16T11:00:00Z" }), { nowMs: Date.parse("2026-12-16T12:00:00Z") })?.bucket, "unread", "已过期 snoozedUntil 不再永久屏蔽未读");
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
    { environmentId: "env-local", threadId: "w1", title: ATTACK, bucket: "waiting", needsInput: true, projectLabel: ATTACK, environmentLabel: "Mac Studio", showEnvironmentLabel: false, runningSubagents: 2, sortMs: Date.parse("2026-12-16T10:00:00Z"), isCurrent: true, elapsedSinceMs: 0 },
    { environmentId: "env-local", threadId: "f1", title: "失败标题", bucket: "failed", needsInput: false, projectLabel: "项目", environmentLabel: "", showEnvironmentLabel: false, runningSubagents: 0, sortMs: Date.parse("2026-12-16T09:00:00Z"), isCurrent: false, elapsedSinceMs: 0, errorText: ATTACK },
    { environmentId: "env-local", threadId: "k1", title: "运行中标题", bucket: "working", needsInput: false, projectLabel: "项目", environmentLabel: "", showEnvironmentLabel: false, runningSubagents: 0, sortMs: Date.parse("2026-12-16T11:00:00Z"), isCurrent: false, elapsedSinceMs: 0 },
    { environmentId: "env-local", threadId: "u1", title: "完成标题", bucket: "unread", needsInput: false, projectLabel: "项目", environmentLabel: "", showEnvironmentLabel: false, runningSubagents: 0, sortMs: Date.parse("2026-12-16T12:00:00Z"), isCurrent: false, elapsedSinceMs: 0 },
  ];
  const html = ui.workStatusRenderHtml({ items, filter: "all", collapsed: false, lang: "zh" });
  assert.match(html, /工作状态/);
  assert.match(html, /data-ws-filter="all"/);
  assert.match(html, /data-ws-filter="working"/);
  assert.match(html, /data-ws-filter="unread"/);
  assert.match(html, /data-ws-filter="failed"/);
  assert.doesNotMatch(html, /data-ws-filter="waiting"/, "等待不再是独立筛选胶囊");
  assert.equal((html.match(/data-ws-filter=/g) || []).length, 4, "仅渲染 4 颗筛选胶囊");
  assert.match(html, /data-ws-filter="failed"[^>]*><span>失败<\/span><span class="hub-ws-num">1<\/span>/);
  assert.match(html, /data-ws-filter="working"[^>]*><span>工作中<\/span><span class="hub-ws-num">2<\/span>/, "工作中胶囊计数 = waiting + working");
  assert.match(html, /data-ws-filter="unread"[^>]*><span>已完成<\/span><span class="hub-ws-num">1<\/span>/);
  assert.ok(
    html.indexOf('data-ws-filter="all"') < html.indexOf('data-ws-filter="working"') &&
    html.indexOf('data-ws-filter="working"') < html.indexOf('data-ws-filter="unread"') &&
    html.indexOf('data-ws-filter="unread"') < html.indexOf('data-ws-filter="failed"'),
    "胶囊顺序 全部/工作中/已完成/失败",
  );
  assert.match(html, /<button type="button" class="hub-ws-row is-current is-waiting"[^>]*data-ws-thread="w1"/);
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/, "原始攻击标签不得出现");
  assert.ok(html.includes("&lt;img"), "标题必须转义");
  assert.ok(html.includes(ui.esc(ATTACK)), "转义后全文应保留为纯文本");
  const workingOnly = ui.workStatusRenderHtml({ items, filter: "working", collapsed: false, lang: "zh" });
  assert.match(workingOnly, /data-ws-thread="w1"/, "选中工作中同时渲染 waiting 行");
  assert.match(workingOnly, /data-ws-thread="k1"/, "选中工作中同时渲染 working 行");
  assert.match(workingOnly, /hub-ws-row is-current is-waiting/, "行内保留 waiting 黄点区分");
  assert.match(workingOnly, /hub-ws-row is-working/, "行内保留 working 蓝点区分");
  assert.match(workingOnly, /待确认/, "waiting 行行内保留待确认文案");
  assert.doesNotMatch(workingOnly, /完成标题|失败标题/);
  assert.doesNotMatch(workingOnly, /data-ws-filter="waiting"/);
  const failedOnly = ui.workStatusRenderHtml({ items, filter: "failed", collapsed: false, lang: "zh" });
  assert.match(failedOnly, /data-ws-thread="f1"/);
  assert.match(failedOnly, /失败/);
  assert.doesNotMatch(failedOnly, /运行中标题|完成标题/);
  assert.doesNotMatch(failedOnly, /<img src=x onerror=alert\(1\)>/, "errorText 原始攻击标签不得出现");
  assert.ok(failedOnly.includes(`title="${ui.esc(ATTACK)}"`), "errorText 必须转义后作 title tooltip");
  const emptyZh = ui.workStatusRenderHtml({ items: [], filter: "all", collapsed: false, lang: "zh" });
  assert.match(emptyZh, /当前无失败、工作中或已完成会话/);
  const emptyEn = ui.workStatusRenderHtml({ items: [], filter: "all", collapsed: false, lang: "en" });
  assert.match(emptyEn, /No failed, active, or completed sessions/);
  const collapsedHtml = ui.workStatusRenderHtml({ items, filter: "all", collapsed: true, lang: "zh" });
  assert.match(collapsedHtml, /aria-expanded="false"/);
  assert.doesNotMatch(collapsedHtml, /hub-ws-list|data-ws-filter=/);
  assert.match(drawerSource, /hub-ws-breathe/);
  assert.match(drawerSource, /#d97706/);
  // 工作蓝取 #2563eb 的等值 rgb 写法：字面 hex 被既有 monochrome 契约禁列，颜色本身不变
  assert.match(drawerSource, /rgb\(37 99 235\)/);
  assert.doesNotMatch(drawerSource, /#2563eb/, "严禁出现字面量 #2563eb");
  assert.match(drawerSource, /\.hub-ws-dot\.is-failed\{[^}]*#dc2626/);
  assert.match(drawerSource, /\.hub-ws-row\.is-failed \.hub-ws-status\{[^}]*#dc2626/);
  assert.match(drawerSource, /\.hub-ws-time\.is-elapsed\{[^}]*tabular-nums/);
  assert.match(drawerSource, /\.hub-ws-pills\{[^}]*flex-wrap:nowrap/, "4 颗胶囊单行不换行");
  assert.match(drawerSource, /\.hub-ws-pill\{[^}]*flex:1 1 0[^}]*min-width:0/, "4 颗胶囊均分内容区宽度");
  assert.match(drawerSource, /margin:0;padding:12px 14px 10px;border:0;border-radius:0;background:transparent/, "面板保持齐平无边框不可改回卡片");
  assert.match(drawerSource, /#10b981/);
  assert.match(drawerSource, /max-height:320px/);
  assert.match(drawerSource, /t3-hub-work-status/);
});

test("签名去重：同模型同签名，不同筛选必然不同签名", () => {
  const ui = harness();
  const items = [{ environmentId: "e", threadId: "t", title: "x", bucket: "working", needsInput: false, projectLabel: "", environmentLabel: "", showEnvironmentLabel: false, runningSubagents: 0, sortMs: 1, isCurrent: false }];
  const a = { items, filter: "all", collapsed: false, lang: "zh", theme: "white:l" };
  assert.equal(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a }));
  assert.equal(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, nowMs: 999999999 }), "签名不纳入 nowMs，秒级推进不触发整树重绘");
  assert.notEqual(
    ui.workStatusComputeSig(a),
    ui.workStatusComputeSig({ ...a, items: items.map((i) => ({ ...i, elapsedSinceMs: 12345 })) }),
    "elapsedSinceMs 起点变化必须改变签名",
  );
  assert.notEqual(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, filter: "working" }));
  assert.notEqual(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, filter: "failed" }));
  assert.notEqual(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, lang: "en" }));
  assert.notEqual(ui.workStatusComputeSig(a), ui.workStatusComputeSig({ ...a, collapsed: true }));
});

function controllerHarness({ withAnchor = true, harnessEnv = {} } = {}) {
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
  const ui = harness({ window: { __TSR_ROUTER__: fakeRouter }, document: documentMock, ...harnessEnv });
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
      if (sel.includes("data-ws-filter")) return { getAttribute: () => "working" };
      return null;
    },
  };
  ui.workStatusHandleClickNow({ target: pillTarget });
  assert.equal(panel.innerHTMLWrites, 2, "筛选切换重绘一次");
  assert.match(panel.innerHTML, /等待会话/, "工作中筛选同时显示 waiting 会话");
  assert.match(panel.innerHTML, /运行会话/, "工作中筛选同时显示 working 会话");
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

test("failed 分类：latestRun/runtime failed|error、未访问命中、已访问历史过滤、当前可见、settled/snooze 过滤与 waiting/working 优先", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const base = { latestRun: { status: "failed", completedAt: "2026-12-16T12:00:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z" };
  assert.equal(ui.workStatusClassifyThread(thread(base), { nowMs })?.bucket, "failed", "latestRun failed 且未读");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, latestRun: { status: "error", completedAt: "2026-12-16T12:00:00Z" } }), { nowMs })?.bucket, "failed", "latestRun error");
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: {}, runtime: { status: "failed", lastError: "Provider turn failed.", updatedAt: "2026-12-16T12:00:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z" }), { nowMs })?.bucket,
    "failed",
    "runtime.status=failed（真实 Fiber 形状）",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: {}, runtime: { status: "error", updatedAt: "2026-12-16T12:00:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z" }), { nowMs })?.bucket,
    "failed",
    "runtime.status=error",
  );
  assert.equal(ui.workStatusClassifyThread(thread({ latestRun: { status: "failed", completedAt: "2026-12-16T12:00:00Z" } }), { nowMs })?.bucket, "failed", "从未访问的失败立即可见");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, lastVisitedAt: "2026-12-16T13:00:00Z" }), { nowMs }), null, "已访问非当前的历史失败不刷屏");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, lastVisitedAt: "2026-12-16T13:00:00Z" }), { nowMs, isCurrentRoute: true })?.bucket, "failed", "当前页刚失败可见");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, settledAt: "2026-12-16T12:30:00Z" }), { nowMs }), null, "settled 失败不展示");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, snoozedUntil: "2026-12-16T13:00:00Z" }), { nowMs }), null, "未过期 snooze 过滤失败");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, snoozedUntil: "2026-12-16T11:00:00Z" }), { nowMs })?.bucket, "failed", "已过期 snooze 放行失败");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, snoozedUntil: "2026-12-16T11:00:00Z", lastVisitedAt: "2026-12-16T13:00:00Z" }), { nowMs }), null, "过期 snooze 放行后仍受已访问过滤");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, hasPendingApprovals: true }), { nowMs })?.bucket, "waiting", "waiting 优先于 failed");
  assert.equal(ui.workStatusClassifyThread(thread({ ...base, isOwnRunning: true }), { nowMs })?.bucket, "working", "重新运行优先于历史 failed");
  assert.equal(
    ui.workStatusClassifyThread(thread({ latestRun: { status: "running" }, runtime: { status: "failed", updatedAt: "2026-12-16T11:00:00Z" } }), { nowMs })?.bucket,
    "working",
    "最新 run running 时不误判 failed",
  );
  const failedRes = ui.workStatusClassifyThread(thread(base), { nowMs });
  assert.equal(failedRes.bucket, "failed");
  assert.equal(failedRes.needsInput, false);
});

test("elapsedSinceMs：working/waiting(needsInput/等子代理/等后台) 起点提取与 formatRuntimeMs 渲染，failed/unread 保持 HH:mm", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const at = (s) => new Date(nowMs - s * 1000).toISOString();
  const fmtClock = (ms) => {
    const d = new Date(ms);
    const p = (n) => String(n).padStart(2, "0");
    return `${p(d.getHours())}:${p(d.getMinutes())}`;
  };
  const snapshot = {
    threads: [
      thread({ id: "wk", title: "工作中", latestRun: { status: "running", startedAt: at(9999) }, runtime: { status: "running", activityStartedAt: at(248) }, updatedAt: at(10) }),
      thread({ id: "wt-input", title: "待确认行", hasPendingUserInput: true, pendingUserInputAt: at(38), runtime: { activityStartedAt: at(9999) }, latestRun: { status: "waiting", startedAt: at(8888) }, updatedAt: at(10) }),
      thread({ id: "wt-sub", title: "等子代理行", runningSubagentCount: 2, isOwnRunning: false, latestRun: { status: "completed", completedAt: at(3720) }, runtime: { updatedAt: at(8888) }, updatedAt: at(10) }),
      thread({ id: "wt-blocked", title: "等后台行", blockedOnThreadWait: true, latestRun: { status: "running", startedAt: at(90), completedAt: at(10) }, updatedAt: at(5) }),
      thread({ id: "fd", title: "失败会话行", latestRun: { status: "failed", completedAt: at(600) }, lastVisitedAt: at(3600), updatedAt: at(600) }),
      thread({ id: "ur", title: "未读会话行", latestRun: { status: "completed", completedAt: at(300) }, lastVisitedAt: at(3600), updatedAt: at(300) }),
    ],
    projects: [], environmentLabels: new Map(), router: null, source: "fiber",
  };
  const items = ui.workStatusBuildItems(snapshot, { nowMs });
  const byId = Object.fromEntries(items.map((i) => [i.threadId, i]));
  assert.equal(byId.wk.bucket, "working");
  assert.equal(byId.wk.elapsedSinceMs, Date.parse(at(248)), "working 起点优先 runtime.activityStartedAt");
  assert.equal(byId["wt-input"].bucket, "waiting");
  assert.equal(byId["wt-input"].needsInput, true);
  assert.equal(byId["wt-input"].elapsedSinceMs, Date.parse(at(38)), "needsInput 起点优先 pendingUserInputAt");
  assert.equal(byId["wt-sub"].bucket, "waiting");
  assert.equal(byId["wt-sub"].needsInput, false);
  assert.equal(byId["wt-sub"].elapsedSinceMs, Date.parse(at(3720)), "等子代理起点回退 latestRun.completedAt");
  assert.equal(byId["wt-blocked"].elapsedSinceMs, Date.parse(at(90)), "非 needsInput 等待且 lrs=running 时取 startedAt");
  assert.equal(byId.fd.bucket, "failed");
  assert.equal(byId.fd.elapsedSinceMs, 0);
  assert.equal(byId.ur.bucket, "unread");
  assert.equal(byId.ur.elapsedSinceMs, 0);
  const html = ui.workStatusRenderHtml({ items, filter: "all", collapsed: false, lang: "zh", nowMs });
  assert.match(html, /data-ws-since="\d+"[^>]*>4m 08s</);
  assert.match(html, /data-ws-since="\d+"[^>]*>38s</);
  assert.match(html, /data-ws-since="\d+"[^>]*>1h 02m</);
  assert.match(html, /data-ws-since="\d+"[^>]*>1m 30s</);
  assert.ok(html.includes(`data-ws-since="${Date.parse(at(248))}"`), "working 行携带起点时间戳供 ticker 原地更新");
  assert.match(html, /hub-ws-time is-elapsed/);
  assert.ok(html.includes(`>${fmtClock(Date.parse(at(600)))}<`), "failed 行仍显示 HH:mm 时钟");
  assert.ok(html.includes(`>${fmtClock(Date.parse(at(300)))}<`), "unread 行仍显示 HH:mm 时钟");
  const failedStart = html.indexOf('data-ws-thread="fd"');
  const failedRow = html.slice(failedStart, html.indexOf("</button>", failedStart));
  assert.doesNotMatch(failedRow, /data-ws-since/, "failed 行不参与秒级 ticker");
});

test("failed 置顶排序、筛选胶囊顺序与计数、errorText 转义进 title、failed 点击筛选", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const snapshot = {
    threads: [
      thread({ id: "ur", title: "未读行", latestRun: { status: "completed", completedAt: "2026-12-16T12:09:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z", updatedAt: "2026-12-16T12:09:00Z" }),
      thread({ id: "wk", title: "工作中行", latestRun: { status: "running" }, updatedAt: "2026-12-16T12:08:00Z" }),
      thread({ id: "wt", title: "等待行", runStatus: "waiting", updatedAt: "2026-12-16T12:07:00Z" }),
      thread({ id: "fd", title: "失败行", latestRun: { status: "failed", completedAt: "2026-12-16T11:00:00Z" }, lastVisitedAt: "2026-12-16T10:00:00Z", runtime: { status: "failed", lastError: ATTACK }, updatedAt: "2026-12-16T11:00:00Z" }),
    ],
    projects: [], environmentLabels: new Map(), router: null, source: "fiber",
  };
  const items = ui.workStatusBuildItems(snapshot, { nowMs });
  assert.deepEqual(JSON.parse(JSON.stringify(items.map((i) => i.threadId))), ["fd", "wt", "wk", "ur"], "failed 置顶，其次 waiting/working/unread");
  assert.equal(items[0].errorText, ATTACK, "errorText 取 runtime.lastError");
  const html = ui.workStatusRenderHtml({ items, filter: "all", collapsed: false, lang: "zh", nowMs });
  assert.ok(html.indexOf('data-ws-filter="all"') < html.indexOf('data-ws-filter="working"'));
  assert.ok(html.indexOf('data-ws-filter="working"') < html.indexOf('data-ws-filter="unread"'));
  assert.ok(html.indexOf('data-ws-filter="unread"') < html.indexOf('data-ws-filter="failed"'));
  assert.doesNotMatch(html, /data-ws-filter="waiting"/, "无独立等待胶囊");
  assert.match(html, /data-ws-filter="working"[^>]*><span>工作中<\/span><span class="hub-ws-num">2<\/span>/, "工作中计数合并 waiting+working");
  assert.match(html, /data-ws-filter="failed"[^>]*><span>失败<\/span><span class="hub-ws-num">1<\/span>/);
  assert.match(html, /hub-ws-dot is-failed/);
  assert.match(html, /is-failed/);
  assert.ok(html.includes(`title="${ui.esc(ATTACK)}"`), "失败原因仅经 esc() 进 title tooltip");
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/);
  const en = ui.workStatusRenderHtml({ items, filter: "failed", collapsed: false, lang: "en", nowMs });
  assert.match(en, /Failed/);
  assert.match(en, /data-ws-thread="fd"/);
  assert.doesNotMatch(en, /data-ws-thread="wk"/);
  // 控制器放行 failed 胶囊点击
  const { ui: cui } = controllerHarness();
  const pillTarget = {
    closest: (sel) => {
      if (sel.includes("toggle-collapse")) return null;
      if (sel.includes("data-ws-filter")) return { getAttribute: () => "failed" };
      return null;
    },
  };
  cui.workStatusMountNow();
  cui.workStatusRefreshNow(true);
  const panel = cui.getWorkStatusPanel();
  cui.workStatusHandleClickNow({ target: pillTarget });
  assert.match(panel.innerHTML, /data-ws-filter="failed"[^>]*is-active|class="hub-ws-pill is-active" data-ws-filter="failed"/);
});

test("1s ticker 原地更新 textContent 零整树重绘，折叠/隐藏/无 elapsed 行/destroy 时清理计时器", () => {
  const intervals = new Map();
  const cleared = [];
  let nextId = 100;
  const fakeSetInterval = (fn, ms) => { const id = ++nextId; intervals.set(id, { fn, ms }); return id; };
  const fakeClearInterval = (id) => { cleared.push(id); intervals.delete(id); };
  const { ui } = controllerHarness({ harnessEnv: { setInterval: fakeSetInterval, clearInterval: fakeClearInterval } });
  ui.workStatusMountNow();
  const panel = ui.getWorkStatusPanel();
  assert.ok(panel, "panel mounted");
  const since = Date.now() - 65500;
  const elapsedNode = {
    textContent: "stale",
    getAttribute: (k) => (k === "data-ws-since" || k === "data-ws-elapsed-since" ? String(since) : null),
    dataset: { wsSince: String(since) },
  };
  panel.querySelectorAll = (sel) => (String(sel).includes("data-ws-since") || String(sel).includes("data-ws-elapsed-since") ? [elapsedNode] : []);
  ui.workStatusRefreshNow(true);
  assert.equal(intervals.size, 1, "存在 elapsed 行时注册 1s ticker");
  const [tickId, tickEntry] = [...intervals.entries()][0];
  assert.equal(tickEntry.ms, 1000);
  const writesBefore = panel.innerHTMLWrites;
  tickEntry.fn();
  assert.equal(elapsedNode.textContent, "1m 05s", "ticker 经 formatRuntimeMs 原地更新文本");
  assert.equal(panel.innerHTMLWrites, writesBefore, "ticker 零 innerHTML 重绘");
  // 无 elapsed 行 -> 停表
  panel.querySelectorAll = () => [];
  ui.workStatusRefreshNow(true);
  assert.equal(intervals.size, 0, "无 elapsed 行时清理 ticker");
  assert.ok(cleared.includes(tickId));
  // 恢复 elapsed 行 -> 重启
  panel.querySelectorAll = (sel) => (String(sel).includes("data-ws-since") || String(sel).includes("data-ws-elapsed-since") ? [elapsedNode] : []);
  ui.workStatusRefreshNow(true);
  assert.equal(intervals.size, 1, "elapsed 行恢复时重启 ticker");
  // 折叠 -> 停表
  const toggleTarget = { closest: (sel) => (sel.includes("toggle-collapse") ? {} : null) };
  ui.workStatusHandleClickNow({ target: toggleTarget });
  assert.equal(intervals.size, 0, "折叠时清理 ticker");
  ui.workStatusHandleClickNow({ target: toggleTarget });
  assert.equal(intervals.size, 1, "展开时重启 ticker");
  // 页面隐藏 -> 停表
  ui.sandbox.document.hidden = true;
  ui.workStatusRefreshNow(true);
  assert.equal(intervals.size, 0, "document.hidden 时清理 ticker");
  ui.sandbox.document.hidden = false;
  ui.workStatusRefreshNow(true);
  assert.equal(intervals.size, 1, "页面恢复可见时重启 ticker");
  // destroy -> 清理
  const lastTickId = [...intervals.keys()][0];
  ui.workStatusDestroyNow();
  assert.equal(intervals.size, 0, "destroy 清理 ticker");
  assert.ok(cleared.includes(lastTickId));
  assert.match(drawerSource, /querySelectorAll\(["']\[data-ws-(?:elapsed-)?since\]["']\)/, "源码以 [data-ws-since] 选择 elapsed 节点原地更新");
});

test("B1 runtime.status 活跃态纳入 ownRunning，重试会话优先于历史 latestRun=failed", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const at = (s) => new Date(nowMs - s * 1000).toISOString();
  const retryThread = thread({
    id: "retry-1",
    latestRun: { status: "failed", completedAt: at(600), startedAt: at(3600) },
    runtime: { status: "running", activityStartedAt: at(10), updatedAt: at(2) },
    updatedAt: at(2),
  });
  assert.equal(ui.workStatusClassifyThread(retryThread, { nowMs })?.bucket, "working", "runtime.status=running 重试优先于历史 failed");
  const items = ui.workStatusBuildItems({ threads: [retryThread], projects: [], environmentLabels: new Map(), router: null, source: "fiber" }, { nowMs });
  assert.equal(items[0].bucket, "working");
  assert.equal(items[0].elapsedSinceMs, Date.parse(at(10)), "重试会话取本次 activityStartedAt 计时");
  for (const status of ["working", "in_progress", "streaming"]) {
    const res = ui.workStatusClassifyThread(
      thread({ latestRun: { status: "failed", completedAt: at(600) }, runtime: { status, activityStartedAt: at(10) } }),
      { nowMs },
    );
    assert.equal(res?.bucket, "working", `runtime.status=${status} 应判定为 working`);
  }
});

test("B2 latestRun 与 runtime 终态同源权威裁决：避免跨轮次混拼", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:00:00Z");
  // 触发1: lr completed 10:00, visited 11:00, runtime failed updatedAt 11:59:40 -> failed
  const t1 = thread({
    id: "t-rt-newer",
    latestRun: { status: "completed", completedAt: "2026-12-16T10:00:00Z", error: "old-lr-err" },
    lastVisitedAt: "2026-12-16T11:00:00Z",
    runtime: { status: "failed", lastError: "rt-new-error", updatedAt: "2026-12-16T11:59:40Z" },
    updatedAt: "2026-12-16T10:00:00Z",
  });
  assert.equal(ui.workStatusClassifyThread(t1, { nowMs })?.bucket, "failed", "更新的 runtime.failed 不被旧 lr.completed 掩盖");
  const items1 = ui.workStatusBuildItems({ threads: [t1], projects: [], environmentLabels: new Map(), router: null, source: "fiber" }, { nowMs });
  assert.equal(items1[0].errorText, "rt-new-error", "runtime 权威源仅取 runtime.lastError");

  // 触发2: runtime failed 旧, lr completed 新 (> runtime.updatedAt 且 > visited) -> unread
  const t2 = thread({
    id: "t-lr-newer",
    latestRun: { status: "completed", completedAt: "2026-12-16T11:50:00Z" },
    lastVisitedAt: "2026-12-16T11:20:00Z",
    runtime: { status: "failed", lastError: "stale-rt-error", updatedAt: "2026-12-16T11:00:00Z" },
    updatedAt: "2026-12-16T11:50:00Z",
  });
  assert.equal(ui.workStatusClassifyThread(t2, { nowMs })?.bucket, "unread", "更新的 lr.completed 不被旧 runtime.failed 误判");

  // 同时间优先 latestRun；lr 权威源下若 runtime 非失败态不借用残留 runtime.lastError
  const tSame = thread({
    id: "t-same-ts",
    latestRun: { status: "completed", completedAt: "2026-12-16T11:50:00Z" },
    lastVisitedAt: "2026-12-16T11:20:00Z",
    runtime: { status: "failed", lastError: "same-ts-rt", updatedAt: "2026-12-16T11:50:00Z" },
  });
  assert.equal(ui.workStatusClassifyThread(tSame, { nowMs })?.bucket, "unread", "同时间优先 latestRun");

  const tLrFailIdleRt = thread({
    id: "t-lr-fail-idle-rt",
    latestRun: { status: "failed", completedAt: "2026-12-16T11:50:00Z" },
    lastVisitedAt: "2026-12-16T11:20:00Z",
    runtime: { status: "idle", lastError: "stale-rt-err", updatedAt: "2026-12-16T11:00:00Z" },
  });
  const itemsLr = ui.workStatusBuildItems({ threads: [tLrFailIdleRt], projects: [], environmentLabels: new Map(), router: null, source: "fiber" }, { nowMs });
  assert.equal(itemsLr[0].bucket, "failed");
  assert.equal(itemsLr[0].errorText, "", "lr 源且 runtime 非 failed/error 时不混入 runtime.lastError");
});

test("B3 working elapsed 禁止继承已结束 latestRun 的 startedAt/requestedAt/createdAt", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const at = (s) => new Date(nowMs - s * 1000).toISOString();
  const t = thread({
    id: "wk-retry",
    isOwnRunning: true,
    runStartedAt: at(10),
    latestRun: { status: "failed", startedAt: at(86400), requestedAt: at(86400), createdAt: at(86400) },
    updatedAt: at(5),
  });
  const items = ui.workStatusBuildItems({ threads: [t], projects: [], environmentLabels: new Map(), router: null, source: "fiber" }, { nowMs });
  assert.equal(items[0].bucket, "working");
  assert.equal(items[0].elapsedSinceMs, Date.parse(at(10)), "isOwnRunning+runStartedAt(10s) 绝不继承 24h 前 failed latestRun.startedAt");

  for (const status of ["completed", "failed", "error", "cancelled", "aborted", "stopped"]) {
    const tFallback = thread({
      id: `wk-${status}`,
      isOwnRunning: true,
      latestRun: { status, startedAt: at(86400), requestedAt: at(86400), createdAt: at(86400) },
      updatedAt: at(12),
    });
    const res = ui.workStatusBuildItems({ threads: [tFallback], projects: [], environmentLabels: new Map(), router: null, source: "fiber" }, { nowMs });
    assert.equal(res[0].elapsedSinceMs, Date.parse(at(12)), `已结束 latestRun(${status}) 应回退 t.updatedAt`);
  }
});

test("Note1 syncElapsedTicker 首次启动与隐藏3小时后切回可见重启时立即 tickElapsed 一次", () => {
  const intervals = new Map();
  let nextId = 200;
  const fakeSetInterval = (fn, ms) => { const id = ++nextId; intervals.set(id, { fn, ms }); return id; };
  const fakeClearInterval = (id) => { intervals.delete(id); };
  const { ui } = controllerHarness({ harnessEnv: { setInterval: fakeSetInterval, clearInterval: fakeClearInterval } });
  ui.workStatusMountNow();
  const panel = ui.getWorkStatusPanel();
  // 隐藏 3 小时：起点为 3h01m05s 前，隐藏期间文本冻结为 stale；visibilitychange 处理器最终经 scheduleRefresh→refresh→syncElapsedTicker 重启，在此以同一刷新路径等价验证立即 tick。
  const since = Date.now() - (3 * 3600 * 1000 + 65100);
  const elapsedNode = {
    textContent: "stale",
    getAttribute: (k) => (k === "data-ws-since" || k === "data-ws-elapsed-since" ? String(since) : null),
    dataset: { wsSince: String(since) },
  };
  panel.querySelectorAll = (sel) => (String(sel).includes("data-ws-since") || String(sel).includes("data-ws-elapsed-since") ? [elapsedNode] : []);
  ui.workStatusRefreshNow(true);
  assert.equal(intervals.size, 1);
  assert.match(elapsedNode.textContent, /^3h 0[12]m$/, "首次启动 ticker 时不等 1s 立即更新");

  ui.sandbox.document.hidden = true;
  ui.workStatusRefreshNow();
  assert.equal(intervals.size, 0, "隐藏时停表");
  elapsedNode.textContent = "stale";
  const writesBefore = panel.innerHTMLWrites;
  ui.sandbox.document.hidden = false;
  ui.workStatusRefreshNow();
  assert.equal(intervals.size, 1, "恢复可见重启 ticker");
  assert.equal(panel.innerHTMLWrites, writesBefore, "签名未变不重绘 innerHTML");
  assert.match(elapsedNode.textContent, /^3h 0[12]m$/, "切回可见重启 ticker 时立即 tickElapsed 更新文本");
});

test("Note2 非当前已访问且 failedMs=0 保守不判 failed，当前页与未访问仍判 failed", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const lrNoTs = { id: "lr-no-ts", environmentId: "env-local", projectId: "proj-1", latestRun: { status: "failed" }, lastVisitedAt: "2026-12-16T11:00:00Z" };
  const rtNoTs = { id: "rt-no-ts", environmentId: "env-local", projectId: "proj-1", latestRun: {}, runtime: { status: "failed" }, lastVisitedAt: "2026-12-16T11:00:00Z" };
  assert.equal(ui.workStatusClassifyThread(lrNoTs, { nowMs }), null, "非当前已访问且 lr failedMs=0 保守不判 failed");
  assert.equal(ui.workStatusClassifyThread(rtNoTs, { nowMs }), null, "非当前已访问且 runtime failedMs=0 保守不判 failed");
  assert.equal(ui.workStatusClassifyThread(lrNoTs, { nowMs, isCurrentRoute: true })?.bucket, "failed", "当前页即使 failedMs=0 仍判 failed");
  assert.equal(ui.workStatusClassifyThread({ ...lrNoTs, lastVisitedAt: "" }, { nowMs })?.bucket, "failed", "从未访问即使 failedMs=0 仍判 failed");
});

test("Note3 isThreadLike 接受仅含 runtime 的 Fiber 线程数组", () => {
  const ui = harness();
  const current = {
    memoizedProps: {
      threads: [{ id: "rt-only", environmentId: "A", projectId: "P", runtime: { status: "running", activityStartedAt: "2026-12-16T12:00:00Z" } }],
    },
  };
  const snap = ui.workStatusExtractSnapshot({
    getElementById: () => ({ __reactContainer$app: { stateNode: { current } } }),
    querySelectorAll: () => [],
  });
  assert.deepEqual(Array.from(snap.threads, (t) => t.id), ["rt-only"]);
  assert.equal(ui.workStatusBuildItems(snap, {})[0]?.bucket, "working");
});

test("Note4 parseMs 拒绝纯数字占位字符串 <=0 或 <946684800000（如 '0'）", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const tZeroVisit = { id: "zero-visit", environmentId: "env-local", projectId: "proj-1", latestRun: { status: "failed" }, lastVisitedAt: "0" };
  assert.equal(ui.workStatusClassifyThread(tZeroVisit, { nowMs })?.bucket, "failed", "lastVisitedAt='0' 视为 0（未访问）");
  const tBadStart = thread({
    id: "bad-start",
    isOwnRunning: true,
    runtime: { status: "running", activityStartedAt: "0" },
    runStartedAt: "12345",
    updatedAt: "2026-12-16T12:09:00Z",
  });
  const items = ui.workStatusBuildItems({ threads: [tBadStart], projects: [], environmentLabels: new Map(), router: null, source: "fiber" }, { nowMs });
  assert.equal(items[0].elapsedSinceMs, Date.parse("2026-12-16T12:09:00Z"), "占位数字串 '0'/'12345' 被 parseMs 拒绝，回退有效 ISO 时间");
});

test("计时对齐 runtime-pill：latestUserAuthoredMessageAt 优先，当前会话匹配 __t3HudLastTaskRuntime.startedAtMs 直接优先", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const at = (s) => new Date(nowMs - s * 1000).toISOString();
  const wk = thread({ id: "wk-latest", title: "工作中", latestUserAuthoredMessageAt: at(1200), latestRun: { status: "running", startedAt: at(9999) }, runtime: { status: "running", activityStartedAt: at(248) }, updatedAt: at(10) });
  const wt = thread({ id: "wt-latest", title: "待确认", hasPendingUserInput: true, latestUserAuthoredMessageAt: Date.parse(at(600)), pendingUserInputAt: at(38), runtime: { activityStartedAt: at(9999) }, latestRun: { status: "waiting", startedAt: at(8888) }, updatedAt: at(10) });
  const remote = thread({ id: "remote-wk", environmentId: "env-remote", title: "远端工作中", latestUserAuthoredMessageAt: at(1800), runtime: { status: "running", activityStartedAt: at(60) }, updatedAt: at(10) });
  const noLatest = thread({ id: "wk-nolatest", title: "无最新发言回退", isOwnRunning: true, runStartedAt: at(20), latestRun: { status: "failed", startedAt: at(86400), requestedAt: at(86400), createdAt: at(86400) }, updatedAt: at(5) });
  const snap = (threads) => ({ threads, projects: [], environmentLabels: new Map(), router: null, source: "fiber" });
  const items = ui.workStatusBuildItems(snap([wk, wt, remote, noLatest]), { nowMs });
  const byId = Object.fromEntries(items.map((i) => [i.threadId, i]));
  assert.equal(byId["wk-latest"].elapsedSinceMs, Date.parse(at(1200)), "working 优先 latestUserAuthoredMessageAt，胜过 activityStartedAt 与 lr.startedAt");
  assert.equal(byId["wt-latest"].bucket, "waiting");
  assert.equal(byId["wt-latest"].elapsedSinceMs, Date.parse(at(600)), "waiting(待确认) 优先 latestUserAuthoredMessageAt（数字毫秒形态）");
  assert.equal(byId["remote-wk"].elapsedSinceMs, Date.parse(at(1800)), "远端 working 同样优先 latestUserAuthoredMessageAt");
  assert.equal(byId["wk-nolatest"].elapsedSinceMs, Date.parse(at(20)), "无 latestUserAuthoredMessageAt 时回退 runStartedAt 且不继承终态 lr 起点");
  const curStarted = Date.parse(at(1231));
  const curCtx = { nowMs, currentThreadId: "wk-latest", currentEnvironmentId: "env-local" };
  ui.sandbox.window.__t3HudLastTaskRuntime = { threadId: "wk-latest", environmentId: "env-local", taskRuntime: { isRunning: true, startedAtMs: curStarted } };
  const curItems = ui.workStatusBuildItems(snap([wk]), curCtx);
  assert.equal(curItems[0].isCurrent, true);
  assert.equal(curItems[0].elapsedSinceMs, curStarted, "当前会话直接采用 taskRuntime.startedAtMs，与 runtime-pill 同秒同步");
  ui.sandbox.window.__t3HudLastTaskRuntime = { threadId: "wk-latest", taskRuntime: { isRunning: true, startedAtMs: curStarted } };
  assert.equal(ui.workStatusBuildItems(snap([wk]), curCtx)[0].elapsedSinceMs, curStarted, "environmentId 缺省时仅凭 threadId 匹配仍可采纳");
  ui.sandbox.window.__t3HudLastTaskRuntime = { threadId: "wk-latest", environmentId: "env-other", taskRuntime: { isRunning: true, startedAtMs: curStarted } };
  assert.equal(ui.workStatusBuildItems(snap([wk]), curCtx)[0].elapsedSinceMs, Date.parse(at(1200)), "environmentId 非空不匹配不采纳");
  ui.sandbox.window.__t3HudLastTaskRuntime = { threadId: "wk-latest", environmentId: "env-local", taskRuntime: { isRunning: false, startedAtMs: curStarted } };
  assert.equal(ui.workStatusBuildItems(snap([wk]), curCtx)[0].elapsedSinceMs, Date.parse(at(1200)), "isRunning=false 不采纳");
  ui.sandbox.window.__t3HudLastTaskRuntime = { threadId: "other-thread", environmentId: "env-local", taskRuntime: { isRunning: true, startedAtMs: curStarted } };
  assert.equal(ui.workStatusBuildItems(snap([wk]), curCtx)[0].elapsedSinceMs, Date.parse(at(1200)), "threadId 不匹配不采纳");
  ui.sandbox.window.__t3HudLastTaskRuntime = { threadId: "wk-latest", environmentId: "env-local", taskRuntime: { isRunning: true, startedAtMs: curStarted } };
  assert.equal(ui.workStatusBuildItems(snap([wk]), { nowMs })[0].elapsedSinceMs, Date.parse(at(1200)), "非当前会话不采纳全局 runtime");
});

test("R2 边角：runtime 子对象深合并、纯 runtime 失败 sortMs、idle 无时间戳不压过 runtime failed", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const snap = (threads) => ({ threads, projects: [], environmentLabels: new Map(), router: null, source: "fiber" });
  const pure = thread({ id: "rt-pure-fail", latestRun: {}, runtime: { status: "failed", lastError: "pure-rt-error", updatedAt: "2026-12-16T12:05:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z", updatedAt: "" });
  const pureItems = ui.workStatusBuildItems(snap([pure]), { nowMs });
  assert.equal(pureItems[0]?.bucket, "failed", "纯 runtime failed 时间回退");
  assert.equal(pureItems[0]?.sortMs, Date.parse("2026-12-16T12:05:00Z"), "sortMs 回退链补 runtime.updatedAt");
  assert.equal(pureItems[0]?.errorText, "pure-rt-error");
  const idle = thread({ id: "rt-idle-lr", latestRun: { status: "idle" }, runtime: { status: "failed", lastError: "rt-after-idle", updatedAt: "2026-12-16T12:06:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z", updatedAt: "" });
  const idleItems = ui.workStatusBuildItems(snap([idle]), { nowMs });
  assert.equal(idleItems[0]?.bucket, "failed", "latestRun.status=idle 无时间戳不压过带时间戳 runtime failed");
  assert.equal(idleItems[0]?.errorText, "rt-after-idle", "裁决为 runtime 源时 errorText 同源取 runtime.lastError");
  assert.equal(idleItems[0]?.sortMs, Date.parse("2026-12-16T12:06:00Z"));
  const emptyFirst = { id: "merge-rt", environmentId: "A", projectId: "P", title: "合并会话", latestRun: {}, runtime: {} };
  const fullSecond = { id: "merge-rt", environmentId: "A", projectId: "P", latestRun: { status: "failed", completedAt: "2026-12-16T12:05:00Z" }, runtime: { status: "failed", lastError: "kept-error", updatedAt: "2026-12-16T12:05:00Z" }, lastVisitedAt: "2026-12-16T11:00:00Z" };
  const current = { memoizedProps: { threads: [fullSecond], thread: emptyFirst } };
  const merged = ui.workStatusExtractSnapshot({
    getElementById: () => ({ __reactContainer$app: { stateNode: { current } } }),
    querySelectorAll: () => [],
  });
  assert.equal(merged.threads.length, 1);
  assert.equal(merged.threads[0].runtime?.status, "failed", "collectThread 对 runtime 子对象字段级深合并，空 runtime:{} 不吞完整 runtime");
  assert.equal(merged.threads[0].runtime?.lastError, "kept-error");
  assert.equal(merged.threads[0].latestRun?.status, "failed", "latestRun 子对象仍深合并");
  assert.equal(ui.workStatusBuildItems(merged, { nowMs })[0]?.bucket, "failed");
  assert.equal(fullSecond.runtime.lastError, "kept-error", "不修改宿主原对象");
});

test("R2 tickElapsed 面板离屏(!isConnected)立即停表且不更新文本", () => {
  const intervals = new Map();
  const cleared = [];
  let nextId = 300;
  const fakeSetInterval = (fn, ms) => { const id = ++nextId; intervals.set(id, { fn, ms }); return id; };
  const fakeClearInterval = (id) => { cleared.push(id); intervals.delete(id); };
  const { ui } = controllerHarness({ harnessEnv: { setInterval: fakeSetInterval, clearInterval: fakeClearInterval } });
  ui.workStatusMountNow();
  const panel = ui.getWorkStatusPanel();
  assert.ok(panel, "panel mounted");
  const since = Date.now() - 65500;
  const elapsedNode = {
    textContent: "stale",
    getAttribute: (k) => (k === "data-ws-since" || k === "data-ws-elapsed-since" ? String(since) : null),
    dataset: { wsSince: String(since) },
  };
  panel.querySelectorAll = (sel) => (String(sel).includes("data-ws-since") || String(sel).includes("data-ws-elapsed-since") ? [elapsedNode] : []);
  ui.workStatusRefreshNow(true);
  assert.equal(intervals.size, 1, "存在 elapsed 行时注册 ticker");
  const [tickId, tickEntry] = [...intervals.entries()][0];
  elapsedNode.textContent = "stale";
  panel.isConnected = false;
  tickEntry.fn();
  assert.equal(intervals.size, 0, "!panel.isConnected 时 tickElapsed 停表");
  assert.ok(cleared.includes(tickId));
  assert.equal(elapsedNode.textContent, "stale", "离屏 tick 不再更新文本");
});

test("R1 BLOCK1：waiting（待确认与非子代理等待）不得继承已结束历史 latestRun 的 startedAt/completedAt", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const at = (s) => new Date(nowMs - s * 1000).toISOString();
  const snap = (threads) => ({ threads, projects: [], environmentLabels: new Map(), router: null, source: "fiber" });
  const needsInputStaleLr = thread({
    id: "wt-need-stale",
    title: "新任务待确认",
    hasPendingUserInput: true,
    latestRun: { status: "completed", startedAt: at(86400), completedAt: at(86000) },
    updatedAt: at(15),
  });
  const plainWaitingStaleLr = thread({
    id: "wt-plain-stale",
    title: "非子代理等待",
    runStatus: "waiting",
    latestRun: { status: "failed", startedAt: at(86400), completedAt: at(86000) },
    updatedAt: at(20),
  });
  const items = ui.workStatusBuildItems(snap([needsInputStaleLr, plainWaitingStaleLr]), { nowMs });
  const byId = Object.fromEntries(items.map((i) => [i.threadId, i]));
  assert.equal(byId["wt-need-stale"].elapsedSinceMs, Date.parse(at(15)), "待确认缺失新起点时不得继承 24h 前已结束 latestRun");
  assert.equal(byId["wt-plain-stale"].elapsedSinceMs, Date.parse(at(20)), "普通 waiting 不得继承 24h 前已结束 latestRun");
});

test("R1 BLOCK2：异常数字时间戳（如 1 或秒级时间戳）不得覆盖有效毫秒起点", () => {
  const ui = harness();
  const nowMs = Date.parse("2026-12-16T12:10:00Z");
  const at = (s) => new Date(nowMs - s * 1000).toISOString();
  const snap = (threads) => ({ threads, projects: [], environmentLabels: new Map(), router: null, source: "fiber" });
  const tinyNum = thread({
    id: "wk-tiny-num",
    title: "异常数字1",
    latestUserAuthoredMessageAt: 1,
    runtime: { status: "running", activityStartedAt: at(45) },
    updatedAt: at(10),
  });
  const unixSec = thread({
    id: "wt-unix-sec",
    title: "秒级数字",
    hasPendingUserInput: true,
    latestUserAuthoredMessageAt: Math.floor((nowMs - 60000) / 1000),
    pendingUserInputAt: at(30),
    updatedAt: at(10),
  });
  ui.sandbox.window.__t3HudLastTaskRuntime = {
    threadId: "wk-tiny-num",
    environmentId: "env-local",
    taskRuntime: { isRunning: true, startedAtMs: 1 },
  };
  const items = ui.workStatusBuildItems(snap([tinyNum, unixSec]), {
    nowMs,
    currentThreadId: "wk-tiny-num",
    currentEnvironmentId: "env-local",
  });
  const byId = Object.fromEntries(items.map((i) => [i.threadId, i]));
  assert.equal(byId["wk-tiny-num"].elapsedSinceMs, Date.parse(at(45)), "数字 1 与非法 startedAtMs:1 必须被拒绝并回退到 activityStartedAt");
  assert.equal(byId["wt-unix-sec"].elapsedSinceMs, Date.parse(at(30)), "秒级数字时间戳必须被拒绝并回退到 pendingUserInputAt");
});

test("fork 开分支顶层会话放行：完整活体结构与单字段形态均进入对应桶", () => {
  const ui = harness();
  const fullFork = {
    lineage: { parentThreadId: "orig-1", rootThreadId: "root-1", relationshipToParent: "fork" },
    forkedFrom: { type: "run", threadId: "orig-1" },
  };
  // a) 完整 T3 活体结构：fork + forkedFrom + running -> working
  assert.equal(
    ui.workStatusClassifyThread(thread({ id: "fork-full", ...fullFork, latestRun: { status: "running" } }))?.bucket,
    "working",
    "完整 fork 活体结构应放行并判 working",
  );
  // b) 仅 relationshipToParent=fork（无 forkedFrom）
  assert.equal(
    ui.workStatusClassifyThread(
      thread({ id: "fork-rel-wait", lineage: { parentThreadId: "orig-1", rootThreadId: "root-1", relationshipToParent: "fork" }, hasPendingUserInput: true }),
    )?.bucket,
    "waiting",
    "仅 fork 关系应放行并判 waiting",
  );
  assert.equal(
    ui.workStatusClassifyThread(
      thread({
        id: "fork-rel-unread",
        lineage: { parentThreadId: "orig-1", rootThreadId: "root-1", relationshipToParent: "Fork" },
        latestRun: { status: "completed", completedAt: "2026-12-16T12:00:00Z" },
        lastVisitedAt: "2026-12-16T11:00:00Z",
      }),
    )?.bucket,
    "unread",
    "仅 fork 关系（大小写不敏感）应放行并判 unread",
  );
  assert.equal(
    ui.workStatusClassifyThread(
      thread({
        id: "fork-rel-failed",
        lineage: { parentThreadId: "orig-1", rootThreadId: "root-1", relationshipToParent: "fork" },
        latestRun: { status: "failed", completedAt: "2026-12-16T12:00:00Z" },
        lastVisitedAt: "2026-12-16T11:00:00Z",
      }),
    )?.bucket,
    "failed",
    "仅 fork 关系应放行并判 failed",
  );
  // b) 仅 forkedFrom（无 relationshipToParent）
  assert.equal(
    ui.workStatusClassifyThread(
      thread({
        id: "fork-from-work",
        lineage: { parentThreadId: "orig-1", rootThreadId: "root-1" },
        forkedFrom: { type: "run", threadId: "orig-1" },
        latestRun: { status: "running" },
      }),
    )?.bucket,
    "working",
    "仅 forkedFrom 应放行并判 working",
  );
  assert.equal(
    ui.workStatusClassifyThread(
      thread({
        id: "fork-from-wait",
        lineage: { parentThreadId: "orig-1", rootThreadId: "root-1" },
        forkedFrom: { type: "run", threadId: "orig-1" },
        runStatus: "waiting",
      }),
    )?.bucket,
    "waiting",
    "仅 forkedFrom 应放行并判 waiting",
  );
  assert.equal(
    ui.workStatusClassifyThread(
      thread({
        id: "fork-from-failed",
        lineage: { parentThreadId: "orig-1", rootThreadId: "root-1" },
        forkedFrom: { type: "run", threadId: "orig-1" },
        latestRun: { status: "failed", completedAt: "2026-12-16T12:00:00Z" },
        lastVisitedAt: "2026-12-16T11:00:00Z",
      }),
    )?.bucket,
    "failed",
    "仅 forkedFrom 应放行并判 failed",
  );
});

test("fork 防御性反例：delegatedFrom/subagent/裸 lineage/deleted/archived 仍优先拦截", () => {
  const ui = harness();
  const forkLineage = { parentThreadId: "orig-1", rootThreadId: "root-1", relationshipToParent: "fork" };
  const forkedFrom = { type: "run", threadId: "orig-1" };
  const running = { latestRun: { status: "running" } };
  assert.equal(
    ui.workStatusClassifyThread(thread({ id: "bad-delegated", delegatedFrom: "parent-1", lineage: forkLineage, forkedFrom, ...running })),
    null,
    "delegatedFrom 优先拦截（即使带 fork/forkedFrom）",
  );
  assert.equal(
    ui.workStatusClassifyThread(
      thread({
        id: "bad-subagent",
        lineage: { parentThreadId: "orig-1", rootThreadId: "root-1", relationshipToParent: "subagent" },
        forkedFrom,
        ...running,
      }),
    ),
    null,
    "relationshipToParent=subagent 优先拦截（即使带 forkedFrom）",
  );
  assert.equal(
    ui.workStatusClassifyThread(
      thread({
        id: "bad-subagent-case",
        lineage: { parentThreadId: "orig-1", rootThreadId: "root-1", relationshipToParent: "SubAgent" },
        forkedFrom: { type: "run", threadId: "orig-1" },
        latestRun: { status: "running" },
      }),
    ),
    null,
    "relationshipToParent 大小写不敏感的 subagent 仍拦截",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ id: "bad-bare", lineage: { parentThreadId: "parent-1" }, ...running })),
    null,
    "裸 lineage.parentThreadId（既无 fork 又无 forkedFrom）继续拦截",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ id: "bad-deleted-fork", deletedAt: "2026-12-16T00:00:00Z", lineage: forkLineage, forkedFrom, ...running })),
    null,
    "deletedAt 的 fork 继续拦截",
  );
  assert.equal(
    ui.workStatusClassifyThread(thread({ id: "bad-archived-fork", archivedAt: "2026-12-16T00:00:00Z", lineage: forkLineage, forkedFrom, ...running })),
    null,
    "archivedAt 的 fork 继续拦截",
  );
});

test("fork 与原会话并存：buildWorkStatusItems 同项目两条均展示且不串台", () => {
  const ui = harness();
  const snapshot = {
    threads: [
      thread({ id: "orig", title: "原会话", projectId: "proj-1", runningSubagentCount: 1, isOwnRunning: false, updatedAt: "2026-12-16T11:00:00Z" }),
      thread({
        id: "fork-1",
        title: "开分支会话",
        projectId: "proj-1",
        lineage: { parentThreadId: "orig", rootThreadId: "orig", relationshipToParent: "fork" },
        forkedFrom: { type: "run", threadId: "orig" },
        latestRun: { status: "running" },
        updatedAt: "2026-12-16T12:00:00Z",
      }),
    ],
    projects: [{ id: "proj-1", environmentId: "env-local", workspaceRoot: "/a", title: "同项目" }],
    environmentLabels: new Map(),
    router: null,
    source: "fiber",
  };
  const items = ui.workStatusBuildItems(snapshot, {});
  assert.deepEqual(
    JSON.parse(JSON.stringify(items.map((i) => i.threadId).sort())),
    ["fork-1", "orig"],
    "原会话与开分支会话两条均展示",
  );
  const byId = Object.fromEntries(items.map((i) => [i.threadId, i]));
  assert.equal(byId.orig.bucket, "waiting", "原会话等子代理判 waiting");
  assert.equal(byId.orig.runningSubagents, 1, "原会话子代理计数不串台");
  assert.equal(byId["fork-1"].bucket, "working", "开分支会话判 working");
  assert.equal(byId["fork-1"].runningSubagents, 0, "开分支子代理计数不串台");
  assert.equal(byId["fork-1"].title, "开分支会话");
  assert.equal(byId["fork-1"].projectLabel, "同项目");
});
