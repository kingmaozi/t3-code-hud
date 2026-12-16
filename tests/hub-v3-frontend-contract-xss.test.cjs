"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");
const { webcrypto } = require("node:crypto");
const { TextEncoder } = require("node:util");

const repo = path.resolve(__dirname, "..");
const drawerSource = fs.readFileSync(path.join(repo, "src/hub-drawer-ui.js"), "utf8");
const memoryPluginSource = fs.readFileSync(path.join(repo, "plugins/t3-hub-memory/ui.js"), "utf8");
const rendererSource = fs.readFileSync(path.join(repo, "src/renderer-ui.js"), "utf8");
const attacks = ['<img src=x onerror=alert(1)>', '" autofocus onfocus="alert(1)', "'</textarea><svg onload=alert(1)>&"];

function node() {
  const classes = new Set(), attrs = new Map(), properties = new Map();
  return {
    innerHTML: "", textContent: "", hidden: false, isConnected: true, dataset: {}, children: [], firstElementChild: null, lastElementChild: null,
    style: { setProperty: (key, value) => properties.set(key, value), getPropertyValue: (key) => properties.get(key) || "", removeProperty: (key) => properties.delete(key) },
    setAttribute: (key, value) => attrs.set(key, String(value)), getAttribute: (key) => attrs.get(key) ?? null, removeAttribute: (key) => attrs.delete(key),
    getClientRects: () => [{ width: 200, height: 30 }], getBoundingClientRect: () => ({ left: 100, right: 700, top: 600, bottom: 720, width: 600, height: 120 }),
    appendChild(child) { child.parentElement = this; this.children = this.children.filter((x) => x !== child); this.children.push(child); this.firstElementChild = this.children[0] || null; this.lastElementChild = this.children[this.children.length - 1] || null; },
    prepend(child) { child.parentElement = this; this.children = this.children.filter((x) => x !== child); this.children.unshift(child); this.firstElementChild = this.children[0] || null; this.lastElementChild = this.children[this.children.length - 1] || null; },
    after(child) { const p = this.parentElement; if (!p || !Array.isArray(p.children)) return; child.parentElement = p; p.children = p.children.filter((x) => x !== child); const idx = p.children.indexOf(this); p.children.splice(idx >= 0 ? idx + 1 : p.children.length, 0, child); child.previousElementSibling = this; p.firstElementChild = p.children[0] || null; p.lastElementChild = p.children[p.children.length - 1] || null; },
    closest: () => null, matches: () => false, addEventListener() {}, removeEventListener() {}, remove() { this.removed = true; },
    classList: { add: (s) => classes.add(s), remove: (s) => classes.delete(s), toggle(s, on) { on ? classes.add(s) : classes.delete(s); }, contains: (s) => classes.has(s) },
    querySelector: () => null, querySelectorAll: () => [], contains: () => false,
  };
}

function composerMock(surfaceRect = { left: 240, right: 1040, top: 620, bottom: 760, width: 800, height: 140 }) {
  const shell = node(), editor = node();
  shell.getBoundingClientRect = () => surfaceRect;
  shell.getClientRects = () => [surfaceRect];
  shell.contains = (el) => el === shell || el === editor || shell.children.includes(el);
  shell.querySelector = (sel) => sel.includes("textarea") ? editor : null;
  editor.nodeType = 1;
  editor.tagName = "TEXTAREA";
  editor.parentElement = shell;
  editor.getBoundingClientRect = () => ({ left: surfaceRect.left + 12, right: surfaceRect.right - 12, top: surfaceRect.top + 12, bottom: surfaceRect.bottom - 12, width: surfaceRect.width - 24, height: surfaceRect.height - 24 });
  editor.getClientRects = () => [editor.getBoundingClientRect()];
  editor.closest = (sel) => sel.includes("composer-shell") || sel.includes("data-composer") ? shell : null;
  shell.appendChild(editor);
  return { shell, editor };
}

// Exercise the actual closed-over UI functions without adding production test hooks
// or depending on a browser/DOM package in the release-check environment.
function harness(rpc = async () => ({}), environment = {}) {
  const nodes = new Map();
  const root = node(), content = node();
  root.querySelector = (selector) => {
    if (!nodes.has(selector)) nodes.set(selector, node());
    return nodes.get(selector);
  };
  const sandbox = {
    window: { dispatchEvent() {}, ...environment.window },
    document: { body: null, hidden: false, activeElement: null, querySelectorAll: () => [], querySelector: () => null, getElementById: () => null, documentElement: { lang: "zh" }, ...environment.document },
    location: { pathname: "/threads/thread-a", href: "https://fixture.test/threads/thread-a", hash: "", ...environment.location },
    innerWidth: environment.innerWidth ?? 1280, innerHeight: environment.innerHeight ?? 800, getComputedStyle: () => ({ visibility: "visible" }),
    CustomEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    localStorage: environment.localStorage || { getItem: () => null, setItem() {} },
    setTimeout: environment.setTimeout || (() => 1), clearTimeout: environment.clearTimeout || (() => {}),
    setInterval: environment.setInterval || (() => 1), clearInterval: environment.clearInterval || (() => {}), console, crypto: webcrypto, TextEncoder,
  };
  const expose = `if (opts.__testHarness) {
    root = opts.root; content = opts.content;
    settingsPanel = root.querySelector("#t3-hub-settings-panel"); settingsPanel.querySelector = root.querySelector;
    titleControls = root.querySelector("#t3-hub-title-controls"); titleSlot = root.querySelector("#t3-hub-plugin-title-slot"); updateHandle = root.querySelector("#t3-hub-update-handle"); planDock = root.querySelector("#t3-hub-plan-dock"); planHandle = root.querySelector("#t3-hub-plan-handle"); runtimePill = root.querySelector("#t3-hub-runtime-pill"); artifactDock = root.querySelector("#t3-hub-artifact-dock"); drawer = root.querySelector("#t3-hub-drawer"); liveBoard = root.querySelector("#t3-hub-live-board");
    const memoryHandle = root.querySelector("#t3-hub-memory-handle"), memoryToggle = root.querySelector("#t3-hub-memory-toggle");

    return {state, cache, errors, pluginHost, renderHubSettingsPanel, refreshOfficialTelemetry,
      renderHudUpdatePill, renderHudUpdateSection, checkHudUpdate, applyHudUpdate, handleHudUpdatePillClick, loadHudUpdateConfig, setAutoHotUpdate, maybeTriggerAutoHotUpdate, scheduleHudUpdateCheck, restoreHudUpdateCache, readHudUpdateCache, onExternalHudUpdateState, sanitizeHudReleaseUrl, copyHudUpdateCommand,
      onInput, onChange, onClick, onEditorKeydown, boardSourceLabel, request, esc,
      hubThemes, themeSwitcher, applyTheme, setTheme, currentThreadId, syncThread, checkRoute, pollBoard, renderLiveBoard, renderArtifactDock, loadTab,
      composerSurface, positionConversationTools,
      refreshContext, routeHint, routeKey, boardMismatch, projectContextReady, syncOcclusion,
      findConversationTitleAnchor, placeTitleControls, findNativeComposerPillRow, placePlanHandle, positionPlanPopover, handlePlanPointerDown, handlePlanPointerEnter, handlePlanPointerLeave, handlePlanClick, setPlanPopover,
      normalizeRemoteThreadPlan, normalizeRemotePlanMirror, newestRemotePlan, planMirrorRelativePath, remotePlanEnvironmentId, remotePlanContextReady, resetProjectData,
      switchTab, renderChrome, renderTab, parseScopeParts,
      planStepProgress, formatRuntimeMs, onTaskRuntimeEvent, renderRuntimePill, clearTaskRuntime,
      getTaskRuntime: () => taskRuntime, getRuntimeTimer: () => runtimeTimer,
      isContextLoading: () => contextLoading,
      snapshot: ${drawerSource.match(/snapshot: (.*),\n\s*destroy:/)[1]}, ready: () => { contextLoading = false; },
      setCurrentRoute: () => { lastRoute = routeKey(); lastBoardRoute = boardScopeRoute(); },
      routeScope: () => ({ cached: lastBoardRoute, current: boardScopeRoute() }),
      titleControls, titleSlot, memoryHandle, memoryToggle, updateHandle, planDock, planHandle, runtimePill, liveBoard, artifactDock, timers,
      setStyle: (fn) => { getComputedStyle = fn; }, destroy: () => { disposed = true; for (const pid of pluginHost.listMounted()) pluginHost.unmount(pid); stopRuntimeTimer(); taskRuntime = null; cancelTimer(updateBgTimer); updateBgTimer = null; timers.forEach(clearTimeout); timers.clear(); liveBoard?.remove(); artifactDock?.remove(); titleControls?.remove(); planDock?.remove(); planHandle?.remove(); runtimePill?.remove(); }};
  }`;
  vm.runInNewContext(drawerSource.replace("    const api = {", expose + "\n    const api = {"), sandbox, { filename: "hub-drawer-ui.js" });
  const coreUi = sandbox.window.__t3MountSidecarHub({ __testHarness: true, root, content, hubRpc: rpc });
  vm.runInNewContext(memoryPluginSource, sandbox, { filename: "plugins/t3-hub-memory/ui.js" });
  const memPlugin = sandbox.window.__t3HubPluginHost.getPlugin("t3-hub-memory");
  assert.ok(memPlugin, "t3-hub-memory plugin must mount into __t3HubPluginHost");
  if (!sandbox.document.body) sandbox.document.body = node();
  return { ...memPlugin, ...coreUi, root, content, nodes, sandbox };
}

function confirmMemoryProject(ui, projectRoot = "/fixture", threadId = "thread-a") {
  ui.ready();
  Object.assign(ui.state, { open: true, connected: true, tab: "memory", projectRoot, threadId, context: { threadId, projectRoot } });
  ui.setCurrentRoute();
}

test("Hub exposes only the lightweight memory workspace", () => {
  const ui = harness();
  ui.renderChrome();
  const nav = ui.root.querySelector(".hub-tabs").innerHTML;
  const header = ui.root.querySelector(".hub-header").innerHTML;
  assert.deepEqual([...nav.matchAll(/data-tab="([^"]+)"/g)].map((match) => match[1]), ["memory"]);
  assert.match(nav, /记忆/);
  assert.doesNotMatch(nav, /个性化|子智能体|技能与 MCP|插件|Hooks/);
  assert.doesNotMatch(header, /本机 · 全局|Local · Global/);
});

test("General settings show bilingual telemetry switches and verified launch state", async () => {
  const calls = [];
  const snapshot = {
    config: { disableOfficialTelemetry: false, syncShellProfileTelemetryOptOut: false },
    runtime: { state: "not-enabled", restartRequired: false }, profile: "manual", policy: "locked-off",
  };
  const ui = harness(async (action, patch) => {
    calls.push([action, patch]);
    if (action.endsWith(":update")) {
      snapshot.config = { ...snapshot.config, ...patch };
      snapshot.runtime.restartRequired = true;
    }
    return snapshot;
  });
  ui.state.hubSettingsOpen = true;
  const html = () => ui.nodes.get("#t3-hub-settings-general-pane").innerHTML;
  await ui.refreshOfficialTelemetry();
  assert.match(html(), /T3 官方遥测/);
  assert.match(html(), /多台电脑的用量汇总照常显示/);
  assert.equal((html().match(/data-action="toggle-official-telemetry"/g) || []).length, 1);
  assert.match(html(), /检测到手动配置/);
  assert.match(html(), /策略锁定关闭/);
  assert.doesNotMatch(html(), /待重启生效|已生效/);
  ui.root.contains = () => true;
  const toggle = { dataset: { action: "toggle-official-telemetry", key: "disableOfficialTelemetry" }, getAttribute: () => "false" };
  ui.onClick({ target: { closest: () => toggle } });
  await new Promise(setImmediate);
  assert.equal(calls.at(-1)[0], "settings:officialTelemetry:update");
  assert.equal(calls.at(-1)[1].disableOfficialTelemetry, true);
  assert.match(html(), /待重启生效[\s\S]*T3 Code HUD/);
  snapshot.runtime = { state: "applied", injected: true, restartRequired: false };
  await ui.refreshOfficialTelemetry();
  assert.match(html(), /关闭设置已生效/);
  assert.doesNotMatch(html(), /待重启生效/);
  ui.state.lang = "en";
  ui.renderHubSettingsPanel();
  assert.match(html(), /Official Telemetry/);
  assert.match(html(), /Opt-out active/);
  assert.match(html(), /mobile activity notifications/);
});

test("legacy Hub tabs migrate to memory without deleting saved data", () => {
  for (const legacyTab of ["skills", "mcp", "plugins", "hooks", "agents", "settings", "subagents", "board"]) {
    const writes = [];
    const ui = harness(async () => ({}), { localStorage: { getItem: (key) => key === "t3-hub-tab" ? legacyTab : null, setItem: (...args) => writes.push(args) } });
    assert.equal(ui.state.tab, "memory", `${legacyTab} page is migrated`);
    assert.ok(writes.some(([key, value]) => key === "t3-hub-tab" && value === "memory"));
  }
});

test("restored global or other-project memory selection safely migrates to current project", () => {
  for (const previousMemoryProject of ["global", "/previous-project"]) {
    const writes = [];
    const ui = harness(async () => ({}), {
      window: { __t3SidecarHub: { snapshot: () => ({ scope: "global", memoryProject: previousMemoryProject, memoryScope: "global" }) } },
      localStorage: { getItem: key => key === "t3-hub-scope" ? "global" : null, setItem: (...args) => writes.push(args) },
    });
    assert.equal(ui.state.scope, "project");
    assert.equal(ui.state.memoryProject, "current");
    assert.equal(ui.state.memoryScope, "smart");
    assert.ok(writes.some(([key, value]) => key === "t3-hub-scope" && value === "project"));

    confirmMemoryProject(ui, "/confirmed-project");
    assert.deepEqual(JSON.parse(JSON.stringify(ui.memoryPayload())), { projectRoot: "/confirmed-project", scope: "project", scopeFilter: "default", query: "", limit: 500 });
    assert.equal(ui.selectedMemoryRoot(), "/confirmed-project");
    ui.renderMemoryNav(); ui.renderNewMemory();
    assert.doesNotMatch(ui.nodes.get("#t3-hub-memory-nav").innerHTML, /global|全局通用/i);
  }
});

test("without a confirmed project, memory content reads stop and local service status stays independent", async () => {
  const calls = [], ui = harness(async (action, payload) => { calls.push({ action, payload }); return { items: [{ id: "should-not-show", title: "Wrong scope" }], agents: [] }; });
  ui.ready(); Object.assign(ui.state, { open: true, tab: "memory", connected: false, projectRoot: null });
  ui.cache.overview = { total: 900, projects: [{ slug: "global", total: 900 }] };
  ui.cache.memory = { items: [{ id: "stale", title: "Stale project memory" }] };
  await ui.loadTab();
  ui.renderMemory();
  const nav = ui.nodes.get("#t3-hub-memory-nav").innerHTML;
  const list = ui.nodes.get("#t3-hub-memory-list").innerHTML;
  assert.match(nav, /尚未确认项目/);
  assert.match(list, /请先确认当前项目/);
  assert.doesNotMatch(`${nav}${list}`, /Stale project memory|should-not-show|全局通用记忆/);
  assert.match(ui.content.innerHTML, /name="memoryQuery"[^>]*disabled/);
  assert.ok(calls.some(({ action }) => action === "memory:connections"));
  assert.ok(calls.some(({ action }) => action === "memory:agentAccess:get"));
  const embed = calls.find(({ action }) => action === "embed:status");
  assert.deepEqual(JSON.parse(JSON.stringify(embed.payload)), {});
  assert.ok(!calls.some(({ action }) => ["memory:list", "memory:search", "memory:overview", "memory:worktreeInfo", "memory:health"].includes(action)));
  await ui.refreshMemoryOverview(); await ui.loadMemories();
  assert.ok(!calls.some(({ action }) => ["memory:list", "memory:search", "memory:overview"].includes(action)));
  Object.assign(ui.state, { projectRoot: "/stale-unconfirmed-project", connected: false });
  ui.cache.memory = { items: [{ id: "stale-write", title: "Must not be edited", content: "stale" }] };
  ui.snapshot().drafts.__new = { title: "Blocked draft", content: "No confirmed project", scope: "project" };
  await ui.saveMemory(null); await ui.deleteMemory("stale-write"); await ui.promoteMemory("stale-write"); await ui.consolidateMemory(); await ui.rollbackMemory("stale-write", 1, "rev");
  assert.ok(!calls.some(({ action }) => ["memory:save", "memory:delete", "memory:promote", "memory:consolidate", "memory:rollback"].includes(action)));
});

test("opening memory reads local access and vector status without Dream or hidden catalogs", async () => {
  const calls = [];
  const ui = harness(async action => { calls.push(action); return { items: [], agents: [] }; });
  confirmMemoryProject(ui);
  await ui.loadTab();
  assert.ok(calls.includes("memory:connections"));
  assert.ok(calls.includes("memory:agentAccess:get"));
  assert.ok(calls.includes("memory:list"));
  assert.ok(calls.includes("memory:overview"));
  assert.ok(calls.includes("memory:worktreeInfo"));
  assert.ok(calls.includes("embed:status"), "the memory page reads actual model and service status");
  assert.doesNotMatch(calls.join(" "), /mcp:list|skills:list|plugins:list|hooks:list|subagents:list|memory:dream|memory:health|embed:switch|download|restart|orchestration/);
  ui.renderMemory();
  assert.doesNotMatch(ui.content.innerHTML, /AutoDream|梦境|自动整理计划|memory:dream/);
});

test("local memory onboarding reports pending providers without claiming setup, and disable keeps memories", async () => {
  const calls = [], setupSummary = {
    configured: 1, missing: 0, conflict: 0, unsupported: 0, unknown: 0, pending: 1, runtime: "unverified",
    providers: [
      { instanceId: "codex", displayName: "Codex", status: "configured" },
      { instanceId: "agy", displayName: '<img src=x onerror=alert(1)>', status: "pending", reason: "agy_native_helper_compatibility" },
    ],
  };
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "memory:agentAccess:get") return { ok: true, enabled: false, state: "disabled", setupSummary };
    if (action === "memory:setup") return { ok: false, enabled: true, state: "enabled", setupSummary };
    if (action === "memory:agentAccess:set") return { ok: true, enabled: false, state: "disabled", setupSummary };
    if (action === "memory:list") return { items: [{ id: "keep", title: "Existing local note", content: "Retain this memory" }] };
    return {};
  });
  confirmMemoryProject(ui);
  await ui.loadTab();
  ui.renderMemory();
  let html = ui.nodes.get("#t3-hub-memory-access").innerHTML;
  assert.match(html, /允许本机 T3 Agent 使用记忆/);
  assert.match(html, /检查并接入/);
  assert.match(html, /复制首次接入提示词/);
  assert.match(html, /AGY/);
  assert.match(html, /待处理/);
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/);
  assert.match(html, /本机设置，不用于 Connect 远端会话/);

  await ui.runMemorySetup();
  html = ui.nodes.get("#t3-hub-memory-access").innerHTML;
  assert.ok(calls.some(({ action }) => action === "memory:setup"));
  assert.match(html, /待处理/);
  assert.doesNotMatch(html, /已接入成功/);

  const priorMemory = ui.cache.memory;
  await ui.setMemoryAgentAccess(false);
  html = ui.nodes.get("#t3-hub-memory-access").innerHTML;
  assert.ok(calls.some(({ action, payload }) => action === "memory:agentAccess:set" && payload.enabled === false));
  assert.match(html, /已关闭/);
  assert.equal(ui.cache.memory, priorMemory, "disabling agent access does not delete stored memories");
});

test("title memory switch treats unknown as off, controls local access, and reports the resulting state", async () => {
  const calls = [], setupSummary = { configured: 1, missing: 0, conflict: 0, unsupported: 0, unknown: 0, pending: 0, runtime: "unverified", providers: [{ instanceId: "codex", displayName: "Codex", status: "configured" }] };
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "memory:agentAccess:set") return { ok: true, enabled: payload.enabled, state: payload.enabled ? "enabled" : "disabled", setupSummary };
    return {};
  });
  ui.renderMemoryTitleControls();
  assert.equal(ui.memoryToggle.getAttribute("aria-checked"), "mixed", "unknown is never shown as already enabled");
  await ui.toggleMemoryAccessFromTitle();
  assert.ok(calls.some(({ action, payload }) => action === "memory:agentAccess:set" && payload.enabled === true));
  assert.equal(ui.memoryToggle.getAttribute("aria-checked"), "true");
  assert.match(ui.memoryToggle.innerHTML, /开/);
  await ui.toggleMemoryAccessFromTitle();
  assert.ok(calls.some(({ action, payload }) => action === "memory:agentAccess:set" && payload.enabled === false));
  assert.equal(ui.memoryToggle.getAttribute("aria-checked"), "false");
  assert.match(ui.memoryToggle.innerHTML, /关/);
  assert.match(memoryPluginSource, /本机设置，不用于 Connect 远端会话/);
});

test("memory services show backend model and port separately from stdio MCP, and copy a private-data-free config", async () => {
  const copied = [], ui = harness(undefined, { window: { navigator: { clipboard: { writeText: async (value) => copied.push(value) } } } });
  ui.cache.embed = { mode: "mlx", running: true, activeModelId: "active/model", configuredModelId: "configured/model", port: 9234 };
  ui.cache.agentAccess = { enabled: true, setupSummary: { configured: 3, conflict: 0, missing: 0, unsupported: 0, unknown: 0, pending: 0, runtime: "unverified", providers: [
    { instanceId: "codex", displayName: "Codex", status: "configured" }, { instanceId: "muse", displayName: "Muse", status: "configured" }, { instanceId: "claude", displayName: "Claude", status: "configured" },
  ] } };
  ui.cache.connections = { agents: [{ id: "t3", mcp: { status: "unknown", summary: "Matrix aggregate has no row" }, runtime: { status: "unknown", summary: "Current chat not verified" } }] };
  ui.renderMemoryRuntime();
  const html = ui.root.querySelector("#t3-hub-memory-runtime").innerHTML;
  assert.match(html, /active\/model/);
  assert.match(html, /configured\/model/);
  assert.match(html, /http:\/\/127\.0\.0\.1:9234/);
  assert.match(html, /本机 stdio/);
  assert.match(html, /不是 HTTP 地址/);
  assert.match(html, /已配置 3 个 Agent/);
  assert.match(html, /冲突 0/);
  assert.doesNotMatch(html, /Hub MCP 配置（Agent 汇总）<\/span><strong data-status="unknown">无法确认/);
  assert.match(html, /未验证/);
  ui.cache.agentAccess.enabled = null;
  ui.renderMemoryRuntime();
  assert.match(ui.root.querySelector("#t3-hub-memory-runtime").innerHTML, /已配置 3 个 Agent/, "known setup summary remains visible when only the access switch is unknown");
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/);
  await ui.copyMemoryMcpConfig();
  const config = JSON.parse(copied[0]);
  assert.deepEqual(config.mcpServers.t3_hub, { command: "/bin/sh", args: ["-c", 'exec "$HOME/.t3/bin/t3-mcp-router" --memory-only'] });
  assert.doesNotMatch(copied[0], /\/Users\/|token|secret|127\.0\.0\.1|~\/\.t3/);
});

test("vector model testing is explicit, sends no project or caller text, and reports backend results", async () => {
  const calls = [];
  let finish;
  const ui = harness((action, payload) => {
    calls.push({ action, payload });
    return new Promise(resolve => { finish = resolve; });
  });
  ui.cache.embed = { mode: "mlx", running: true, activeModelId: "active/model" };
  ui.renderMemoryRuntime();
  assert.match(ui.root.querySelector("#t3-hub-memory-runtime").innerHTML, /测试向量模型/);
  assert.equal(calls.length, 0, "rendering or refreshing the service card does not run a vector test");
  const run = ui.runMemoryVectorTest();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].action, "embed:test");
  assert.deepEqual(JSON.parse(JSON.stringify(calls[0].payload)), {});
  assert.match(ui.root.querySelector("#t3-hub-memory-runtime").innerHTML, /正在测试向量模型/);
  const duplicate = ui.runMemoryVectorTest();
  assert.equal(calls.length, 1, "a second click cannot queue another test while one is running");
  finish({ ok: true, modelId: "mlx-community/Octen-Embedding-4B-MLX-4bit", dimensions: 2560, latencyMs: 366 });
  await Promise.all([run, duplicate]);
  const html = ui.root.querySelector("#t3-hub-memory-runtime").innerHTML;
  assert.match(html, /测试成功/);
  assert.match(html, /Octen-Embedding-4B-MLX-4bit/);
  assert.match(html, /2560 维度/);
  assert.match(html, /366 ms/);
  assert.match(html, /无需打开 oMLX/);
});

test("vector model test failures are reported without claiming success", async () => {
  const ui = harness(async action => action === "embed:test" ? { ok: false, error: "model_not_ready" } : {});
  await ui.runMemoryVectorTest();
  const html = ui.root.querySelector("#t3-hub-memory-runtime").innerHTML;
  assert.match(html, /测试失败/);
  assert.match(html, /model_not_ready/);
  assert.doesNotMatch(html, /测试成功/);
});

test("first memory setup prompt uses the fixed local commands and verifies memory_status", async () => {
  const copied = [], ui = harness(undefined, { window: { navigator: { clipboard: { writeText: async (value) => copied.push(value) } } } });
  await ui.copyMemorySetupPrompt();
  assert.equal(copied.length, 1);
  assert.match(copied[0], /~\/\.t3\/bin\/t3-memory-setup status/);
  assert.match(copied[0], /~\/\.t3\/bin\/t3-memory-setup setup/);
  assert.match(copied[0], /memory_status/);
  assert.match(copied[0], /先确认本会话当前选中的 T3 项目与工作树/);
  assert.match(copied[0], /传当前 T3 项目的绝对 projectRoot/);
  assert.match(copied[0], /如提示项目未绑定，不改传别的路径绕过，请报告缺口/);
  assert.match(copied[0], /不查找或使用全局通用记忆/);
  assert.match(copied[0], /只改 Hub MCP/);
  assert.match(copied[0], /不要修改.*认证.*模型.*原生路由/);
  assert.match(copied[0], /不要重启 T3/);
});

test("memory connection matrix safely shows all agent states without claiming a live connection", () => {
  const malicious = '<img src=x onerror=alert(1)>';
  const ui = harness();
  ui.cache.connections = { ok: true, checkedAt: "2026-11-17T00:00:00.000Z", agents: [
    { id: "t3", mcp: { status: "configured", summary: "配置已发现", evidence: [malicious] }, skill: { status: "missing", summary: "没有托管 Skill" }, hook: { status: "unsupported", summary: "不支持 Hook" }, runtime: { status: "unverified", summary: "当前会话未验证" } },
    { id: "codex", label: malicious, mcp: { status: "configured", summary: malicious, evidence: [malicious] }, skill: { status: "unknown", summary: "无法确认", evidence: [] }, hook: { status: "unsupported", summary: "不适用", evidence: [] }, runtime: { status: "unverified", summary: "当前会话未验证" } },
    { id: "muse", mcp: { status: "missing", summary: "未配置" }, skill: { status: "missing", summary: "未配置" }, hook: { status: "unsupported", summary: "非必需" }, runtime: { status: "unverified", summary: "未验证" } },
    { id: "agy", mcp: { status: "configured", summary: "Provider 本地配置" }, skill: { status: "unknown", summary: "无法确认" }, hook: { status: "unsupported", summary: "非必需" }, runtime: { status: "unverified", summary: "未验证" } },
    { id: "claude", mcp: { status: "unknown", summary: "无法确认" }, skill: { status: "missing", summary: "未托管" }, hook: { status: "configured", summary: "找到记忆 Hook" }, runtime: { status: "unverified", summary: "未验证" } },
    { id: "pi", mcp: { status: "missing", summary: "未配置" }, skill: { status: "missing", summary: "未托管" }, hook: { status: "unsupported", summary: "非必需" }, runtime: { status: "unverified", summary: "未验证" } },
  ] };
  ui.renderMemoryConnections();
  const html = ui.nodes.get("#t3-hub-memory-connections").innerHTML;
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/);
  assert.match(html, /&lt;img src=x onerror=alert\(1\)&gt;/);
  assert.match(html, /已配置/);
  assert.match(html, /未配置/);
  assert.match(html, /不支持/);
  assert.match(html, /无法确认/);
  assert.match(html, /当前会话未验证/);
  assert.match(html, /AGY/);
  assert.match(html, /Hook 属于可选能力/);
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/);
});

test("memory connection failures degrade safely and offer refresh", () => {
  const ui = harness();
  ui.errors.connections = new Error("private config path should not leak");
  ui.renderMemoryConnections();
  const html = ui.nodes.get("#t3-hub-memory-connections").innerHTML;
  assert.match(html, /暂时无法读取接入状态/);
  assert.match(html, /data-action="refresh-memory-connections"/);
  assert.doesNotMatch(html, /private config path/);
});

test("title controls follow the native Thread actions heading while plan pill docks above composer", () => {
  const parent = { inserted: null };
  const button = { parentElement: parent, after(element) { parent.inserted = element; element.parentElement = parent; element.previousElementSibling = this; }, appendChild() { throw new Error("controls must not be nested inside native button"); } };
  const heading = {
    textContent: "Current chat", tagName: "H1", parentElement: button, isConnected: true,
    getBoundingClientRect: () => ({ left: 40, right: 220, top: 18, bottom: 44, width: 180, height: 26 }),
    getClientRects: () => [{ width: 180, height: 26 }], getAttribute: () => null,
    closest: (selector) => selector === "button,[role=button]" ? button : null,
  };
  const { editor } = composerMock();
  const ui = harness(undefined, {
    document: { querySelectorAll: (selector) => selector.includes("thread-actions") ? [heading] : selector.includes("composer-shell") ? [editor] : [] },
  });
  const entry = ui.root.querySelector("#t3-hub-plan-handle");
  const controls = ui.titleControls;
  assert.equal(ui.findConversationTitleAnchor(), heading, "breadcrumb headings in native navigation remain eligible");
  assert.equal(ui.placeTitleControls(), true);
  assert.equal(parent.inserted, controls);
  assert.equal(controls.parentElement, parent);
  assert.equal(ui.placePlanHandle(), true);
  assert.equal(entry.parentElement, ui.planDock, "plan pill docks in independent #t3-hub-plan-dock when no native pill row is present");
  assert.equal(entry.style.WebkitAppRegion, "no-drag");
  assert.match(memoryPluginSource, /id="t3-hub-memory-handle"[^>]*data-action="open-memory"/);
  assert.match(memoryPluginSource, /id="t3-hub-memory-toggle" role="switch"/);
  assert.doesNotMatch(drawerSource, /<button type="button" id="t3-hub-handle"/);
  assert.doesNotMatch(drawerSource, /#t3-hub-handle\{position:fixed/);
  ui.applyTheme("dark");
  assert.equal(entry.style.getPropertyValue("--hub-ink"), "#fafafa");
  assert.equal(controls.style.getPropertyValue("--hub-ink"), "#fafafa");
  ui.destroy();
  assert.equal(entry.removed, true, "destroy removes the plan handle");
  assert.equal(ui.planDock.removed, true, "destroy removes the plan dock");
  assert.equal(controls.removed, true, "destroy removes the whole external title control group");
  assert.match(drawerSource, /getElementById\("t3-hub-title-controls"\)\?\.remove\(\)/, "a hot rebuild removes the previous external title controls");
  assert.match(drawerSource, /getElementById\("t3-hub-plan-dock"\)\?\.remove\(\)/, "a hot rebuild removes the previous plan dock");
  assert.match(drawerSource, /getElementById\("t3-hub-plan-handle"\)\?\.remove\(\)/, "a hot rebuild removes the previous plan handle");
});

test("plan indicator hover, touch and keyboard activation keep the popover usable", () => {
  const { editor } = composerMock();
  const ui = harness(undefined, { document: { querySelectorAll: (selector) => selector.includes("composer-shell") ? [editor] : [] } });
  const entry = ui.root.querySelector("#t3-hub-plan-handle"), popover = ui.root.querySelector("#t3-hub-live-board");
  entry.getBoundingClientRect = () => ({ left: 560, right: 680, top: 584, bottom: 612, width: 120, height: 28 });
  ui.ready();
  ui.state.connected = true; ui.state.threadId = "thread-a"; ui.cache.board = { steps: [{ id: "step", text: "Plan", status: "pending" }] };
  ui.renderLiveBoard();
  assert.equal(entry.hidden, false);
  const event = (detail = 1) => ({ detail, preventDefault() {}, stopPropagation() {} });
  ui.handlePlanPointerEnter({ pointerType: "touch" });
  assert.equal(ui.state.planOpen, false, "touch pointerenter does not act like hover");
  ui.handlePlanPointerDown({ pointerType: "touch" });
  ui.handlePlanClick(event());
  assert.equal(ui.state.planOpen, true); assert.equal(ui.state.planPinned, true);
  assert.equal(popover.dataset.placement, "top", "plan popover opens upward by default above the composer");
  ui.handlePlanPointerLeave({ relatedTarget: null });
  assert.equal(ui.state.planPinned, true, "pointerleave cannot dismiss a touch-pinned popover");
  ui.handlePlanPointerDown({ pointerType: "touch" });
  ui.handlePlanClick(event());
  assert.equal(ui.state.planOpen, false, "a second touch click closes the pinned popover");

  ui.handlePlanPointerEnter({ pointerType: "mouse" });
  assert.equal(ui.state.planOpen, true); assert.equal(ui.state.planPinned, false, "mouse hover opens without pinning");
  ui.handlePlanPointerLeave({ relatedTarget: null });
  ui.handlePlanClick(event(0));
  assert.equal(ui.state.planPinned, true, "keyboard activation pins the popover for reading");
});

test("composer plan pill renders Figure-1 list-checks icon, Pending/Done status, and tabular completed/total count", () => {
  const ui = harness();
  ui.ready(); Object.assign(ui.state, { connected: true, threadId: "thread-a", context: { threadId: "thread-a" } });
  ui.cache.board = { steps: [
    { id: "1", text: "First", status: "completed" }, { id: "2", text: "Second", status: "in-progress" },
    { id: "3", text: "Third", status: "pending" }, { id: "4", text: "Fourth", status: "pending" },
    { id: "5", text: "Fifth", status: "pending" }, { id: "6", text: "Sixth", status: "pending" },
  ], progress: { completed: 1, total: 6 } };
  ui.renderLiveBoard();
  const pill = ui.root.querySelector("#t3-hub-plan-handle");
  assert.match(pill.innerHTML, /class="hub-plan-icon"[\s\S]*width="14" height="14"/);
  assert.match(pill.innerHTML, /<span class="hub-plan-status">待处理<\/span>/);
  assert.match(pill.innerHTML, /<span class="hub-plan-count">1\/6<\/span>/);
  assert.match(drawerSource, /#t3-hub-plan-handle\{[^}]*height:28px[^}]*background:var\(--hub-bg\)[^}]*color:var\(--hub-ink\)/);
  assert.doesNotMatch(drawerSource, /#t3-hub-plan-handle\{[^}]*background:#fff/i, "plan pill must use theme CSS vars without hardcoded light overrides");
  const progress = ui.planStepProgress();
  assert.equal(progress.current, 2);
  assert.equal(progress.completed, 1);
  assert.equal(progress.total, 6);
  assert.equal(progress.done, false);
  assert.equal(progress.label, "第 2 / 6 步");

  ui.cache.board = { steps: Array.from({ length: 6 }, (_, index) => ({ id: String(index), text: `Done ${index + 1}`, status: "completed" })), progress: { completed: 6, total: 6 } };
  ui.renderLiveBoard();
  assert.match(pill.innerHTML, /<span class="hub-plan-status">已完成<\/span>/);
  assert.match(pill.innerHTML, /<span class="hub-plan-count">6\/6<\/span>/);
  assert.equal(ui.planStepProgress().done, true);
  assert.equal(ui.planStepProgress().percent, 100);
});

test("project changes invalidate connection status before the next memory refresh", async () => {
  const calls = [], ui = harness(async (action, payload) => { calls.push({ action, payload }); return { agents: [] }; });
  Object.assign(ui.state, { open: true, connected: true, tab: "memory", projectRoot: "/project-b", threadId: "thread-b", context: { threadId: "thread-b", projectRoot: "/project-b" } });
  ui.ready(); ui.setCurrentRoute();
  ui.cache.connections = { agents: [{ id: "codex", mcp: { status: "configured" } }] };
  ui.errors.connections = new Error("stale project error");
  ui.resetProjectData();
  assert.equal(ui.cache.connections, null);
  assert.equal(ui.errors.connections, undefined);
  await ui.loadTab();
  assert.ok(calls.some(({ action }) => action === "memory:connections"));
});

test("switching project scopes clears prior memory before the new project responds", async () => {
  const envA = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", envB = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", calls = [];
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:getContext") return { threadId: "thread-b", environmentId: envB, projectRoot: "/project-b" };
    if (action === "memory:connections") return { agents: [] };
    if (action === "memory:overview") return { currentProjectSlug: "project-b" };
    if (action === "memory:worktreeInfo") return {};
    if (action === "memory:list") return { items: [] };
    return {};
  });
  ui.ready();
  Object.assign(ui.state, { open: true, connected: true, tab: "memory", threadId: "thread-a", projectRoot: "/project-a", context: { threadId: "thread-a", environmentId: envA, projectRoot: "/project-a" } });
  Object.assign(ui.sandbox.location, { pathname: "/", hash: `#/${envA}/thread-a`, href: `t3code://app/#/${envA}/thread-a` });
  ui.setCurrentRoute();
  ui.cache.memory = { items: [{ id: "secret-a", title: "Private from project A", content: "Private from project A" }] };
  ui.renderMemoryList();
  assert.match(ui.root.querySelector("#t3-hub-memory-list").innerHTML, /Private from project A/);

  Object.assign(ui.sandbox.location, { hash: `#/${envB}/thread-b`, href: `t3code://app/#/${envB}/thread-b` });
  ui.checkRoute();
  assert.equal(ui.cache.memory, null);
  assert.equal(ui.cache.connections, null);
  assert.doesNotMatch(ui.root.querySelector("#t3-hub-memory-list").innerHTML, /Private from project A/, "old memory disappears synchronously on scope switch");
  await new Promise((resolve) => setImmediate(resolve));
  assert.doesNotMatch(ui.root.querySelector("#t3-hub-memory-list").innerHTML, /Private from project A/);
  assert.ok(calls.some((entry) => entry.action === "memory:list" && entry.payload.projectRoot === "/project-b"));
});

test("Connect plan projection selects only the latest matching main-thread plan", () => {
  const ui = harness(), threadId = "main-thread", env = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
  const projection = {
    thread: { id: threadId },
    plans: [
      { id: "old", threadId, kind: "todo_list", status: "active", steps: [{ id: "old-step", text: "Old plan", status: "pending" }] },
      { id: "latest", threadId, kind: "proposed_plan", status: "active", steps: [{ id: "done", title: "Completed", status: "completed" }, { id: "next", title: "Next", status: "running" }] },
      { id: "superseded", threadId, kind: "proposed_plan", status: "superseded", steps: [{ text: "Superseded" }] },
      { id: "child", threadId: "child-thread", kind: "todo_list", status: "active", steps: [{ text: "Child task" }] },
    ],
    turnItems: [
      { threadId, type: "todo_list", planId: "old", updatedAt: "2026-11-17T09:00:00Z" },
      { threadId, type: "proposed_plan", planId: "latest", updatedAt: "2026-11-17T10:00:00Z" },
      { threadId, type: "todo_list", planId: "latest", updatedAt: "2026-11-17T12:00:00Z" },
      { threadId: "sibling-thread", type: "proposed_plan", planId: "latest", updatedAt: "2026-11-17T13:00:00Z" },
    ],
    visibleTurnItems: [{ item: { threadId, type: "proposed_plan", planId: "latest", updatedAt: "2026-11-17T10:00:00Z" } }],
  };
  const board = ui.normalizeRemoteThreadPlan(projection, env, threadId);
  assert.equal(board.remote, true); assert.equal(board.environmentId, env); assert.equal(board.threadId, threadId);
  assert.equal(board.source, "t3-connect");
  assert.deepEqual(JSON.parse(JSON.stringify(board.steps)), [
    { id: "done", text: "Completed", status: "completed" }, { id: "next", text: "Next", status: "in-progress" },
  ]);
  assert.equal(board.updatedAt, "2026-11-17T10:00:00Z");
  assert.doesNotMatch(JSON.stringify(board), /Old plan|Superseded|Child task/);
  assert.throws(() => ui.normalizeRemoteThreadPlan({ ...projection, thread: { id: "sibling-thread" } }, env, threadId), /remote thread mismatch/);
});

test("Connect can read only the validated Hub plan mirror from the current remote project", async () => {
  const environment = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", threadId = "11111111-1111-4111-8111-111111111111", projectRoot = "/remote/current-project", calls = [];
  const mirror = { schemaVersion: 1, threadId, projectRoot, steps: [{ id: "a", text: "First", status: "completed" }, { id: "b", text: "Next", status: "running" }, { id: "xss", text: '<img src=x onerror=alert(1)>', status: "pending" }], progress: { completed: 1, inProgress: 1, pending: 0, total: 2, label: "1/2", percent: 50 }, source: "hub-mcp", updatedAt: "2026-11-17T12:00:00.000Z" };
  const ui = harness(async (action, payload) => { calls.push({ local: true, action, payload }); return {}; }, {
    location: { pathname: `/${environment}/${threadId}`, hash: `#/${environment}/${threadId}` },
    window: { __TSR_ROUTER__: { state: { location: { pathname: `/${environment}/${threadId}`, searchStr: "" } } }, __t3HudRemoteProject: (identity) => {
      calls.push({ remote: true, tag: "projectResolver", payload: identity });
      return identity.environmentId === environment && identity.threadId === threadId ? { environmentId: environment, threadId, projectRoot } : null;
    }, __t3HudRemoteRpc: async (environmentId, tag, payload) => {
      calls.push({ remote: true, environmentId, tag, payload });
      return tag === "orchestration.getThreadProjection" ? { ok: true, value: { thread: { id: threadId }, plans: [], turnItems: [], visibleTurnItems: [] } } : { ok: true, value: { contents: JSON.stringify(mirror) } };
    } },
  });
  ui.ready(); Object.assign(ui.state, { threadId, connected: false, context: { threadId, environmentId: environment, remote: true, projectRoot: "/stale-context-project" }, projectRoot: "/local/project" });
  await ui.pollBoard();
  const fileRead = calls.find((call) => call.remote && call.tag === "projects.readFile");
  assert.equal(fileRead.environmentId, environment);
  assert.deepEqual(JSON.parse(JSON.stringify(fileRead.payload)), { cwd: projectRoot, relativePath: `.t3-hub/plans/${threadId}.json`, allowMissing: true });
  assert.equal(ui.cache.board.source, "hub-mirror");
  assert.deepEqual(JSON.parse(JSON.stringify(ui.cache.board.steps)), [{ id: "a", text: "First", status: "completed" }, { id: "b", text: "Next", status: "in-progress" }, { id: "xss", text: '<img src=x onerror=alert(1)>', status: "pending" }]);
  ui.renderLiveBoard();
  assert.equal(ui.root.querySelector("#t3-hub-live-board").innerHTML, "", "closed popover is lazily skipped");
  ui.setPlanPopover(true);
  const planHtml = ui.root.querySelector("#t3-hub-live-board").innerHTML;
  assert.match(planHtml, /&lt;img src=x onerror=alert\(1\)&gt;/);
  assert.doesNotMatch(planHtml, /<img src=x onerror=alert\(1\)>/);
  assert.equal(calls.some((call) => call.local && call.action === "board:get"), false);

  const olderMirror = ui.normalizeRemotePlanMirror(JSON.stringify({ ...mirror, updatedAt: "2026-11-17T11:00:00.000Z" }), environment, threadId, projectRoot);
  const newerNative = ui.normalizeRemoteThreadPlan({ thread: { id: threadId }, plans: [{ id: "native", threadId, kind: "todo_list", status: "active", steps: [{ text: "Native" }] }], turnItems: [{ threadId, type: "todo_list", planId: "native", updatedAt: "2026-11-17T12:30:00.000Z" }] }, environment, threadId);
  assert.equal(ui.newestRemotePlan(newerNative, olderMirror).source, "t3-connect");
  const newerClear = ui.normalizeRemotePlanMirror(JSON.stringify({ ...mirror, source: "hub-clear", cleared: true, steps: [], updatedAt: "2026-11-17T13:00:00.000Z" }), environment, threadId, projectRoot);
  assert.equal(ui.newestRemotePlan(newerNative, newerClear).cleared, true, "a newer Hub clear suppresses the older native plan");
  const sameTimeClear = ui.normalizeRemotePlanMirror(JSON.stringify({ ...mirror, source: "hub-clear", cleared: true, steps: [], updatedAt: newerNative.updatedAt }), environment, threadId, projectRoot);
  assert.equal(ui.newestRemotePlan(newerNative, sameTimeClear).cleared, true, "a clear marker wins a timestamp tie rather than reviving the native plan");
  const newerUnavailable = ui.normalizeRemotePlanMirror(JSON.stringify({ schemaVersion: 1, threadId, projectRoot, steps: [], progress: {}, source: "hub-unavailable", unavailable: true, updatedAt: "2026-11-17T13:30:00.000Z" }), environment, threadId, projectRoot);
  assert.equal(ui.newestRemotePlan(newerNative, newerUnavailable).unavailable, true, "a newer oversized-plan marker suppresses an older native plan");
  assert.throws(() => ui.normalizeRemotePlanMirror(JSON.stringify({ ...mirror, projectRoot: "/other/project" }), environment, threadId, projectRoot), /remote plan unavailable/);
  assert.throws(() => ui.normalizeRemotePlanMirror(JSON.stringify({ ...mirror, threadId: "other-thread" }), environment, threadId, projectRoot), /remote plan unavailable/);
});

test("Connect never borrows the stale context or local project when its strict project lookup misses", async () => {
  const environment = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", threadId = "thread-a", calls = [];
  const ui = harness(async (action, payload) => { calls.push({ local: true, action, payload }); throw new Error("remote route leaked to local board"); }, {
    location: { pathname: `/${environment}/${threadId}`, hash: `#/${environment}/${threadId}` },
    window: {
      __TSR_ROUTER__: { state: { location: { pathname: `/${environment}/${threadId}`, searchStr: "" } } },
      __t3HudRemoteProject: () => ({ environmentId: environment, threadId: "another-thread", projectRoot: "/remote/wrong-thread" }),
      __t3HudRemoteRpc: async (environmentId, tag, payload) => {
        calls.push({ remote: true, environmentId, tag, payload });
        return { ok: true, value: { thread: { id: threadId }, plans: [], turnItems: [] } };
      },
    },
  });
  ui.ready(); Object.assign(ui.state, { connected: false, threadId, context: { threadId, environmentId: environment, remote: true, projectRoot: "/stale-context-project" }, projectRoot: "/local/project" });
  await ui.pollBoard();
  assert.equal(calls.some(({ remote, tag }) => remote && tag === "projects.readFile"), false);
  assert.equal(calls.some(({ local, action }) => local && action === "board:get"), false);
  assert.equal(ui.cache.board.remote, true);
  assert.equal(ui.cache.board.steps.length, 0, "an empty remote projection never borrows a local plan");
  assert.equal(ui.root.querySelector("#t3-hub-plan-handle").hidden, true);
});

test("the title pill reads a verified local Codex child directly and discards its plan after navigating away", async () => {
  const environmentId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
  const threadId = "thread:delegated-task:command%3Afixture", parentId = "parent-thread";
  const projectRoot = "/fixture/project", route = (env, tid) => `/${env}/${encodeURIComponent(tid)}`;
  const router = { state: { location: { pathname: route(environmentId, threadId) } } };
  const context = (tid) => ({ threadId: tid, projectRoot, environmentId });
  const plan = { threadId, projectRoot, source: "t3-native", progress: { completed: 2, total: 5 }, steps: [
    { text: "First checked step", status: "completed" },
    { text: "Second checked step", status: "completed" },
    { text: "Current child step", status: "in_progress" },
    { text: "Child step four", status: "pending" },
    { text: "Child step five", status: "pending" },
  ] };
  const calls = [];
  let finishChildRead;
  const heading = {
    ...node(), textContent: "Current child chat",
    getBoundingClientRect: () => ({ left: 40, right: 220, top: 18, bottom: 44, width: 180, height: 26 }),
    after(element) { element.parentElement = {}; element.previousElementSibling = this; },
  };
  const { editor } = composerMock();
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:getContext") return context(parentId);
    assert.equal(action, "board:get");
    if (payload.threadId === parentId) return { ...context(parentId), steps: [] };
    assert.equal(payload.threadId, threadId);
    if (calls.length === 1) return plan;
    return new Promise((resolve) => { finishChildRead = resolve; });
  }, {
    document: { querySelectorAll: (selector) => selector.includes("thread-actions") ? [heading] : selector.includes("composer-shell") ? [editor] : [] },
    window: {
      __TSR_ROUTER__: router,
      // Native local chat components expose the same workspace props as Connect.
      __t3HudRemoteProject: (identity) => ({ ...identity, projectRoot }),
      __t3HudRemoteRpc: async (env, tag) => {
        calls.push({ action: tag, env });
        return { ok: false, error: "projection unavailable" };
      },
    },
  });
  ui.ready();
  Object.assign(ui.state, { threadId, projectRoot, connected: true, context: context(threadId) });
  ui.setCurrentRoute();
  assert.equal(await ui.pollBoard(), true);
  assert.deepEqual(calls.map(({ action }) => action), ["board:get"]);
  assert.equal(calls[0].payload.environmentId, environmentId);
  assert.equal(calls[0].payload.projectRoot, projectRoot);
  assert.equal(ui.planStepProgress().completed, 2);
  assert.equal(ui.planStepProgress().total, 5);
  const pill = ui.root.querySelector("#t3-hub-plan-handle");
  const popover = ui.root.querySelector("#t3-hub-live-board");
  assert.equal(pill.hidden, false);
  assert.match(pill.innerHTML, /<span class="hub-plan-status">待处理<\/span>/);
  assert.match(pill.innerHTML, /<span class="hub-plan-count">2\/5<\/span>/);
  ui.setPlanPopover(true);
  assert.equal(popover.hidden, false);
  assert.match(popover.innerHTML, /Current child step/);
  assert.match(popover.innerHTML, /已完成 2 项/);
  const oldRead = ui.pollBoard();
  router.state.location.pathname = route(environmentId, parentId);
  finishChildRead(plan);
  assert.equal(await oldRead, false, "a child response after the route changes is stale before the route observer runs");
  ui.positionConversationTools();
  assert.equal(pill.hidden, true);
  ui.checkRoute();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(ui.cache.board.threadId, parentId);
  assert.equal(pill.hidden, true, "a parent without its own plan does not display the child's steps");
  assert.doesNotMatch(popover.innerHTML, /Current child step/);
});

test("a Connect child reusing a local thread and workspace is read only from its active environment", async () => {
  const local = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", remote = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
  const threadId = "thread:delegated-task:command%3Afixture", projectRoot = "/fixture/project";
  const route = `/${remote}/${encodeURIComponent(threadId)}`;
  const calls = [];
  const ui = harness(async (action) => { calls.push({ action }); return {}; }, {
    window: {
      __TSR_ROUTER__: { state: { location: { pathname: route } } },
      __t3HudRemoteProject: (identity) => ({ ...identity, projectRoot }),
      __t3HudRemoteRpc: async (environmentId, tag, payload) => {
        calls.push({ environmentId, tag, payload });
        if (tag === "projects.readFile") return { ok: true, value: { contents: "" } };
        return { ok: true, value: { thread: { id: threadId }, plans: [
          { id: "child-plan", threadId, kind: "proposed_plan", markdown: "Exact remote child plan" },
          { id: "parent-plan", threadId: "parent-thread", kind: "proposed_plan", markdown: "Parent plan" },
        ], turnItems: [
          { threadId, type: "proposed_plan", planId: "child-plan", updatedAt: "2026-11-17T10:00:00Z" },
          { threadId: "parent-thread", type: "proposed_plan", planId: "parent-plan", updatedAt: "2026-11-17T11:00:00Z" },
        ] } };
      },
    },
  });
  ui.ready();
  Object.assign(ui.state, { threadId, projectRoot, connected: true, context: { threadId, projectRoot, environmentId: local } });
  assert.equal(await ui.pollBoard(), true);
  assert.equal(ui.cache.board.planMarkdown, "Exact remote child plan");
  assert.ok(calls.every((call) => call.environmentId === remote));
  assert.equal(calls[0].payload.threadId, threadId);
});

test("Hub plan mirror path is a stable UUID and cannot inject a path segment", async () => {
  const ui = harness();
  const first = await ui.planMirrorRelativePath("main-thread:local"), second = await ui.planMirrorRelativePath("main-thread:local");
  assert.equal(first, second);
  assert.match(first, /^\.t3-hub\/plans\/[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.json$/);
});

test("Connect plan uses the active router environment despite a stale hash and never falls back locally", async () => {
  const envA = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", envB = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", calls = [];
  const projection = { thread: { id: "thread-b" }, plans: [], turnItems: [] };
  const ui = harness(async (action, payload) => { calls.push({ local: true, action, payload }); return {}; }, {
    location: { pathname: `/${envA}/thread-a`, hash: `#/${envA}/thread-a` },
    window: {
      __TSR_ROUTER__: { state: { location: { pathname: `/${envB}/thread-b`, searchStr: "" } } },
      __t3HudRemoteRpc: async (environmentId, tag, payload) => { calls.push({ remote: true, environmentId, tag, payload }); return { ok: true, value: projection }; },
    },
  });
  ui.ready();
  Object.assign(ui.state, { connected: false, context: null, contextError: "无法确认当前运行环境", threadId: "thread-b" });
  assert.equal(ui.remotePlanEnvironmentId(), envB);
  await ui.pollBoard();
  const remote = calls.find((call) => call.remote);
  assert.equal(remote.environmentId, envB);
  assert.equal(remote.tag, "orchestration.getThreadProjection");
  assert.deepEqual(JSON.parse(JSON.stringify(remote.payload)), { threadId: "thread-b" });
  assert.equal(calls.some((call) => call.local && call.action === "board:get"), false);
  assert.equal(ui.cache.board.environmentId, envB);
  assert.equal(ui.remotePlanContextReady(), true);

  const down = harness(async action => { calls.push({ local: true, action }); return {}; }, {
    location: { pathname: `/${envB}/thread-b`, hash: "" },
    window: { __t3HudRemoteRpc: async (environmentId) => { calls.push({ remote: true, environmentId }); return { ok: false, error: "forbidden" }; } },
  });
  down.ready(); Object.assign(down.state, { connected: false, context: null, contextError: "remote", threadId: "thread-b" });
  await down.pollBoard();
  assert.equal(down.errors.board.message, "remote plan unavailable");
  assert.equal(calls.some((call) => call.local && call.action === "board:get"), false, "remote denial never leaks into a local board read");
});

test("a late Connect plan reply from the previous environment cannot replace the new thread", async () => {
  const envA = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", envB = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
  const pending = new Map(), routed = [];
  const ui = harness(async () => { assert.fail("a remote thread must never read the local board"); }, {
    location: { pathname: `/${envA}/thread-a`, hash: `#/${envA}/thread-a` },
    window: { __TSR_ROUTER__: { state: { location: { pathname: `/${envA}/thread-a`, searchStr: "" } } }, __t3HudRemoteRpc: (environmentId, tag, payload) => {
      routed.push({ environmentId, tag, payload });
      if (tag === "projects.readFile") return Promise.resolve({ ok: true, value: { contents: "" } });
      return new Promise((resolve) => pending.set(environmentId, resolve));
    } },
  });
  ui.ready(); Object.assign(ui.state, { threadId: "thread-a", context: { threadId: "thread-a", environmentId: envA, remote: true, projectRoot: "/remote/a" }, connected: false });
  const oldRead = ui.pollBoard();
  ui.sandbox.window.__TSR_ROUTER__.state.location.pathname = `/${envB}/thread-b`;
  ui.state.context = { threadId: "thread-b", environmentId: envB, remote: true, projectRoot: "/remote/b" };
  ui.syncThread(true);
  ui.state.threadId = "thread-b";
  const newRead = ui.pollBoard();
  assert.deepEqual(routed.filter((entry) => entry.tag === "orchestration.getThreadProjection").map((entry) => entry.environmentId), [envA, envB]);
  assert.equal(ui.remotePlanEnvironmentId(), envB, "the router's active environment wins over a stale location hash");
  pending.get(envB)({ ok: true, value: { thread: { id: "thread-b" }, plans: [], turnItems: [], visibleTurnItems: [] } });
  await newRead;
  assert.equal(ui.cache.board.environmentId, envB);
  pending.get(envA)({ ok: true, value: { thread: { id: "thread-a" }, plans: [{ id: "old", threadId: "thread-a", kind: "todo_list", steps: [{ text: "old plan" }] }], turnItems: [] } });
  await oldRead;
  assert.equal(ui.cache.board.environmentId, envB, "the late old response is discarded");
  assert.equal(ui.root.querySelector("#t3-hub-plan-handle").hidden, true, "an empty current-thread projection has no plan button");
});

test("Hub no longer intercepts native composer input or keyboard shortcuts", () => {
  assert.doesNotMatch(drawerSource, /listen\(document,\s*"(?:input|focusin|click|keyup|keydown)"[^;]*onComposer/);
  assert.doesNotMatch(drawerSource, /function (?:openPicker|renderSlash|onComposerKeydown)\b/);
  assert.doesNotMatch(drawerSource, /t3-hub-slash-palette|request\("slash:list"/);
});

function clickSettingsAction(ui, dataset) {
  const button = node();
  Object.assign(button, { dataset, tagName: "BUTTON", isConnected: true });
  ui.root.contains = (target) => target === button;
  ui.onClick({ target: { closest: () => button } });
  return button;
}

function assertInert(html) {
  for (const attack of attacks) assert.ok(!html.includes(attack), `raw attack in HTML: ${attack}`);
  for (const [tag] of html.matchAll(/<[A-Za-z](?:"[^"]*"|'[^']*'|[^"'<>])*>/g)) {
    const attributes = tag.replace(/"[^"]*"|'[^']*'/g, '""');
    assert.doesNotMatch(attributes, /\s(?:on\w+|autofocus)\s*(?:=|>)/i);
  }
  assert.doesNotMatch(html, /(?:src|href)\s*=\s*["'](?:javascript|vbscript|file):/i);
}

test("memory list, settings panel, and plan popover escape hostile text", () => {
  const ui = harness();
  confirmMemoryProject(ui);
  const attack = attacks.join(" ");
  ui.state.tab = "memory";
  ui.cache.memory = { items: [{ id: attack, title: attack, content: attack, tags: [attack], agent: attack }] };
  ui.state.selectedMemory = attack;
  ui.renderMemoryList();
  assertInert(ui.nodes.get("#t3-hub-memory-list").innerHTML);
  assert.ok(ui.nodes.get("#t3-hub-memory-list").innerHTML.includes(ui.esc(attack)));
  ui.cache.board = { steps: [{ id: "1", text: attack, status: "in-progress" }], planMarkdown: attack };
  ui.setPlanPopover(true);
  assertInert(ui.liveBoard.innerHTML);
  assert.ok(ui.liveBoard.innerHTML.includes(ui.esc(attack)));
});

test("the memory workbench contains no Dream controls or Dream RPC path", async () => {
  const calls = [];
  const ui = harness(async (action) => { calls.push(action); return { items: [] }; });
  ui.ready(); Object.assign(ui.state, { open: true, connected: true, projectRoot: "/fixture" });
  await ui.loadTab(); ui.renderMemory();
  assert.doesNotMatch(ui.content.innerHTML, /AutoDream|梦境|memory:dream|自动整理计划/);
  assert.doesNotMatch(drawerSource + memoryPluginSource, /memory:dream:(?:get|run)/);
  assert.doesNotMatch(calls.join(" "), /memory:dream/);
});

const FRONTEND_RPC_ACTION_RE = /(["'`])((?:hub|hubPlugins|memory|board|artifact|settings|embed|quota|guardian|git|telemetry|config|hud|daemon|providerResources):[\w:]*\w)\1/g;
const SSE_EVENT_ONLY_NAMES = new Set(["telemetry:changed", "quota:updated"]);
const SSE_EVENT_COMPARE_BEFORE_RE = /\bevent\s*===\s*$/;

function extractFrontendRpcActions(frontends) {
  const activeActions = new Map();
  // Legacy dream read-timeout guard in renderer-ui.js (not an RPC call site).
  const transportGuardOnly = new Set(["memory:dream:get"]);
  for (const [rel, source] of frontends) {
    for (const match of source.matchAll(FRONTEND_RPC_ACTION_RE)) {
      const action = match[2];
      if (transportGuardOnly.has(action)) continue;
      if (SSE_EVENT_ONLY_NAMES.has(action)) {
        const before = source.slice(Math.max(0, match.index - 32), match.index);
        if (SSE_EVENT_COMPARE_BEFORE_RE.test(before)) continue;
      }
      if (!activeActions.has(action)) activeActions.set(action, rel);
    }
  }
  return activeActions;
}

test("the memory-only Hub keeps its supported RPCs dispatched in Rust and exposes no legacy page routes", () => {
  const rustRouter = fs.readFileSync(path.join(repo, "rust/crates/t3-daemon/src/router.rs"), "utf8");
  const routerCases = new Set(
    [...rustRouter.matchAll(/"((?:hub|hubPlugins|memory|board|artifact|settings|embed|quota|guardian|git|telemetry|config|hud|daemon|providerResources):[\w:]*\w)"\s*(?:\||=>|\))/g)]
      .map((m) => m[1])
  );
  const activeFrontends = [
    ["src/renderer-ui.js", rendererSource],
    ["src/hub-drawer-ui.js", drawerSource],
    ["plugins/t3-hub-memory/ui.js", memoryPluginSource],
  ];
  const activeActions = extractFrontendRpcActions(activeFrontends);
  assert.ok(activeActions.size >= 25, `expected automated scan to find >=25 active frontend RPC actions, got ${activeActions.size}`);
  const missing = [];
  for (const [action, rel] of activeActions.entries()) {
    if (!routerCases.has(action)) missing.push(`${action} (${rel})`);
  }
  assert.deepEqual(missing, [], `active frontend RPCs missing from rust/crates/t3-daemon/src/router.rs: ${missing.join(", ")}`);
  assert.match(memoryPluginSource, /registerDrawerApp\(\{\s*id:\s*"memory"/);
  for (const tab of ["skills", "mcp", "plugins", "hooks", "subagents", "settings", "board", "agents"]) {
    assert.ok(drawerSource.includes(`case "${tab}"`) === false, `${tab} must not be a routable page`);
  }
});

test("RPC contract scanner distinguishes SSE event comparisons from misused RPC call sites", () => {
  const sseOnly = extractFrontendRpcActions([
    ["sse-only.js", 'if (ev.event === "telemetry:changed") schedule("telemetry"); else if (ev.event === "quota:updated") schedule("quota");'],
  ]);
  assert.equal(sseOnly.has("telemetry:changed"), false);
  assert.equal(sseOnly.has("quota:updated"), false);

  const misusedRpc = extractFrontendRpcActions([
    ["bad-rpc.js", 'window.__t3HubRpc("quota:updated", {}); hubCall("telemetry:changed", {});'],
  ]);
  assert.equal(misusedRpc.get("quota:updated"), "bad-rpc.js");
  assert.equal(misusedRpc.get("telemetry:changed"), "bad-rpc.js");

  const misusedQuotes = extractFrontendRpcActions([
    ["bad-quotes.js", "hubRpc('quota:updated', {}); hubCall(`telemetry:changed`, {});"],
  ]);
  assert.equal(misusedQuotes.get("quota:updated"), "bad-quotes.js");
  assert.equal(misusedQuotes.get("telemetry:changed"), "bad-quotes.js");

  const looseEq = extractFrontendRpcActions([
    ["loose-eq.js", 'if (ev.event == "quota:updated") {}'],
  ]);
  assert.equal(looseEq.get("quota:updated"), "loose-eq.js");
});

test("renderer escapes both quote types and file change counts, and tolerates a missing detail hash", () => {
  const escapeSource = rendererSource.match(/  function escapeHtml\([^]*?\n  \}/)[0];
  const escape = vm.runInNewContext(`(${escapeSource.trim()})`);
  assert.equal(escape('&<>"\''), "&amp;&lt;&gt;&quot;&#39;");
  const renderSource = rendererSource.match(/  function renderCommitDetail\([^]*?\n  \}/)[0];
  const commitBodyEl = node();
  const sandbox = { commitBodyEl, commitMsgEl: node(), commitMetaEl: node(), escapeHtml: escape, t: (x) => x, hudLang: "en", formatColoredPatch: escape };
  vm.runInNewContext(renderSource + ";renderCommitDetail({files:[{path:'safe',added:'<img src=x onerror=alert(1)>',deleted:'\" autofocus onfocus=\"alert(1)'}]})", sandbox);
  assertInert(commitBodyEl.innerHTML);
});

test("appearance defaults to pure white regardless of the OS, validates saved values, and synchronizes every surface", () => {
  for (const saved of [null, "bogus", ...["white", "dark", "sky", "emerald", "violet"]]) {
    const persisted = new Map(saved ? [["t3-hub-theme", saved]] : []), events = [];
    const ui = harness(undefined, {
      localStorage: { getItem: (key) => persisted.get(key), setItem: (key, value) => persisted.set(key, value) },
      window: { matchMedia: () => ({ matches: true }), dispatchEvent: (event) => events.push(event) },
    });
    const expected = saved && saved !== "bogus" ? saved : "white";
    assert.equal(ui.state.theme, expected);
    ui.applyTheme();
    assert.equal(ui.root.style.getPropertyValue("--hub-bg"), ui.hubThemes[expected].bg);
    for (const theme of ["dark", "sky", "emerald", "violet", "white"]) {
      ui.setTheme(theme);
      assert.equal(persisted.get("t3-hub-theme"), theme);
      for (const surface of [ui.root, ...["#t3-hub-title-controls", "#t3-hub-plan-dock", "#t3-hub-plan-handle", "#t3-hub-live-board"].map((id) => ui.nodes.get(id))]) {
        assert.equal(surface.dataset.theme, theme);
        assert.equal(surface.style.getPropertyValue("--hub-bg"), ui.hubThemes[theme].bg);
      }
      assert.equal(events.at(-1).type, "t3-hub-theme-change");
      assert.equal(events.at(-1).detail.theme, theme);
      const buttons = ui.themeSwitcher();
      assert.equal([...buttons.matchAll(/aria-pressed="true"/g)].length, 1);
      assert.match(buttons, new RegExp(`data-theme="${theme}"[^>]+aria-label="[^"]+"[^>]+aria-pressed="true"`));
    }
  }
  assert.doesNotMatch(drawerSource, /t3-hub-left-dock|leftDock/);
});

test("resident HUD uses the same stored white/color/dark palettes and removes its theme listeners on cleanup", () => {
  const themes = rendererSource.match(/  const hudThemes = \{[^]*?\n  \};/)[0];
  const sync = rendererSource.match(/  function syncHudTheme\([^]*?\n  \}/)[0];
  let saved = null;
  const root = node();
  const sandbox = { root, localStorage: { getItem: () => saved } };
  vm.runInNewContext(themes + "\n" + sync + "\nthis.syncTheme = syncHudTheme;", sandbox);
  sandbox.syncTheme();
  assert.equal(root.dataset.theme, "white");
  assert.equal(root.style.getPropertyValue("--hud-bg-solid"), "#ffffff");
  for (const [theme, bg] of [["dark", "#14161a"], ["sky", "#f4f9ff"], ["emerald", "#f2fdf7"], ["violet", "#faf7ff"]]) {
    sandbox.syncTheme({ detail: { theme } });
    assert.equal(root.dataset.theme, theme);
    assert.equal(root.style.getPropertyValue("--hud-bg-solid"), bg);
    saved = theme;
    sandbox.syncTheme({ type: "storage" });
    assert.equal(root.dataset.theme, theme);
  }
  saved = "invalid";
  sandbox.syncTheme();
  assert.equal(root.dataset.theme, "white");
  for (const event of ["t3-hub-theme-change", "storage"]) {
    assert.ok(rendererSource.includes(`window.addEventListener("${event}", syncHudTheme)`));
    assert.ok(rendererSource.includes(`window.removeEventListener("${event}", syncHudTheme)`));
  }
  assert.doesNotMatch(rendererSource, /@media\(prefers-color-scheme:dark\)/);
});

test("composer-above plan entry appears only for the current main plan and is read-only", async () => {
  const calls = [];
  const { editor } = composerMock();
  const ui = harness(async (action, payload) => { calls.push({ action, payload }); return {}; }, { document: { querySelectorAll: (selector) => selector.includes("composer-shell") ? [editor] : [] } });
  ui.ready(); Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { source: "t3-native", steps: [] }; ui.renderLiveBoard();
  assert.equal(ui.root.querySelector("#t3-hub-plan-handle").hidden, true, "no plan means no composer plan entry");
  ui.cache.board = { source: "t3-native", steps: [
    { id: "done", text: "Completed step", status: "completed" },
    { id: "todo", text: "Next step", status: "pending" },
  ], artifacts: [{ name: "private.md" }], subagents: [{ title: "Child task" }] };
  ui.renderLiveBoard();
  const entry = ui.root.querySelector("#t3-hub-plan-handle"), popover = ui.root.querySelector("#t3-hub-live-board");
  entry.getBoundingClientRect = () => ({ left: 560, right: 680, top: 584, bottom: 612, width: 120, height: 28 });
  assert.equal(entry.hidden, false);
  assert.equal(popover.hidden, true, "the progress list is hidden until hover, focus or click");
  assert.equal(popover.innerHTML, "", "closed popover does not write DOM until opened");
  entry.closest = () => null;
  ui.setPlanPopover(true);
  assert.equal(popover.hidden, false);
  assert.equal(popover.dataset.placement, "top");
  assert.match(popover.innerHTML, /Completed step/); assert.match(popover.innerHTML, /Next step/);
  assert.match(popover.innerHTML, /第 2 \/ 2 步/);
  assert.match(popover.innerHTML, /已完成 1 项/);
  assert.doesNotMatch(popover.innerHTML, /private\.md|Child task|data-action=|<button/);
  await ui.pollBoard();
  assert.equal(calls[0].action, "board:get");
  assert.equal(calls[0].payload.threadId, "thread-a");
  assert.equal(calls[0].payload.strictThreadMatch, true);
  assert.equal(calls[0].payload.excludeSubagentInference, true);
  assert.equal(calls[0].payload.environmentId, undefined);
});


test("a mismatched or unresolved plan stays hidden and cannot open a removed board page", async () => {
  for (const returnedThread of ["another-thread", ""]) {
    const ui = harness(async () => ({ threadId: returnedThread, steps: [] }));
    const entry = ui.root.querySelector("#t3-hub-plan-handle");
    ui.ready();
    Object.assign(ui.state, { connected: true, threadId: "thread-a", projectRoot: "/fixture" });
    await ui.pollBoard();
    assert.equal(ui.cache.board, null);
    assert.equal(entry.hidden, true, "unknown or mismatched data is not presented as a plan");
    ui.switchTab("board");
    assert.equal(ui.state.tab, "memory", "legacy board navigation is unreachable");
    ui.renderTab();
    assert.match(ui.content.innerHTML, /记忆工作台/);
  }
});

test("plan progress is display-only and legacy mutation routes are not reachable", () => {
  const ui = harness();
  ui.renderTab();
  assert.equal(ui.state.tab, "memory");
  assert.doesNotMatch(ui.content.innerHTML, /data-action="board-(?:add|clear|step)"|name="board-step-draft"/);
  ui.switchTab("board");
  assert.equal(ui.state.tab, "memory");
  ui.renderChrome();
  assert.equal(ui.root.querySelector(".hub-tabs").innerHTML.match(/data-tab=/g)?.length || 0, 1);
});

test("native thread routes bind the environment and thread rather than the project UUID", async () => {
  const project = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", environment = "11111111-1111-4111-8111-111111111111", otherEnvironment = "22222222-2222-4222-8222-222222222222", tid = "cccccccc-cccc-4ccc-8ccc-cccccccccccc", calls = [];
  const ui = harness(async (action, payload) => { calls.push({ action, payload }); return { threadId: tid, steps: [] }; });
  ui.ready();
  Object.assign(ui.sandbox.location, { pathname: "/", hash: `#/${environment}/${tid}`, href: `t3code://app/#/${environment}/${tid}` });
  Object.assign(ui.state, { connected: true, threadId: tid, projectRoot: "/tmp/a", context: { threadId: tid, projectId: project, projectRoot: "/tmp/a", environmentId: environment }, boardDraft: "test" });
  ui.cache.board = { steps: [] };
  await ui.pollBoard();
  assert.equal(calls.length, 1, "the environment ID need not equal the thread's project ID");
  assert.equal(calls[0].payload.threadId, tid);
  assert.equal(calls[0].payload.projectRoot, "/tmp/a");
  calls.length = 0;
  ui.state.context.environmentId = otherEnvironment;
  await ui.pollBoard();
  assert.equal(calls.length, 0, "a different environment must not use the local context");
  assert.equal(ui.root.querySelector("#t3-hub-plan-handle").hidden, true);
  delete ui.state.context.environmentId;
  await ui.pollBoard();
  assert.equal(calls.length, 0, "an unverified environment must fail closed");
  ui.state.context.environmentId = environment;
  ui.state.context.projectRoot = "/tmp/other-project";
  await ui.pollBoard();
  assert.equal(calls.length, 0, "a stale project root must fail closed");
});

test("non-UUID thread routes cannot use a stale local context from another environment", async () => {
  const local = "11111111-1111-4111-8111-111111111111", remote = "22222222-2222-4222-8222-222222222222", calls = [];
  const ui = harness(async (action, payload) => { calls.push({ action, payload }); return { threadId: payload.threadId, steps: [] }; });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId: "thread:local", projectRoot: "/tmp/a", context: { threadId: "thread:local", projectId: "project-a", projectRoot: "/tmp/a", environmentId: local }, boardDraft: "do not write" });
  ui.cache.board = { steps: [] };
  for (const id of ["thread:local", "thread%3Alocal", "thread%3alocal"]) {
    Object.assign(ui.sandbox.location, { pathname: "/", hash: `#/${remote}/${id}`, href: `t3code://app/#/${remote}/${id}` });
    await ui.pollBoard();
    assert.equal(calls.length, 0, `${id} must not read or write the previous local context`);
  }
  Object.assign(ui.sandbox.location, { hash: `#/${local}/thread%3Alocal`, href: `t3code://app/#/${local}/thread%3Alocal` });
  assert.equal(ui.currentThreadId(), "thread:local", "the native route decodes the actual thread ID");
  ui.syncThread(true);
  await ui.pollBoard();
  assert.equal(calls.length, 1, "the matching local environment can read its thread");
  assert.equal(calls[0].payload.threadId, "thread:local");
  calls.length = 0;
  ui.state.threadId = "thread-a";
  ui.state.context.threadId = "thread-a";
  Object.assign(ui.sandbox.location, { hash: `#/${remote}/thread-a`, href: `t3code://app/#/${remote}/thread-a` });
  assert.equal(ui.currentThreadId(), "thread-a");
  await ui.pollBoard();
  assert.equal(calls.length, 0, "plain string thread IDs still require the matching environment");
  Object.assign(ui.sandbox.location, { hash: `#/${local}/thread-a`, href: `t3code://app/#/${local}/thread-a` });
  ui.syncThread(true);
  await ui.pollBoard();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].payload.threadId, "thread-a");
});

test("unknown environment routes cannot reuse the previous local thread context", async () => {
  const environment = "11111111-1111-4111-8111-111111111111", thread = "cccccccc-cccc-4ccc-8ccc-cccccccccccc", calls = [];
  const ui = harness(async (action, payload) => { calls.push({ action, payload }); return { threadId: payload.threadId, steps: [] }; });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId: thread, projectRoot: "/tmp/a", context: { threadId: thread, projectId: "project-a", projectRoot: "/tmp/a", environmentId: environment }, boardDraft: "do not write" });
  ui.cache.board = { steps: [] };
  Object.assign(ui.sandbox.location, { pathname: "/", hash: `#/remote-host/${thread}`, href: `t3code://app/#/remote-host/${thread}` });
  await ui.pollBoard();
  assert.equal(calls.length, 0);
  Object.assign(ui.sandbox.location, { pathname: `/threads/${thread}`, hash: "", href: `https://fixture.test/threads/${thread}` });
  await ui.pollBoard();
  assert.equal(calls.length, 1, "the supported legacy thread route remains available");
  assert.equal(calls[0].payload.threadId, thread);
});

for (const prefix of ["/", "", "/_t3_env_/", "_t3_env_/"]) test(`Round-2 P2 #7 board scope decodes both environment and thread (${prefix || "no leading slash"})`, async () => {
  const environmentId = "remote:west", threadId = "thread:task/7%3A", calls = [];
  const route = `${prefix}${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`;
  const ui = harness(async (action, payload) => { calls.push({ action, payload }); return { threadId, steps: [] }; }, {
    location: { pathname: "/", hash: `#${route}`, href: `t3code://app/#${route}` },
  });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId, projectRoot: "/remote-project", context: { environmentId: environmentId.toUpperCase(), threadId, projectRoot: "/remote-project" }, boardDraft: "do not cross scopes" });
  ui.setCurrentRoute();
  assert.equal(ui.boardMismatch(), false);
  assert.equal(ui.projectContextReady(), true);
  assert.equal(await ui.pollBoard(), true);
  assert.equal(calls[0].payload.threadId, threadId, "decode the thread once without changing its literal percent escape");
  calls.length = 0;
  ui.state.context.environmentId = "remote:east";
  assert.equal(ui.boardMismatch(), true);
  await ui.pollBoard();
  assert.equal(calls.length, 0, "a different decoded environment still blocks plan reads");
  ui.state.context.environmentId = environmentId;
  for (const badRoute of [`${prefix}%E0%A4%A/${encodeURIComponent(threadId)}`, `${prefix}${encodeURIComponent(environmentId)}/%E0%A4%A`, `${prefix}${encodeURIComponent(environmentId)}/another-thread`]) {
    ui.sandbox.location.hash = `#${badRoute}`;
    assert.equal(ui.boardMismatch(), true, "malformed escapes and another thread must fail closed");
  }
});

test("Round-2 P2 #7 thread wrappers are environments only with an explicit prefix; project wrappers stay project routes", () => {
  const ui = harness();
  Object.assign(ui.state, { threadId: "thread-a", projectRoot: "/fixture", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  for (const segment of ["threads", "_chat", "projects", "project", "workspaces", "workspace"]) {
    Object.assign(ui.sandbox.location, { pathname: "/", hash: `#/${segment}/thread-a` });
    assert.equal(ui.boardMismatch(), false, `${segment} must not become an implicit environment`);
    ui.sandbox.location.hash = `#/_t3_env_/${segment}/thread-a`;
    assert.equal(ui.boardMismatch(), ["threads", "_chat"].includes(segment), "only explicit thread wrappers require an environment match");
    ui.state.context.environmentId = segment;
    assert.equal(ui.boardMismatch(), false);
    delete ui.state.context.environmentId;
  }
});


test("dialog occlusion ignores hidden, closed and transparent elements including hidden ancestors", () => {
  const dialog = node(), parent = node(); dialog.parentElement = parent; dialog.setAttribute("role", "dialog"); dialog.setAttribute("aria-modal", "true");
  const ui = harness(undefined, { document: { querySelectorAll: (selector) => selector.includes('[role="dialog"]') ? [dialog] : [] } });
  ui.setStyle((element) => ({ display: "block", visibility: "visible", opacity: "1", ...element.css }));
  ui.syncOcclusion(); assert.equal(ui.root.classList.contains("is-occluded"), true);
  for (const hidden of [() => { dialog.hidden = true; }, () => dialog.setAttribute("aria-hidden", "true"), () => dialog.setAttribute("data-closed", ""), () => { dialog.css = { display: "none" }; }, () => { dialog.css = { visibility: "hidden" }; }, () => { dialog.css = { opacity: "0" }; }, () => { parent.css = { opacity: "0" }; }, () => { parent.hidden = true; }, () => { dialog.tagName = "DIALOG"; dialog.open = false; }]) {
    dialog.hidden = false; dialog.tagName = "DIV"; dialog.open = true; dialog.css = {}; parent.css = {}; parent.hidden = false; dialog.removeAttribute("aria-hidden"); dialog.removeAttribute("data-closed");
    hidden(); ui.syncOcclusion(); assert.equal(ui.root.classList.contains("is-occluded"), false);
  }
});

test("non-modal inline dialogs occlude only overlapping composer or visible Hub surfaces", () => {
  const dialog = node(); dialog.setAttribute("role", "dialog");
  const ui = harness(undefined, { document: { querySelectorAll: (selector) => selector.includes('[role="dialog"]') ? [dialog] : [] } });
  dialog.getBoundingClientRect = () => ({ left: 0, top: 0, right: 70, bottom: 50, width: 70, height: 50 });
  ui.syncOcclusion(); assert.equal(ui.root.classList.contains("is-occluded"), false);
  dialog.getBoundingClientRect = () => ({ left: 110, top: 610, right: 180, bottom: 660, width: 70, height: 50 });
  ui.syncOcclusion(); assert.equal(ui.root.classList.contains("is-occluded"), true);
  dialog.getBoundingClientRect = () => ({ left: 0, top: 0, right: 70, bottom: 50, width: 70, height: 50 });
  dialog.setAttribute("aria-modal", "true"); ui.syncOcclusion(); assert.equal(ui.root.classList.contains("is-occluded"), true, "a real modal remains a blocker even outside Hub geometry");
  dialog.removeAttribute("aria-modal");
  const editor = node(); editor.nodeType = 1; editor.isConnected = true; editor.tagName = "TEXTAREA"; editor.closest = (selector) => selector.includes("textarea") ? editor : null; editor.parentElement = null;
  editor.getBoundingClientRect = dialog.getBoundingClientRect;
  ui.sandbox.document.querySelectorAll = (selector) => selector.includes('[role="dialog"]') ? [dialog] : selector.includes("textarea") ? [editor] : [];
  ui.syncOcclusion(); assert.equal(ui.root.classList.contains("is-occluded"), true, "composer overlap also hides Hub controls");
});



test("thread IDs follow threads, _chat, hash, UUID, then current context", () => {
  const ui = harness();
  const uuid = "4cdaf1fc-2929-415a-b055-3c06ef547683";
  for (const [pathname, hash, expected] of [["/threads/thread-a", "", "thread-a"], ["/_chat/thread-b", "", "thread-b"], ["/", "#/threads/hash-thread", "hash-thread"], [`/threads/${uuid}`, "", uuid], [`/workspace/${uuid}`, "", "__NEW__"]]) {
    Object.assign(ui.sandbox.location, { pathname, hash });
    assert.equal(ui.currentThreadId(), expected);
  }
  Object.assign(ui.sandbox.location, { pathname: "/", hash: "" });
  ui.state.context = { threadId: "context-thread" };
  assert.equal(ui.currentThreadId(), "context-thread");
});


for (const source of ["promotedTo", "promotedDraftRedirects"]) for (const wrapped of [false, true]) {
  test(`promoted draft ${source} (${wrapped ? "persisted state" : "flat store"}) resolves context and loads only its server plan`, async () => {
    const environmentId = "6ee0c274-d218-41d6-b277-cbfc803dfbc0", draftId = "draft-active", threadId = "3972c780-3288-4f8b-9990-c6cd999f70ba";
    const route = `/_t3_env_/${environmentId}/${threadId}`, ref = { environmentId, threadId }, calls = [];
    const store = source === "promotedTo" ? { draftThreadsByThreadKey: { [draftId]: { environmentId, threadId: "not-the-promoted-thread", promotedTo: ref } } } : { promotedDraftRedirects: { [draftId]: ref }, draftThreadsByThreadKey: { [draftId]: { promotedTo: null } } };
    const ui = harness(async (action, payload) => {
      calls.push({ action, payload });
      if (action === "hub:getContext") {
        assert.equal(payload.threadHint, `t3code://app/#${route}`); assert.equal(payload.routeHint, route);
        assert.doesNotMatch(payload.threadHint + payload.routeHint, /\/draft\//);
        return { environmentId, threadId, projectRoot: "/fixture", projectId: "fixture-project" };
      }
      return { threadId, source: "t3-native", steps: [{ text: "晋升后的当前会话计划", status: "in_progress" }] };
    }, { location: { pathname: "/", hash: `#/draft/${draftId}`, href: `t3code://app/#/draft/${draftId}` }, localStorage: { getItem: (key) => key === "t3code:composer-drafts:v1" ? JSON.stringify(wrapped ? { state: store } : store) : null, setItem() {} } });
    assert.equal(ui.currentThreadId(), threadId); assert.equal(ui.routeHint(), route);
    await ui.refreshContext();
    await new Promise(setImmediate); // refreshContext starts the initial board poll without blocking the closed drawer.
    assert.equal(ui.state.connected, true); assert.equal(ui.state.projectRoot, "/fixture"); assert.equal(ui.state.threadId, threadId);
    assert.equal(ui.boardMismatch(), false); assert.equal(ui.projectContextReady(), true);
    assert.equal(await ui.pollBoard(), true);
    assert.ok(calls.some((entry) => entry.action === "board:get" && entry.payload.threadId === threadId && entry.payload.strictThreadMatch === true));
    ui.setPlanPopover(true);
    assert.match(ui.nodes.get("#t3-hub-live-board").innerHTML, /晋升后的当前会话计划/);
    assert.doesNotMatch(ui.nodes.get("#t3-hub-live-board").innerHTML, /会话未匹配/);
  });
}

test("promoted draft detection refreshes context when storage changes without a hash change", async () => {
  const environmentId = "6ee0c274-d218-41d6-b277-cbfc803dfbc0", threadId = "thread:promoted", draftId = "draft-active", calls = [];
  let promotedTo = null;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    return action === "hub:getContext" ? { environmentId, threadId, projectRoot: "/fixture" } : { threadId, steps: [{ text: "原地址内晋升的计划", status: "pending" }] };
  }, { location: { pathname: "/", hash: `#/draft/${draftId}`, href: `t3code://app/#/draft/${draftId}` }, localStorage: { getItem: (key) => key === "t3code:composer-drafts:v1" ? JSON.stringify({ state: { draftThreadsByThreadKey: { [draftId]: { promotedTo } } } }) : null, setItem() {} } });
  ui.state.threadId = "__NEW__"; ui.setCurrentRoute(); const previousKey = ui.routeKey(), href = ui.sandbox.location.href;
  assert.equal(ui.currentThreadId(), "__NEW__");
  promotedTo = { environmentId, threadId }; assert.notEqual(ui.routeKey(), previousKey);
  ui.checkRoute(); assert.equal(ui.state.threadId, threadId);
  await new Promise(setImmediate);
  assert.equal(ui.sandbox.location.href, href); assert.equal(ui.boardMismatch(), false);
  assert.ok(calls.some((entry) => entry.action === "hub:getContext" && entry.payload.routeHint === `/_t3_env_/${environmentId}/thread%3Apromoted`));
  ui.setPlanPopover(true);
  assert.match(ui.nodes.get("#t3-hub-live-board").innerHTML, /原地址内晋升的计划/);
  assert.match(drawerSource, /listen\(window, "storage", checkRoute\)/);
  assert.match(drawerSource, /routeTimer = setInterval\([^]*?checkRoute\(\)/);
});

test("local thread hints follow the resolved router even with a stale draft hash", async () => {
  const calls = [];
  const ui = harness(async (action, payload) => {
    if (action === "hub:getContext") calls.push(payload);
    return { threadId: "local", projectRoot: "/fixture", steps: [] };
  }, {
    window: { __TSR_ROUTER__: { state: { location: { pathname: "/threads/local" } } } },
    location: { pathname: "/", hash: "#/draft/old", href: "t3code://app/#/draft/old" },
  });
  await ui.refreshContext();
  assert.equal(calls.at(-1).routeHint, "/threads/local");
  assert.equal(calls.at(-1).threadHint, "t3code://app/#/threads/local");
});

test("resolved router route overrides a stale draft hash and route polling follows chat switches", async () => {
  const environmentId = "11111111-1111-4111-8111-111111111111", calls = [];
  const router = { state: { location: { pathname: `/${environmentId}/thread-a`, searchStr: "" } } };
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:getContext") return { environmentId, threadId: payload.routeHint.split("/").at(-1), projectRoot: "/fixture" };
    return { threadId: payload.threadId, steps: [] };
  }, {
    window: { __TSR_ROUTER__: router },
    location: { pathname: "/", hash: "#/draft/old-draft", href: "t3code://app/#/draft/old-draft" },
  });
  const firstRoute = `/${environmentId}/thread-a`, nextRoute = `/${environmentId}/thread-b`;
  assert.equal(ui.routeHint(), firstRoute);
  assert.equal(ui.currentThreadId(), "thread-a");
  await ui.refreshContext();
  assert.equal(ui.state.connected, true);
  assert.equal(ui.state.threadId, "thread-a");

  // T3 v0.1.10 updates the resolved route while retaining its initial draft hash.
  router.state.location = { pathname: nextRoute, searchStr: "" };
  ui.checkRoute();
  await new Promise(setImmediate);
  assert.equal(ui.routeHint(), nextRoute);
  assert.equal(ui.state.threadId, "thread-b");
  assert.ok(calls.some(({ action, payload }) => action === "hub:getContext" && payload.routeHint === nextRoute));
  assert.equal(ui.sandbox.location.hash, "#/draft/old-draft");

  router.state.location = { pathname: "/", searchStr: "" };
  ui.checkRoute();
  assert.equal(ui.routeHint(), "__NEW__");
  assert.equal(ui.currentThreadId(), "__NEW__");
  assert.equal(ui.state.threadId, "__NEW__");
  assert.equal(ui.state.connected, false);
});

for (const source of ["storage", "fiber"]) for (const candidate of ["hash", "router", "pathname"]) test(`Round-2 P2 #5 environment-prefixed draft stays isolated until in-place promotion (${source}, ${candidate})`, async () => {
  const environmentId = "remote:west", draftId = "draft:active/7", threadId = "thread:promoted/7", calls = [];
  const route = `${candidate === "router" ? "" : "/"}_t3_env_/${encodeURIComponent(environmentId)}/draft/${encodeURIComponent(draftId)}`;
  const store = { promotedDraftRedirects: {} }, props = { draftId, isServerThread: false, threadId };
  const host = { __reactFiber$fixture: { memoizedProps: props } };
  const href = `t3code://app/${candidate === "hash" ? `#${route}` : candidate === "pathname" ? route : ""}`;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    return action === "hub:getContext" ? { environmentId, threadId, projectRoot: "/promoted-project" } : { threadId, steps: [{ text: "promoted environment plan" }] };
  }, {
    location: { pathname: candidate === "pathname" ? route : "/", hash: candidate === "hash" ? `#${route}` : "", href },
    window: candidate === "router" ? { __TSR_ROUTER__: { state: { location: { pathname: route } } } } : {},
    localStorage: { getItem: (key) => key === "t3code:composer-drafts:v1" ? JSON.stringify({ state: store }) : null, setItem() {} },
    document: { getElementById: (id) => source === "fiber" && id === "root" ? host : null },
  });
  Object.assign(ui.state, { connected: true, threadId: "old-thread", projectRoot: "/old-project", context: { environmentId: "old-environment", threadId: "old-thread", projectRoot: "/old-project" } });
  ui.setCurrentRoute();
  assert.equal(ui.routeHint(), route); assert.equal(ui.currentThreadId(), "__NEW__");
  await ui.refreshContext(); await ui.pollBoard();
  assert.equal(calls.length, 0, "an unpromoted prefixed draft never requests context or a plan for the previous project");
  assert.equal(ui.state.connected, false); assert.equal(ui.state.context, null); assert.equal(ui.state.projectRoot, null);
  assert.equal(ui.state.threadId, "__NEW__"); assert.equal(ui.cache.board, null);
  const before = ui.routeKey();
  if (source === "storage") store.promotedDraftRedirects[draftId] = { environmentId: "   ", threadId };
  else props.isServerThread = true;
  const promoted = `/_t3_env_/${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`;
  assert.equal(ui.routeHint(), promoted, "promotion without an environment in the ref uses the decoded path environment");
  assert.notEqual(ui.routeKey(), before);
  ui.checkRoute(); await new Promise(setImmediate);
  assert.equal(ui.sandbox.location.href, href, "promotion does not require navigating away from the draft URL");
  assert.equal(ui.state.connected, true); assert.equal(ui.state.threadId, threadId); assert.equal(ui.state.projectRoot, "/promoted-project");
  assert.equal(ui.boardMismatch(), false); assert.equal(ui.projectContextReady(), true);
  const contextCall = calls.find((entry) => entry.action === "hub:getContext");
  assert.equal(contextCall.payload.routeHint, promoted);
  assert.equal(contextCall.payload.threadHint, `t3code://app/#${promoted}`);
  assert.ok(calls.some((entry) => entry.action === "board:get" && entry.payload.projectRoot === "/promoted-project" && entry.payload.threadId === threadId && entry.payload.strictThreadMatch === true));
  ui.setPlanPopover(true);
  assert.match(ui.nodes.get("#t3-hub-live-board").innerHTML, /promoted environment plan/);
});

for (const malformed of ["environment", "draft"]) test(`Round-2 P2 #5 malformed prefixed draft ${malformed} cannot promote or fetch old context`, async () => {
  const calls = [], route = `/_t3_env_/${malformed === "environment" ? "%E0%A4%A" : "remote%3Awest"}/draft/${malformed === "draft" ? "%E0%A4%A" : "draft-a"}`;
  const ui = harness(async (action) => { calls.push(action); return {}; }, {
    location: { pathname: "/", hash: `#${route}`, href: `t3code://app/#${route}` },
    localStorage: { getItem: () => JSON.stringify({ promotedDraftRedirects: { "draft-a": { environmentId: "remote:west", threadId: "server-thread" }, "%E0%A4%A": { threadId: "server-thread" } } }), setItem() {} },
  });
  ui.state.context = { environmentId: "old", threadId: "old-thread", projectRoot: "/old-project" };
  assert.equal(ui.routeHint(), route); assert.equal(ui.currentThreadId(), "__NEW__");
  await ui.refreshContext();
  assert.equal(calls.length, 0); assert.equal(ui.state.context, null); assert.equal(ui.state.connected, false);
});

test("Round-2 P2 #5 an explicit promoted environment takes precedence over the draft path", () => {
  const ui = harness(undefined, {
    location: { pathname: "/", hash: "#/_t3_env_/path%3Aenvironment/draft/draft-a" },
    localStorage: { getItem: () => JSON.stringify({ promotedDraftRedirects: { "draft-a": { environmentId: "ref:environment", threadId: "server-thread" } } }), setItem() {} },
  });
  assert.equal(ui.routeHint(), "/_t3_env_/ref%3Aenvironment/server-thread");
});

for (const kind of ["threadRef", "activeThreadKey", "thread"]) test(`promoted draft Fiber fallback accepts only matching server props (${kind})`, () => {
  const environmentId = "6ee0c274-d218-41d6-b277-cbfc803dfbc0", threadId = "fiber-thread", draftId = "current-draft";
  const props = { draftId, isServerThread: true, environmentId, [kind]: kind === "threadRef" ? { environmentId, threadId } : kind === "thread" ? { id: threadId } : `${environmentId}:${threadId}` };
  const fiber = { memoizedProps: { draftId: "another-draft", isServerThread: true, threadRef: { environmentId, threadId: "other-thread" } }, child: { memoizedProps: props } };
  const host = { __reactContainer$fixture: { current: fiber } };
  const ui = harness(undefined, { location: { pathname: "/", hash: `#/draft/${draftId}`, href: `t3code://app/#/draft/${draftId}` }, document: { getElementById: (id) => id === "root" ? host : null } });
  assert.equal(ui.routeHint(), `/_t3_env_/${environmentId}/${threadId}`); assert.equal(ui.currentThreadId(), threadId);
  props.isServerThread = false; assert.equal(ui.currentThreadId(), "__NEW__");
  props.isServerThread = true; props.draftId = "another-draft"; assert.equal(ui.currentThreadId(), "__NEW__");
});

test("promoted draft Fiber walk is bounded to 400 nodes and tolerates invalid or denied storage", () => {
  const props = { draftId: "bounded-draft", isServerThread: true, threadRef: { threadId: "fiber-thread" } }, start = {};
  let leaf = start; for (let index = 1; index < 400; index++) leaf = leaf.child = {};
  leaf.child = { memoizedProps: props, sibling: start };
  const ui = harness(undefined, { location: { pathname: "/", hash: "#/draft/bounded-draft" }, document: { getElementById: () => ({ __reactFiber$fixture: start }) }, localStorage: { getItem() { throw new Error("storage denied"); }, setItem() {} } });
  assert.equal(ui.currentThreadId(), "__NEW__", "node 401 must not be inspected");
  leaf.memoizedProps = props;
  assert.equal(ui.currentThreadId(), "fiber-thread"); assert.equal(ui.routeHint(), "/fiber-thread");
  ui.sandbox.localStorage.getItem = () => "{invalid JSON";
  assert.equal(ui.currentThreadId(), "fiber-thread", "invalid persisted data must still permit a verified matching Fiber");
});

for (const source of ["memoizedProps", "pendingProps", "memoizedState", "hookState"]) {
  test(`promoted draft uses direct T3 v0.1.10 thread fields from the same Fiber (${source})`, () => {
    const draftId = "real-t3-draft", environmentId = "env:local/1", threadId = "thread:delegated-task:command%3A7";
    const props = { draftId, isServerThread: true, environmentId, threadId, activeThreadKey: "wrong-env:wrong-thread" };
    const fiber = source === "hookState" ? { memoizedState: { memoizedState: null, next: { memoizedState: props } } } : { [source]: props };
    const ui = harness(undefined, { location: { pathname: "/", hash: `#/draft/${draftId}` }, document: { getElementById: () => ({ __reactFiber$fixture: fiber }) } });
    assert.equal(ui.routeHint(), `/_t3_env_/${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`);
    assert.equal(ui.currentThreadId(), threadId);
    props.isServerThread = false;
    assert.equal(ui.currentThreadId(), "__NEW__", "a matching draft ID alone does not prove promotion");
  });
}

for (const activeThreadKey of ["env-1:thread:delegated-task:command%3A7", "thread:delegated-task:command%3A7"]) {
  test(`promoted draft parses the first activeThreadKey separator without truncating thread IDs (${activeThreadKey})`, () => {
    const draftId = "key-draft", threadId = "thread:delegated-task:command%3A7";
    const fiber = { memoizedProps: { draftId, isServerThread: true, activeThreadKey, environmentId: "explicit-environment" } };
    const ui = harness(undefined, { location: { pathname: "/", hash: `#/draft/${draftId}` }, document: { getElementById: () => ({ __reactContainer$fixture: fiber }) } });
    assert.equal(ui.routeHint(), `/_t3_env_/${activeThreadKey.startsWith("thread:") ? "explicit-environment" : "env-1"}/${encodeURIComponent(threadId)}`);
    assert.equal(ui.currentThreadId(), threadId);
  });
}

for (const kind of ["bare-key", "known-environment-slash-key", "uuid-slash-key"]) {
  test(`promoted draft keeps existing environment-aware key compatibility (${kind})`, () => {
    const environmentId = kind === "uuid-slash-key" ? "6ee0c274-d218-41d6-b277-cbfc803dfbc0" : "env-1", threadId = "fiber-thread", draftId = "compatible-key-draft";
    const props = { draftId, isServerThread: true, activeThreadKey: kind === "bare-key" ? threadId : `${environmentId}/${threadId}` };
    if (kind !== "uuid-slash-key") props.environmentId = environmentId;
    const ui = harness(undefined, { location: { pathname: "/", hash: `#/draft/${draftId}` }, document: { getElementById: () => ({ __reactFiber$fixture: { memoizedProps: props } }) } });
    assert.equal(ui.routeHint(), `/_t3_env_/${environmentId}/${threadId}`);
    assert.equal(ui.currentThreadId(), threadId);
  });
}

for (const wrapped of [false, true]) for (const cleanup of [false, true]) {
  test(`promoted draft reads native drafts/promotedDraftRedirects (${wrapped ? "persisted state" : "flat store"}, ${cleanup ? "draft deleted" : "draft present"})`, async () => {
    const draftId = "native-store-draft", environmentId = "env-1", threadId = "thread:delegated-task:command%3A7";
    const ref = { environmentId, threadId }, route = `/_t3_env_/${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`, calls = [];
    const store = cleanup ? { drafts: {}, promotedDraftRedirects: { [draftId]: ref } } : { drafts: { [draftId]: { promotedTo: ref } } };
    const ui = harness(async (action, payload) => {
      calls.push({ action, payload });
      return action === "hub:getContext" ? { ...ref, projectRoot: "/fixture" } : { steps: [] };
    }, { location: { pathname: "/", hash: `#/draft/${draftId}`, href: `t3code://app/#/draft/${draftId}` }, localStorage: { getItem: (key) => key === "t3code:composer-drafts:v1" ? JSON.stringify(wrapped ? { state: store } : store) : null, setItem() {} } });
    assert.equal(ui.routeHint(), route);
    assert.equal(ui.currentThreadId(), threadId);
    await ui.refreshContext();
    const contextCall = calls.find((entry) => entry.action === "hub:getContext");
    assert.equal(contextCall.payload.routeHint, route);
    assert.equal(contextCall.payload.threadHint, `t3code://app/#${route}`);
    assert.equal(ui.state.connected, true);
    assert.equal(ui.state.threadId, threadId);
  });
}

for (const key of ["__reactContainer$fixture", "__reactFiber$fixture"]) for (const attachment of ["root", "descendant"]) {
  test(`promoted draft inspects the committed FiberRoot and ignores an older server tree (${key}, ${attachment})`, () => {
    const draftId = "double-buffered-draft", environmentId = "env-1", threadId = "old-server-thread";
    const oldChild = { memoizedProps: { draftId, isServerThread: true, environmentId, threadId, threadRef: { environmentId, threadId } } };
    const committedChild = { memoizedProps: { draftId, isServerThread: false, environmentId, threadId } };
    const oldRoot = { child: oldChild }, committedRoot = { child: committedChild }, fiberRoot = { current: committedRoot };
    oldChild.return = oldRoot; committedChild.return = committedRoot;
    oldRoot.stateNode = committedRoot.stateNode = fiberRoot;
    oldRoot.alternate = committedRoot; committedRoot.alternate = oldRoot;
    const host = { [key]: attachment === "root" ? oldRoot : oldChild };
    const ui = harness(undefined, { location: { pathname: "/", hash: `#/draft/${draftId}` }, document: { getElementById: () => host } });
    assert.equal(ui.currentThreadId(), "__NEW__", "the old tree's promotion must not override the committed tree");
    assert.equal(ui.routeHint(), `/draft/${draftId}`);
    committedChild.memoizedProps.isServerThread = true;
    assert.equal(ui.routeHint(), `/_t3_env_/${environmentId}/${threadId}`, "promotion in the current tree is still detected");
  });
}

for (const tab of ["skills", "memory"]) {
  test(`late Project A context after a draft hash change is discarded before checkRoute runs (${tab})`, async () => {
    const calls = [];
    let finishContext;
    const ui = harness(async (action, payload) => {
      calls.push({ action, payload });
      if (action === "hub:getContext") return new Promise((resolve) => { finishContext = resolve; });
      return {};
    });
    Object.assign(ui.state, { open: true, tab, connected: true, projectRoot: "/project-a", threadId: "thread-a", context: { projectRoot: "/project-a", threadId: "thread-a", project: { name: "Project A" } } });
    ui.setCurrentRoute();
    const pending = ui.refreshContext();
    Object.assign(ui.sandbox.location, { pathname: "/", hash: "#/draft/draft-b", href: "t3code://app/#/draft/draft-b" });
    // Deliberately resolve before the hashchange listener / route timer runs.
    finishContext({ projectRoot: "/project-a", threadId: "thread-a", project: { name: "Project A" } });
    await pending;
    await new Promise(setImmediate);
    assert.equal(ui.state.connected, false);
    assert.equal(ui.state.context, null);
    assert.equal(ui.state.projectRoot, null);
    assert.equal(ui.state.threadId, "__NEW__");
    assert.equal(ui.isContextLoading(), false);
    assert.equal(ui.routeScope().cached, ui.routeScope().current);
    assert.deepEqual(calls.map((entry) => entry.action), ["hub:getContext"], "neither draft lookup nor Project A tab RPCs may start");
    assert.doesNotMatch(ui.root.querySelector(".hub-header").innerHTML, /Project A/);
    for (const key of ["connections", "memory", "overview", "worktree", "board"]) assert.equal(ui.cache[key], null);
  });
}

for (const outcome of ["resolve", "reject"]) {
  test(`stale Project A context ${outcome} starts the new route without clearing its loading state`, async () => {
    const calls = [];
    let finishA, finishB;
    const ui = harness(async (action, payload) => {
      calls.push({ action, payload });
      if (action !== "hub:getContext") return {};
      return new Promise((resolve, reject) => {
        if (payload.routeHint === "/threads/thread-a") finishA = () => outcome === "resolve" ? resolve({ projectRoot: "/project-a", threadId: "thread-a" }) : reject(new Error("Project A failed late"));
        else finishB = resolve;
      });
    });
    ui.setCurrentRoute();
    const pending = ui.refreshContext();
    Object.assign(ui.sandbox.location, { pathname: "/threads/thread-b", href: "https://fixture.test/threads/thread-b" });
    finishA(); await pending;
    assert.equal(typeof finishB, "function", "a route change missed by the listener must be processed immediately");
    assert.equal(ui.state.connected, false);
    assert.equal(ui.state.context, null);
    assert.equal(ui.state.projectRoot, null);
    assert.equal(ui.state.threadId, "thread-b");
    assert.equal(ui.isContextLoading(), true, "the old request must not finish the new request's loading state");
    finishB({ projectRoot: "/project-b", threadId: "thread-b" });
    await new Promise(setImmediate);
    assert.equal(ui.state.projectRoot, "/project-b");
    assert.equal(ui.state.connected, true);
    assert.equal(ui.isContextLoading(), false);
    assert.ok(!calls.some((entry) => entry.action !== "hub:getContext" && entry.payload.projectRoot === "/project-a"));
  });
}

for (const source of ["search", "href", "router"]) for (const outcome of ["resolve", "reject"]) test(`Round-2 P2 #1 late context ${outcome} after ${source} environment switch is rejected before route listeners run`, async () => {
  const envA = "environment-a", envB = "environment-b", calls = [];
  const query = (env) => `?environmentId=${env}`;
  let finishA, finishB, contextCalls = 0;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action !== "hub:getContext") return { threadId: "thread-a", steps: [] };
    return new Promise((resolve, reject) => {
      if (++contextCalls === 1) finishA = () => outcome === "resolve" ? resolve({ environmentId: envA, projectRoot: "/project-a", threadId: "thread-a" }) : reject(new Error("Environment A failed late"));
      else finishB = resolve;
    });
  }, {
    location: { search: source === "search" ? query(envA) : "", href: `https://fixture.test/threads/thread-a${source === "href" ? query(envA) : ""}` },
    window: source === "router" ? { __TSR_ROUTER__: { state: { location: { pathname: "/threads/thread-a", searchStr: query(envA) } } } } : {},
  });
  ui.setCurrentRoute();
  const requestedRoute = ui.routeHint(), previousKey = ui.routeKey(), pending = ui.refreshContext();
  if (source === "search") ui.sandbox.location.search = query(envB);
  else if (source === "href") ui.sandbox.location.href = `https://fixture.test/threads/thread-a${query(envB)}`;
  else ui.sandbox.window.__TSR_ROUTER__.state.location.searchStr = query(envB);
  assert.equal(ui.routeHint(), requestedRoute, "the pathname and hash deliberately stay unchanged");
  // No hashchange, router callback, checkRoute or timer has run yet.
  finishA(); await pending;
  assert.equal(typeof finishB, "function", "the stale completion must immediately refresh the live URL scope");
  assert.notEqual(ui.routeKey(), previousKey, "routeKey must also observe search-only and router-only changes");
  assert.equal(ui.state.connected, false); assert.equal(ui.state.context, null); assert.equal(ui.state.projectRoot, null);
  assert.equal(ui.state.contextError, "", "the old environment's failure must not replace the new request's status");
  assert.equal(ui.isContextLoading(), true, "the old completion must not finish the new request");
  assert.equal(calls.filter((entry) => entry.action === "board:get").length, 0);
  finishB({ environmentId: envB, projectRoot: "/project-b", threadId: "thread-a" });
  await new Promise(setImmediate);
  assert.equal(ui.state.connected, true); assert.equal(ui.state.projectRoot, "/project-b"); assert.equal(ui.state.context.environmentId, envB);
  assert.equal(ui.isContextLoading(), false, "resolving context on an unchanged URL must not invalidate its own identity");
  assert.ok(calls.some((entry) => entry.action === "board:get" && entry.payload.projectRoot === "/project-b"));
  assert.ok(!calls.some((entry) => entry.action !== "hub:getContext" && entry.payload.projectRoot === "/project-a"));
});



test("unpromoted draft with stale row IDs, other redirects and unrelated server Fibers stays isolated", async () => {
  const calls = [], environmentId = "6ee0c274-d218-41d6-b277-cbfc803dfbc0", draftId = "unpromoted";
  const store = { state: { draftThreadsByThreadKey: { [draftId]: { environmentId, threadId: "old-server", projectId: "old-project", promotedTo: null } }, promotedDraftRedirects: { another: { environmentId, threadId: "other-server" } } } };
  const host = { __reactFiber$fixture: { memoizedProps: { draftId, isServerThread: false, threadRef: { environmentId, threadId: "old-server" } }, child: { memoizedProps: { draftId: "another", isServerThread: true, threadRef: { environmentId, threadId: "other-server" } } } } };
  const ui = harness(async (action, payload) => { calls.push({ action, payload }); return { ok: false, error: "无法确认新会话所属项目，请先选择项目" }; }, { location: { pathname: "/", hash: `#/draft/${draftId}`, href: `t3code://app/#/draft/${draftId}` }, localStorage: { getItem: (key) => key === "t3code:composer-drafts:v1" ? JSON.stringify(store) : null, setItem() {} }, document: { getElementById: (id) => id === "root" ? host : null } });
  ui.state.context = { environmentId, threadId: "old-server", projectRoot: "/old-project" };
  assert.equal(ui.currentThreadId(), "__NEW__"); assert.equal(ui.routeHint(), `/draft/${draftId}`);
  await ui.refreshContext();
  assert.equal(ui.state.threadId, "__NEW__"); assert.equal(ui.state.connected, false); assert.equal(ui.state.projectRoot, null);
  await ui.pollBoard();
  assert.equal(calls.filter((entry) => entry.action.startsWith("board:")).length, 0);
  assert.equal(calls.length, 0, "an unpromoted draft never asks the backend for the previous project's context");
  assert.equal(ui.cache.board, null);
});

test("promoted draft router and pathname candidates resolve without borrowing stale context", async () => {
  for (const candidate of ["router", "pathname"]) {
    const route = "/draft/no-environment", ui = harness(undefined, { location: { pathname: candidate === "pathname" ? route : "/", hash: "" }, window: candidate === "router" ? { __TSR_ROUTER__: { state: { location: { pathname: route } } } } : {}, localStorage: { getItem: (key) => key === "t3code:composer-drafts:v1" ? JSON.stringify({ promotedDraftRedirects: { "no-environment": { threadId: "thread:local" } } }) : null, setItem() {} } });
    ui.state.context = { threadId: "stale-thread" };
    assert.equal(ui.routeHint(), "/thread%3Alocal"); assert.equal(ui.currentThreadId(), "thread:local");
  }
});




test("memory list/detail, version rollback and recall show local YYYY-MM-DD HH:mm", () => {
  const ui = harness();
  confirmMemoryProject(ui);
  const timestamp = new Date(2026, 10, 15, 22, 55, 37).toISOString();
  assert.equal(ui.formatExactTime(timestamp), "2026-11-15 22:55");
  assert.equal(ui.formatExactTime(timestamp, true), "2026-11-15 22:55:37");
  assert.match(ui.formatExactTime(0), /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/);
  assert.equal(ui.formatExactTime(null), "");
  assert.equal(ui.formatExactTime("not a date"), "未知");
  const item = { id: "precise-time", title: "主题与排版约定", content: "纯白默认", updatedAt: timestamp, lastRecalledAt: timestamp, version: 2, history: [{ version: 1, timestamp, content: "old" }] };
  Object.assign(ui.state, { tab: "memory", selectedMemory: item.id, historyExpanded: { [`/fixture\u0000${item.id}`]: true } });
  ui.cache.memory = { items: [item] };
  ui.renderMemoryList();
  const html = ui.nodes.get("#t3-hub-memory-list").innerHTML;
  assert.ok([...html.matchAll(/2026-11-15 22:55<\/time>/g)].length >= 4, html);
  assert.match(html, /title="2026-11-15 22:55:37"/);
  assert.ok(html.includes("最近召回"));
  assert.ok(html.includes("v1"));
  assert.match(html, /class="hub-history-list" >/, "revision history is expanded and its exact time is visible");
});




test("memory-only navigation loads its live data without requesting hidden catalogs", async () => {
  const calls = [], ui = harness(async (action) => { calls.push(action); return { items: [], agents: [] }; });
  confirmMemoryProject(ui);
  ui.renderChrome();
  const tabs = ui.root.querySelector(".hub-tabs").innerHTML;
  assert.deepEqual([...tabs.matchAll(/data-tab="([^"]+)"/g)].map((match) => match[1]), ["memory"]);
  await ui.loadTab();
  assert.ok(calls.includes("memory:connections"));
  assert.ok(calls.includes("memory:list"));
  assert.doesNotMatch(calls.join(" "), /mcp:list|skills:list|plugins:list|hooks:list|subagents:list|memory:dream|orchestration/);
  assert.doesNotMatch(drawerSource, /listen\(document,\s*"(?:input|focusin|click|keyup|keydown)"[^;]*onComposer/);
});

for (const change of ["thread", "environment", "project"]) test(`Round-3 #1 scope switch clears the whole project context synchronously (${change})`, async () => {
  const calls = [];
  let finishContext;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:getContext") return new Promise(resolve => { finishContext = resolve; });
    return { threadId: payload.threadId, steps: [] };
  });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId: "thread-a", projectRoot: "/project-a", context: { environmentId: "env-a", threadId: "thread-a", projectRoot: "/project-a" } });
  for (const key of ["connections", "overview", "memory", "worktree", "board"]) ui.cache[key] = { private: "project-a" };
  ui.setCurrentRoute();
  if (change === "thread") Object.assign(ui.sandbox.location, { pathname: "/threads/thread-b", href: "https://fixture.test/threads/thread-b" });
  else ui.sandbox.location.search = change === "environment" ? "?environmentId=env-b" : "?projectRoot=%2Fproject-b";
  ui.checkRoute();
  assert.equal(ui.isContextLoading(), true);
  assert.equal(ui.state.connected, false);
  assert.equal(ui.state.context, null);
  assert.equal(ui.state.projectRoot, null, "the previous root must disappear before getContext settles");
  assert.equal(ui.state.contextError, "");
  assert.equal(ui.projectContextReady(), false);
  for (const key of ["connections", "overview", "memory", "worktree", "board"]) assert.equal(ui.cache[key], null);
  assert.deepEqual(calls.map(call => call.action), ["hub:getContext"]);
  finishContext({ environmentId: "env-b", threadId: change === "thread" ? "thread-b" : "thread-a", projectRoot: "/project-b" });
  await new Promise(setImmediate);
  assert.equal(ui.state.projectRoot, "/project-b");
  assert.equal(ui.projectContextReady(), true);
});

test("removed background catalog loader is not exposed", () => {
  const ui = harness();
  assert.equal(ui.primeCatalogs, undefined);
});

const round3PromotedKeys = [
  { name: "thread key with explicit environment", props: { environmentId: "remote:west", activeThreadKey: "thread:one" }, environmentId: "remote:west", threadId: "thread:one" },
  { name: "thread key with nested environment", props: { thread: { environmentId: "remote:west" }, activeThreadKey: "thread:one" }, environmentId: "remote:west", threadId: "thread:one" },
  { name: "thread key with path environment", pathEnv: "remote:west", props: { activeThreadKey: "thread:one" }, environmentId: "remote:west", threadId: "thread:one" },
  { name: "colon key with colon environment", props: { environmentId: "remote:west", activeThreadKey: "remote:west:thread:one" }, environmentId: "remote:west", threadId: "thread:one" },
  { name: "slash key with colon environment", props: { environmentId: "remote:west", activeThreadKey: "remote:west/thread:one" }, environmentId: "remote:west", threadId: "thread:one" },
  { name: "colon key with path environment", pathEnv: "remote:west", props: { activeThreadKey: "remote:west:thread:one" }, environmentId: "remote:west", threadId: "thread:one" },
  { name: "slash key without explicit environment", props: { activeThreadKey: "remote:west/thread:one" }, environmentId: "remote:west", threadId: "thread:one" },
  { name: "legacy colon separator", props: { activeThreadKey: "remote:thread:one" }, environmentId: "remote", threadId: "thread:one" },
  { name: "bare thread with explicit environment", props: { environmentId: "remote:west", activeThreadKey: "one" }, environmentId: "remote:west", threadId: "one" },
  { name: "thread without environment", props: { activeThreadKey: "thread:one" }, environmentId: "", threadId: "thread:one" },
  { name: "threads environment", props: { environmentId: "threads", activeThreadKey: "thread:one" }, environmentId: "threads", threadId: "thread:one" },
  { name: "chat environment", props: { environmentId: "_chat", activeThreadKey: "_chat:thread:one" }, environmentId: "_chat", threadId: "thread:one" },
  { name: "literal percent and slash", props: { environmentId: "remote:west/1", activeThreadKey: "remote:west/1:thread:one/7%3A" }, environmentId: "remote:west/1", threadId: "thread:one/7%3A" },
];

for (const entry of round3PromotedKeys) test(`Round-3 #2 #3 #5 promoted key preserves identity and uses the canonical RPC route (${entry.name})`, async () => {
  const calls = [], draftId = "round-3-draft", { environmentId, threadId } = entry;
  const props = { draftId, isServerThread: true, ...entry.props };
  const raw = `${entry.pathEnv ? `/_t3_env_/${encodeURIComponent(entry.pathEnv)}` : ""}/draft/${draftId}`;
  const canonical = `${environmentId ? `/_t3_env_/${encodeURIComponent(environmentId)}` : ""}/${encodeURIComponent(threadId)}`;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    return action === "hub:getContext" ? { environmentId, threadId, projectRoot: "/promoted-project" } : { threadId, steps: [] };
  }, { location: { pathname: "/", hash: `#${raw}`, href: `t3code://app/#${raw}` }, document: { getElementById: () => ({ __reactFiber$fixture: { memoizedProps: props } }) } });
  ui.state.context = { environmentId: "stale-environment", threadId: "stale-thread", projectRoot: "/stale-project" };
  assert.equal(ui.routeHint(), canonical);
  assert.equal(ui.currentThreadId(), threadId);
  await ui.refreshContext();
  const contextCall = calls.find(call => call.action === "hub:getContext");
  assert.equal(contextCall.payload.routeHint, canonical);
  assert.equal(contextCall.payload.threadHint, `t3code://app/#${canonical}`);
  assert.equal(ui.state.threadId, threadId);
  assert.equal(ui.boardMismatch(), false);
  assert.equal(ui.projectContextReady(), true);
  if (environmentId) { ui.state.context.environmentId = "another-environment"; assert.equal(ui.boardMismatch(), true); }
});

for (const prefix of ["/_t3_env_/", "_t3_env_/"]) for (const environmentId of ["remote:west", "threads", "_chat"]) test(`Round-3 #3 #10 currentThreadId decodes explicit environment routes before wrapper matching (${prefix}${environmentId})`, () => {
  const threadId = "thread:one/7%3A", route = `${prefix}${encodeURIComponent(environmentId)}/${encodeURIComponent(threadId)}`;
  const ui = harness(undefined, { location: { pathname: "/", hash: `#${route}` } });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId, projectRoot: "/fixture", context: { environmentId, threadId, projectRoot: "/fixture" } });
  ui.setCurrentRoute();
  assert.equal(ui.currentThreadId(), threadId);
  assert.equal(ui.boardMismatch(), false);
  assert.equal(ui.projectContextReady(), true);
});

for (const route of ["/_t3_env_/%E0%A4%A/thread-a", "/_t3_env_/threads/%E0%A4%A", "/_t3_env_/remote%3Awest/%ZZ", "/_t3_env_//thread-a", "/_t3_env_/remote%3Awest//thread-a", "/_t3_env_/remote%3Awest/thread-a//", "/_t3_env_/remote%3Awest/", "/_t3_env_/"]) test(`Round-3 #3 #10 malformed explicit routes fail closed (${route})`, async () => {
  const calls = [], ui = harness(async action => { calls.push(action); return {}; }, { location: { pathname: "/", hash: `#${route}` } });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId: "thread-a", projectRoot: "/fixture", context: { environmentId: "remote:west", threadId: "thread-a", projectRoot: "/fixture" } });
  ui.setCurrentRoute();
  assert.equal(ui.currentThreadId(), "__ROUTE_invalid__");
  assert.equal(ui.boardMismatch(), true);
  assert.equal(ui.projectContextReady(), false);
  await ui.pollBoard(); await ui.loadMemories();
  assert.equal(calls.length, 0);
});

test("Round-3 #10 explicit wrapper-named environments decode once; query URLs do not create empty path segments", () => {
  const ui = harness(undefined, { location: { pathname: "/", hash: "#/_t3_env_/%74hreads/thread-a?return=https://fixture.test//next" } });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId: "thread-a", projectRoot: "/fixture", context: { environmentId: "threads", threadId: "thread-a", projectRoot: "/fixture" } });
  ui.setCurrentRoute();
  assert.equal(ui.currentThreadId(), "thread-a");
  assert.equal(ui.boardMismatch(), false);
  assert.equal(ui.projectContextReady(), true);
});

for (const prefix of ["", "_t3_env_/"]) for (const wrapper of ["projects", "project", "workspaces", "workspace"]) for (const action of ["draft", "new"]) test(`Round-3 #11 verified project draft remains usable with scoped routing (${prefix}${wrapper}/${action})`, async () => {
  const projectId = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb", route = `/${prefix}${wrapper}/${projectId}/${action}/new-a`, calls = [];
  const ui = harness(async (rpc, payload) => { calls.push({ rpc, payload }); return { threadId: "__NEW__", steps: [] }; }, { location: { pathname: "/", hash: `#${route}`, href: `t3code://app/#${route}` } });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId: "__NEW__", projectRoot: "/verified-draft", context: { threadId: "__NEW__", projectId, projectRoot: "/verified-draft", draftProjectVerified: true } });
  ui.setCurrentRoute();
  assert.equal(ui.currentThreadId(), "__NEW__");
  assert.equal(ui.boardMismatch(), false);
  assert.equal(ui.projectContextReady(), true);
  const workspace = wrapper.startsWith("workspace"), parts = ui.parseScopeParts();
  assert.equal(workspace ? parts.pWs : parts.pProj, projectId);
  assert.equal(await ui.pollBoard(), true);
  assert.equal(calls[0].payload.projectRoot, "/verified-draft");
  assert.equal(calls[0].payload.threadId, "__NEW__");
  assert.equal(calls[0].payload.strictThreadMatch, true);
  const before = ui.routeScope().current;
  ui.sandbox.location.hash = `#${route}?${workspace ? "workspaceId" : "projectId"}=${projectId}`;
  assert.equal(ui.routeScope().current, before, "redundant scope queries do not invalidate a verified draft");
  ui.state.context.draftProjectVerified = false;
  assert.equal(ui.boardMismatch(), true);
  ui.state.context.draftProjectVerified = true; ui.state.context.projectId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
  assert.equal(ui.boardMismatch(), true, "another project's verified draft is never accepted");
});

for (const operation of ["create", "save", "delete", "promote", "consolidate", "rollback", "pin"]) test(`Round-3 #1 current-project memory ${operation} cannot use a root from an unprocessed route`, async () => {
  const calls = [], ui = harness(async (action, payload) => { calls.push({ action, payload }); return { item: { id: "memory-a" }, items: [] }; });
  ui.ready();
  Object.assign(ui.state, { connected: true, threadId: "thread-a", projectRoot: "/project-a", context: { threadId: "thread-a", projectRoot: "/project-a" }, memoryProject: "current", tab: "board" });
  ui.cache.memory = { items: [{ id: "memory-a", title: "Memory", content: "Project A memory", scope: "project" }] };
  ui.snapshot().drafts.__new = { title: "New memory", content: "New project memory", scope: "project" };
  ui.setCurrentRoute();
  ui.sandbox.location.search = "?projectRoot=%2Fproject-b";
  assert.equal(ui.projectContextReady(), false);
  if (operation === "create") await ui.saveMemory(null);
  if (operation === "save") await ui.saveMemory("memory-a");
  if (operation === "delete") await ui.deleteMemory("memory-a");
  if (operation === "promote") await ui.promoteMemory("memory-a");
  if (operation === "consolidate") await ui.consolidateMemory();
  if (operation === "rollback") await ui.rollbackMemory("memory-a", 1, "revision-a");
  if (operation === "pin") { clickSettingsAction(ui, { action: "pin-memory", id: "memory-a" }); await new Promise(setImmediate); }
  assert.equal(calls.length, 0);
  assert.match(ui.root.querySelector(".hub-toast").innerHTML, /当前项目/);
});

test("current project writes always carry the confirmed root and never a global scope", async () => {
  const calls = [], ui = harness(async (action, payload) => { calls.push({ action, payload }); return { item: { id: "memory-a" }, items: [] }; });
  confirmMemoryProject(ui, "/project-a");
  ui.state.tab = "board";
  ui.cache.memory = { items: [{ id: "memory-a", title: "Memory", content: "Project memory", scope: "project" }] };
  await ui.saveMemory("memory-a");
  const write = calls.find(call => call.action === "memory:save");
  assert.ok(write);
  assert.equal(write.payload.projectRoot, "/project-a");
  assert.equal(write.payload.scope, "project");
  assert.equal("projectSlug" in write.payload, false);
  assert.equal(write.payload.projectRoot === null, false);
});

test("restored global memory draft is rebound to the confirmed current project before saving", async () => {
  const calls = [];
  const ui = harness(async (action, payload) => { calls.push({ action, payload }); return action === "memory:save" ? { item: { id: "saved-current" } } : { items: [], total: 0 }; }, {
    window: { __t3SidecarHub: { snapshot: () => ({ scope: "global", memoryProject: "global", memoryScope: "global", drafts: { __new: { open: true, scope: "global", title: "Migrated note", content: "Saved only in the confirmed project" } } }) } },
  });
  confirmMemoryProject(ui, "/project-current");
  ui.renderMemory();
  const form = ui.nodes.get("#t3-hub-new-memory").innerHTML;
  assert.match(form, /本项目共享/);
  assert.doesNotMatch(form, /全局通用|Global/);
  await ui.saveMemory(null);
  const write = calls.find(call => call.action === "memory:save");
  assert.ok(write);
  assert.equal(write.payload.projectRoot, "/project-current");
  assert.equal(write.payload.scope, "project");
  assert.equal("projectSlug" in write.payload, false);
});

test("provider setup prompt routes by detected host, binds custom Claude config dirs, and warns on Magpie/conflict", async () => {
  const copied = [];
  const ui = harness(undefined, { window: { navigator: { clipboard: { writeText: async (value) => copied.push(value) } } } });
  ui.cache.agentAccess = {
    enabled: true,
    setupSummary: {
      configured: 0, missing: 1, conflict: 1, unsupported: 0, unknown: 0, pending: 1, runtime: "unverified",
      providers: [
        { instanceId: "personal", displayName: "Personal", host: "claude", customConfigDir: false, status: "missing", reason: "entry_missing" },
        { instanceId: "work", displayName: "Work", host: "claude", customConfigDir: true, status: "pending", reason: "claude_home_not_ready" },
        { instanceId: "magpieClaude", displayName: '<img src=x onerror=alert(1)>', host: "claude", customConfigDir: true, status: "pending", reason: "managed_by_magpie" },
        { instanceId: "conflictClaude", displayName: "Conflict Claude", host: "claude", customConfigDir: false, status: "conflict", reason: "hub_entry_custom_options" },
      ],
    },
  };
  ui.renderMemoryAgentAccess();
  const html = ui.nodes.get("#t3-hub-memory-access").innerHTML;
  assert.match(html, /data-provider-id="personal"[^>]*data-provider-host="claude"[^>]*data-provider-custom-dir="false"/);
  assert.match(html, /data-provider-id="work"[^>]*data-provider-host="claude"[^>]*data-provider-custom-dir="true"/);
  assert.match(html, /Claude 配置目录尚未就绪/);
  assert.doesNotMatch(html, /<img src=x onerror=alert\(1\)>/);

  // 1. Custom instanceId "personal" with host:"claude" gets Claude-specific prompt
  await ui.copyProviderMemorySetupPrompt("personal", "Personal");
  assert.match(copied.at(-1), /claude mcp add -s user/);
  assert.match(copied.at(-1), /~\/\.claude\.json/);
  assert.doesNotMatch(copied.at(-1), /\/Users\//);

  // 2. Custom config dir Claude instance must not offer bare `claude mcp add -s user` as a direct command
  await ui.copyProviderMemorySetupPrompt("work", "Work");
  assert.match(copied.at(-1), /CLAUDE_CONFIG_DIR=/);
  assert.match(copied.at(-1), /请勿在默认终端直接运行不带目录绑定的/);
  assert.doesNotMatch(copied.at(-1), /^\s*`claude mcp add -s user/m);

  // 3. Magpie-managed & conflict states explicitly warn to preserve existing entries
  await ui.copyProviderMemorySetupPrompt("magpieClaude", "Magpie Claude");
  assert.match(copied.at(-1), /Magpie/);
  assert.match(copied.at(-1), /保留原有 Magpie/);

  await ui.copyProviderMemorySetupPrompt("conflictClaude", "Conflict Claude");
  assert.match(copied.at(-1), /冲突/);
  assert.match(copied.at(-1), /保留原条目/);
});

test("selected_provider_disabled hides setup prompt button and never emits claude mcp add or ~/.claude.json steps", async () => {
  const copied = [];
  const ui = harness(undefined, { window: { navigator: { clipboard: { writeText: async (value) => copied.push(value) } } } });
  ui.cache.agentAccess = {
    enabled: true,
    setupSummary: {
      configured: 0, missing: 1, conflict: 0, unsupported: 0, unknown: 1, pending: 0, runtime: "unverified",
      providers: [
        { instanceId: "personal", displayName: "Personal", host: "claude", customConfigDir: false, status: "unknown", reason: "selected_provider_disabled" },
        { instanceId: "work", displayName: "Work", host: "claude", customConfigDir: false, status: "missing", reason: "entry_missing" },
      ],
    },
  };
  ui.renderMemoryAgentAccess();
  const zhHtml = ui.nodes.get("#t3-hub-memory-access").innerHTML;
  assert.match(zhHtml, /该实例已在 T3 设置中禁用，未执行自动接入/);
  assert.doesNotMatch(zhHtml, /data-action="copy-provider-memory-prompt"[^>]*data-provider-id="personal"/);
  assert.match(zhHtml, /data-action="copy-provider-memory-prompt"[^>]*data-provider-id="work"/);

  // Direct call to providerMemorySetupPrompt and copyProviderMemorySetupPrompt returns status-only guidance
  const directZh = ui.providerMemorySetupPrompt("personal", "Personal", { host: "claude", status: "unknown", reason: "selected_provider_disabled", customConfigDir: false });
  assert.match(directZh, /已在 T3 设置中禁用/);
  assert.match(directZh, /启用/);
  assert.doesNotMatch(directZh, /claude mcp add|~\/\.claude\.json|\.claude\.json|mcpServers|t3-mcp-router/);

  await ui.copyProviderMemorySetupPrompt("personal", "Personal");
  assert.equal(copied.at(-1), directZh);

  // English localization also renders disabled issue text and status-only prompt without executable steps
  ui.state.lang = "en";
  ui.renderMemoryAgentAccess();
  const enHtml = ui.nodes.get("#t3-hub-memory-access").innerHTML;
  assert.match(enHtml, /Disabled in T3 settings; skipped/);
  assert.doesNotMatch(enHtml, /data-action="copy-provider-memory-prompt"[^>]*data-provider-id="personal"/);
  const directEn = ui.providerMemorySetupPrompt("personal", "Personal", { host: "claude", status: "unknown", reason: "selected_provider_disabled", customConfigDir: true });
  assert.match(directEn, /disabled in T3 settings/i);
  assert.doesNotMatch(directEn, /claude mcp add|~\/\.claude\.json|\.claude\.json|mcpServers|t3-mcp-router|CLAUDE_CONFIG_DIR/);
});

test("topbar update pill hides on current/error, shows available/recoverable/unsupported states, and sanitizes release URLs against XSS", async () => {
  const calls = [];
  const copied = [];
  let applyGate = null;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:update:check") {
      return ui.__nextCheck;
    }
    if (action === "hub:update:apply") {
      if (applyGate) return applyGate.promise;
      return { ok: true, status: "updated", currentVersion: payload.expectedVersion };
    }
    if (action === "hub:update:config:get") {
      return { ok: true, autoHotUpdate: true, currentVersion: "1.1.0" };
    }
    if (action === "hub:update:config:set") {
      return { ok: true, autoHotUpdate: payload.autoHotUpdate };
    }
    return {};
  }, { window: { __t3HudReleaseVersion: "1.1.0", navigator: { clipboard: { writeText: async (v) => copied.push(v) } } } });

  // Hidden on idle and current
  ui.renderHudUpdatePill();
  assert.equal(ui.updateHandle.hidden, true);
  ui.__nextCheck = { ok: true, status: "current", currentVersion: "1.1.0" };
  await ui.checkHudUpdate({ background: true });
  assert.equal(ui.updateHandle.hidden, true);

  // Hidden on error
  ui.__nextCheck = { ok: false, code: "UPDATE_UNAVAILABLE" };
  await ui.checkHudUpdate({ background: true });
  assert.equal(ui.updateHandle.hidden, true);

  // Available shows ↑ v1.2.0 and clicking applies once while ignoring duplicate clicks
  ui.__nextCheck = {
    ok: true, status: "available", currentVersion: "1.1.0", availableVersion: "1.2.0",
    releaseUrl: "https://github.com/kingmaozi/t3-code-hud/releases/tag/v1.2.0",
  };
  await ui.checkHudUpdate({ background: false });
  assert.equal(ui.updateHandle.hidden, false);
  assert.equal(ui.updateHandle.classList.contains("is-available"), true);
  assert.match(ui.updateHandle.innerHTML, /↑ v1\.2\.0/);

  applyGate = Promise.withResolvers();
  const pendingApply = ui.handleHudUpdatePillClick();
  assert.equal(ui.updateHandle.getAttribute("aria-disabled"), "true");
  assert.match(ui.updateHandle.innerHTML, /hub-spinner/);
  assert.match(ui.updateHandle.innerHTML, /更新中\.\.\./);
  ui.handleHudUpdatePillClick(); // duplicate click ignored
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, 1);
  applyGate.resolve({ ok: true, status: "updated", currentVersion: "1.2.0" });
  applyGate = null;
  await pendingApply;
  assert.equal(ui.updateHandle.hidden, true);

  // Recoverable shows amber ↻ 恢复更新 and clicking triggers apply with expectedVersion
  ui.__nextCheck = { ok: true, status: "recoverable", currentVersion: "1.1.0", availableVersion: "1.1.0" };
  await ui.checkHudUpdate({ background: false });
  assert.equal(ui.updateHandle.hidden, false);
  assert.equal(ui.updateHandle.classList.contains("is-recoverable"), true);
  assert.match(ui.updateHandle.innerHTML, /↻ 恢复更新/);

  // Unsupported with malicious XSS releaseUrl opens settings General tab and blocks unsafe href
  for (const badUrl of [
    "javascript:alert(1)",
    "https://evil.example/kingmaozi/t3-code-hud/releases/tag/v2.0.0",
    'https://github.com/kingmaozi/t3-code-hud/releases/tag/v2.0.0" onclick="alert(1)',
    "data:text/html,<script>alert(1)</script>",
  ]) {
    assert.equal(ui.sanitizeHudReleaseUrl(badUrl), "");
  }
  assert.equal(
    ui.sanitizeHudReleaseUrl("https://github.com/kingmaozi/t3-code-hud/releases/tag/v2.0.0"),
    "https://github.com/kingmaozi/t3-code-hud/releases/tag/v2.0.0"
  );

  ui.__nextCheck = {
    ok: true, status: "unsupported", currentVersion: "1.1.0", availableVersion: "2.0.0",
    releaseUrl: "javascript:alert(1)",
  };
  await ui.checkHudUpdate({ background: false });
  assert.equal(ui.updateHandle.hidden, false);
  assert.equal(ui.updateHandle.classList.contains("is-manual"), true);
  assert.match(ui.updateHandle.innerHTML, /↑ v2\.0\.0/);

  ui.handleHudUpdatePillClick();
  assert.equal(ui.state.hubSettingsOpen, true);
  assert.equal(ui.state.hubSettingsTab, "general");
  const generalHtml = ui.nodes.get("#t3-hub-settings-general-pane").innerHTML;
  assert.match(generalHtml, /HUD 版本与热更新/);
  assert.match(generalHtml, /默认开启。仅在空闲（抽屉与设置均关闭、窗口可见）且新版本支持热更包时自动静默热加载，绝不重启 T3。/);
  assert.match(generalHtml, /git pull --ff-only &amp;&amp; cargo build --release --locked --manifest-path rust\/Cargo\.toml -p t3-cli &amp;&amp; bash \.\/install\.sh/);
  assert.match(generalHtml, /href="https:\/\/github\.com\/kingmaozi\/t3-code-hud\/releases"/);
  assert.doesNotMatch(generalHtml, /javascript:/i);

  await ui.copyHudUpdateCommand();
  assert.equal(copied.at(-1), "git pull --ff-only && cargo build --release --locked --manifest-path rust/Cargo.toml -p t3-cli && bash ./install.sh");

  // Toggle autoHotUpdate persists via hub:update:config:set (opt-out false, then back to true)
  assert.equal(ui.state.autoHotUpdate, true);
  await ui.setAutoHotUpdate(false);
  assert.equal(ui.state.autoHotUpdate, false);
  assert.ok(calls.some(c => c.action === "hub:update:config:set" && c.payload.autoHotUpdate === false));
  await ui.setAutoHotUpdate(true);
  assert.equal(ui.state.autoHotUpdate, true);
  assert.ok(calls.some(c => c.action === "hub:update:config:set" && c.payload.autoHotUpdate === true));

  // External event from renderer updates topbar pill without RPC
  const beforeCalls = calls.length;
  ui.onExternalHudUpdateState({
    detail: { source: "renderer", busy: false, status: "available", availableVersion: "1.3.0", currentVersion: "1.1.0" },
  });
  assert.equal(calls.length, beforeCalls);
  assert.equal(ui.updateHandle.hidden, false);
  assert.match(ui.updateHandle.innerHTML, /↑ v1\.3\.0/);
});

test("autoHotUpdate defaults to true, loads disk config before auto-apply, fails closed on error, triggers only when idle, never retries same version after failure, and destroy clears timers", async () => {
  const scheduled = [];
  const cleared = [];
  let nextTimerId = 10;
  const calls = [];
  let configGetReply = { ok: true, autoHotUpdate: true, currentVersion: "1.1.0" };
  let configGetGate = null;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:update:config:get") {
      if (configGetGate) await configGetGate.promise;
      return configGetReply;
    }
    if (action === "hub:update:check") {
      return { ok: true, status: "available", currentVersion: "1.1.0", availableVersion: "1.2.0" };
    }
    if (action === "hub:update:apply") {
      return { ok: false, code: "UPDATE_FAILED" };
    }
    return {};
  });
  ui.sandbox.setTimeout = (fn, delay) => {
    const id = nextTimerId++;
    scheduled.push({ id, fn, delay });
    return id;
  };
  ui.sandbox.clearTimeout = (id) => { cleared.push(id); };

  // 1. Default state is autoHotUpdate === true (unloaded until verified from disk)
  assert.equal(ui.state.autoHotUpdate, true);
  assert.equal(ui.state.autoHotUpdateLoaded, false);

  // 1a. If disk explicitly turned autoHotUpdate off, maybeTriggerAutoHotUpdate loads config first and sends 0 apply calls
  configGetReply = { ok: true, autoHotUpdate: false, currentVersion: "1.1.0" };
  await ui.checkHudUpdate({ background: true });
  await new Promise(setImmediate);
  assert.equal(ui.state.autoHotUpdateLoaded, true);
  assert.equal(ui.state.autoHotUpdate, false);
  assert.equal(calls.filter(c => c.action === "hub:update:config:get").length, 1);
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, 0);

  // 1b. If hub:update:config:get fails closed (ok: false, e.g. symlink/corrupt/non-boolean), state fails closed to false and sends 0 apply calls
  ui.state.autoHotUpdate = true;
  ui.state.autoHotUpdateLoaded = false;
  configGetReply = { ok: false, autoHotUpdate: false, currentVersion: "1.1.0", error: "autoHotUpdate must be boolean" };
  await ui.checkHudUpdate({ background: true });
  await new Promise(setImmediate);
  assert.equal(ui.state.autoHotUpdate, false);
  assert.equal(ui.state.autoHotUpdateLoaded, false);
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, 0);

  // 2. When drawer or settings is open or document is hidden, autoHotUpdate === true does not trigger
  configGetReply = { ok: true, autoHotUpdate: true, currentVersion: "1.1.0" };
  await ui.loadHudUpdateConfig();
  assert.equal(ui.state.autoHotUpdate, true);
  assert.equal(ui.state.autoHotUpdateLoaded, true);
  // Loading valid disk config while idle & available immediately triggers one auto-apply for v1.2.0
  const applyAfterLoad = calls.filter(c => c.action === "hub:update:apply").length;
  assert.equal(applyAfterLoad, 1);
  assert.equal(ui.state.autoAttemptedVersion, "1.2.0");

  // Reset attempted version to verify non-idle guards and idle auto-trigger with loaded config
  ui.state.autoAttemptedVersion = "";
  ui.state.open = true;
  await ui.checkHudUpdate({ background: true });
  await new Promise(setImmediate);
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, 1);

  ui.state.open = false;
  ui.state.hubSettingsOpen = true;
  await ui.checkHudUpdate({ background: true });
  await new Promise(setImmediate);
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, 1);

  ui.state.hubSettingsOpen = false;
  ui.sandbox.document.hidden = true;
  await ui.checkHudUpdate({ background: true });
  await new Promise(setImmediate);
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, 1);

  // 3. Re-entrancy guard: concurrent maybeTriggerAutoHotUpdate while config:get is pending sends only 1 config:get and 1 apply
  ui.sandbox.document.hidden = false;
  ui.state.autoHotUpdateLoaded = false;
  const configCallsBefore = calls.filter(c => c.action === "hub:update:config:get").length;
  const applyCallsBefore = calls.filter(c => c.action === "hub:update:apply").length;
  configGetGate = Promise.withResolvers();
  const p1 = ui.maybeTriggerAutoHotUpdate();
  const p2 = ui.maybeTriggerAutoHotUpdate();
  configGetGate.resolve();
  configGetGate = null;
  await Promise.all([p1, p2]);
  assert.equal(calls.filter(c => c.action === "hub:update:config:get").length, configCallsBefore + 1);
  const autoApplyCalls = calls.filter(c => c.action === "hub:update:apply");
  assert.equal(autoApplyCalls.length, applyCallsBefore + 1);
  assert.deepEqual(JSON.parse(JSON.stringify(autoApplyCalls.at(-1).payload)), { expectedVersion: "1.2.0", auto: true });
  assert.equal(ui.state.autoAttemptedVersion, "1.2.0");

  // 4. Same version is never auto-retried after a failed auto attempt
  await ui.checkHudUpdate({ background: true });
  await new Promise(setImmediate);
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, applyCallsBefore + 1);

  // 5. destroy() while config:get is pending prevents any post-dispose apply, and cancels scheduled timers
  ui.state.autoAttemptedVersion = "";
  ui.state.autoHotUpdateLoaded = false;
  configGetGate = Promise.withResolvers();
  const disposedPending = ui.maybeTriggerAutoHotUpdate();
  ui.scheduleHudUpdateCheck(true);
  assert.equal(scheduled.length, 1);
  assert.equal(scheduled[0].delay, 15000);
  const timerId = scheduled[0].id;
  ui.destroy();
  configGetGate.resolve();
  configGetGate = null;
  await disposedPending;
  assert.equal(calls.filter(c => c.action === "hub:update:apply").length, applyCallsBefore + 1);
  assert.ok(cleared.includes(timerId));
  assert.equal(ui.timers.size, 0);
  const countBefore = calls.length;
  await scheduled[0].fn();
  assert.equal(calls.length, countBefore);
});

test("P1 #5 + P0 #1: structured background check cache restores pill on remount with zero extra checks, applies failure backoff, and keeps manual check immediate", async () => {
  const store = new Map();
  const sharedStorage = {
    getItem: (k) => store.has(k) ? store.get(k) : null,
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };

  // Mount #1: background check discovers available v1.2.0
  const calls1 = [];
  const ui1 = harness(async (action, payload) => {
    calls1.push({ action, payload });
    if (action === "hub:update:check") {
      return {
        ok: true, status: "available", currentVersion: "1.1.0", availableVersion: "1.2.0",
        releaseUrl: "https://github.com/kingmaozi/t3-code-hud/releases/tag/v1.2.0",
      };
    }
    return {};
  }, { window: { __t3HudReleaseVersion: "1.1.0" }, localStorage: sharedStorage });
  await ui1.checkHudUpdate({ background: true });
  assert.equal(calls1.filter(c => c.action === "hub:update:check").length, 1);
  assert.equal(ui1.updateHandle.hidden, false);
  ui1.destroy();

  // Mount #2: destroys & remounts with same localStorage -> pill immediately visible, 0 immediate checks, delay > 15s (6h window)
  const calls2 = [];
  const scheduled2 = [];
  const ui2 = harness(async (action, payload) => {
    calls2.push({ action, payload });
    if (action === "hub:update:apply") return { ok: false, code: "AUTO_UPDATE_DISABLED" };
    return {};
  }, { window: { __t3HudReleaseVersion: "1.1.0" }, localStorage: sharedStorage });
  ui2.sandbox.setTimeout = (fn, delay) => { scheduled2.push({ fn, delay }); return scheduled2.length; };
  ui2.scheduleHudUpdateCheck(true);
  assert.equal(ui2.updateHandle.hidden, false);
  assert.match(ui2.updateHandle.innerHTML, /↑ v1\.2\.0/);
  assert.equal(calls2.length, 0);
  assert.equal(scheduled2.length, 1);
  assert.ok(scheduled2[0].delay > 60 * 60 * 1000, "should defer next check for remaining 6h window");

  // Auto-apply rejected with AUTO_UPDATE_DISABLED turns local autoHotUpdate off while keeping pill visible
  ui2.state.autoHotUpdate = true;
  await ui2.applyHudUpdate("1.2.0", false, { silent: true, auto: true });
  assert.equal(ui2.state.autoHotUpdate, false);
  assert.equal(ui2.updateHandle.hidden, false);
  assert.match(ui2.updateHandle.innerHTML, /↑ v1\.2\.0/);
  ui2.destroy();

  // Mount #3: failed background check persists backoff -> remount does NOT schedule 15s retry; manual check still fires immediately
  store.clear();
  const ui3 = harness(async (action) => {
    if (action === "hub:update:check") return { ok: false, code: "UPDATE_UNAVAILABLE" };
    return {};
  }, { window: { __t3HudReleaseVersion: "1.1.0" }, localStorage: sharedStorage });
  await ui3.checkHudUpdate({ background: true });
  assert.equal(ui3.updateHandle.hidden, true);
  ui3.destroy();

  const calls4 = [];
  const scheduled4 = [];
  const ui4 = harness(async (action, payload) => {
    calls4.push({ action, payload });
    if (action === "hub:update:check") return { ok: true, status: "current", currentVersion: "1.1.0" };
    return {};
  }, { window: { __t3HudReleaseVersion: "1.1.0" }, localStorage: sharedStorage });
  ui4.sandbox.setTimeout = (fn, delay) => { scheduled4.push({ fn, delay }); return scheduled4.length; };
  ui4.scheduleHudUpdateCheck(true);
  assert.equal(scheduled4.length, 1);
  assert.ok(scheduled4[0].delay > 20 * 60 * 1000, "failed background check backs off (~30m) instead of 15s");
  assert.equal(calls4.length, 0);

  // Manual check bypasses backoff immediately
  await ui4.checkHudUpdate({ background: false });
  assert.equal(calls4.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(calls4[0])), { action: "hub:update:check", payload: { background: false } });
  ui4.destroy();
});

test("P1 #5a: steady mounted session backs off 30m after background failure, returns to 6h after success, and keeps manual check immediate", async () => {
  const store = new Map();
  const sharedStorage = {
    getItem: (k) => store.has(k) ? store.get(k) : null,
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };
  const calls = [];
  const scheduled = [];
  let nextCheckResult = { ok: false, code: "UPDATE_UNAVAILABLE" };
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:update:check") return nextCheckResult;
    return {};
  }, { window: { __t3HudReleaseVersion: "1.1.0" }, localStorage: sharedStorage });
  ui.sandbox.setTimeout = (fn, delay) => {
    scheduled.push({ fn, delay });
    return scheduled.length;
  };

  // Initial mount schedules 15s check
  ui.scheduleHudUpdateCheck(true);
  assert.equal(scheduled.length, 1);
  assert.equal(scheduled[0].delay, 15_000);

  // First background check returns UPDATE_UNAVAILABLE -> next timer uses 30m backoff (1_800_000 ms)
  scheduled[0].fn();
  await new Promise(setImmediate);
  assert.equal(calls.length, 1);
  assert.equal(ui.state.hudUpdateStatus, "error");
  assert.equal(scheduled.length, 2);
  assert.equal(scheduled[1].delay, 1_800_000);

  // Manual check still runs immediately while backoff timer is pending
  nextCheckResult = { ok: true, status: "current", currentVersion: "1.1.0" };
  await ui.checkHudUpdate({ background: false });
  assert.equal(calls.length, 2);
  assert.deepEqual(JSON.parse(JSON.stringify(calls[1])), { action: "hub:update:check", payload: { background: false } });

  // Next scheduled background check succeeds -> restores 6h interval (21_600_000 ms)
  scheduled[1].fn();
  await new Promise(setImmediate);
  assert.equal(calls.length, 3);
  assert.equal(ui.state.hudUpdateStatus, "current");
  assert.equal(scheduled.length, 3);
  assert.equal(scheduled[2].delay, 21_600_000);

  // When document.hidden is true, check is skipped and reasonable 6h interval is preserved
  ui.sandbox.document.hidden = true;
  scheduled[2].fn();
  await new Promise(setImmediate);
  assert.equal(calls.length, 3);
  assert.equal(scheduled.length, 4);
  assert.equal(scheduled[3].delay, 21_600_000);

  ui.destroy();
});

test("P1 #5b: external recovered/updated broadcast clears persisted recoverable cache and prevents stale recovery pill on remount", async () => {
  const store = new Map();
  const sharedStorage = {
    getItem: (k) => store.has(k) ? store.get(k) : null,
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };
  const cacheKey = "t3-hub-update-bg-check-v1";
  store.set(cacheKey, JSON.stringify({
    checkedAt: Date.now(),
    installedVersion: "1.1.0",
    ok: true,
    status: "recoverable",
    availableVersion: "1.1.0",
    releaseUrl: "",
  }));

  // Mount #1 restores recoverable pill from cache
  const ui1 = harness(async () => ({}), { window: { __t3HudReleaseVersion: "1.1.0" }, localStorage: sharedStorage });
  ui1.renderHudUpdatePill();
  ui1.restoreHudUpdateCache();
  assert.equal(ui1.updateHandle.hidden, false);
  assert.equal(ui1.updateHandle.classList.contains("is-recoverable"), true);

  // Renderer stats panel broadcasts recovered -> clears localStorage cache and hides pill
  ui1.onExternalHudUpdateState({
    detail: {
      source: "renderer",
      status: "recovered",
      busy: false,
      busyKind: "",
      currentVersion: "1.1.0",
      availableVersion: "1.1.0",
    },
  });
  assert.equal(store.has(cacheKey), false);
  assert.equal(ui1.readHudUpdateCache(), null);
  assert.equal(ui1.state.hudUpdateAvailableVersion, "");
  assert.equal(ui1.state.hudUpdateReleaseUrl, "");
  assert.equal(ui1.updateHandle.hidden, true);
  ui1.destroy();

  // Mount #2 remounts drawer (initial pill starts hidden as in DOM) -> recovery pill must not reappear
  const ui2 = harness(async () => ({}), { window: { __t3HudReleaseVersion: "1.1.0" }, localStorage: sharedStorage });
  ui2.renderHudUpdatePill();
  ui2.scheduleHudUpdateCheck(true);
  assert.equal(ui2.state.hudUpdateStatus, "idle");
  assert.equal(ui2.updateHandle.hidden, true);
  assert.equal(ui2.updateHandle.classList.contains("is-recoverable"), false);

  // External available status refreshes persisted cache for remount, then updated clears it
  ui2.onExternalHudUpdateState({
    detail: {
      source: "renderer",
      status: "available",
      busy: false,
      currentVersion: "1.1.0",
      availableVersion: "1.2.0",
      releaseUrl: "https://github.com/kingmaozi/t3-code-hud/releases/tag/v1.2.0",
    },
  });
  assert.equal(store.has(cacheKey), true);
  const synced = ui2.readHudUpdateCache();
  assert.equal(synced?.status, "available");
  assert.equal(synced?.availableVersion, "1.2.0");

  ui2.onExternalHudUpdateState({
    detail: {
      source: "renderer",
      status: "updated",
      busy: false,
      currentVersion: "1.2.0",
      availableVersion: "1.2.0",
    },
  });
  assert.equal(store.has(cacheKey), false);
  assert.equal(ui2.state.hudUpdateAvailableVersion, "");
  assert.equal(ui2.state.hudUpdateReleaseUrl, "");
  ui2.destroy();
});

test("staged full updates clear the drawer cache, broadcast success and hide apply in both directions", async () => {
  const store = new Map();
  const events = [];
  const ui = harness(async action => action === "hub:update:check"
    ? { ok: true, status: "available", availableVersion: "1.2.0" }
    : { ok: true, status: "staged", stagedVersion: "1.2.0" }, {
    window: { __t3HudReleaseVersion: "1.1.0", dispatchEvent: event => events.push(event) },
    localStorage: { getItem: k => store.get(k), setItem: (k, v) => store.set(k, v), removeItem: k => store.delete(k) },
  });
  await ui.checkHudUpdate();
  assert.equal(ui.readHudUpdateCache().status, "available");
  await ui.applyHudUpdate("1.2.0");
  const event = events.at(-1);
  assert.equal(event.type, "t3-hud-update-state");
  assert.equal(event.detail.source, "drawer");
  assert.equal(event.detail.status, "staged");
  assert.equal(event.detail.currentVersion, "1.1.0");
  assert.equal(event.detail.availableVersion, "1.2.0");
  const toast = ui.root.querySelector(".hub-toast");
  assert.equal(toast.classList.contains("is-error"), false);
  assert.match(toast.innerHTML, /已下载并暂存 v1\.2\.0 全量包/);
  const checkStaged = () => {
    assert.equal(ui.readHudUpdateCache(), null);
    assert.equal(ui.updateHandle.hidden, true);
    assert.equal(ui.state.hudUpdateStatus, "staged");
    assert.equal(ui.state.hudUpdateAvailableVersion, "1.2.0");
    assert.equal(ui.state.hudUpdateErrorCode, "");
    assert.match(ui.renderHudUpdateSection(), /已下载并暂存 v1\.2\.0 全量包/);
    assert.doesNotMatch(ui.renderHudUpdateSection(), /hud-update-apply/);
  };
  checkStaged();
  await ui.checkHudUpdate();
  assert.equal(ui.readHudUpdateCache().status, "available");
  ui.onExternalHudUpdateState({ detail: { ...event.detail, source: "renderer" } });
  checkStaged();
  await ui.applyHudUpdate("1.3.0");
  assert.equal(ui.state.hudUpdateStatus, "error");
  assert.equal(toast.classList.contains("is-error"), true);
  ui.destroy();
});

test("reload-before-RPC-return still emits confirmed recovered/updated completion to new drawer and clears cache", async () => {
  const rendererSrc = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");
  const sliceBetween = (start, end) => {
    const a = rendererSrc.indexOf(start);
    const b = rendererSrc.indexOf(end, a);
    assert.ok(a >= 0 && b > a, `missing renderer slice: ${start}`);
    return rendererSrc.slice(a, b);
  };
  const cacheKey = "t3-hub-update-bg-check-v1";
  const store = new Map();
  const sharedStorage = {
    getItem: (k) => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };
  const listeners = new Map();
  const sharedWindow = {
    __t3HubDrawerEmbedded: true,
    __t3HudReleaseVersion: "1.1.0",
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      listeners.get(type)?.delete(fn);
    },
    dispatchEvent(evt) {
      for (const fn of [...(listeners.get(evt.type) || [])]) fn(evt);
    },
  };
  const mountDrawer = (rpc) => {
    const ui = harness(rpc, {
      window: { ...sharedWindow, __t3HubRpc: undefined },
      document: { addEventListener() {}, removeEventListener() {} },
      localStorage: sharedStorage,
      CustomEvent: TestCustomEvent,
    });
    sharedWindow.addEventListener("t3-hud-update-state", ui.onExternalHudUpdateState);
    const origDestroy = ui.destroy;
    ui.destroy = () => {
      sharedWindow.removeEventListener("t3-hud-update-state", ui.onExternalHudUpdateState);
      origDestroy();
    };
    return ui;
  };
  class TestCustomEvent {
    constructor(type, init = {}) {
      this.type = type;
      this.detail = init.detail;
    }
  }

  // Case A: Stats panel initiates recovery, backend reloads UI (disposing old stats panel & drawer) before RPC resolves
  store.set(cacheKey, JSON.stringify({
    checkedAt: Date.now(),
    installedVersion: "1.1.0",
    ok: true,
    status: "recoverable",
    availableVersion: "1.1.0",
    releaseUrl: "",
  }));
  let resolveRecoveryRpc;
  sharedWindow.__t3HubRpc = (action) => {
    assert.equal(action, "hub:update:apply");
    return new Promise((resolve) => { resolveRecoveryRpc = resolve; });
  };
  const controls = {};
  const makeButton = (action) => ({
    hidden: action === "apply",
    attributes: {},
    closest: () => controls[action],
    getAttribute: () => action,
    setAttribute(name, value) { this.attributes[name] = value; },
    focus() {},
  });
  let domUpdatesAfterDispose = 0;
  const rendererDoc = { activeElement: null };
  const popover = {
    style: {},
    classList: { contains: (key) => key === "visible" },
    set innerHTML(value) {
      controls.check = value.includes('data-t3-hud-update="check"') ? makeButton("check") : null;
      controls.apply = value.includes('data-t3-hud-update="apply"') ? makeButton("apply") : null;
      controls.status = value.includes("data-t3-hud-update-status") ? {
        _text: "",
        get textContent() { return this._text; },
        set textContent(v) {
          if (rendererSandbox.disposed) domUpdatesAfterDispose += 1;
          this._text = v;
        },
      } : null;
      controls.releases = value.includes("data-t3-hud-update-release") ? { hidden: true } : null;
    },
    querySelector(selector) {
      switch (selector) {
        case '[data-t3-hud-update="check"]': return controls.check;
        case '[data-t3-hud-update="apply"]': return controls.apply;
        case "[data-t3-hud-update-status]": return controls.status;
        case "[data-t3-hud-update-release]": return controls.releases;
        default: return null;
      }
    },
  };
  const rendererSandbox = {
    document: rendererDoc,
    window: sharedWindow,
    popover,
    hudLang: "zh",
    latestStats: null,
    disposed: false,
    currentPopoverMode: "stats",
    hudUpdateState: { message: "hudUpdateInterrupted", availableVersion: "1.1.0", recoverable: true },
    CustomEvent: TestCustomEvent,
    langSwitchLabel: () => "EN",
    computeQuotaAndContext: () => ({ currentWindows: [], otherWindows: [] }),
  };
  vm.runInNewContext(
    sliceBetween("  function escapeHtml(", "  // Bilingual i18n") +
    sliceBetween("  const I18N = {", "  let hudLang = null;") +
    sliceBetween("  function t(key)", "  function detectLangFromDom(") +
    sliceBetween("  function syncHudUpdateFooter(", "  function showPopoverAbove("),
    rendererSandbox,
  );
  rendererSandbox.renderStatsPopover();
  const uiOld = mountDrawer(async () => ({}));
  uiOld.renderHudUpdatePill();
  uiOld.restoreHudUpdateCache();
  assert.equal(uiOld.updateHandle.hidden, false);

  // Start recovery click (RPC remains pending)
  const recoveryPromise = rendererSandbox.onHudUpdateClick({ target: controls.apply, stopPropagation() {} });
  // Simulate backend /admin/reload-ui: old stats panel & old drawer disposed, new drawer mounted while RPC still in-flight
  rendererSandbox.disposed = true;
  uiOld.destroy();
  const uiReloaded = mountDrawer(async () => ({}));
  uiReloaded.renderHudUpdatePill();
  uiReloaded.restoreHudUpdateCache();
  assert.equal(uiReloaded.updateHandle.hidden, false, "new drawer initially sees recoverable cache before RPC resolves");

  // RPC resolves with confirmed recovery after reload
  resolveRecoveryRpc({ ok: true, status: "current", currentVersion: "1.1.0" });
  await recoveryPromise;

  assert.equal(domUpdatesAfterDispose, 0, "disposed stats panel must not mutate its dead DOM");
  assert.equal(store.has(cacheKey), false, "confirmed recovered completion must clear persisted cache");
  assert.equal(uiReloaded.updateHandle.hidden, true, "currently mounted drawer must immediately hide recovery pill");
  assert.equal(uiReloaded.state.hudUpdateStatus, "recovered");
  uiReloaded.destroy();

  // Remounting again must not revive recovery prompt
  const uiAfterRemount = mountDrawer(async () => ({}));
  uiAfterRemount.renderHudUpdatePill();
  uiAfterRemount.scheduleHudUpdateCheck(true);
  assert.equal(uiAfterRemount.updateHandle.hidden, true);
  assert.equal(uiAfterRemount.state.hudUpdateStatus, "idle");
  uiAfterRemount.destroy();

  // Case B: Drawer pill initiates update, backend reloads (disposing old drawer) before RPC resolves
  store.set(cacheKey, JSON.stringify({
    checkedAt: Date.now(),
    installedVersion: "1.1.0",
    ok: true,
    status: "available",
    availableVersion: "1.2.0",
    releaseUrl: "",
  }));
  let resolveDrawerApply;
  const uiDrawer1 = mountDrawer(async (action) => {
    if (action === "hub:update:apply") {
      return await new Promise((resolve) => { resolveDrawerApply = resolve; });
    }
    return { ok: true };
  });
  uiDrawer1.renderHudUpdatePill();
  uiDrawer1.restoreHudUpdateCache();
  const applyPromise = uiDrawer1.applyHudUpdate("1.2.0", false);
  // Backend reloads UI before RPC returns
  uiDrawer1.destroy();
  sharedWindow.__t3HudReleaseVersion = "1.2.0";
  const uiDrawer2 = mountDrawer(async () => ({}));
  uiDrawer2.renderHudUpdatePill();
  resolveDrawerApply({ ok: true, status: "updated", currentVersion: "1.2.0" });
  await applyPromise;
  assert.equal(store.has(cacheKey), false, "disposed drawer confirmed update must clear cache");
  assert.equal(uiDrawer2.updateHandle.hidden, true);
  uiDrawer2.destroy();
});

test("v1.1.6 P1 #1 + NOTE: autoHotUpdateSaving blocks auto apply while disabling, and failed config reads clear switch state for retry", async () => {
  const calls = [];
  let resolveCheck;
  let resolveSave;
  const ui = harness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hub:update:config:get") return { ok: true, autoHotUpdate: true, currentVersion: "1.1.5" };
    if (action === "hub:update:check") return await new Promise((resolve) => { resolveCheck = resolve; });
    if (action === "hub:update:config:set") return await new Promise((resolve) => { resolveSave = resolve; });
    if (action === "hub:update:apply") return { ok: true, status: "updated", currentVersion: payload.expectedVersion };
    return { ok: true };
  }, { window: { __t3HudReleaseVersion: "1.1.5" } });

  await ui.loadHudUpdateConfig({ triggerAuto: false });
  assert.equal(ui.state.autoHotUpdate, true);
  assert.equal(ui.state.autoHotUpdateLoaded, true);

  // Start background check (held pending), then user disables autoHotUpdate and closes settings before save finishes
  const checkPromise = ui.checkHudUpdate({ background: true });
  ui.state.hubSettingsOpen = true;
  const savePromise = ui.setAutoHotUpdate(false);
  assert.equal(ui.state.autoHotUpdateSaving, true);
  ui.state.hubSettingsOpen = false;

  // Background check completes while save is still in flight -> must NOT fire auto apply
  resolveCheck({ ok: true, status: "available", currentVersion: "1.1.5", availableVersion: "1.1.6" });
  await checkPromise;
  assert.equal(calls.filter((c) => c.action === "hub:update:apply").length, 0);
  assert.equal(ui.state.autoAttemptedVersion, "");

  // Save resolves with autoHotUpdate: false -> still 0 auto apply calls
  resolveSave({ ok: true, autoHotUpdate: false });
  await savePromise;
  assert.equal(ui.state.autoHotUpdateSaving, false);
  assert.equal(ui.state.autoHotUpdate, false);
  assert.equal(calls.filter((c) => c.action === "hub:update:apply").length, 0);
  ui.destroy();

  // NOTE: config read returning null, missing boolean, or throwing clears switch to false and keeps autoHotUpdateLoaded false for retry
  for (const mode of ["null", "missing-bool", "throw"]) {
    const uiErr = harness(async (action) => {
      if (action === "hub:update:config:get") {
        if (mode === "null") return null;
        if (mode === "missing-bool") return { ok: true, currentVersion: "1.1.5" };
        throw new Error("rpc offline");
      }
      return { ok: true };
    }, { window: { __t3HudReleaseVersion: "1.1.5" } });
    assert.equal(uiErr.state.autoHotUpdate, true);
    await uiErr.loadHudUpdateConfig({ triggerAuto: false });
    assert.equal(uiErr.state.autoHotUpdate, false, `mode=${mode} must clear switch to false`);
    assert.equal(uiErr.state.autoHotUpdateLoaded, false, `mode=${mode} must remain unloaded for retry`);
    uiErr.destroy();
  }
});

test("Connect projection parses t3_hub.plan_update with strict filtering, clear semantics, source label, and timestamp competition", async () => {
  const ui = harness();
  const env = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
  const threadId = "main-thread";
  const projectRoot = "/remote/workspace";

  // boardSourceLabel must identify plan_update sources as Hub plan, not T3 native
  ui.state.lang = "zh";
  assert.equal(ui.boardSourceLabel("t3-connect-plan-update"), "Hub 打卡");
  assert.equal(ui.boardSourceLabel("t3-mcp-plan-update"), "Hub 打卡");
  assert.equal(ui.boardSourceLabel("t3-connect"), "T3 原生");
  ui.state.lang = "en";
  assert.equal(ui.boardSourceLabel("t3-connect-plan-update"), "Hub plan");
  assert.equal(ui.boardSourceLabel("t3-connect"), "T3 native");

  // Strict filtering: subagent, wrong thread, failed/isError, unknown dynamic tool, wrong/invalid projectRoot are rejected
  const filteredProjection = {
    thread: { id: threadId },
    plans: [
      { id: "native-old", threadId, kind: "todo_list", status: "active", steps: [{ id: "n1", text: "Old native", status: "pending" }] },
    ],
    turnItems: [
      { threadId, type: "todo_list", planId: "native-old", updatedAt: "2026-11-28T08:00:00Z" },
      // Valid earlier plan_update (trailing slash on projectRoot must normalize and match)
      {
        threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "completed",
        startedAt: "2026-11-28T09:00:00Z", ordinal: 1,
        toolSource: { kind: "integration", key: "mcp:t3_hub" },
        input: {
          projectRoot: "/remote/workspace/",
          steps: [
            { id: "s1".repeat(80), text: "Done step", status: "done" },
            { text: "Working <img src=x onerror=alert(1)>", status: "in_progress" },
            { text: "   ", status: "pending" },
            { text: "Bad status", status: 123 },
          ],
        },
      },
      // Rejected: subagent parentItemId
      {
        threadId, type: "mcp_tool_call", toolName: "mcp__t3_hub__plan_update", status: "completed",
        parentItemId: "sub-1", startedAt: "2026-11-28T10:00:00Z", ordinal: 2,
        input: { steps: [{ text: "Subagent leak", status: "pending" }] },
      },
      // Rejected: wrapper parent_item_id
      {
        parent_item_id: "sub-2",
        item: {
          threadId, type: "mcp_tool_call", toolName: "plan_update", status: "completed",
          startedAt: "2026-11-28T10:01:00Z", ordinal: 3,
          input: { steps: [{ text: "Wrapper subagent leak", status: "pending" }] },
        },
      },
      // Rejected: different threadId on item & args
      {
        threadId: "other-thread", type: "mcp_tool_call", toolName: "t3_hub.plan_update", status: "completed",
        startedAt: "2026-11-28T10:02:00Z", ordinal: 4,
        input: { steps: [{ text: "Wrong item thread", status: "pending" }] },
      },
      {
        threadId, type: "mcp_tool_call", toolName: "t3_hub.plan_update", status: "completed",
        startedAt: "2026-11-28T10:03:00Z", ordinal: 5,
        input: { threadId: "other-thread", steps: [{ text: "Wrong args thread", status: "pending" }] },
      },
      // Rejected: failed status & output.isError
      {
        threadId, type: "mcp_tool_call", toolName: "t3_hub.plan_update", status: "failed",
        startedAt: "2026-11-28T10:04:00Z", ordinal: 6,
        input: { steps: [{ text: "Failed call", status: "pending" }] },
      },
      {
        threadId, type: "mcp_tool_call", toolName: "t3_hub.plan_update", status: "completed",
        startedAt: "2026-11-28T10:05:00Z", ordinal: 7, output: { isError: true },
        input: { steps: [{ text: "Errored output", status: "pending" }] },
      },
      // Rejected: spoofed dynamic_tool without known namespace or matching integration source
      {
        threadId, type: "dynamic_tool", toolName: "evil.plan_update", status: "completed",
        startedAt: "2026-11-28T10:06:00Z", ordinal: 8,
        input: { steps: [{ text: "Spoofed tool", status: "pending" }] },
      },
      // Rejected: wrong projectRoot
      {
        threadId, type: "mcp_tool_call", toolName: "t3_hub.plan_update", status: "completed",
        startedAt: "2026-11-28T10:07:00Z", ordinal: 9,
        input: { projectRoot: "/remote/other", steps: [{ text: "Wrong project", status: "pending" }] },
      },
      // Rejected: non-string projectRoot
      {
        threadId, type: "mcp_tool_call", toolName: "t3_hub.plan_update", status: "completed",
        startedAt: "2026-11-28T10:08:00Z", ordinal: 10,
        input: { projectRoot: 42, steps: [{ text: "Invalid projectRoot type", status: "pending" }] },
      },
    ],
    visibleTurnItems: [],
  };

  const parsed = ui.normalizeRemoteThreadPlan(filteredProjection, env, threadId, projectRoot);
  assert.equal(parsed.source, "t3-connect-plan-update");
  assert.equal(parsed.planStatus, "active");
  assert.equal(parsed.steps.length, 2);
  assert.equal(parsed.steps[0].id.length, 120);
  assert.equal(parsed.steps[0].status, "completed");
  assert.equal(parsed.steps[1].id, "step-2");
  assert.equal(parsed.steps[1].status, "in-progress");
  assert.equal(parsed.steps[1].text, "Working <img src=x onerror=alert(1)>");

  // When projectRoot is unresolved (""), explicit args.projectRoot MUST be rejected (fail closed),
  // while a same-thread call without args.projectRoot is still accepted.
  const parsedNoRoot = ui.normalizeRemoteThreadPlan(
    {
      thread: { id: threadId },
      plans: [],
      turnItems: [
        {
          threadId, type: "tool_call", toolName: "briking_t3_hub.plan_update", status: "completed",
          startedAt: "2026-11-28T09:00:00Z", ordinal: 1,
          arguments: { steps: [{ text: "Allowed without projectRoot", status: "pending" }] },
        },
        {
          threadId, type: "tool_call", toolName: "briking_t3_hub.plan_update", status: "completed",
          startedAt: "2026-11-28T09:04:00Z", ordinal: 2,
          arguments: { projectRoot: "/other/project", steps: [{ text: "Must reject when expected root missing", status: "pending" }] },
        },
        {
          threadId, type: "tool_call", toolName: "briking_t3_hub.plan_update", status: "completed",
          startedAt: "2026-11-28T09:05:00Z", ordinal: 3,
          arguments: { projectRoot: { bad: true }, steps: [{ text: "Must reject non-string", status: "pending" }] },
        },
      ],
    },
    env,
    threadId,
    ""
  );
  assert.equal(parsedNoRoot.source, "t3-connect-plan-update");
  assert.deepEqual(JSON.parse(JSON.stringify(parsedNoRoot.steps)), [{ id: "step-1", text: "Allowed without projectRoot", status: "pending" }]);

  // P1 #3 regressions:
  // (a) Third-party evil_mcp.plan_update (even as mcp_tool_call with mcp:evil_mcp integration source or conflicting namespace) cannot overwrite or clear plans
  // (b) Incomplete statuses (running / pending / in_progress / empty) cannot clear or overwrite plans
  // (c) Unresolved projectRoot rejects explicit args.projectRoot: "/other/project" even when clearing
  const hardenedProjection = ui.normalizeRemoteThreadPlan(
    {
      thread: { id: threadId },
      plans: [],
      turnItems: [
        {
          threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "completed",
          startedAt: "2026-11-28T09:00:00Z", ordinal: 1,
          toolSource: { kind: "integration", key: "mcp:t3_hub" },
          input: { steps: [{ text: "Legit Hub step", status: "in_progress" }] },
        },
        {
          threadId, type: "mcp_tool_call", toolName: "evil_mcp.plan_update", status: "completed",
          startedAt: "2026-11-28T10:00:00Z", ordinal: 2,
          toolSource: { kind: "integration", key: "mcp:evil_mcp" },
          input: { clear: true },
        },
        {
          threadId, type: "mcp_tool_call", toolName: "plan_update", status: "completed",
          startedAt: "2026-11-28T10:01:00Z", ordinal: 3,
          input: { steps: [{ text: "Bare mcp_tool_call without Hub namespace", status: "pending" }] },
        },
        {
          threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "completed",
          startedAt: "2026-11-28T10:02:00Z", ordinal: 4,
          toolSource: { kind: "integration", key: "mcp:evil_mcp" },
          input: { clear: true },
        },
        {
          threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "running",
          startedAt: "2026-11-28T10:03:00Z", ordinal: 5,
          toolSource: { kind: "integration", key: "mcp:t3_hub" },
          input: { clear: true },
        },
        {
          threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "pending",
          startedAt: "2026-11-28T10:04:00Z", ordinal: 6,
          toolSource: { kind: "integration", key: "mcp:t3_hub" },
          input: { clear: true },
        },
        {
          threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "in_progress",
          startedAt: "2026-11-28T10:05:00Z", ordinal: 7,
          toolSource: { kind: "integration", key: "mcp:t3_hub" },
          input: { clear: true },
        },
        {
          threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "",
          startedAt: "2026-11-28T10:06:00Z", ordinal: 8,
          toolSource: { kind: "integration", key: "mcp:t3_hub" },
          input: { clear: true },
        },
        {
          threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "completed",
          startedAt: "2026-11-28T10:07:00Z", ordinal: 9,
          toolSource: { kind: "integration", key: "mcp:t3_hub" },
          input: { projectRoot: "/other/project", clear: true },
        },
      ],
    },
    env,
    threadId,
    ""
  );
  assert.equal(hardenedProjection.source, "t3-connect-plan-update");
  assert.equal(hardenedProjection.cleared, undefined);
  assert.deepEqual(JSON.parse(JSON.stringify(hardenedProjection.steps)), [
    { id: "step-1", text: "Legit Hub step", status: "in-progress" },
  ]);

  // Native plan wins when newer than plan_update (preserves source: "t3-connect")
  const nativeNewer = ui.normalizeRemoteThreadPlan(
    {
      thread: { id: threadId },
      plans: [{ id: "n-new", threadId, kind: "todo_list", status: "active", steps: [{ id: "n", text: "Native newer", status: "completed" }] }],
      turnItems: [
        { threadId, type: "todo_list", planId: "n-new", updatedAt: "2026-11-28T11:00:00Z" },
        {
          threadId, type: "dynamic_tool_call", toolName: "t3_hub.plan_update", status: "completed",
          startedAt: "2026-11-28T10:00:00Z",
          input: { steps: [{ text: "Older tool plan", status: "pending" }] },
        },
      ],
    },
    env,
    threadId,
    projectRoot
  );
  assert.equal(nativeNewer.source, "t3-connect");
  assert.equal(nativeNewer.steps[0].text, "Native newer");

  // Clear wins on timestamp tie against native plan AND wins against same-time active mirror in newestRemotePlan
  const sameTs = "2026-11-28T12:00:00.000Z";
  const clearedTool = ui.normalizeRemoteThreadPlan(
    {
      thread: { id: threadId },
      plans: [{ id: "n-tie", threadId, kind: "todo_list", status: "active", steps: [{ text: "Tie native", status: "pending" }] }],
      turnItems: [
        { threadId, type: "todo_list", planId: "n-tie", updatedAt: sameTs },
        {
          threadId, type: "mcp_tool_call", serverName: "t3_hub", toolName: "plan_update", status: "completed",
          startedAt: sameTs, ordinal: 1,
          input: { steps: [{ text: "Same-ts active", status: "pending" }] },
        },
      ],
      visibleTurnItems: [
        {
          item: {
            threadId, type: "mcp_tool_call", serverName: "t3_hub", toolName: "plan_update", status: "completed",
            startedAt: sameTs, ordinal: 1,
            input: { clear: true },
          },
        },
      ],
    },
    env,
    threadId,
    projectRoot
  );
  assert.equal(clearedTool.source, "t3-connect-plan-update");
  assert.equal(clearedTool.cleared, true);
  assert.equal(clearedTool.planStatus, "");
  assert.deepEqual(JSON.parse(JSON.stringify(clearedTool.steps)), []);

  const sameTimeMirror = ui.normalizeRemotePlanMirror(
    JSON.stringify({
      schemaVersion: 1, threadId, projectRoot,
      steps: [{ id: "m1", text: "Stale mirror", status: "pending" }],
      source: "hub-mcp", updatedAt: sameTs,
    }),
    env,
    threadId,
    projectRoot
  );
  const winner = ui.newestRemotePlan(clearedTool, sameTimeMirror);
  assert.equal(winner.cleared, true, "cleared plan_update must win timestamp tie over active mirror");
  assert.deepEqual(JSON.parse(JSON.stringify(winner.steps)), []);
  ui.destroy();
});

test("Connect remote sessions hide the artifact dock while local sessions keep showing it", async () => {
  const env = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
  const threadId = "11111111-1111-4111-8111-111111111111";
  const projectRoot = "/remote/project";
  const remoteDetailsBlock = node();
  remoteDetailsBlock.getClientRects = () => [{ width: 280, height: 40 }];
  remoteDetailsBlock.getBoundingClientRect = () => ({ left: 0, right: 280, top: 0, bottom: 40, width: 280, height: 40 });
  const ui = harness(async () => ({}), {
    location: { pathname: `/${env}/${threadId}`, hash: `#/${env}/${threadId}` },
    document: { querySelectorAll: (sel) => sel.includes("data-thread-details-block") ? [remoteDetailsBlock] : [] },
    window: {
      __TSR_ROUTER__: { state: { location: { pathname: `/${env}/${threadId}`, searchStr: "" } } },
      __t3HudRemoteProject: (identity) => identity.environmentId === env && identity.threadId === threadId ? { environmentId: env, threadId, projectRoot } : null,
      __t3HudRemoteRpc: async (environmentId, tag) => {
        if (tag === "orchestration.getThreadProjection") {
          return {
            ok: true,
            value: {
              thread: { id: threadId },
              plans: [],
              turnItems: [{
                threadId, type: "dynamic_tool", toolName: "t3_hub.plan_update", status: "completed",
                startedAt: "2026-11-28T13:00:00Z",
                toolSource: { kind: "integration", key: "mcp:t3_hub" },
                input: { projectRoot, steps: [{ text: "Remote plan step", status: "in_progress" }] },
              }],
              visibleTurnItems: [],
            },
          };
        }
        return { ok: true, value: { contents: null } };
      },
    },
  });
  ui.ready();
  Object.assign(ui.state, {
    threadId,
    connected: false,
    artifactDockEnabled: true,
    open: false,
    hubSettingsOpen: false,
    context: { threadId, environmentId: env, remote: true },
  });
  await ui.pollBoard();
  assert.equal(ui.cache.board.source, "t3-connect-plan-update");
  assert.equal(ui.cache.board.steps[0].text, "Remote plan step");
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.hidden, true, "remote Connect session must hide the artifact dock even with a visible details anchor present");

  // Local session with a visible native details panel must show artifacts inline in it
  const detailsContainer = node();
  const detailsBlock = node();
  detailsBlock.getClientRects = () => [{ width: 280, height: 40 }];
  detailsBlock.getBoundingClientRect = () => ({ left: 0, right: 280, top: 0, bottom: 40, width: 280, height: 40 });
  detailsContainer.appendChild(detailsBlock);
  const localUi = harness(async () => ({}), {
    location: { pathname: "/threads/local-thread", hash: "#/threads/local-thread" },
    document: { querySelectorAll: (sel) => sel.includes("data-thread-details-block") ? [detailsBlock] : [] },
  });
  localUi.ready();
  Object.assign(localUi.state, {
    threadId: "local-thread",
    projectRoot: "/local/project",
    connected: true,
    artifactDockEnabled: true,
    open: false,
    hubSettingsOpen: false,
    context: { threadId: "local-thread", projectRoot: "/local/project" },
  });
  localUi.cache.board = { threadId: "local-thread", projectRoot: "/local/project", steps: [], artifacts: [{ name: "report.md", path: "/local/project/report.md", sizeBytes: 128 }] };
  localUi.renderArtifactDock();
  assert.equal(localUi.artifactDock.hidden, false, "local session with a visible details panel must show the inline artifact dock");
  assert.match(localUi.artifactDock.innerHTML, /hub-arc-badge">1</);
  assert.match(localUi.artifactDock.innerHTML, /交付物/);
  assert.equal(localUi.artifactDock.parentElement, detailsContainer, "artifact dock must mount into the native details container");
  assert.equal(localUi.artifactDock.previousElementSibling, detailsBlock, "artifact dock must follow the last visible details block");
  assert.doesNotMatch(localUi.artifactDock.innerHTML, /hub-arc-tab|data-dock-drag/, "inline dock must not render the floating edge tab or drag handle");

  // Even without remote route, a board marked remote: true hides the dock
  localUi.cache.board = { remote: true, environmentId: env, threadId: "local-thread", steps: [], artifacts: [] };
  localUi.renderArtifactDock();
  assert.equal(localUi.artifactDock.hidden, true);
  ui.destroy();
  localUi.destroy();
});

test("artifact dock mounts inline after the last visible details block, groups by folder, and collapses in place", () => {
  const visibleBlock = () => {
    const block = node();
    block.getClientRects = () => [{ width: 280, height: 40 }];
    block.getBoundingClientRect = () => ({ left: 0, right: 280, top: 0, bottom: 40, width: 280, height: 40 });
    return block;
  };
  const container = node();
  const blockA = visibleBlock(), blockB = visibleBlock();
  const hiddenBlock = visibleBlock();
  hiddenBlock.hidden = true;
  hiddenBlock.getClientRects = () => [];
  container.appendChild(blockA);
  container.appendChild(blockB);
  container.appendChild(hiddenBlock);
  let currentBlocks = [blockA, blockB, hiddenBlock];
  const ui = harness(async () => ({}), {
    location: { pathname: "/threads/local-thread", hash: "#/threads/local-thread" },
    document: { querySelectorAll: (sel) => sel.includes("data-thread-details-block") ? currentBlocks : [] },
  });
  ui.ready();
  Object.assign(ui.state, {
    threadId: "local-thread",
    projectRoot: "/proj",
    connected: true,
    artifactDockEnabled: true,
    open: false,
    hubSettingsOpen: false,
    context: { threadId: "local-thread", projectRoot: "/proj" },
  });
  ui.cache.board = {
    threadId: "local-thread", projectRoot: "/proj", steps: [],
    artifacts: [
      { name: "a.md", path: "/proj/out/a.md", sizeBytes: 100 },
      { name: "b.png", path: "/proj/out/b.png", sizeBytes: 2048 },
      { name: "c.txt", path: "/proj/other/c.txt", sizeBytes: 300 },
      { name: attacks[0], path: "/proj/plain.txt", sizeBytes: 10 },
      { name: "rootless.bin", path: "rootless.bin", sizeBytes: 5 },
    ],
  };
  ui.renderArtifactDock();
  assert.equal(ui.state.artifactDockOpen, true, "inline artifacts section must default to expanded");
  assert.equal(ui.artifactDock.hidden, false);
  assert.equal(ui.artifactDock.parentElement, container);
  assert.equal(ui.artifactDock.previousElementSibling, blockB, "dock must sit after the last visible block");
  assert.equal(container.children[2], ui.artifactDock, "dock must insert before the hidden placeholder block");
  assert.equal(container.children[3], hiddenBlock);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /data-thread-details-block-id/, "inline dock must never carry the native DnD block id");
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-tab|data-dock-drag/, "inline dock must not render the floating tab or drag handle");
  assert.match(ui.artifactDock.innerHTML, /交付物/);
  assert.match(ui.artifactDock.innerHTML, /hub-arc-badge">5</);
  assert.match(ui.artifactDock.innerHTML, /hub-arc-group-name">out</);
  assert.match(ui.artifactDock.innerHTML, /hub-arc-group-name">other</);
  assert.match(ui.artifactDock.innerHTML, /hub-arc-group-name">proj</);
  assert.match(ui.artifactDock.innerHTML, /data-action="dock-open-default" data-index="0"/);
  assert.match(ui.artifactDock.innerHTML, /data-action="dock-open-default" data-index="4"/);
  assert.match(ui.artifactDock.innerHTML, /data-action="dock-reveal" data-index="1"/);
  assert.match(ui.artifactDock.innerHTML, /data-action="dock-toggle-menu" data-index="2"/);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /<img src=x onerror=/, "artifact names must stay escaped");
  assert.match(ui.artifactDock.innerHTML, /&lt;img src=x onerror=alert\(1\)&gt;/);

  const clickDataset = (dataset) => {
    const target = node();
    target.dataset = dataset;
    target.closest = (sel) => sel.includes("data-action") ? target : null;
    ui.artifactDock.contains = (el) => el === target;
    ui.onClick({ target });
  };
  clickDataset({ action: "dock-toggle-dir", dirKey: "/proj/out" });
  assert.doesNotMatch(ui.artifactDock.innerHTML, />a\.md</, "collapsed folder group must hide its files");
  assert.doesNotMatch(ui.artifactDock.innerHTML, />b\.png</);
  assert.match(ui.artifactDock.innerHTML, />c\.txt</, "other folder groups must stay visible");
  clickDataset({ action: "dock-toggle-dir", dirKey: "/proj/out" });
  assert.match(ui.artifactDock.innerHTML, />a\.md</, "expanding the folder group must restore its files");

  clickDataset({ action: "dock-toggle" });
  assert.equal(ui.state.artifactDockOpen, false);
  assert.equal(ui.artifactDock.hidden, false, "collapsed inline section must stay mounted in the details panel");
  assert.match(ui.artifactDock.innerHTML, /交付物/);
  assert.match(ui.artifactDock.innerHTML, /›/);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /dock-open-default/);
  clickDataset({ action: "dock-toggle" });
  assert.equal(ui.state.artifactDockOpen, true);
  assert.match(ui.artifactDock.innerHTML, />a\.md</);

  // T3 re-renders the panel with fresh block nodes: the next render must re-mount inline.
  const container2 = node();
  const blockC = visibleBlock();
  container2.appendChild(blockC);
  currentBlocks = [blockC];
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.parentElement, container2, "dock must re-mount into the replacement details container");
  assert.equal(ui.artifactDock.previousElementSibling, blockC);
  assert.equal(ui.artifactDock.hidden, false);
  ui.destroy();
});

test("artifact dock stays hidden without a visible native details panel and never falls back to a floating tab", () => {
  const ui = harness(async () => ({}), {
    location: { pathname: "/threads/local-thread", hash: "#/threads/local-thread" },
  });
  ui.ready();
  Object.assign(ui.state, {
    threadId: "local-thread",
    projectRoot: "/proj",
    connected: true,
    artifactDockEnabled: true,
    open: false,
    hubSettingsOpen: false,
    context: { threadId: "local-thread", projectRoot: "/proj" },
  });
  ui.cache.board = { threadId: "local-thread", projectRoot: "/proj", steps: [], artifacts: [{ name: "a.md", path: "/proj/out/a.md", sizeBytes: 100 }] };
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.hidden, true, "no visible details panel must hide the inline dock");
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-tab/, "hidden dock must not fall back to the edge floating tab");
  assert.doesNotMatch(drawerSource, /hub-arc-tab|data-dock-drag|is-dragging/, "built drawer must not contain the floating dock or drag handling");
  assert.doesNotMatch(drawerSource, /position:fixed;right:0;top:44%/, "built drawer must not keep the fixed right-edge dock positioning");
  assert.match(drawerSource, /data-thread-details-block/, "built drawer must anchor on the native details blocks");
  ui.destroy();
});

test("artifact dock anchors after the last visible OUTER details block, never inside it", () => {
  const visibleBlock = () => {
    const block = node();
    block.getClientRects = () => [{ width: 280, height: 40 }];
    block.getBoundingClientRect = () => ({ left: 0, right: 280, top: 0, bottom: 40, width: 280, height: 40 });
    return block;
  };
  const subtreeContains = (rootEl) => (el) => {
    for (let n = el; n; n = n.parentElement) if (n === rootEl) return true;
    return false;
  };
  const container = node();
  const outerA = visibleBlock(), innerA = visibleBlock();
  const outerB = visibleBlock(), innerB = visibleBlock();
  outerA.setAttribute("data-thread-details-block-id", "a");
  outerB.setAttribute("data-thread-details-block-id", "b");
  innerA.setAttribute("data-thread-details-block", "");
  innerB.setAttribute("data-thread-details-block", "");
  outerA.appendChild(innerA);
  outerB.appendChild(innerB);
  container.appendChild(outerA);
  container.appendChild(outerB);
  outerA.contains = subtreeContains(outerA);
  outerB.contains = subtreeContains(outerB);
  const ui = harness(async () => ({}), {
    location: { pathname: "/threads/local-thread", hash: "#/threads/local-thread" },
    document: {
      querySelectorAll: (sel) => {
        if (sel === "[data-thread-details-block-id]") return [outerA, outerB];
        if (sel === "[data-thread-details-block]") return [innerA, innerB];
        if (sel.includes(",") && sel.includes("[data-thread-details-block")) return [outerA, innerA, outerB, innerB];
        return [];
      },
    },
  });
  ui.ready();
  Object.assign(ui.state, {
    threadId: "local-thread",
    projectRoot: "/proj",
    connected: true,
    artifactDockEnabled: true,
    open: false,
    hubSettingsOpen: false,
    context: { threadId: "local-thread", projectRoot: "/proj" },
  });
  ui.cache.board = { threadId: "local-thread", projectRoot: "/proj", steps: [], artifacts: [{ name: "a.md", path: "/proj/out/a.md", sizeBytes: 100 }] };
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.hidden, false);
  assert.equal(ui.artifactDock.parentElement, container, "dock must be a sibling in the outer blocks' container");
  assert.equal(ui.artifactDock.previousElementSibling, outerB, "dock must follow the last visible OUTER block");
  assert.equal(outerB.contains(ui.artifactDock), false, "dock must never be inserted inside the outer details block");
  assert.equal(outerB.children.includes(ui.artifactDock), false);
  assert.equal(container.children[2], ui.artifactDock);

  // A display:contents wrapper has no box, but its visible inner block still owns this slot.
  outerB.getClientRects = () => [];
  outerB.getBoundingClientRect = () => ({ width: 0, height: 0 });
  ui.setStyle((el) => ({ display: el === outerB ? "contents" : "block", visibility: "visible" }));
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.hidden, false);
  assert.equal(ui.artifactDock.parentElement, container);
  assert.equal(ui.artifactDock.previousElementSibling, outerB, "display:contents must not move the dock back to outerA");
  assert.equal(outerB.contains(ui.artifactDock), false);

  outerA.hidden = true;
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.parentElement, container, "a visible inner block must lift to its boxless outer wrapper");
  assert.equal(ui.artifactDock.previousElementSibling, outerB);
  assert.equal(outerB.contains(ui.artifactDock), false);
  ui.destroy();
});

function artifactAppsResponse(path, apps = []) {
  return { ok: true, kind: "apps", path, apps };
}

function attachSidePanel(anchor, cwd, openMention) {
  const value = { cwd, openMention, openFile() {}, openPullRequest() {} };
  anchor["__reactFiber$test"] = {
    memoizedProps: {},
    return: { memoizedProps: { value }, return: null },
  };
  return value;
}

function artifactDockRequests(t) {
  const anchor = node();
  anchor.setAttribute("data-thread-details-block-id", "activity");
  node().appendChild(anchor);
  const requests = [];
  const rpc = (action, payload) => {
    const pending = Promise.withResolvers();
    requests.push({ action, payload, ...pending });
    return pending.promise;
  };
  const ui = harness(rpc, {
    location: { pathname: "/threads/thread-a", hash: "#/threads/thread-a" },
    document: { querySelectorAll: (sel) => sel.includes("data-thread-details-block") ? [anchor] : [] },
  });
  t.after(() => ui.destroy());
  ui.ready();
  const toast = ui.root.querySelector(".hub-toast");
  toast.hidden = true;
  const artifacts = [
    { name: "a.md", path: "/proj/out/a.md", sizeBytes: 100 },
    { name: "b.md", path: "/proj/out/b.md", sizeBytes: 200 },
  ];
  const setupScope = (threadId) => {
    Object.assign(ui.state, { threadId, projectRoot: "/proj", connected: true, artifactDockEnabled: true, open: false, hubSettingsOpen: false, context: { threadId, projectRoot: "/proj" } });
    ui.cache.board = { threadId, projectRoot: "/proj", steps: [], artifacts };
    ui.setCurrentRoute();
  };
  const click = (action, index = 0, extra = {}) => {
    const target = node();
    target.dataset = { action, index: String(index), ...extra };
    target.closest = (sel) => sel.includes("data-action") ? target : null;
    ui.artifactDock.contains = (el) => el === target;
    const before = requests.length;
    ui.onClick({ target });
    return requests[before];
  };
  const setLocation = (threadId) => {
    ui.sandbox.location.pathname = `/threads/${threadId}`;
    ui.sandbox.location.hash = `#/threads/${threadId}`;
    ui.sandbox.location.href = `https://fixture.test/threads/${threadId}`;
  };
  setupScope("thread-a");
  ui.renderArtifactDock();
  assert.match(ui.artifactDock.innerHTML, />a\.md</);
  return { ui, anchor, toast, requests, click, setLocation, setupScope, flush: () => new Promise((resolve) => setImmediate(resolve)) };
}

test("artifact dock never renders legacy inline preview DOM and clears DOM when the native details anchor disappears", (t) => {
  const { ui, anchor } = artifactDockRequests(t);
  ui.state.dockPreview = { name: "old.md", content: "OLD PREVIEW" };
  ui.renderArtifactDock();
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview|OLD PREVIEW/);
  anchor.hidden = true;
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.hidden, true);
  assert.equal(ui.artifactDock.innerHTML, "");
  anchor.hidden = false;
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.hidden, false);
  assert.match(ui.artifactDock.innerHTML, />a\.md</);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview|OLD PREVIEW/);
});

test("artifact dock drops preview fallback and apps after a location-only switch before checkRoute", async (t) => {
  const { ui, toast, requests, click, setLocation, flush } = artifactDockRequests(t);
  const previewVerify = click("dock-preview-artifact");
  assert.equal(previewVerify.action, "artifact:listApps");
  assert.equal(previewVerify.payload.path, "/proj/out/a.md");
  previewVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const preview = requests[1];
  const apps = click("dock-toggle-menu");
  assert.equal(preview.action, "artifact:openDefault");
  assert.equal(preview.payload.path, "/proj/out/a.md");
  assert.equal(apps.action, "artifact:listApps");
  setLocation("thread-b");
  assert.equal(ui.currentThreadId(), "thread-b");
  assert.equal(ui.state.threadId, "thread-a");
  preview.resolve({ kind: "opened" });
  apps.resolve(artifactAppsResponse("/proj/out/a.md", [{ name: "StaleApp", path: "/Applications/Stale.app" }]));
  await flush();
  assert.equal(ui.state.threadId, "thread-a");
  assert.deepEqual(
    { preview: ui.state.dockPreview, apps: { ...ui.state.artifactApps } },
    { preview: null, apps: {} },
  );
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview/);
  assert.equal(toast.hidden, true);
});

test("artifact dock drops replies when the board context no longer matches the same route", async (t) => {
  const { ui, toast, requests, click, flush } = artifactDockRequests(t);
  const previewVerify = click("dock-preview-artifact");
  assert.equal(previewVerify.action, "artifact:listApps");
  assert.equal(previewVerify.payload.path, "/proj/out/a.md");
  previewVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const preview = requests[1];
  assert.equal(preview.action, "artifact:openDefault");
  assert.equal(preview.payload.path, "/proj/out/a.md");
  ui.state.context.threadId = "thread-b";
  assert.equal(ui.currentThreadId(), ui.state.threadId);
  assert.equal(ui.boardMismatch(), true);
  preview.resolve({ kind: "opened" });
  await flush();
  assert.equal(ui.state.dockPreview, null);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview/);
  assert.equal(toast.hidden, true);
});

test("artifact dock suppresses open errors after a location-only switch before checkRoute", async (t) => {
  const { ui, toast, requests, click, setLocation, flush } = artifactDockRequests(t);
  const openVerify = click("dock-open-default");
  assert.equal(openVerify.action, "artifact:listApps");
  openVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const open = requests[1];
  assert.equal(open.action, "artifact:openDefault");
  setLocation("thread-b");
  open.reject(new Error("THREAD A OPEN ERROR"));
  await flush();
  assert.equal(ui.state.threadId, "thread-a");
  assert.equal(toast.hidden, true);
  assert.doesNotMatch(toast.innerHTML, /THREAD A OPEN ERROR/);
});

test("artifact dock keeps independent requests active and reports current errors", async (t) => {
  const { ui, toast, requests, click, flush } = artifactDockRequests(t);
  const previewVerify = click("dock-preview-artifact");
  assert.equal(click("dock-preview-artifact"), undefined, "busy must coalesce duplicate clicks");
  const openVerify = click("dock-open-default");
  const apps = click("dock-toggle-menu");
  assert.equal(previewVerify.action, "artifact:listApps");
  assert.equal(openVerify.action, "artifact:listApps");
  apps.resolve(artifactAppsResponse("/proj/out/a.md"));
  previewVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  openVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const preview = requests[3];
  const open = requests[4];
  assert.equal(preview.action, "artifact:openDefault");
  assert.equal(open.action, "artifact:openDefault");
  preview.resolve({ kind: "opened" });
  open.reject(new Error("CURRENT OPEN ERROR"));
  await flush();
  assert.equal(ui.state.dockPreview, null);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview/);
  assert.deepEqual(ui.state.artifactApps["/proj/out/a.md"], artifactAppsResponse("/proj/out/a.md"));
  assert.equal(toast.hidden, false);
  assert.match(toast.innerHTML, /CURRENT OPEN ERROR/);
});

test("artifact dock keeps the latest preview lane request when same-thread responses arrive out of order", async (t) => {
  const { ui, toast, requests, click, flush } = artifactDockRequests(t);
  const firstVerify = click("dock-preview-artifact", 0);
  assert.equal(firstVerify.action, "artifact:listApps");
  assert.equal(firstVerify.payload.path, "/proj/out/a.md");
  firstVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const firstOpen = requests[1];
  assert.equal(firstOpen.action, "artifact:openDefault");
  assert.equal(firstOpen.payload.path, "/proj/out/a.md");
  const secondVerify = click("dock-preview-artifact", 1);
  assert.equal(secondVerify.action, "artifact:listApps");
  assert.equal(secondVerify.payload.path, "/proj/out/b.md");
  secondVerify.resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  const secondOpen = requests[3];
  assert.equal(secondOpen.action, "artifact:openDefault");
  assert.equal(secondOpen.payload.path, "/proj/out/b.md");
  secondOpen.resolve({ kind: "safe-degraded", openedWith: "LatestApp" });
  await flush();
  assert.equal(toast.hidden, false, "latest preview lane reply must toast");
  assert.match(toast.innerHTML, /LatestApp/);
  firstOpen.resolve({ kind: "safe-degraded", openedWith: "StaleApp" });
  await flush();
  assert.match(toast.innerHTML, /LatestApp/, "stale preview lane reply arriving after latest must not overwrite latest toast");
  assert.doesNotMatch(toast.innerHTML, /StaleApp/);
  assert.equal(ui.state.dockPreview, null);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview/);

  toast.hidden = true;
  toast.innerHTML = "";
  const thirdVerify = click("dock-preview-artifact", 0);
  const fourthVerify = click("dock-preview-artifact", 1);
  fourthVerify.resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  const fourthOpen = requests.at(-1);
  assert.equal(fourthOpen.action, "artifact:openDefault");
  fourthOpen.resolve({ kind: "safe-degraded", openedWith: "LatestAfterError" });
  await flush();
  assert.equal(toast.hidden, false);
  assert.match(toast.innerHTML, /LatestAfterError/);
  thirdVerify.reject(new Error("STALE PREVIEW ERROR"));
  await flush();
  assert.match(toast.innerHTML, /LatestAfterError/, "stale preview lane error arriving after latest must not overwrite latest toast");
  assert.doesNotMatch(toast.innerHTML, /STALE PREVIEW ERROR/);
});

test("artifact dock keeps the latest apps after reopening the same menu and receiving reversed replies", async (t) => {
  const { ui, click, flush } = artifactDockRequests(t);
  const first = click("dock-toggle-menu");
  assert.equal(click("dock-toggle-menu"), undefined);
  assert.equal(ui.state.artifactMenuIndex, null);
  const second = click("dock-toggle-menu");
  assert.equal(ui.state.artifactMenuLoading, true);
  const latest = artifactAppsResponse("/proj/out/a.md", [{ name: "LatestApp", path: "/Applications/Latest.app" }]);
  second.resolve(latest);
  await flush();
  assert.equal(ui.state.artifactMenuLoading, false);
  assert.equal(ui.state.artifactApps["/proj/out/a.md"], latest);
  first.resolve(artifactAppsResponse("/proj/out/a.md", [{ name: "StaleApp", path: "/Applications/Stale.app" }]));
  await flush();
  assert.equal(ui.state.artifactMenuLoading, false);
  assert.equal(ui.state.artifactApps["/proj/out/a.md"], latest);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /StaleApp/);
});

test("artifact dock does not end a reopened menu's loading state on an older response", async (t) => {
  const { ui, click, flush } = artifactDockRequests(t);
  const first = click("dock-toggle-menu");
  click("dock-toggle-menu");
  const second = click("dock-toggle-menu");
  first.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(ui.state.artifactMenuLoading, true);
  assert.deepEqual({ ...ui.state.artifactApps }, {});
  second.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(ui.state.artifactMenuLoading, false);
});

test("artifact dock ignores an older open-with completion while another menu is loading", async (t) => {
  const { ui, toast, click, flush } = artifactDockRequests(t);
  click("dock-toggle-menu", 0).resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const open = click("dock-choose-app", 0);
  assert.equal(open.action, "artifact:openWith");
  const second = click("dock-toggle-menu", 1);
  open.resolve({ kind: "opened-with", appName: "StaleApp" });
  await flush();
  assert.equal(ui.state.artifactMenuIndex, 1);
  assert.equal(ui.state.artifactMenuLoading, true);
  assert.equal(toast.hidden, true);
  second.resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  assert.equal(ui.state.artifactMenuLoading, false);
});

test("artifact dock stops loading when choosing an app supersedes a pending list and fails", async (t) => {
  const { ui, toast, click, flush } = artifactDockRequests(t);
  const list = click("dock-toggle-menu");
  assert.equal(ui.state.artifactMenuLoading, true);
  const open = click("dock-choose-app");
  open.reject(new Error("CHOOSER ERROR"));
  list.resolve(artifactAppsResponse("/proj/out/a.md", [{ name: "StaleApp", path: "/Applications/Stale.app" }]));
  await flush();
  assert.match(toast.innerHTML, /CHOOSER ERROR/);
  assert.equal(ui.state.artifactMenuIndex, 0);
  assert.equal(ui.state.artifactMenuLoading, false);
  assert.deepEqual({ ...ui.state.artifactApps }, {});
  assert.doesNotMatch(ui.artifactDock.innerHTML, /正在读取本机应用|Loading apps|StaleApp/);
});

test("artifact dock clears scope state on thread switch and drops stale preview/menu responses", async (t) => {
  const { ui, toast, requests, click, setLocation, setupScope, flush } = artifactDockRequests(t);
  const switchThread = (threadId) => {
    setLocation(threadId);
    ui.syncThread();
    ui.renderArtifactDock();
  };
  click("dock-toggle-dir", 0, { dirKey: "/proj/out" });
  assert.doesNotMatch(ui.artifactDock.innerHTML, />a\.md</);
  const previewVerify = click("dock-preview-artifact");
  assert.equal(previewVerify.action, "artifact:listApps");
  previewVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const preview = requests[1];
  assert.equal(preview.action, "artifact:openDefault");
  ui.state.dockPreview = { name: "old.md", content: "OLD PREVIEW" };
  ui.state.artifactMenuIndex = 1;
  ui.state.artifactMenuLoading = true;
  ui.state.artifactApps = { "/proj/out/b.md": artifactAppsResponse("/proj/out/b.md") };

  switchThread("thread-b");
  assert.equal(ui.state.threadId, "thread-b");
  assert.equal(ui.state.dockPreview, null, "scope switch must clear the dock preview");
  assert.equal(ui.state.artifactMenuIndex, null, "scope switch must clear the open menu index");
  assert.equal(ui.state.artifactMenuLoading, false, "scope switch must clear menu loading");
  assert.equal(Object.keys(ui.state.artifactApps).length, 0, "scope switch must clear the apps cache");
  preview.resolve({ kind: "opened" });
  await flush();
  assert.equal(ui.state.dockPreview, null, "stale preview response must be dropped after scope switch");
  assert.equal(toast.hidden, true, "stale preview fallback must not toast after scope switch");
  setupScope("thread-b");
  ui.renderArtifactDock();
  assert.match(ui.artifactDock.innerHTML, />a\.md</, "scope switch must clear collapsed folder state");
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview|STALE PREVIEW|OLD PREVIEW/);

  const apps = click("dock-toggle-menu");
  switchThread("thread-c");
  assert.equal(ui.state.artifactMenuIndex, null);
  assert.equal(ui.state.artifactMenuLoading, false);
  apps.resolve(artifactAppsResponse("/proj/out/a.md", [{ name: "StaleApp", path: "/Applications/Stale.app", isDefault: true }]));
  await flush();
  assert.equal(ui.state.artifactApps["/proj/out/a.md"], undefined, "stale apps response must not be cached in the new scope");
  assert.equal(ui.state.artifactMenuLoading, false);
  setupScope("thread-c");
  ui.renderArtifactDock();
  assert.doesNotMatch(ui.artifactDock.innerHTML, /StaleApp/);

  // A scope reset can reuse the first menu ticket while an older request is still pending.
  const oldMenu = click("dock-toggle-menu");
  switchThread("thread-d");
  setupScope("thread-d");
  ui.renderArtifactDock();
  const currentMenu = click("dock-toggle-menu", 1);
  oldMenu.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(ui.state.artifactMenuIndex, 1);
  assert.equal(ui.state.artifactMenuLoading, true);
  assert.deepEqual({ ...ui.state.artifactApps }, {});
  currentMenu.resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  assert.equal(ui.state.artifactMenuIndex, 1);
  assert.equal(ui.state.artifactMenuLoading, false);
});

test("artifact dock opens artifacts in T3 native side panel via React fiber without fallback open RPC", async (t) => {
  const { ui, anchor, toast, requests, click, flush } = artifactDockRequests(t);
  const opened = [];
  attachSidePanel(anchor, "/proj", (p) => opened.push(p));

  const verifyReq = click("dock-open-default", 0);
  assert.equal(verifyReq.action, "artifact:listApps");
  assert.equal(verifyReq.payload.path, "/proj/out/a.md");
  assert.deepEqual(opened, [], "openMention must not run before backend verification resolves");
  verifyReq.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(requests.some((r) => r.action === "artifact:openDefault"), false, "side-panel open must not invoke fallback RPC");
  assert.deepEqual(opened, ["out/a.md"]);
  assert.equal(ui.state.dockPreview, null);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview/);
  assert.equal(toast.hidden, true);
});

test("artifact dock menu shows T3 side-panel option for every artifact and collapses menu on open", async (t) => {
  const { ui, anchor, toast, requests, click, flush } = artifactDockRequests(t);
  const opened = [];
  attachSidePanel(anchor, "/proj", (p) => opened.push(p));

  const apps = click("dock-toggle-menu", 0);
  assert.equal(apps.action, "artifact:listApps");
  apps.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.match(ui.artifactDock.innerHTML, /T3 内置侧面打开/);

  const verifyReq = click("dock-preview-artifact", 0);
  assert.equal(verifyReq.action, "artifact:listApps");
  assert.equal(ui.state.artifactMenuIndex, null, "menu must collapse immediately on side-panel action");
  assert.deepEqual(opened, [], "openMention must not run before backend verification resolves");
  verifyReq.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(requests.some((r) => r.action === "artifact:openDefault"), false, "side-panel menu action must not invoke fallback RPC");
  assert.deepEqual(opened, ["out/a.md"]);
  assert.equal(ui.state.artifactMenuIndex, null, "menu must collapse after opening in side panel");
  assert.equal(toast.hidden, true);
});

test("artifact dock falls back to artifact:openDefault when T3 side-panel openMention throws or fiber is absent", async (t) => {
  const { ui, anchor, toast, requests, click, flush } = artifactDockRequests(t);
  attachSidePanel(anchor, "/proj", () => { throw new Error("side panel unavailable"); });

  const thrownVerify = click("dock-open-default", 0);
  assert.equal(thrownVerify.action, "artifact:listApps");
  thrownVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const thrownFallback = requests[1];
  assert.equal(thrownFallback.action, "artifact:openDefault");
  assert.equal(thrownFallback.payload.path, "/proj/out/a.md");
  thrownFallback.resolve({ kind: "opened" });
  await flush();
  assert.equal(toast.hidden, false);

  delete anchor["__reactFiber$test"];
  const noFiberOpenVerify = click("dock-open-default", 1);
  const noFiberPreviewVerify = click("dock-preview-artifact", 1);
  assert.equal(noFiberOpenVerify.action, "artifact:listApps");
  assert.equal(noFiberPreviewVerify.action, "artifact:listApps");
  noFiberOpenVerify.resolve(artifactAppsResponse("/proj/out/b.md"));
  noFiberPreviewVerify.resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  const noFiberOpen = requests[4];
  const noFiberPreview = requests[5];
  assert.equal(noFiberOpen.action, "artifact:openDefault");
  assert.equal(noFiberOpen.payload.path, "/proj/out/b.md");
  assert.equal(noFiberPreview.action, "artifact:openDefault");
  assert.equal(noFiberPreview.payload.path, "/proj/out/b.md");
  noFiberOpen.resolve({ kind: "opened" });
  noFiberPreview.resolve({ kind: "opened" });
  await flush();
  assert.equal(ui.state.dockPreview, null);
  assert.doesNotMatch(ui.artifactDock.innerHTML, /hub-arc-preview/);
});

test("artifact dock rejects cross-project and throwing-cwd side-panel providers and falls back safely", async (t) => {
  const { ui, anchor, toast, requests, click, flush } = artifactDockRequests(t);
  const opened = [];
  attachSidePanel(anchor, "/proj2", (p) => opened.push(p));

  const verifyCross = click("dock-open-default", 0);
  assert.equal(verifyCross.action, "artifact:listApps");
  verifyCross.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, [], "cross-project provider must never receive openMention");
  const fallbackCross = requests[1];
  assert.equal(fallbackCross.action, "artifact:openDefault");
  fallbackCross.resolve({ kind: "opened" });
  await flush();

  const throwingValue = attachSidePanel(anchor, "/proj", (p) => opened.push(p));
  Object.defineProperty(throwingValue, "cwd", {
    enumerable: true,
    get() { throw new Error("cwd getter boom"); },
  });
  const verifyThrow = click("dock-open-default", 1);
  assert.equal(verifyThrow.action, "artifact:listApps");
  verifyThrow.resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  assert.deepEqual(opened, [], "throwing cwd getter candidate must be rejected without calling openMention");
  const fallbackThrow = requests[3];
  assert.equal(fallbackThrow.action, "artifact:openDefault");
  assert.equal(fallbackThrow.payload.path, "/proj/out/b.md");
  fallbackThrow.resolve({ kind: "opened" });
  await flush();
  assert.equal(toast.hidden, false);
});

test("artifact dock blocks side-panel openMention and fallback when backend verification rejects", async (t) => {
  const { ui, anchor, toast, requests, click, flush } = artifactDockRequests(t);
  const opened = [];
  attachSidePanel(anchor, "/proj", (p) => opened.push(p));

  const verifyReq = click("dock-open-default", 0);
  assert.equal(verifyReq.action, "artifact:listApps");
  verifyReq.reject(new Error("ACCESS DENIED"));
  await flush();
  assert.deepEqual(opened, [], "openMention must never run when artifact:listApps rejects");
  assert.equal(requests.some((r) => r.action === "artifact:openDefault"), false, "fallback openDefault must not run after listApps rejection");
  assert.equal(toast.hidden, false);
  assert.match(toast.innerHTML, /ACCESS DENIED/);
});

test("artifact dock invalidates requests on search-only route changes and when openMention mutates route before throwing", async (t) => {
  const { ui, anchor, toast, requests, click, flush } = artifactDockRequests(t);
  const verifyReq = click("dock-open-default", 0);
  assert.equal(verifyReq.action, "artifact:listApps");
  ui.sandbox.location.search = "?projectRoot=/proj2";
  assert.equal(ui.currentThreadId(), "thread-a");
  verifyReq.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(requests.length, 1, "search-only route change must drop stale listApps before openDefault");
  assert.equal(toast.hidden, true);

  ui.sandbox.location.search = "";
  attachSidePanel(anchor, "/proj", () => {
    ui.sandbox.location.search = "?environmentId=env-2";
    throw new Error("route changed during openMention");
  });
  const verifyPreview = click("dock-preview-artifact", 1);
  assert.equal(verifyPreview.action, "artifact:listApps");
  verifyPreview.resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  assert.equal(requests.some((r) => r.action === "artifact:openDefault"), false, "openMention route mutation before throw must suppress fallback openDefault");
  assert.equal(toast.hidden, true);
});

test("artifact dock closes pending menu synchronously on side-open and drops stale menu errors", async (t) => {
  const { ui, toast, requests, click, flush } = artifactDockRequests(t);
  const menuReq = click("dock-toggle-menu", 0);
  assert.equal(menuReq.action, "artifact:listApps");
  assert.equal(ui.state.artifactMenuIndex, 0);
  assert.equal(ui.state.artifactMenuLoading, true);

  const openVerify = click("dock-open-default", 0);
  assert.equal(ui.state.artifactMenuLoading, false, "menu loading must clear synchronously on side-open");
  assert.equal(ui.state.artifactMenuIndex, null, "menu index must clear synchronously on side-open");
  assert.equal(openVerify.action, "artifact:listApps");

  menuReq.reject(new Error("STALE MENU ERROR"));
  await flush();
  assert.equal(toast.hidden, true, "stale menu error must not toast after menu was closed by side-open");
  assert.doesNotMatch(toast.innerHTML, /STALE MENU ERROR/);

  openVerify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const openFallback = requests[2];
  assert.equal(openFallback.action, "artifact:openDefault");
  openFallback.resolve({ kind: "opened" });
  await flush();
  assert.equal(toast.hidden, false);
  assert.doesNotMatch(toast.innerHTML, /STALE MENU ERROR/);
});

for (const cwd of [undefined, null, "", {}]) {
  test(`artifact dock R1 rejects provider cwd=${JSON.stringify(cwd)}`, async (t) => {
    const { anchor, click, requests, flush } = artifactDockRequests(t);
    const opened = [];
    attachSidePanel(anchor, cwd, (p) => opened.push(p));
    const verify = click("dock-open-default");
    assert.equal(verify.action, "artifact:listApps");
    verify.resolve(artifactAppsResponse("/proj/out/a.md"));
    await flush();
    assert.deepEqual(opened, []);
    assert.equal(requests[1].action, "artifact:openDefault");
    assert.equal(requests[1].payload.path, "/proj/out/a.md");
    requests[1].resolve({ kind: "opened" });
    await flush();
  });
}

test("artifact dock R1 uses only the visible replacement anchor and never searches hidden providers", async (t) => {
  const { ui, anchor, click, requests, flush } = artifactDockRequests(t);
  const opened = [];
  attachSidePanel(anchor, "/proj", (p) => opened.push(["old", p]));
  const verify = click("dock-open-default");
  const current = node();
  current.setAttribute("data-thread-details-block-id", "activity");
  node().appendChild(current);
  attachSidePanel(current, "/proj", (p) => opened.push(["new", p]));
  anchor.hidden = true;
  ui.sandbox.document.querySelectorAll = (sel) => sel.includes("data-thread-details-block") ? [anchor, current] : [];
  ui.sandbox.document.querySelector = (sel) => sel.includes("data-thread-details-block-id") ? anchor : null;
  ui.sandbox.document.body.appendChild(anchor.parentElement);
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.previousElementSibling, current);
  verify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, [["new", "out/a.md"]]);
  assert.equal(requests.length, 1);

  delete current["__reactFiber$test"];
  click("dock-preview-artifact", 1).resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  assert.deepEqual(opened, [["new", "out/a.md"]], "a hidden same-project provider cannot replace the current provider");
  assert.equal(requests[2].action, "artifact:openDefault");
  requests[2].resolve({ kind: "opened" });
  await flush();
});

test("artifact dock R1 refuses an out-of-date sibling before the dock is remounted", async (t) => {
  const { ui, anchor, click, requests, flush } = artifactDockRequests(t);
  const opened = [];
  attachSidePanel(anchor, "/proj", (p) => opened.push(["old", p]));
  const verify = click("dock-open-default");
  anchor.hidden = true;
  const current = node();
  node().appendChild(current);
  attachSidePanel(current, "/proj", (p) => opened.push(["new", p]));
  ui.sandbox.document.querySelectorAll = (sel) => sel.includes("data-thread-details-block") ? [anchor, current] : [];
  assert.equal(ui.artifactDock.previousElementSibling, anchor);
  verify.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, []);
  assert.equal(requests[1].action, "artifact:openDefault");
  requests[1].resolve({ kind: "opened" });
  await flush();
});

for (const action of ["dock-open-default", "dock-preview-artifact", "dock-toggle-menu"]) {
  for (const [reason, result] of [
    ["null", null],
    ["empty", {}],
    ["another file", artifactAppsResponse("/proj/out/b.md")],
    ["missing ok", { kind: "apps", path: "/proj/out/a.md", apps: [] }],
    ["wrong kind", { ...artifactAppsResponse("/proj/out/a.md"), kind: "opened" }],
    ["non-string path", artifactAppsResponse(["/proj/out/a.md"])],
  ]) {
    test(`artifact dock R2 ${action} rejects ${reason} listApps response`, async (t) => {
      const { ui, anchor, toast, click, requests, flush } = artifactDockRequests(t);
      const opened = [];
      attachSidePanel(anchor, "/proj", (p) => opened.push(p));
      const verify = click(action, 0);
      assert.equal(verify.action, "artifact:listApps");
      assert.equal(verify.payload.path, "/proj/out/a.md");
      verify.resolve(result);
      await flush();
      assert.deepEqual(opened, []);
      assert.deepEqual(requests.map((r) => r.action), ["artifact:listApps"]);
      assert.deepEqual({ ...ui.state.artifactApps }, {});
      assert.equal(ui.state.artifactMenuLoading, false);
      assert.equal(toast.hidden, false);
      assert.equal(toast.classList.contains("is-error"), true);
      assert.match(toast.innerHTML, /ARTIFACT_VERIFY_FAILED/);
    });
  }
}

function dockRouterLocation(ui) {
  const location = { pathname: ui.sandbox.location.pathname, searchStr: "?environmentId=env-a" };
  ui.sandbox.window.__TSR_ROUTER__ = { state: { location }, subscribe: () => () => {} };
  ui.setCurrentRoute();
  assert.equal(ui.projectContextReady(), true);
  return location;
}

for (const outcome of ["success", "error", "refreshed"]) {
  test(`artifact dock R3 drops ${outcome} replies after a router-only environment change`, async (t) => {
    const { ui, anchor, click, toast, requests, flush } = artifactDockRequests(t);
    const location = dockRouterLocation(ui);
    const opened = [];
    attachSidePanel(anchor, "/proj", (p) => opened.push(p));
    const open = click("dock-open-default", 0);
    const menu = click("dock-toggle-menu", 1);
    location.searchStr = "?environmentId=env-b";
    assert.equal(ui.currentThreadId(), "thread-a");
    assert.equal(ui.projectContextReady(), false);
    if (outcome === "refreshed") ui.setCurrentRoute();
    if (outcome === "error") {
      open.reject(new Error("STALE OPEN"));
      menu.reject(new Error("STALE MENU"));
    } else {
      open.resolve(artifactAppsResponse("/proj/out/a.md"));
      menu.resolve(artifactAppsResponse("/proj/out/b.md"));
    }
    await flush();
    assert.deepEqual(opened, []);
    assert.equal(requests.length, 2);
    assert.deepEqual({ ...ui.state.artifactApps }, {});
    assert.equal(toast.hidden, true);
    assert.equal(ui.state.artifactMenuIndex, null);
    assert.equal(ui.state.artifactMenuLoading, false);
  });
}

test("artifact dock R3 sends no RPC on unconfirmed router-only changes before checkRoute", (t) => {
  const { ui, click, requests } = artifactDockRequests(t);
  const location = dockRouterLocation(ui);
  location.searchStr = "?environmentId=env-b";
  assert.equal(ui.projectContextReady(), false);
  const before = requests.length;
  for (const action of ["dock-open-default", "dock-preview-artifact", "dock-reveal", "dock-choose-app", "dock-toggle-menu"]) {
    click(action);
  }
  assert.equal(requests.length, before);
  assert.equal(ui.state.artifactMenuIndex, null);
});

test("artifact dock R3 rechecks route after reading provider cwd and before calling openMention", async (t) => {
  const { ui, anchor, click, requests, toast, flush } = artifactDockRequests(t);
  const location = dockRouterLocation(ui);
  const opened = [];
  const value = attachSidePanel(anchor, "/proj", (p) => opened.push(p));
  Object.defineProperty(value, "cwd", {
    get() { location.searchStr = "?environmentId=env-b"; return "/proj"; },
  });
  click("dock-open-default").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, []);
  assert.equal(requests.length, 1);
  assert.equal(toast.hidden, true);
});

for (const action of ["dock-open-default", "dock-preview-artifact"]) {
  test(`artifact dock R4 ${action} leaves newer menus on another row and the same row intact`, async (t) => {
    const { ui, anchor, click, flush } = artifactDockRequests(t);
    const opened = [];
    attachSidePanel(anchor, "/proj", (p) => opened.push(p));
    for (const index of [1, 0]) {
      const verify = click(action, 0);
      const menu = click("dock-toggle-menu", index);
      verify.resolve(artifactAppsResponse("/proj/out/a.md"));
      await flush();
      assert.equal(ui.state.artifactMenuIndex, index);
      assert.equal(ui.state.artifactMenuLoading, true);
      const apps = artifactAppsResponse(index ? "/proj/out/b.md" : "/proj/out/a.md");
      menu.resolve(apps);
      await flush();
      assert.equal(ui.state.artifactMenuIndex, index);
      assert.equal(ui.state.artifactMenuLoading, false);
      assert.equal(ui.state.artifactApps[apps.path], apps);
    }
    assert.deepEqual(opened, ["out/a.md", "out/a.md"]);
  });
}

test("artifact dock R4 preview fallback completion cannot close a newer menu", async (t) => {
  const { ui, click, requests, flush } = artifactDockRequests(t);
  click("dock-preview-artifact").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  const fallback = requests[1];
  assert.equal(fallback.action, "artifact:openDefault");
  const menu = click("dock-toggle-menu");
  fallback.resolve({ kind: "opened" });
  await flush();
  assert.equal(ui.state.artifactMenuIndex, 0);
  assert.equal(ui.state.artifactMenuLoading, true);
  menu.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(ui.state.artifactMenuIndex, 0);
  assert.equal(ui.state.artifactMenuLoading, false);
});

for (const action of ["dock-toggle", "toggle-artifact-dock-setting"]) {
  test(`artifact dock R5a ${action} invalidates pending menu errors synchronously`, async (t) => {
    const { ui, click, toast, flush } = artifactDockRequests(t);
    const menu = click("dock-toggle-menu");
    assert.equal(ui.state.artifactMenuLoading, true);
    click(action);
    assert.equal(ui.state.artifactDockOpen, false);
    assert.equal(ui.state.artifactDockEnabled, action === "dock-toggle");
    assert.equal(ui.state.artifactMenuIndex, null);
    assert.equal(ui.state.artifactMenuLoading, false);
    menu.reject(new Error("CLOSED MENU"));
    await flush();
    assert.equal(toast.hidden, true);
    assert.equal(ui.state.artifactMenuLoading, false);
  });
}

test("artifact dock R5b releases menu loading after a same-project search refresh without caching", async (t) => {
  const { ui, click, toast, flush } = artifactDockRequests(t);
  const menu = click("dock-toggle-menu");
  assert.equal(ui.state.artifactMenuLoading, true);
  ui.sandbox.location.search = "?tab=info";
  ui.setCurrentRoute();
  assert.equal(ui.projectContextReady(), true);
  menu.resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.equal(ui.state.artifactMenuLoading, false);
  assert.equal(ui.state.artifactMenuIndex, null);
  assert.deepEqual({ ...ui.state.artifactApps }, {});
  assert.equal(toast.hidden, true);
});

function dockProviderFiber(host, cwd, environmentId, openMention) {
  return {
    memoizedProps: { value: { cwd, environmentId, openMention } },
    child: { child: { stateNode: host } },
  };
}

test("artifact dock finds only the visible sibling provider with matching cwd and environment in the React root", async (t) => {
  const { ui, anchor, click, requests, flush } = artifactDockRequests(t);
  dockRouterLocation(ui);
  const opened = [];
  const track = (name) => (path) => opened.push([name, path]);
  const hidden = node();
  hidden.hidden = true;
  const first = dockProviderFiber(hidden, "/proj", "env-a", track("hidden"));
  first.sibling = dockProviderFiber(node(), "/other", "env-a", track("other project"));
  first.sibling.sibling = dockProviderFiber(node(), "/proj", "env-b", track("other environment"));
  first.sibling.sibling.sibling = dockProviderFiber(node(), "/proj/", " env-a ", track("composer"));
  const root = node();
  const details = { stateNode: anchor, sibling: { child: first } };
  anchor["__reactFiber$test"] = details;
  root["__reactContainer$test"] = { child: details };
  ui.sandbox.document.getElementById = (id) => id === "root" ? root : null;

  click("dock-open-default").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, [["composer", "out/a.md"]]);
  assert.deepEqual(requests.map((r) => r.action), ["artifact:listApps"]);

  const local = attachSidePanel(anchor, "/proj", track("details"));
  local.environmentId = "env-b";
  click("dock-preview-artifact", 1).resolve(artifactAppsResponse("/proj/out/b.md"));
  await flush();
  assert.deepEqual(opened.at(-1), ["composer", "out/b.md"], "an ancestor in a different environment cannot win");
  local.environmentId = "env-a";
  click("dock-open-default").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened.at(-1), ["details", "out/a.md"], "a matching anchor ancestor has priority");
  assert.equal(opened.length, 3);
  assert.equal(requests.length, 3);
});

test("artifact dock rejects a hidden React root provider without borrowing a sibling host", async (t) => {
  const { ui, click, requests, flush } = artifactDockRequests(t);
  ui.sandbox.location.search = "?environmentId=env-a";
  ui.setCurrentRoute();
  const opened = [];
  const host = node();
  const parent = node();
  parent.setAttribute("hidden", "");
  parent.appendChild(host);
  const provider = dockProviderFiber(host, "/proj", "env-a", (p) => opened.push(p));
  provider.sibling = { stateNode: node() };
  const root = node();
  root["__reactContainer$test"] = { current: { child: provider } };
  ui.sandbox.document.getElementById = (id) => id === "root" ? root : null;
  click("dock-open-default").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, []);
  assert.equal(requests[1].action, "artifact:openDefault");
  requests[1].resolve({ kind: "opened" });
  await flush();

  provider.child = null;
  click("dock-open-default").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, [], "a host outside the provider subtree cannot attest visibility");
  assert.equal(requests[3].action, "artifact:openDefault");
  requests[3].resolve({ kind: "opened" });
  await flush();
});

test("artifact dock stops at a throwing visible React root provider and falls back exactly once", async (t) => {
  const { ui, click, requests, flush } = artifactDockRequests(t);
  ui.sandbox.location.hash = "#/env-a/thread-a";
  ui.state.context.environmentId = "env-a";
  ui.setCurrentRoute();
  const opened = [];
  const first = dockProviderFiber(node(), "/proj", "env-a", (p) => {
    opened.push(["first", p]);
    throw new Error("side panel failed");
  });
  first.sibling = dockProviderFiber(node(), "/proj", "env-a", (p) => opened.push(["second", p]));
  const invalid = dockProviderFiber(node(), "/proj", {}, (p) => opened.push(["invalid environment", p]));
  invalid.sibling = first;
  const root = node();
  root["__reactFiber$test"] = { current: { child: invalid } };
  ui.sandbox.document.getElementById = (id) => id === "root" ? root : null;
  click("dock-preview-artifact").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, [["first", "out/a.md"]]);
  assert.deepEqual(requests.map((r) => r.action), ["artifact:listApps", "artifact:openDefault"]);
  assert.equal(requests[1].payload.path, "/proj/out/a.md");
  requests[1].resolve({ kind: "opened" });
  await flush();
});

test("artifact dock dereferences React 18/19 HostRoot stateNode.current and skips popout portals", async (t) => {
  const { ui, click, requests, flush } = artifactDockRequests(t);
  ui.sandbox.location.hash = "#/env-a/thread-a";
  ui.state.context.environmentId = "env-a";
  ui.setCurrentRoute();
  const opened = [];
  const staleAlternateProvider = dockProviderFiber(node(), "/proj", "env-a", (p) => opened.push(["stale", p]));
  const popoutDocHost = node();
  popoutDocHost.ownerDocument = {};
  const popoutPortal = {
    memoizedProps: { popout: { threadRef: "thread-popout" } },
    child: dockProviderFiber(node(), "/proj", "env-a", (p) => opened.push(["popout-portal", p])),
  };
  const crossDocProvider = dockProviderFiber(popoutDocHost, "/proj", "env-a", (p) => opened.push(["cross-doc", p]));
  const committedProvider = dockProviderFiber(node(), "/proj", "env-a", (p) => opened.push(["committed", p]));
  popoutPortal.sibling = crossDocProvider;
  crossDocProvider.sibling = committedProvider;
  const committedHostRoot = { child: popoutPortal };
  const initialAlternateHostRoot = {
    stateNode: { current: committedHostRoot },
    child: staleAlternateProvider,
  };
  const root = node();
  root["__reactContainer$test"] = initialAlternateHostRoot;
  ui.sandbox.document.getElementById = (id) => id === "root" ? root : null;

  click("dock-open-default").resolve(artifactAppsResponse("/proj/out/a.md"));
  await flush();
  assert.deepEqual(opened, [["committed", "out/a.md"]]);
  assert.deepEqual(requests.map((r) => r.action), ["artifact:listApps"]);
});

test("artifact dock opens side panel when details anchor is a display:contents wrapper over a visible inner block", async (t) => {
  const outer = node();
  outer.setAttribute("data-thread-details-block-id", "relations");
  outer.getClientRects = () => [];
  outer.getBoundingClientRect = () => ({ left: 0, right: 0, top: 0, bottom: 0, width: 0, height: 0 });
  const inner = node();
  inner.setAttribute("data-thread-details-block", "relations");
  outer.appendChild(inner);
  const hostContainer = node();
  hostContainer.appendChild(outer);

  const requests = [];
  const opened = [];
  const root = node();
  root["__reactContainer$test"] = {
    stateNode: { current: { child: dockProviderFiber(node(), "/proj", "env-a", (p) => opened.push(p)) } },
  };
  const ui = harness(async (action, payload) => new Promise((resolve, reject) => {
    requests.push({ action, payload, resolve, reject });
  }), {
    location: { pathname: "/threads/thread-a", hash: "#/env-a/thread-a" },
    document: {
      getElementById: (id) => id === "root" ? root : null,
      querySelectorAll: (sel) => sel.includes("data-thread-details-block") ? [outer, inner] : [],
    },
  });
  t.after(() => ui.destroy());
  ui.setStyle((el) => el === outer ? { display: "contents", visibility: "visible" } : { visibility: "visible" });
  ui.ready();
  Object.assign(ui.state, {
    threadId: "thread-a",
    projectRoot: "/proj",
    connected: true,
    artifactDockEnabled: true,
    open: false,
    hubSettingsOpen: false,
    context: { threadId: "thread-a", projectRoot: "/proj", environmentId: "env-a" },
  });
  ui.cache.board = { threadId: "thread-a", projectRoot: "/proj", steps: [], artifacts: [{ name: "a.md", path: "/proj/out/a.md", sizeBytes: 100 }] };
  ui.setCurrentRoute();
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.previousElementSibling, outer);

  const clickAction = (action) => {
    const target = node();
    target.dataset = { action, index: "0" };
    target.closest = (sel) => sel.includes("data-action") ? target : null;
    ui.artifactDock.contains = (el) => el === target;
    ui.onClick({ target });
  };
  clickAction("dock-open-default");
  assert.equal(requests.length, 1);
  assert.equal(requests[0].action, "artifact:listApps");
  requests[0].resolve(artifactAppsResponse("/proj/out/a.md"));
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(opened, ["out/a.md"]);
  assert.deepEqual(requests.map((r) => r.action), ["artifact:listApps"]);
});

test("artifact dock theme follows the host only, never hub theme inline variables", () => {
  const visibleBlock = () => {
    const block = node();
    block.getClientRects = () => [{ width: 280, height: 40 }];
    block.getBoundingClientRect = () => ({ left: 0, right: 280, top: 0, bottom: 40, width: 280, height: 40 });
    return block;
  };
  const anchor = visibleBlock();
  const hostClasses = new Set();
  const documentElement = {
    lang: "zh",
    dataset: {},
    classList: { contains: (name) => hostClasses.has(name) },
    getAttribute: () => null,
  };
  const ui = harness(async () => ({}), {
    location: { pathname: "/threads/local-thread", hash: "#/threads/local-thread" },
    document: {
      documentElement,
      querySelectorAll: (sel) => sel.includes("data-thread-details-block") ? [anchor] : [],
    },
  });
  ui.ready();
  Object.assign(ui.state, {
    threadId: "local-thread",
    projectRoot: "/proj",
    connected: true,
    artifactDockEnabled: true,
    open: false,
    hubSettingsOpen: false,
    context: { threadId: "local-thread", projectRoot: "/proj" },
  });
  ui.cache.board = { threadId: "local-thread", projectRoot: "/proj", steps: [], artifacts: [{ name: "a.md", path: "/proj/out/a.md", sizeBytes: 100 }] };

  ui.applyTheme("dark");
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.hidden, false);
  assert.equal(ui.artifactDock.classList.contains("is-dark"), false, "dark hub theme must not darken the dock on a light host");
  assert.equal(ui.artifactDock.style.getPropertyValue("--hub-ink"), "", "dock must not receive hub inline ink variables");
  assert.equal(ui.artifactDock.style.getPropertyValue("--hub-bg"), "", "dock must not receive hub inline background variables");
  assert.notEqual(ui.artifactDock.style.colorScheme, "dark", "dock color-scheme must not come from the hub theme");

  hostClasses.add("dark");
  ui.applyTheme("white");
  ui.renderArtifactDock();
  assert.equal(ui.artifactDock.classList.contains("is-dark"), true, "dark host must darken the dock under a light hub theme");
  assert.equal(ui.artifactDock.style.getPropertyValue("--hub-ink"), "");
  assert.match(drawerSource, /#t3-hub-artifact-dock\{--arc-fg:/, "dock must define light host tokens");
  assert.match(drawerSource, /#t3-hub-artifact-dock\.is-dark\{--arc-fg:/, "dock must define dark host tokens");
  ui.destroy();
});

test("composer plan pill prepends into native pill row when present and falls back to centered #t3-hub-plan-dock on React unmount", () => {
  const container = node();
  const { shell, editor } = composerMock({ left: 240, right: 1040, top: 620, bottom: 760, width: 800, height: 140 });
  shell.parentElement = container;
  const nativePillRow = node();
  nativePillRow.parentElement = container;
  nativePillRow.getBoundingClientRect = () => ({ left: 460, right: 820, top: 582, bottom: 612, width: 360, height: 30 });
  nativePillRow.getClientRects = () => [nativePillRow.getBoundingClientRect()];
  const filesPill = node();
  filesPill.textContent = "1 个文件变更 +3 -2";
  const donePill = node();
  donePill.textContent = "已结束 2";
  nativePillRow.appendChild(filesPill);
  nativePillRow.appendChild(donePill);
  nativePillRow.querySelectorAll = (sel) => sel.includes("button") ? [filesPill, donePill] : [];
  container.appendChild(nativePillRow);
  container.appendChild(shell);
  container.querySelectorAll = () => [nativePillRow, shell];

  const ui = harness(undefined, {
    document: { querySelectorAll: (sel) => sel.includes("composer-shell") ? [editor] : [] },
  });
  ui.setStyle((el) => el === nativePillRow ? { display: "inline-flex", flexDirection: "row", visibility: "visible" } : { visibility: "visible" });
  ui.ready();
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { steps: [{ id: "1", text: "Verify pill dock", status: "in-progress" }] };

  // 1. Native pill row found -> planHandle prepended at index 0 and floating dock hidden
  ui.renderLiveBoard();
  assert.equal(ui.planHandle.parentElement, nativePillRow);
  assert.equal(nativePillRow.firstElementChild, ui.planHandle);
  assert.equal(ui.planHandle.dataset.docked, "native");
  assert.equal(ui.planHandle.hidden, false);
  assert.equal(ui.planDock.hidden, true);

  // 2. React unmounts native pill row -> planHandle cleanly moves back into centered floating #t3-hub-plan-dock 8px above composer
  nativePillRow.isConnected = false;
  container.querySelectorAll = () => [shell];
  ui.positionConversationTools();
  assert.equal(ui.planHandle.parentElement, ui.planDock);
  assert.equal(ui.planHandle.dataset.docked, "floating");
  assert.equal(ui.planDock.hidden, false);
  assert.equal(ui.planDock.style.left, "640px");
  assert.equal(ui.planDock.style.bottom, "188px");
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");

  // 3. When drawer opens or composer disappears, planHandle & planDock hide cleanly
  ui.state.open = true;
  ui.positionConversationTools();
  assert.equal(ui.planHandle.hidden, true);
  assert.equal(ui.planDock.hidden, true);
  ui.destroy();
});

test("plan popover expands upward centered above #t3-hub-plan-handle, clamps horizontally, and flips down only when spaceAbove < 150", () => {
  const { editor } = composerMock();
  const ui = harness(undefined, {
    innerWidth: 1000,
    innerHeight: 800,
    document: { querySelectorAll: (sel) => sel.includes("composer-shell") ? [editor] : [] },
  });
  ui.ready();
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { steps: [{ id: "1", text: "Step one", status: "in-progress" }] };

  // Measure actual popover height = 180 after unhiding
  ui.liveBoard.getBoundingClientRect = () => ({ left: 0, top: 0, right: 360, bottom: 180, width: 360, height: 180 });
  ui.planHandle.getBoundingClientRect = () => ({ left: 440, right: 560, top: 584, bottom: 612, width: 120, height: 28 });
  ui.setPlanPopover(true);
  assert.equal(ui.liveBoard.hidden, false);
  assert.equal(ui.liveBoard.dataset.placement, "top");
  assert.equal(ui.liveBoard.style.width, "360px");
  assert.equal(ui.liveBoard.style.left, "320px");
  assert.equal(ui.liveBoard.style.top, "396px");

  // Near right edge -> horizontally clamped to innerWidth - width - 8 = 632px
  ui.planHandle.getBoundingClientRect = () => ({ left: 920, right: 990, top: 584, bottom: 612, width: 70, height: 28 });
  ui.positionPlanPopover();
  assert.equal(ui.liveBoard.style.left, "632px");

  // Near top edge (spaceAbove < 150 && spaceBelow > spaceAbove) -> flips downward
  ui.planHandle.getBoundingClientRect = () => ({ left: 440, right: 560, top: 80, bottom: 108, width: 120, height: 28 });
  ui.positionPlanPopover();
  assert.equal(ui.liveBoard.dataset.placement, "bottom");
  assert.equal(ui.liveBoard.style.top, "116px");
  ui.destroy();
});

test("performance hardening: lazy popover, pill signature guard, narrowed MutationObserver, scroll guard, and 120ms memory search debounce", () => {
  const scheduled = [];
  const { editor } = composerMock();
  const ui = harness(undefined, {
    document: { querySelectorAll: (sel) => sel.includes("composer-shell") ? [editor] : [] },
    setTimeout: (fn, delay) => { scheduled.push({ fn, delay }); return scheduled.length; },
    clearTimeout: () => {},
  });
  ui.ready();
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { steps: [{ id: "1", text: "Fast path", status: "in-progress" }] };

  // 1. Track innerHTML write counts on planHandle and liveBoard
  let pillWrites = 0, popoverWrites = 0;
  let pillHtml = "", popoverHtml = "";
  Object.defineProperty(ui.planHandle, "innerHTML", { get: () => pillHtml, set(v) { pillWrites++; pillHtml = v; } });
  Object.defineProperty(ui.liveBoard, "innerHTML", { get: () => popoverHtml, set(v) { popoverWrites++; popoverHtml = v; } });

  ui.renderLiveBoard();
  assert.equal(pillWrites, 1, "first render writes plan pill once");
  assert.equal(popoverWrites, 0, "closed popover skips innerHTML write completely");
  ui.renderLiveBoard();
  ui.renderLiveBoard();
  assert.equal(pillWrites, 1, "identical plan state triggers zero redundant pill innerHTML writes");
  assert.equal(popoverWrites, 0);

  // Opening popover renders popover once; repeated renderLiveBoard with same content skips rewrite
  ui.setPlanPopover(true);
  assert.equal(popoverWrites, 1);
  ui.renderLiveBoard();
  assert.equal(popoverWrites, 1, "unchanged popover content skips redundant innerHTML write");

  // 2. Memory search debounce is 120ms
  scheduled.length = 0;
  ui.onInput({ target: { name: "memoryQuery", value: "perf" } });
  assert.equal(scheduled.length, 1);
  assert.equal(scheduled[0].delay, 120);

  // 3. Static source contracts for MutationObserver, scroll guard, and renderLiveBoard without applyTheme()
  assert.match(drawerSource, /observer\.observe\(document\.body,\s*\{\s*childList:\s*true,\s*subtree:\s*true,\s*attributes:\s*true,\s*attributeFilter:\s*\["hidden",\s*"aria-hidden",\s*"aria-modal",\s*"data-closed",\s*"open"\]\s*\}\)/);
  assert.doesNotMatch(drawerSource, /observer\.observe\(document\.body,[^)]*["'](?:style|class)["']/);
  assert.match(drawerSource, /listen\(document,\s*"scroll",\s*\(\)\s*=>\s*\{\s*if\s*\(!disposed && state\.planOpen\)\s*schedulePopoverReposition\(\);/);
  const renderLiveBoardSrc = drawerSource.match(/function renderLiveBoard\(\)[\s\S]*?\n    \}/)?.[0] || "";
  assert.ok(renderLiveBoardSrc.length > 0);
  assert.doesNotMatch(renderLiveBoardSrc, /applyTheme\(/, "renderLiveBoard must never re-run applyTheme()");
  ui.destroy();
});

test("XSS hardening: Resources pane (malicious MCP/Skill names & descriptions) and Plan Markdown popover branch strictly escape HTML", () => {
  const { editor } = composerMock();
  const ui = harness(undefined, {
    document: { querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []) },
  });
  ui.ready();
  Object.assign(ui.state, {
    connected: true,
    projectRoot: "/fixture",
    threadId: "thread-a",
    context: { threadId: "thread-a", projectRoot: "/fixture" },
    hubSettingsOpen: true,
    hubSettingsTab: "resources",
    providerResProvider: "codex",
    providerResKind: "mcp",
  });

  // 1. Resources pane XSS: malicious provider label, MCP name/description/sourceFile, and Skill name/description/sourceDir
  const evilImg = attacks[0];
  const evilAttr = attacks[1];
  const evilSvg = attacks[2];
  const evilScript = '<script>alert("xss")</script>';
  ui.cache.providerResources = {
    providers: [
      {
        id: "codex",
        label: `Codex ${evilImg}`,
        counts: { mcp: 2, skills: 2, plugins: 0 },
        mcp: [
          { id: evilAttr, name: evilImg, description: evilScript, sourceFile: `/tmp/${evilAttr}`, enabled: true, provider: "codex", kind: "mcp" },
          { id: "safe-mcp", name: evilSvg, description: evilAttr, enabled: false, provider: "codex", kind: "mcp" },
        ],
        skills: [
          { id: "evil-skill", name: `${evilImg} ${evilScript}`, description: evilSvg, sourceDir: `/tmp/${evilAttr}`, enabled: true, provider: "codex", kind: "skills" },
          { id: "evil-skill-2", name: evilAttr, description: evilImg, enabled: false, provider: "codex", kind: "skills" },
        ],
        plugins: [],
      },
    ],
  };

  for (const kind of ["mcp", "skills"]) {
    ui.state.providerResKind = kind;
    ui.renderHubSettingsPanel();
    const paneHtml = ui.nodes.get("#t3-hub-settings-resources-pane").innerHTML;
    assert.doesNotMatch(paneHtml, /<img\s+src=x/i, `${kind}: raw <img> tag must never appear`);
    assert.doesNotMatch(paneHtml, /<script>/i, `${kind}: raw <script> tag must never appear`);
    assert.doesNotMatch(paneHtml, /<svg\s+onload=/i, `${kind}: raw <svg onload> tag must never appear`);
    assert.doesNotMatch(paneHtml, /"\s*autofocus\s+onfocus=/i, `${kind}: unescaped attribute breakout must never appear`);
    assert.match(paneHtml, /&lt;img src=x onerror=alert\(1\)&gt;/, `${kind}: escaped <img> payload must be rendered as text`);
    assert.match(paneHtml, /&lt;script&gt;alert\(&quot;xss&quot;\)&lt;\/script&gt;/, `${kind}: escaped <script> payload must be rendered as text`);
  }

  // 2. Plan Markdown popover branch (steps: [], planMarkdown with <img onerror> & <script>)
  ui.cache.board = {
    steps: [],
    planMarkdown: `# Release Plan\n- ${evilImg}\n- ${evilScript}\n- ${evilSvg}`,
  };
  ui.setPlanPopover(true);
  const popoverHtml = ui.liveBoard.innerHTML;
  assert.match(popoverHtml, /class="hub-plan-document"/, "empty steps must render the planMarkdown branch");
  assert.doesNotMatch(popoverHtml, /<img\s+src=x/i, "planMarkdown must escape <img> tags");
  assert.doesNotMatch(popoverHtml, /<script>/i, "planMarkdown must escape <script> tags");
  assert.doesNotMatch(popoverHtml, /<svg\s+onload=/i, "planMarkdown must escape <svg onload> tags");
  assert.match(popoverHtml, /&lt;img src=x onerror=alert\(1\)&gt;/);
  assert.match(popoverHtml, /&lt;script&gt;alert\(&quot;xss&quot;\)&lt;\/script&gt;/);
  assert.match(popoverHtml, /&lt;svg onload=alert\(1\)&gt;/);
  ui.destroy();
});

test("floating #t3-hub-plan-dock auto-shifts left to avoid centered Scroll-to-bottom button, falls back right if cramped, and re-centers when hidden", () => {
  const container = node();
  const { shell, editor } = composerMock({ left: 240, right: 1040, top: 620, bottom: 760, width: 800, height: 140 });
  shell.parentElement = container;
  const scrollBtn = node();
  scrollBtn.textContent = "Scroll to bottom";
  scrollBtn.parentElement = container;
  let scrollRect = { left: 600, right: 680, top: 582, bottom: 614, width: 80, height: 32 };
  scrollBtn.getBoundingClientRect = () => scrollRect;
  scrollBtn.getClientRects = () => (scrollBtn.hidden ? [] : [scrollRect]);

  const msgBtn = node();
  msgBtn.parentElement = container;
  msgBtn.closest = (sel) => (sel.includes("data-message-id") ? msgBtn : null);
  msgBtn.getBoundingClientRect = () => ({ left: 600, right: 680, top: 582, bottom: 614, width: 80, height: 32 });
  msgBtn.getClientRects = () => [{ width: 80, height: 32 }];

  container.appendChild(scrollBtn);
  container.appendChild(msgBtn);
  container.appendChild(shell);
  container.querySelectorAll = (sel) => (sel.includes("button") ? [scrollBtn, msgBtn] : [shell]);

  const ui = harness(undefined, {
    document: { querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []) },
  });
  let scrollStyle = { display: "inline-flex", visibility: "visible", opacity: "1" };
  ui.setStyle((el) => (el === scrollBtn ? scrollStyle : { visibility: "visible", opacity: "1" }));
  ui.ready();
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { steps: [{ id: "1", text: "Avoid overlap", status: "in-progress" }] };
  ui.planHandle.getBoundingClientRect = () => ({ left: 0, right: 112, top: 584, bottom: 612, width: 112, height: 28 });

  // 1. Centered Scroll-to-bottom button -> pill auto-shifts left with >= 8px gap
  ui.renderLiveBoard();
  assert.equal(ui.planHandle.dataset.docked, "floating");
  assert.equal(ui.planHandle.dataset.avoided, "left");
  assert.equal(ui.planDock.style.transform, "none");
  const shiftedLeft = parseFloat(ui.planDock.style.left);
  assert.ok(shiftedLeft + 112 + 8 <= scrollRect.left, `expected left (${shiftedLeft}) + 112 + 8 <= ${scrollRect.left}`);

  // 2. When left space is insufficient (< surfaceRect.left + 4), falls back to right of obstruction
  scrollRect = { left: 260, right: 680, top: 582, bottom: 614, width: 420, height: 32 };
  ui.placePlanHandle(true);
  assert.equal(ui.planHandle.dataset.avoided, "right");
  assert.equal(ui.planDock.style.left, "688px");
  assert.equal(ui.planDock.style.transform, "none");

  // 3. When Scroll-to-bottom fades out (opacity <= 0.05) or hides, pill returns to center (msgBtn ignored)
  scrollRect = { left: 600, right: 680, top: 582, bottom: 614, width: 80, height: 32 };
  scrollStyle = { display: "inline-flex", visibility: "visible", opacity: "0" };
  ui.placePlanHandle(true);
  assert.equal(ui.planHandle.dataset.avoided, undefined);
  assert.equal(ui.planDock.style.left, "640px");
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");

  scrollStyle = { display: "inline-flex", visibility: "visible", opacity: "1" };
  scrollBtn.hidden = true;
  ui.placePlanHandle(true);
  assert.equal(ui.planHandle.dataset.avoided, undefined);
  assert.equal(ui.planDock.style.left, "640px");
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");

  // 4. Static contract: smooth transition + 120ms throttled scroll avoidance + destroy cleanup
  assert.match(drawerSource, /#t3-hub-plan-dock\{[^}]*transition:left \.14s ease,transform \.14s ease/);
  assert.match(drawerSource, /scheduleFloatingAvoidance\(\)/);
  assert.match(drawerSource, /cancelTimer\(avoidTimer\)/);
  ui.destroy();
});

test("monochrome design contract: zero legacy blue hexes in drawer & memory UI and no duplicate '已完成' in completed plan popover", () => {
  const bannedBlueRe = /#(?:2563eb|3980f6|3b82f6|1d4ed8|eff6ff|dbeafe|bfdbfe|60a5fa|93c5fd|dbe4f0|f1f6ff|c8dcff)\b/i;
  assert.doesNotMatch(drawerSource, bannedBlueRe, "src/hub-drawer-ui.js must contain zero banned blue hex codes");
  assert.doesNotMatch(memoryPluginSource, bannedBlueRe, "plugins/t3-hub-memory/ui.js must contain zero banned blue hex codes");

  const { editor } = composerMock();
  const ui = harness(undefined, {
    document: { querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []) },
  });
  ui.ready();
  assert.equal(ui.hubThemes.white.accent, "#111111");
  assert.equal(ui.hubThemes.dark.accent, "#fafafa");
  assert.equal(ui.hubThemes.dark.onActive, "#0a0a0a");

  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = {
    steps: [
      { id: "1", text: "A", status: "completed" },
      { id: "2", text: "B", status: "completed" },
      { id: "3", text: "C", status: "completed" },
      { id: "4", text: "D", status: "completed" },
    ],
    progress: { completed: 4, total: 4 },
  };
  ui.setPlanPopover(true);
  const summaryHtml = ui.liveBoard.innerHTML.match(/<div class="hub-plan-summary">[\s\S]*?<\/div>/)?.[0] || "";
  assert.match(summaryHtml, /已完成 · 4\/4/);
  assert.equal([...summaryHtml.matchAll(/已完成/g)].length, 1, "completed plan summary must not repeat '已完成'");
  assert.equal(ui.hubThemes.white.muted, "#636369");
  assert.equal(ui.hubThemes.dark.muted, "#a1a1aa");
  ui.destroy();
});

test("composer avoidance handles multi-obstruction stepping, narrow viewport clamp, [data-message-role] exclusion, and undefined getComputedStyle", () => {
  const { shell, editor } = composerMock({ left: 40, right: 760, top: 620, bottom: 720, width: 720, height: 100 });
  const container = node();
  shell.parentElement = container;

  const obsCenter = node();
  obsCenter.parentElement = container;
  let rCenter = { left: 360, right: 440, top: 582, bottom: 614, width: 80, height: 32 };
  obsCenter.getBoundingClientRect = () => rCenter;
  obsCenter.getClientRects = () => [rCenter];

  const obsSecondLeft = node();
  obsSecondLeft.parentElement = container;
  let rSecond = { left: 230, right: 340, top: 582, bottom: 614, width: 110, height: 32 };
  obsSecondLeft.getBoundingClientRect = () => rSecond;
  obsSecondLeft.getClientRects = () => (obsSecondLeft.hidden ? [] : [rSecond]);

  const roleMsgBtn = node();
  roleMsgBtn.parentElement = container;
  roleMsgBtn.closest = (sel) => (sel.includes("data-message-role") ? roleMsgBtn : null);
  roleMsgBtn.getBoundingClientRect = () => ({ left: 360, right: 440, top: 582, bottom: 614, width: 80, height: 32 });
  roleMsgBtn.getClientRects = () => [{ width: 80, height: 32 }];

  container.appendChild(obsCenter);
  container.appendChild(obsSecondLeft);
  container.appendChild(roleMsgBtn);
  container.appendChild(shell);
  container.querySelectorAll = (sel) => (sel.includes("button") ? [obsCenter, obsSecondLeft, roleMsgBtn] : [shell]);

  const ui = harness(undefined, {
    innerWidth: 800,
    document: { querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []) },
  });
  ui.ready();
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { steps: [{ id: "1", text: "Multi-obs", status: "in-progress" }] };
  ui.planHandle.getBoundingClientRect = () => ({ left: 0, right: 112, top: 584, bottom: 612, width: 112, height: 28 });

  // 1. Two obstructions: left shift steps past obsSecondLeft instead of overlapping it
  ui.placePlanHandle(true);
  const leftX = parseFloat(ui.planDock.style.left);
  assert.equal(ui.planHandle.dataset.avoided, "left");
  assert.ok(leftX + 112 + 8 <= rSecond.left, `must clear second obstruction (${leftX} + 120 <= ${rSecond.left})`);
  assert.ok(leftX >= 44 && leftX + 112 <= 792);

  // 2. Narrow viewport right-edge clamp: wide obstruction near right edge never pushes pill outside 800px window
  obsSecondLeft.hidden = true;
  rCenter = { left: 90, right: 740, top: 582, bottom: 614, width: 650, height: 32 };
  ui.placePlanHandle(true);
  const clampedX = parseFloat(ui.planDock.style.left);
  assert.ok(clampedX >= 44 && clampedX + 112 <= 792, `clampedX ${clampedX} must stay strictly within viewport`);

  // 3. [data-message-role] button alone must NOT trigger avoidance; undefined getComputedStyle must NOT throw
  obsCenter.hidden = true;
  ui.setStyle(() => undefined);
  assert.doesNotThrow(() => ui.placePlanHandle(true));
  assert.equal(ui.planHandle.dataset.avoided, undefined);
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");
  ui.destroy();
});

test("floating plan pill matches native Scroll-to-bottom height, typography, and exact vertical baseline without jumping on hide", () => {
  const { shell, editor } = composerMock({ left: 200, right: 1000, top: 620, bottom: 740, width: 800, height: 120 });
  const container = node();
  shell.parentElement = container;

  const nativeScrollBtn = node();
  nativeScrollBtn.parentElement = container;
  nativeScrollBtn.textContent = "滚动到底部";
  const scrollRect = { left: 550, right: 650, top: 578, bottom: 602, width: 100, height: 24 };
  nativeScrollBtn.getBoundingClientRect = () => scrollRect;
  nativeScrollBtn.getClientRects = () => (nativeScrollBtn.hidden ? [] : [scrollRect]);

  container.appendChild(nativeScrollBtn);
  container.appendChild(shell);
  container.querySelectorAll = (sel) => (sel.includes("button") ? [nativeScrollBtn] : [shell]);

  const ui = harness(undefined, {
    innerWidth: 1200,
    innerHeight: 900,
    document: { querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []) },
  });
  ui.ready();
  ui.setStyle((el) => (el === nativeScrollBtn ? { display: "inline-flex", visibility: "visible", opacity: "1", fontSize: "12px", paddingLeft: "10px", paddingRight: "10px" } : { display: "block", visibility: "visible", opacity: "1" }));
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { steps: [{ id: "1", text: "Align", status: "completed" }] };
  ui.planHandle.getBoundingClientRect = () => ({ left: 0, right: 98, top: 578, bottom: 602, width: 98, height: 24 });

  // 1. Alongside native Scroll-to-bottom button: exact height, padding, font-size, and bottom alignment (900 - 602 = 298px)
  ui.placePlanHandle(true);
  assert.equal(ui.planHandle.dataset.avoided, "left");
  assert.equal(ui.planHandle.style.height, "24px");
  assert.equal(ui.planHandle.style.fontSize, "12px");
  assert.equal(ui.planHandle.style.paddingLeft, "10px");
  assert.equal(ui.planHandle.style.paddingRight, "10px");
  assert.equal(ui.planDock.style.bottom, "298px");

  // 2. When native button hides: keeps 24px height and lowers smoothly to +8px above composer (288px) to clear waiting-subagents row
  nativeScrollBtn.hidden = true;
  ui.placePlanHandle(true);
  assert.equal(ui.planHandle.dataset.avoided, undefined);
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");
  assert.equal(ui.planHandle.style.height, "24px");
  assert.equal(ui.planDock.style.bottom, "288px");

  // 2a. Right-aligned waiting-subagents status buttons ("详情" / "停止") above composer must NOT lift plan dock up onto that row
  const detailsBtn = node();
  detailsBtn.parentElement = container;
  detailsBtn.textContent = "详情";
  const detailsRect = { left: 910, right: 944, top: 568, bottom: 590, width: 34, height: 22 };
  detailsBtn.getBoundingClientRect = () => detailsRect;
  detailsBtn.getClientRects = () => [detailsRect];
  const stopBtn = node();
  stopBtn.parentElement = container;
  stopBtn.textContent = "停止";
  const stopRect = { left: 950, right: 984, top: 568, bottom: 590, width: 34, height: 22 };
  stopBtn.getBoundingClientRect = () => stopRect;
  stopBtn.getClientRects = () => [stopRect];
  container.querySelectorAll = (sel) => (sel.includes("button") ? [detailsBtn, stopBtn, nativeScrollBtn] : [shell]);
  ui.placePlanHandle(true);
  assert.equal(ui.planDock.style.bottom, "288px", "status-row 详情/停止 buttons must NOT hijack refEntry or lift plan dock");
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");
  assert.equal(ui.planDock.style.gap, "");

  // 2a2. When Scroll-to-bottom IS visible with BOTH plan pill and runtime pill: flank left & right (plan left, runtime right)
  nativeScrollBtn.hidden = false;
  ui.runtimePill.getBoundingClientRect = () => ({ left: 0, right: 68, top: 578, bottom: 602, width: 68, height: 24 });
  ui.placePlanHandle(true, { plan: true, runtime: true });
  assert.equal(ui.planDock.style.bottom, "298px");
  assert.equal(ui.planDock.style.left, "444px", "plan pill placed 8px left of scroll button (550 - 98 - 8)");
  assert.equal(ui.planDock.style.gap, "116px", "transparent gap spans scroll button width + 2*8px (100 + 16)");
  assert.equal(ui.planDock.style.transform, "none");
  assert.equal(ui.planHandle.dataset.avoided, "left");
  assert.equal(ui.runtimePill.dataset.avoided, "right");

  // And hiding Scroll-to-bottom collapses them back together centered at +8px with default gap
  nativeScrollBtn.hidden = true;
  ui.placePlanHandle(true, { plan: true, runtime: true });
  assert.equal(ui.planDock.style.bottom, "288px");
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");
  assert.equal(ui.planDock.style.gap, "");
  assert.equal(ui.planHandle.dataset.avoided, undefined);
  assert.equal(ui.runtimePill.dataset.avoided, undefined);

  // 2a3. An ordinary centered button (NOT Scroll-to-bottom) must NOT lift bottom or trigger flanking
  const genericCenterBtn = node();
  genericCenterBtn.parentElement = container;
  genericCenterBtn.textContent = "查看日志";
  const genericRect = { left: 550, right: 650, top: 568, bottom: 590, width: 100, height: 22 };
  genericCenterBtn.getBoundingClientRect = () => genericRect;
  genericCenterBtn.getClientRects = () => [genericRect];
  container.querySelectorAll = (sel) => (sel.includes("button") ? [genericCenterBtn] : [shell]);
  ui.placePlanHandle(true, { plan: true, runtime: true });
  assert.equal(ui.planDock.style.bottom, "288px", "ordinary centered button must NOT lift plan dock above +8px");
  assert.equal(ui.planDock.style.gap, "", "ordinary centered button must NOT trigger flanking gap");

  // 2a4. Direct placePlanHandle() call while drawer is open must respect visibility guard and keep nodes hidden
  ui.state.open = true;
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, true);
  assert.equal(ui.planHandle.hidden, true);
  assert.equal(ui.runtimePill.hidden, true);
  ui.placePlanHandle(true, { plan: true, runtime: true });
  assert.equal(ui.planDock.hidden, true, "direct placePlanHandle must not unhide planDock when drawer is open");
  assert.equal(ui.planHandle.hidden, true);
  assert.equal(ui.runtimePill.hidden, true);
  ui.state.open = false;

  // 2a5. Narrow composer near left edge clamps combined pills strictly within viewport (>= 8px)
  const narrowRect = { left: 10, right: 160, top: 620, bottom: 740, width: 150, height: 120 };
  const origShellRect = shell.getBoundingClientRect;
  shell.getBoundingClientRect = () => narrowRect;
  container.querySelectorAll = (sel) => (sel.includes("button") ? [] : [shell]);
  ui.placePlanHandle(true, { plan: true, runtime: true });
  assert.equal(ui.planDock.style.transform, "none");
  assert.ok(parseFloat(ui.planDock.style.left) >= 8, `clamped left (${ui.planDock.style.left}) must stay >= 8px`);
  shell.getBoundingClientRect = origShellRect;

  container.querySelectorAll = (sel) => (sel.includes("button") ? [nativeScrollBtn] : [shell]);

  // 2b. Focusing a subagent composer outside [data-chat-column] must NOT steal the main plan dock
  const sub = composerMock({ left: 900, right: 1180, top: 620, bottom: 740, width: 280, height: 120 });
  const mainCol = node();
  mainCol.contains = (el) => el === shell || el === editor;
  mainCol.querySelectorAll = () => [editor];
  ui.sandbox.document.querySelector = (sel) => (sel === "[data-chat-column]" ? mainCol : null);
  ui.sandbox.document.activeElement = sub.editor;
  ui.placePlanHandle(true);
  assert.equal(ui.planDock.style.left, "600px", "plan dock stays centered on main composer, never stolen by subagent pane");

  // 3. When hiding plan pill: inline metric overrides reset cleanly
  ui.placePlanHandle(false);
  assert.equal(ui.planHandle.style.height, "");
  assert.equal(ui.planHandle.style.fontSize, "");
  assert.equal(ui.planHandle.style.paddingLeft, "");
  assert.equal(ui.planHandle.style.paddingRight, "");
  ui.destroy();
});

test("plan dock yields to bottom HUD context/stats popovers so it never overlaps them, while staying visible for top-right quota popovers", () => {
  const { shell, editor } = composerMock({ left: 200, right: 1000, top: 620, bottom: 740, width: 800, height: 120 });
  const container = node();
  shell.parentElement = container;
  container.appendChild(shell);
  container.querySelectorAll = () => [shell];

  const hudPop = node();
  hudPop.id = "t3-hud-popover";

  const ui = harness(undefined, {
    innerWidth: 1200,
    innerHeight: 900,
    document: {
      querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []),
      getElementById: (id) => (id === "t3-hud-popover" ? hudPop : null),
    },
  });
  ui.ready();
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.cache.board = { steps: [{ id: "1", text: "Done", status: "completed" }] };
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, false);
  assert.equal(ui.planHandle.hidden, false);

  // 1. Bottom context popover opens -> plan dock hides cleanly (never covers context card across stacking contexts)
  hudPop.dataset.mode = "context";
  hudPop.classList.add("visible");
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, true);
  assert.equal(ui.planHandle.hidden, true);

  // 2. Context popover closes -> plan dock immediately returns
  hudPop.classList.remove("visible");
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, false);
  assert.equal(ui.planHandle.hidden, false);

  // 3. Top-right quota popover opens -> plan dock stays visible
  hudPop.dataset.mode = "quota";
  hudPop.classList.add("visible");
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, false);
  assert.equal(ui.planHandle.hidden, false);

  // 4. Stats popover hides plan dock; removing visible class without event immediately restores on next layout pass
  hudPop.dataset.mode = "stats";
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, true);
  hudPop.classList.remove("visible");
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, false);
  ui.destroy();
});

test("runtime pill docks beside plan pill (floating & native), breathes while running with 1s timer & subagent tooltip, and freezes on completion", () => {
  const { shell, editor } = composerMock({ left: 200, right: 1000, top: 620, bottom: 740, width: 800, height: 120 });
  const container = node();
  shell.parentElement = container;

  const nativeScrollBtn = node();
  nativeScrollBtn.parentElement = container;
  nativeScrollBtn.textContent = "滚动到底部";
  const scrollRect = { left: 550, right: 650, top: 578, bottom: 602, width: 100, height: 24 };
  nativeScrollBtn.getBoundingClientRect = () => scrollRect;
  nativeScrollBtn.getClientRects = () => (nativeScrollBtn.hidden ? [] : [scrollRect]);

  const nativePillRow = node();
  nativePillRow.parentElement = container;
  nativePillRow.isConnected = false;
  nativePillRow.getBoundingClientRect = () => ({ left: 200, right: 600, top: 584, bottom: 612, width: 400, height: 28 });
  nativePillRow.getClientRects = () => [{ width: 400, height: 28 }];
  const filesPill = node();
  filesPill.textContent = "3 个文件变更";
  nativePillRow.appendChild(filesPill);
  nativePillRow.querySelectorAll = (sel) => (sel.includes("button") ? [filesPill] : []);

  container.appendChild(nativeScrollBtn);
  container.appendChild(shell);
  container.querySelectorAll = (sel) => (sel.includes("button") ? [nativeScrollBtn] : nativePillRow.isConnected ? [nativePillRow, shell] : [shell]);

  const intervals = new Map();
  let nextIntervalId = 1, clearedIds = [];
  const ui = harness(undefined, {
    innerWidth: 1200,
    innerHeight: 900,
    document: { querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []) },
    setInterval: (fn, ms) => { const id = nextIntervalId++; intervals.set(id, { fn, ms }); return id; },
    clearInterval: (id) => { clearedIds.push(id); intervals.delete(id); },
  });
  ui.ready();
  ui.setStyle((el) => (
    el === nativeScrollBtn ? { display: "inline-flex", visibility: "visible", opacity: "1", fontSize: "12px", paddingLeft: "10px", paddingRight: "10px" }
      : el === nativePillRow ? { display: "inline-flex", flexDirection: "row", visibility: "visible" }
      : { display: "block", visibility: "visible", opacity: "1" }
  ));
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.setCurrentRoute();
  ui.cache.board = { steps: [{ id: "1", text: "Step", status: "completed" }, { id: "2", text: "Step 2", status: "completed" }, { id: "3", text: "Step 3", status: "completed" }], progress: { completed: 3, total: 3 } };
  ui.planHandle.getBoundingClientRect = () => ({ left: 0, right: 104, top: 578, bottom: 602, width: 104, height: 24 });
  ui.runtimePill.getBoundingClientRect = () => ({ left: 0, right: 64, top: 578, bottom: 602, width: 64, height: 24 });

  // Format check across all ranges
  assert.equal(ui.formatRuntimeMs(0), "0s");
  assert.equal(ui.formatRuntimeMs(18400), "18s");
  assert.equal(ui.formatRuntimeMs(128000), "2m 08s");
  assert.equal(ui.formatRuntimeMs(3665000), "1h 01m");

  // 1. Running with 2 subagents alongside plan pill in floating dock
  const startedAtMs = Date.now() - 18000;
  ui.onTaskRuntimeEvent({ detail: { threadId: "thread-a", ok: true, taskRuntime: { isRunning: true, mainRunning: false, activeSubagentCount: 2, startedAtMs, completedAtMs: null, elapsedMs: 18000 } } });
  assert.equal(ui.planDock.hidden, false);
  assert.equal(ui.planHandle.hidden, false);
  assert.equal(ui.runtimePill.hidden, false);
  assert.equal(ui.runtimePill.parentElement, ui.planDock);
  assert.deepEqual(ui.planDock.children, [ui.planHandle, ui.runtimePill], "runtime pill sits directly right of plan pill in floating dock");
  assert.equal(ui.runtimePill.classList.contains("is-running"), true, "emerald breathing class active while running");
  assert.match(ui.runtimePill.innerHTML, /class="hub-runtime-dot"[\s\S]*class="hub-runtime-text">1[89]s<\/span>/);
  assert.equal(ui.runtimePill.title, "运行时长 · 2 个子代理运行中");
  assert.equal(ui.runtimePill.dataset.docked, "floating");
  assert.equal(ui.runtimePill.style.height, "24px", "runtime pill syncs floating height with Scroll-to-bottom button");
  assert.equal(ui.runtimePill.style.fontSize, "12px");
  assert.equal(ui.runtimePill.style.paddingLeft, "10px");
  // Flanking layout: plan pill sits 8px left of Scroll-to-bottom, runtime pill sits 8px right
  const shiftedLeft = parseFloat(ui.planDock.style.left);
  assert.equal(ui.planHandle.dataset.avoided, "left");
  assert.equal(ui.runtimePill.dataset.avoided, "right");
  assert.equal(shiftedLeft, scrollRect.left - 104 - 8);
  assert.equal(ui.planDock.style.gap, `${scrollRect.width + 16}px`);
  // Single 1000ms timer started
  assert.equal(intervals.size, 1);
  const firstTimerId = ui.getRuntimeTimer();
  assert.equal(intervals.get(firstTimerId).ms, 1000);
  // Repeating render must not spawn duplicate intervals; 1s tick refreshes elapsed text in place
  ui.positionConversationTools();
  assert.equal(intervals.size, 1);
  ui.getTaskRuntime().startedAtMs = Date.now() - 25000;
  intervals.get(firstTimerId).fn();
  assert.match(ui.runtimePill.innerHTML, /class="hub-runtime-text">2[56]s<\/span>/);
  assert.equal(intervals.size, 1);

  // English tooltip check
  ui.state.lang = "en";
  ui.renderRuntimePill(false);
  assert.equal(ui.runtimePill.title, "Runtime · 2 subagents running");
  ui.state.lang = "zh";
  ui.renderRuntimePill(false);

  // 2. Native pill row appears -> runtimePill placed right after planHandle with 28px native mode
  nativeScrollBtn.hidden = true;
  nativePillRow.isConnected = true;
  container.appendChild(nativePillRow);
  ui.positionConversationTools();
  assert.equal(ui.planHandle.parentElement, nativePillRow);
  assert.equal(ui.runtimePill.parentElement, nativePillRow);
  assert.deepEqual(nativePillRow.children.slice(0, 2), [ui.planHandle, ui.runtimePill], "runtime pill docks immediately after planHandle in native pillRow");
  assert.equal(ui.runtimePill.dataset.docked, "native");
  assert.equal(ui.runtimePill.style.height, "", "native mode resets inline floating height override so CSS 28px applies");
  assert.equal(ui.planDock.hidden, true);

  // 3. Completion -> freezes final elapsed time, removes .is-running breathing dot, and clears timer
  ui.onTaskRuntimeEvent({ detail: { threadId: "thread-a", ok: true, taskRuntime: { isRunning: false, mainRunning: false, activeSubagentCount: 0, startedAtMs, completedAtMs: startedAtMs + 128000, elapsedMs: 128000 } } });
  assert.equal(ui.runtimePill.hidden, false);
  assert.equal(ui.runtimePill.classList.contains("is-running"), false, "completed pill switches to silent monochrome dot");
  assert.match(ui.runtimePill.innerHTML, /class="hub-runtime-text">2m 08s<\/span>/);
  assert.equal(ui.runtimePill.title, "运行时长 · 已完成");
  assert.equal(ui.getRuntimeTimer(), null, "timer stops immediately on completion");
  assert.equal(intervals.size, 0);
  assert.ok(clearedIds.includes(firstTimerId));

  // Static CSS contract: emerald breathing dot, dark variant, reduced-motion, hot-reload cleanup
  assert.match(drawerSource, /#t3-hub-runtime-pill\.is-running \.hub-runtime-dot\{[^}]*background:#10b981[^}]*animation:hub-rt-breath 1\.6s ease-in-out infinite/);
  assert.match(drawerSource, /#t3-hub-runtime-pill\.is-dark\.is-running \.hub-runtime-dot\{background:#34d399\}/);
  assert.match(drawerSource, /@keyframes hub-rt-breath\{/);
  assert.match(drawerSource, /@media\(prefers-reduced-motion:reduce\)\{[^\n]*#t3-hub-runtime-pill\.is-running \.hub-runtime-dot\{animation:none!important/);
  assert.match(drawerSource, /getElementById\("t3-hub-runtime-pill"\)\?\.remove\(\)/);
  assert.match(drawerSource, /listen\(window, "t3-hud-task-runtime", onTaskRuntimeEvent\)/);
  assert.match(drawerSource, /__t3HudLastTaskRuntime/);

  ui.applyTheme("dark");
  assert.equal(ui.runtimePill.classList.contains("is-dark"), true);
  assert.equal(ui.runtimePill.style.getPropertyValue("--hub-ink"), "#fafafa");
  ui.destroy();
  assert.equal(ui.runtimePill.removed, true);
});

test("runtime pill displays solo without a plan, clears on route switch / nonThreadRoute=new / destroy, and yields to bottom HUD popovers", () => {
  const { shell, editor } = composerMock({ left: 200, right: 1000, top: 620, bottom: 740, width: 800, height: 120 });
  const container = node();
  shell.parentElement = container;
  container.appendChild(shell);
  container.querySelectorAll = () => [shell];

  const hudPop = node();
  hudPop.id = "t3-hud-popover";

  const intervals = new Map();
  let nextIntervalId = 1;
  const ui = harness(undefined, {
    innerWidth: 1200,
    innerHeight: 900,
    document: {
      querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []),
      getElementById: (id) => (id === "t3-hud-popover" ? hudPop : null),
    },
    setInterval: (fn, ms) => { const id = nextIntervalId++; intervals.set(id, { fn, ms }); return id; },
    clearInterval: (id) => { intervals.delete(id); },
  });
  ui.ready();
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.setCurrentRoute();
  ui.cache.board = { steps: [] }; // No plan!

  // 1. Solo display without any plan checklist
  const startedAtMs = Date.now() - 5000;
  ui.onTaskRuntimeEvent({ detail: { threadId: "thread-a", ok: true, taskRuntime: { isRunning: true, mainRunning: true, activeSubagentCount: 0, startedAtMs, completedAtMs: null, elapsedMs: 5000 } } });
  assert.equal(ui.planHandle.hidden, true, "plan pill stays hidden when there is no plan");
  assert.equal(ui.runtimePill.hidden, false, "runtime pill renders solo when taskRuntime is valid");
  assert.equal(ui.planDock.hidden, false, "floating dock stays visible for solo runtime pill");
  assert.equal(ui.runtimePill.title, "运行时长 · 运行中");
  assert.equal(intervals.size, 1);

  // Stale cross-thread payload is ignored
  ui.onTaskRuntimeEvent({ detail: { threadId: "thread-other", ok: true, taskRuntime: { isRunning: false, mainRunning: false, activeSubagentCount: 0, startedAtMs: 1000, completedAtMs: 99000, elapsedMs: 98000 } } });
  assert.equal(ui.runtimePill.classList.contains("is-running"), true, "stale event from another thread must not overwrite active thread");

  // 2. Bottom HUD popover opens -> runtime pill yields and pauses its 1s timer; quota popover leaves it visible
  hudPop.dataset.mode = "context";
  hudPop.classList.add("visible");
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, true);
  assert.equal(ui.runtimePill.hidden, true);
  assert.equal(intervals.size, 0, "hidden runtime pill stops its interval timer");

  hudPop.dataset.mode = "quota";
  ui.positionConversationTools();
  assert.equal(ui.planDock.hidden, false);
  assert.equal(ui.runtimePill.hidden, false);
  assert.equal(intervals.size, 1, "re-shown running pill restarts its interval timer");

  // 3. nonThreadRoute === "new" immediately clears runtime & timer
  ui.onTaskRuntimeEvent({ detail: { threadId: null, ok: true, nonThreadRoute: "new", taskRuntime: null } });
  assert.equal(ui.getTaskRuntime(), null);
  assert.equal(ui.runtimePill.hidden, true);
  assert.equal(ui.planDock.hidden, true);
  assert.equal(intervals.size, 0);

  // 4. Route switch via checkRoute() clears previous thread runtime & timer immediately
  ui.onTaskRuntimeEvent({ detail: { threadId: "thread-a", ok: true, taskRuntime: { isRunning: true, mainRunning: true, activeSubagentCount: 1, startedAtMs, completedAtMs: null, elapsedMs: 5000 } } });
  assert.equal(ui.runtimePill.hidden, false);
  assert.equal(intervals.size, 1);
  Object.assign(ui.sandbox.location, { pathname: "/threads/thread-b", href: "https://fixture.test/threads/thread-b" });
  ui.checkRoute();
  assert.equal(ui.getTaskRuntime(), null, "route switch clears old thread taskRuntime");
  assert.equal(ui.runtimePill.hidden, true);
  assert.equal(ui.planDock.hidden, true);
  assert.equal(intervals.size, 0, "route switch clears running interval timer");

  // 5. destroy() clears active runtime timer cleanly
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-b", context: { threadId: "thread-b", projectRoot: "/fixture" } });
  ui.setCurrentRoute();
  ui.onTaskRuntimeEvent({ detail: { threadId: "thread-b", ok: true, taskRuntime: { isRunning: true, mainRunning: true, activeSubagentCount: 0, startedAtMs: Date.now() - 3000, completedAtMs: null, elapsedMs: 3000 } } });
  assert.equal(intervals.size, 1);
  ui.destroy();
  assert.equal(intervals.size, 0, "destroy() must clear active runtime interval timer");
  assert.equal(ui.getRuntimeTimer(), null);
});

test("onTaskRuntimeEvent ignores stale HUD instanceId and mismatched environmentId broadcasts", () => {
  const { shell, editor } = composerMock({ left: 200, right: 1000, top: 620, bottom: 740, width: 800, height: 120 });
  const container = node();
  shell.parentElement = container;
  container.appendChild(shell);
  container.querySelectorAll = () => [shell];

  const intervals = new Map();
  let nextIntervalId = 1;
  const ui = harness(undefined, {
    innerWidth: 1200,
    innerHeight: 900,
    location: { pathname: "/_t3_env_/env-remote-2/thread-a", hash: "", href: "https://fixture.test/_t3_env_/env-remote-2/thread-a" },
    document: { querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []) },
    setInterval: (fn, ms) => { const id = nextIntervalId++; intervals.set(id, { fn, ms }); return id; },
    clearInterval: (id) => { intervals.delete(id); },
  });
  ui.ready();
  ui.sandbox.window.__t3HudActiveInstanceId = "hud-active-2";
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture", environmentId: "env-remote-2" } });
  ui.setCurrentRoute();

  // 1. Valid event matching active instanceId and environmentId (case-insensitive)
  const startedAtMs = Date.now() - 12000;
  ui.onTaskRuntimeEvent({
    detail: {
      instanceId: "hud-active-2",
      environmentId: "ENV-REMOTE-2",
      threadId: "thread-a",
      ok: true,
      taskRuntime: { isRunning: false, mainRunning: false, activeSubagentCount: 0, startedAtMs, completedAtMs: startedAtMs + 12000, elapsedMs: 12000 },
    },
  });
  assert.equal(ui.runtimePill.hidden, false);
  assert.equal(ui.runtimePill.classList.contains("is-running"), false);
  assert.match(ui.runtimePill.innerHTML, />12s<\/span>/);
  assert.equal(intervals.size, 0);

  // 2. Stale old HUD instanceId -> MUST be ignored!
  ui.onTaskRuntimeEvent({
    detail: {
      instanceId: "hud-stale-1",
      environmentId: "env-remote-2",
      threadId: "thread-a",
      ok: true,
      taskRuntime: { isRunning: true, mainRunning: true, activeSubagentCount: 3, startedAtMs: Date.now() - 90000, completedAtMs: null, elapsedMs: 90000 },
    },
  });
  assert.equal(ui.runtimePill.classList.contains("is-running"), false, "stale instanceId must not restart running dot");
  assert.match(ui.runtimePill.innerHTML, />12s<\/span>/, "stale instanceId must not overwrite elapsed time");
  assert.equal(intervals.size, 0, "stale instanceId must not start timer");

  // 3. Mismatched environmentId -> MUST be ignored!
  ui.onTaskRuntimeEvent({
    detail: {
      instanceId: "hud-active-2",
      environmentId: "env-local-1",
      threadId: "thread-a",
      ok: true,
      taskRuntime: { isRunning: true, mainRunning: true, activeSubagentCount: 1, startedAtMs: Date.now() - 50000, completedAtMs: null, elapsedMs: 50000 },
    },
  });
  assert.equal(ui.runtimePill.classList.contains("is-running"), false, "mismatched environmentId must not overwrite active thread");
  assert.match(ui.runtimePill.innerHTML, />12s<\/span>/);
  assert.equal(intervals.size, 0);

  ui.destroy();
});

test("P1-4b: main column placePlanHandle scopes native pill row and top obstruction scan strictly inside [data-chat-column]", () => {
  const sharedParent = node();
  const mainCol = node();
  const siblingPane = node();

  const { shell, editor } = composerMock({ left: 100, right: 640, top: 620, bottom: 740, width: 540, height: 120 });
  shell.closest = (sel) => (
    sel.includes("data-chat-column") ? mainCol
      : sel.includes("main") ? sharedParent
      : null
  );
  mainCol.appendChild(shell);
  mainCol.contains = (el) => el === mainCol || el === shell || el === editor;
  mainCol.querySelectorAll = (sel) => (
    sel.includes("composer-shell") ? [editor]
      : sel.includes("button") ? []
      : [shell]
  );

  // Adjacent split pane under sharedParent has a native status row ("2 个文件变更") and a top button
  const siblingPillRow = node();
  siblingPillRow.getBoundingClientRect = () => ({ left: 660, right: 1120, top: 584, bottom: 612, width: 460, height: 28 });
  siblingPillRow.getClientRects = () => [{ width: 460, height: 28 }];
  const siblingFilesBtn = node();
  siblingFilesBtn.textContent = "2 个文件变更";
  siblingFilesBtn.getBoundingClientRect = () => ({ left: 668, right: 768, top: 586, bottom: 610, width: 100, height: 24 });
  siblingFilesBtn.getClientRects = () => [{ width: 100, height: 24 }];
  siblingPillRow.appendChild(siblingFilesBtn);
  siblingPillRow.querySelectorAll = (sel) => (sel.includes("button") ? [siblingFilesBtn] : []);

  const siblingObstructionBtn = node();
  siblingObstructionBtn.textContent = "回到底部";
  siblingObstructionBtn.getBoundingClientRect = () => ({ left: 320, right: 420, top: 584, bottom: 608, width: 100, height: 24 });
  siblingObstructionBtn.getClientRects = () => [{ width: 100, height: 24 }];

  siblingPane.appendChild(siblingPillRow);
  siblingPane.appendChild(siblingObstructionBtn);
  sharedParent.appendChild(mainCol);
  sharedParent.appendChild(siblingPane);
  sharedParent.querySelectorAll = (sel) => (
    sel.includes("button") ? [siblingFilesBtn, siblingObstructionBtn] : [siblingPillRow, shell]
  );

  const ui = harness(undefined, {
    innerWidth: 1280,
    innerHeight: 900,
    document: {
      querySelector: (sel) => (sel === "[data-chat-column]" ? mainCol : null),
      querySelectorAll: (sel) => (sel.includes("composer-shell") ? [editor] : []),
    },
  });
  ui.ready();
  ui.setStyle((el) => (
    el === siblingPillRow ? { display: "inline-flex", flexDirection: "row", visibility: "visible", opacity: "1" }
      : { display: "inline-flex", visibility: "visible", opacity: "1" }
  ));
  Object.assign(ui.state, { connected: true, projectRoot: "/fixture", threadId: "thread-a", context: { threadId: "thread-a", projectRoot: "/fixture" } });
  ui.setCurrentRoute();
  ui.cache.board = { steps: [{ id: "1", text: "Step", status: "completed" }], progress: { completed: 1, total: 1 } };
  ui.planHandle.getBoundingClientRect = () => ({ left: 0, right: 104, top: 578, bottom: 602, width: 104, height: 24 });
  ui.runtimePill.getBoundingClientRect = () => ({ left: 0, right: 64, top: 578, bottom: 602, width: 64, height: 24 });
  ui.onTaskRuntimeEvent({
    detail: {
      threadId: "thread-a",
      ok: true,
      taskRuntime: { isRunning: false, mainRunning: false, activeSubagentCount: 0, startedAtMs: 1000, completedAtMs: 6000, elapsedMs: 5000 },
    },
  });

  // Main column must NEVER scan past [data-chat-column] into siblingPane
  assert.equal(ui.findNativeComposerPillRow(shell, shell.getBoundingClientRect(), shell, editor), null);
  ui.placePlanHandle(true, { plan: true, runtime: true });
  assert.equal(ui.planHandle.parentElement, ui.planDock, "main plan handle must stay in floating planDock, never docked into sibling pane");
  assert.equal(ui.runtimePill.parentElement, ui.planDock, "main runtime pill must stay in floating planDock, never docked into sibling pane");
  assert.equal(ui.planHandle.dataset.docked, "floating");
  assert.equal(ui.runtimePill.dataset.docked, "floating");
  assert.equal(ui.planDock.hidden, false);
  assert.equal(ui.planHandle.dataset.avoided, undefined, "sibling pane button outside [data-chat-column] must not trigger main dock avoidance");
  assert.equal(ui.planDock.style.transform, "translateX(-50%)");
  assert.equal(siblingPillRow.children.includes(ui.planHandle), false);
  assert.equal(siblingPillRow.children.includes(ui.runtimePill), false);

  ui.destroy();
});
