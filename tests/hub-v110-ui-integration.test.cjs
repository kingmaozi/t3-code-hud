"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const drawerSource = fs.readFileSync(path.join(__dirname, "../src/hub-drawer-ui.js"), "utf8");
const memoryPluginSource = fs.readFileSync(path.join(__dirname, "../plugins/t3-hub-memory/ui.js"), "utf8");

function makeFakeNode(onIdRegistered) {
  const attrs = new Map();
  const classes = new Set();
  const children = new Map();
  let _id = "";
  const node = {
    get id() { return _id; },
    set id(v) { _id = String(v || ""); if (_id && onIdRegistered) onIdRegistered(`#${_id}`, node); },
    innerHTML: "",
    textContent: "",
    dataset: {},
    style: { setProperty() {} },
    children: [],
    hidden: false,
    disabled: false,
    inert: false,
    isConnected: true,
    appendChild(child) {
      child.parentElement = this;
      this.children = this.children.filter((c) => c !== child);
      this.children.push(child);
      if (child.id && onIdRegistered) onIdRegistered(`#${child.id}`, child);
      return child;
    },
    setAttribute(k, v) { attrs.set(k, String(v)); if (k === "id") this.id = v; },
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
    removeAttribute(k) { attrs.delete(k); },
    querySelector(sel) {
      if (sel.startsWith("#")) {
        const direct = this.children.find((c) => c.id === sel.slice(1));
        if (direct) return direct;
      }
      if (!children.has(sel)) children.set(sel, makeFakeNode(onIdRegistered));
      return children.get(sel);
    },
    querySelectorAll() { return []; },
    contains(target) {
      if (!target) return true;
      for (let cur = target; cur; cur = cur.parentElement) if (cur === this) return true;
      return true;
    },
    getBoundingClientRect() { return { left: 100, top: 10, right: 200, bottom: 36, width: 100, height: 26 }; },
    classList: {
      add(c) { classes.add(c); },
      remove(c) { classes.delete(c); },
      toggle(c, force) { if (force === undefined) { if (classes.has(c)) classes.delete(c); else classes.add(c); } else if (force) classes.add(c); else classes.delete(c); },
      contains(c) { return classes.has(c); },
    },
    closest() { return null; },
    addEventListener() {},
    removeEventListener() {},
    remove() {
      if (this.parentElement) {
        this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
        this.parentElement = null;
      }
    },
  };
  return node;
}

function createUiHarness(rpcHandler) {
  const storage = new Map();
  const nodes = new Map();
  const registerNode = (sel, el) => { nodes.set(sel, el); };
  const root = makeFakeNode(registerNode);
  const content = makeFakeNode(registerNode);
  const settingsPanel = makeFakeNode(registerNode);
  const artifactDock = makeFakeNode(registerNode);
  const titleControls = makeFakeNode(registerNode);
  const titleSlot = makeFakeNode(registerNode);
  const planDock = makeFakeNode(registerNode);
  const liveBoard = makeFakeNode(registerNode);
  const planHandle = makeFakeNode(registerNode);
  const pluginPanesHost = makeFakeNode(registerNode);
  pluginPanesHost.id = "t3-hub-settings-plugin-panes";
  pluginPanesHost.querySelector = (sel) => (sel.startsWith("#") ? pluginPanesHost.children.find((c) => c.id === sel.slice(1)) || null : null);
  planDock.appendChild = (child) => { child.parentElement = planDock; };
  for (const [k, v] of [
    ["#t3-hub-settings-panel", settingsPanel],
    ["#t3-hub-settings-plugin-panes", pluginPanesHost],
    ["#t3-hub-artifact-dock", artifactDock],
    ["#t3-hub-title-controls", titleControls],
    ["#t3-hub-plugin-title-slot", titleSlot],
    ["#t3-hub-plan-dock", planDock],
    ["#t3-hub-live-board", liveBoard],
    ["#t3-hub-plan-handle", planHandle],
    [".hub-content", content],
  ]) nodes.set(k, v);
  root.querySelector = (sel) => {
    if (sel.startsWith("#t3-hub-settings-plugin-pane-")) {
      return pluginPanesHost.children.find((c) => `#${c.id}` === sel) || null;
    }
    if (!nodes.has(sel)) nodes.set(sel, makeFakeNode(registerNode));
    return nodes.get(sel);
  };
  settingsPanel.querySelector = root.querySelector;
  const winListeners = new Map();
  const sandbox = {
    window: {
      addEventListener(type, fn) {
        if (!winListeners.has(type)) winListeners.set(type, new Set());
        winListeners.get(type).add(fn);
      },
      removeEventListener(type, fn) { winListeners.get(type)?.delete(fn); },
      dispatchEvent(ev) { for (const fn of winListeners.get(ev.type) || []) fn(ev); },
    },
    document: {
      body: makeFakeNode(registerNode),
      head: { appendChild() {} },
      hidden: false,
      activeElement: null,
      querySelectorAll: () => [],
      querySelector: () => null,
      getElementById: (id) => nodes.get(`#${id}`) || null,
      createElement: () => makeFakeNode(registerNode),
      documentElement: { lang: "zh" },
    },
    location: { pathname: "/threads/t-1", href: "https://fixture.test/threads/t-1", hash: "" },
    innerWidth: 1280,
    innerHeight: 800,
    getComputedStyle: () => ({ visibility: "visible" }),
    CustomEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
    },
    setTimeout: () => 1,
    clearTimeout() {},
    setInterval: () => 1,
    clearInterval() {},
    console,
  };
  const expose = `if (opts.__testHarness) { root=opts.root; content=opts.content; drawer=root.querySelector('#drawer'); titleControls=root.querySelector('#t3-hub-title-controls'); titleSlot=root.querySelector('#t3-hub-plugin-title-slot'); updateHandle=root.querySelector('#t3-hub-update-handle'); planDock=root.querySelector('#t3-hub-plan-dock'); settingsPanel=root.querySelector('#t3-hub-settings-panel'); artifactDock=root.querySelector('#t3-hub-artifact-dock'); liveBoard=root.querySelector('#t3-hub-live-board'); planHandle=root.querySelector('#t3-hub-plan-handle'); contextLoading=false; listen(window, "t3-hub-open-settings", (e) => { const d = e?.detail || {}; setHubSettingsOpen(d.toggle ? !state.hubSettingsOpen : true, d.tab || "general"); }); return { state, cache, storage: opts.storage, pluginHost, settingsPanel, artifactDock, titleControls, titleSlot, planDock, planHandle, liveBoard, content, onClick, renderArtifactDock, renderHubSettingsPanel, renderLiveBoard, setPlanPopover, setHubSettingsOpen, openSettings: (tab = "general") => setHubSettingsOpen(true, tab), setArtifactDockEnabled, loadProviderResources, toggleProviderResourceItem, dockToggleMenu, dockOpenDefault, dockOpenWith, dockPreviewMarkdown }; }`;
  const instrumented = drawerSource.replace("    const api = {", expose + "\n    const api = {");
  assert.notEqual(instrumented, drawerSource);
  vm.runInNewContext(instrumented, sandbox);
  const coreUi = sandbox.window.__t3MountSidecarHub({ __testHarness: true, root, content, storage, hubRpc: rpcHandler });
  vm.runInNewContext(memoryPluginSource, sandbox, { filename: "plugins/t3-hub-memory/ui.js" });
  const memPlugin = sandbox.window.__t3HubPluginHost.getPlugin("t3-hub-memory");
  assert.ok(memPlugin, "t3-hub-memory plugin must mount into __t3HubPluginHost");
  const ui = { ...memPlugin, ...coreUi };
  return { ui, storage, nodes, settingsPanel, artifactDock, titleControls, titleSlot, planDock, planHandle, liveBoard, content, sandbox };
}

test("Memory settings migrate into Settings panel while Memory drawer stays clean with shortcut", () => {
  const { ui, content, nodes, settingsPanel, sandbox } = createUiHarness(async () => ({ ok: true }));
  ui.cache.embed = {
    running: true,
    ready: true,
    mode: "mlx",
    port: 8001,
    activeModelId: "mlx-community/Qwen3-Embedding-4B-4bit-DWQ",
    configuredModelId: "mlx-community/Qwen3-Embedding-4B-4bit-DWQ",
    models: [
      { id: "mlx-community/Qwen3-Embedding-4B-4bit-DWQ", name: "Qwen3 4B", sizeMb: 2080, dim: 2560, downloaded: true },
      { id: "mlx-community/bge-m3-mlx-8bit", name: "BGE-M3 8-bit", sizeMb: 576, dim: 1024, downloaded: false },
    ],
  };
  ui.renderMemory();
  assert.match(content.innerHTML, /data-action="open-hub-memory-settings"/, "Memory drawer provides quick shortcut to Settings");
  assert.doesNotMatch(content.innerHTML, /id="t3-hub-engine"/, "Vector engine settings moved out of Memory drawer into Settings");
  assert.match(memoryPluginSource, /id="t3-hub-settings-memory-pane"[\s\S]*id="t3-hub-engine"/, "Memory plugin hosts memory & vector settings");
  assert.match(memoryPluginSource, /class="hub-memory-combo"[\s\S]*id="t3-hub-memory-handle"[\s\S]*id="t3-hub-memory-toggle"/, "Memory and on/off toggle joined in one combo pill");

  ui.setHubSettingsOpen(true, "memory");
  assert.equal(ui.state.hubSettingsOpen, true);
  assert.equal(ui.state.hubSettingsTab, "memory");
  assert.equal(settingsPanel.hidden, false, "Settings panel must be visible");
  assert.equal(settingsPanel.querySelector("#t3-hub-settings-general-pane").hidden, true, "General pane hidden when Memory tab is active");
  assert.equal(settingsPanel.querySelector("#t3-hub-settings-resources-pane").hidden, true, "Resources pane hidden when Memory tab is active");
  assert.equal(settingsPanel.querySelector("#t3-hub-settings-plugins-pane").hidden, true, "Plugins pane hidden when Memory tab is active");

  const memPane = settingsPanel.querySelector("#t3-hub-settings-plugin-pane-memory");
  assert.ok(memPane, "Memory plugin settings pane must be mounted into #t3-hub-settings-plugin-panes");
  assert.equal(memPane.hidden, false, "Mounted Memory settings pane must be visible (not hidden)");
  assert.equal(memPane.parentElement, nodes.get("#t3-hub-settings-plugin-panes"), "Memory pane is a real child of #t3-hub-settings-plugin-panes");
  assert.match(memPane.innerHTML, /id="t3-hub-settings-memory-pane"/, "Memory pane renders its root container");
  assert.match(memPane.innerHTML, /id="t3-hub-engine"/, "Memory pane renders #t3-hub-engine inside the mounted pane");
  assert.match(memPane.innerHTML, /id="t3-hub-memory-access"/);
  assert.match(memPane.innerHTML, /id="t3-hub-memory-runtime-hints"/);

  const engineHtml = nodes.get("#t3-hub-engine").innerHTML;
  assert.match(engineHtml, /name="embed-model"/);
  assert.match(engineHtml, /data-action="switch-embed"/);
  assert.match(engineHtml, /hf-mirror/);
  assert.match(engineHtml, /BGE-M3 8-bit/);

  // Real click flow: switch to General tab via sidebar click -> hides memory pane & shows general pane
  const clickBtn = (dataset) => {
    const btn = { dataset, disabled: false, closest(sel) { return sel === "[data-action]" ? this : null; } };
    ui.onClick({ target: btn });
  };
  clickBtn({ action: "hub-settings-tab", tab: "general" });
  assert.equal(ui.state.hubSettingsTab, "general");
  assert.equal(memPane.hidden, true, "Switching to General hides the Memory plugin settings pane");
  assert.equal(settingsPanel.querySelector("#t3-hub-settings-general-pane").hidden, false);

  // Real click flow: clicking drawer shortcut [open-hub-memory-settings] re-activates Memory pane
  clickBtn({ action: "open-hub-memory-settings" });
  assert.equal(ui.state.hubSettingsOpen, true);
  assert.equal(ui.state.hubSettingsTab, "memory");
  assert.equal(settingsPanel.hidden, false);
  assert.equal(memPane.hidden, false, "Drawer shortcut re-opens and unhides mounted Memory pane");

  // Real window event flow: toggle closes Settings, tab="memory" re-opens visible Memory pane
  sandbox.window.dispatchEvent(new sandbox.CustomEvent("t3-hub-open-settings", { detail: { toggle: true } }));
  assert.equal(ui.state.hubSettingsOpen, false);
  assert.equal(settingsPanel.hidden, true);
  sandbox.window.dispatchEvent(new sandbox.CustomEvent("t3-hub-open-settings", { detail: { tab: "memory" } }));
  assert.equal(ui.state.hubSettingsOpen, true);
  assert.equal(settingsPanel.hidden, false);
  assert.equal(memPane.hidden, false);
});

test("Settings panel lazily loads standalone provider resources & guardian with zero Magpie references", async () => {
  const calls = [];
  const { ui, settingsPanel } = createUiHarness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "providerResources:list") {
      return {
        ok: true,
        providers: [
          {
            id: "codex",
            label: "Codex",
            counts: { mcp: 1, skills: 1, plugins: 1 },
            mcp: [{ id: "codegraph", name: "codegraph", description: "/usr/local/bin/codegraph", enabled: true, provider: "codex", kind: "mcp" }],
            skills: [{ id: "pdf", name: "pdf", description: "PDF tools", enabled: false, provider: "codex", kind: "skills" }],
            plugins: [{ id: "github@openai-curated", name: "github", description: "openai-curated", enabled: true, provider: "codex", kind: "plugins" }],
          },
        ],
      };
    }
    if (action === "guardian:status") return { ok: true, enabled: false };
    if (action === "guardian:set") return { ok: true, enabled: payload.enabled };
    return { ok: true };
  });

  ui.setHubSettingsOpen(true, "general");
  await new Promise((r) => setImmediate(r));
  assert.ok(calls.some((c) => c.action === "guardian:status"));
  const sidebarHtml = settingsPanel.querySelector("#t3-hub-settings-sidebar").innerHTML;
  const generalHtml = settingsPanel.querySelector("#t3-hub-settings-general-pane").innerHTML;
  assert.match(sidebarHtml, /T3 Hub/);
  assert.match(sidebarHtml, /常规设置/);
  assert.match(sidebarHtml, /资源库/);
  assert.match(sidebarHtml, /插件/);
  assert.match(sidebarHtml, /记忆与向量/);
  assert.match(generalHtml, /右侧圆弧产物悬浮窗/);
  assert.match(generalHtml, /T3 升级自动防掉线守护/);

  ui.setHubSettingsOpen(true, "resources");
  await new Promise((r) => setImmediate(r));
  assert.ok(calls.some((c) => c.action === "providerResources:list"));
  const resourcesHtml = settingsPanel.querySelector("#t3-hub-settings-resources-pane").innerHTML;
  assert.match(resourcesHtml, /codegraph/);
  assert.doesNotMatch(sidebarHtml + generalHtml + resourcesHtml, /magpie/i, "Settings UI must be 100% Magpie-free");
});

test("Right-edge curved artifact dock expands, lists apps, previews escaped Markdown, and respects Settings toggle", async () => {
  const calls = [];
  const { ui, artifactDock, storage } = createUiHarness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "artifact:listApps") {
      return { ok: true, kind: "apps", apps: [{ name: "Typora", path: "/Applications/Typora.app", isDefault: true }] };
    }
    if (action === "artifact:openDefault") return { ok: true, kind: "opened" };
    if (action === "artifact:openWith") return { ok: true, kind: "opened-with", appName: "Typora" };
    if (action === "board:openArtifact" && payload.operation === "preview") {
      return { ok: true, kind: "markdown", name: "plan.md", content: "# Hello <script>xss()</script>" };
    }
    return { ok: true };
  });

  Object.assign(ui.state, { connected: true, projectRoot: "/proj", threadId: "t-1", context: { threadId: "t-1", projectRoot: "/proj" } });
  ui.cache.board = { artifacts: [{ name: "plan.md", path: "/brain/t-1/plan.md", sizeBytes: 2048 }], steps: [], progress: { completed: 0, total: 0 } };

  ui.renderArtifactDock();
  assert.equal(artifactDock.hidden, false);
  assert.match(artifactDock.innerHTML, /hub-arc-tab/);
  assert.match(artifactDock.innerHTML, />1</);

  // Expand dock
  ui.state.artifactDockOpen = true;
  ui.renderArtifactDock();
  assert.match(artifactDock.innerHTML, /plan\.md/);
  assert.match(artifactDock.innerHTML, /data-action="dock-open-default"/);
  assert.match(artifactDock.innerHTML, /data-action="dock-toggle-menu"/);

  // Open-with menu lists apps
  await ui.dockToggleMenu(0);
  assert.match(artifactDock.innerHTML, /Typora/);
  assert.match(artifactDock.innerHTML, /选择其他应用/);

  // Markdown preview escapes HTML
  await ui.dockPreviewMarkdown(0, null);
  assert.match(artifactDock.innerHTML, /&lt;script&gt;xss\(\)&lt;\/script&gt;/);

  // Open default + open with
  await ui.dockOpenDefault(0, null);
  await ui.dockOpenWith(0, "/Applications/Typora.app", false, null);
  assert.ok(calls.some((c) => c.action === "artifact:openDefault"));
  assert.ok(calls.some((c) => c.action === "artifact:openWith" && c.payload.appPath === "/Applications/Typora.app"));

  // Disabling dock in Settings hides it and persists
  ui.setArtifactDockEnabled(false);
  assert.equal(artifactDock.hidden, true);
  assert.equal(storage.get("t3-hub-artifact-dock-v1"), "false");
});

test("Unsupported memory agents expose tailored setup prompts, Settings memory tab has history quickbar, and Skills sync switch passes syncAllProviders", async () => {
  const calls = [];
  const { ui, nodes, settingsPanel } = createUiHarness(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "providerResources:toggle") return { ok: true, enabled: payload.enabled, syncedProviders: ["Codex", "OpenCode"] };
    if (action === "providerResources:list") return { ok: true, providers: [] };
    return { ok: true };
  });

  // 1. Unsupported agents (OpenCode / Devin) show tailored setup prompt buttons & generated prompts
  ui.cache.agentAccess = {
    enabled: true,
    setupSummary: {
      configured: 1,
      unsupported: 2,
      providers: [
        { instanceId: "codex", displayName: "Codex", status: "configured" },
        { instanceId: "opencode", displayName: "OpenCode", status: "unsupported", reason: "unsupported_driver" },
        { instanceId: "acpRegistry_devin", displayName: "Devin", status: "unsupported", reason: "unsupported_driver" },
      ],
    },
  };
  ui.renderMemoryAgentAccess();
  const accessHtml = nodes.get("#t3-hub-memory-access").innerHTML;
  assert.match(accessHtml, /data-action="copy-provider-memory-prompt"[^>]*data-provider-id="opencode"/);
  assert.match(accessHtml, /data-action="copy-provider-memory-prompt"[^>]*data-provider-id="acpRegistry_devin"/);
  assert.match(accessHtml, /自动写入暂不支持，可复制专属接入提示词/);

  const ocPrompt = ui.providerMemorySetupPrompt("opencode", "OpenCode");
  assert.match(ocPrompt, /~\/\.config\/opencode\/opencode\.json/);
  assert.match(ocPrompt, /t3-mcp-router\\" --memory-only/);
  assert.doesNotMatch(ocPrompt, /magpie/i);

  const devinPrompt = ui.providerMemorySetupPrompt("acpRegistry_devin", "Devin");
  assert.match(devinPrompt, /~\/\.config\/devin\/mcp_config\.json/);
  assert.match(devinPrompt, /mcpServers/);
  assert.doesNotMatch(devinPrompt, /magpie/i);

  await ui.copyProviderMemorySetupPrompt("opencode", "OpenCode");
  assert.match(nodes.get("#t3-hub-memory-access").innerHTML, /OpenCode 专属接入提示词/);

  // 2. Settings -> Memory tab shows quickbar to Memory Workspace & local folder
  ui.setHubSettingsOpen(true, "memory");
  const quickbarHtml = settingsPanel.querySelector("#t3-hub-settings-memory-quickbar").innerHTML;
  assert.match(quickbarHtml, /data-action="open-memory-from-settings"/);
  assert.match(quickbarHtml, /data-action="open-memory-folder"/);

  // 3. Resources -> Skills tab shows cross-provider sync toggle & passes syncAllProviders: true
  ui.state.hubSettingsTab = "resources";
  ui.state.providerResKind = "skills";
  ui.state.skillSyncAllProviders = true;
  ui.renderHubSettingsPanel();
  const resourcesHtml = settingsPanel.querySelector("#t3-hub-settings-resources-pane").innerHTML;
  assert.match(resourcesHtml, /同名 Skill 跨端同步开关/);
  assert.match(resourcesHtml, /data-action="toggle-skill-sync-all"/);

  const fakeToggleBtn = {
    dataset: { provider: "codex", kind: "skills", id: "cdp-inject", sourceDir: "/fake/.codex/skills" },
    getAttribute: (k) => (k === "aria-checked" ? "true" : null),
    classList: { add() {}, remove() {} },
    isConnected: true,
    tagName: "BUTTON",
    innerHTML: "",
  };
  await ui.toggleProviderResourceItem(fakeToggleBtn);
  const toggleCall = calls.find((c) => c.action === "providerResources:toggle");
  assert.ok(toggleCall, "providerResources:toggle called");
  assert.equal(toggleCall.payload.syncAllProviders, true);

  // 4. Clicking a memory card (data-action="open-memory" WITH data-id) selects & expands it instead of being shadowed by title openMemoryFromTitle
  ui.state.tab = "memory";
  ui.state.selectedMemory = null;
  const fakeMemCardBtn = {
    dataset: { action: "open-memory", id: "mem-42" },
    disabled: false,
    closest(sel) { return sel === "[data-action]" ? this : null; },
  };
  ui.onClick({ target: fakeMemCardBtn });
  assert.equal(ui.state.selectedMemory, "mem-42", "Clicking memory card expands it rather than invoking title openMemoryFromTitle");
  assert.match(drawerSource, /#t3-hub-drawer\.is-single-tab\{grid-template-columns:minmax\(0,1fr\)\}/);
  assert.match(drawerSource, /#t3-hub-settings-panel\{[^}]*width:min\(860px,94vw\)/);
});

test("Topbar removes settings/plan handles, settings opens via t3-hub-open-settings & openSettings, syncedFiles toast works, and plan pill matches Figure 1", async () => {
  // 1. Source contract: #t3-hub-title-controls only contains #t3-hub-plugin-title-slot and #t3-hub-update-handle
  const titleMatch = drawerSource.match(/<div id="t3-hub-title-controls"[\s\S]*?<\/div><div id="t3-hub-plan-dock"/);
  assert.ok(titleMatch, "title controls block precedes independent #t3-hub-plan-dock");
  assert.match(titleMatch[0], /id="t3-hub-plugin-title-slot"/);
  assert.match(titleMatch[0], /id="t3-hub-update-handle"/);
  assert.doesNotMatch(titleMatch[0], /id="t3-hub-settings-handle"/);
  assert.doesNotMatch(titleMatch[0], /id="t3-hub-plan-handle"/);
  assert.doesNotMatch(titleMatch[0], /hub-memory-combo/, "Core shell topbar must not hardcode memory UI");
  assert.match(drawerSource, /openSettings:\s*\(tab = "general"\) => setHubSettingsOpen\(true, tab\)/);
  assert.match(drawerSource, /listen\(window,\s*"t3-hub-open-settings"/);

  // 2. Event & API driven settings open/toggle/tab switching + syncedFiles toast
  const { ui, nodes, planHandle, sandbox } = createUiHarness(async (action, payload) => {
    if (action === "providerResources:toggle") return { ok: true, enabled: payload.enabled, syncedFiles: ["/a/mcp.json", "/b/mcp.json"] };
    if (action === "providerResources:list") return { ok: true, providers: [] };
    if (action === "guardian:status") return { ok: true, enabled: false };
    return { ok: true };
  });

  sandbox.window.dispatchEvent(new sandbox.CustomEvent("t3-hub-open-settings", { detail: { tab: "memory" } }));
  assert.equal(ui.state.hubSettingsOpen, true);
  assert.equal(ui.state.hubSettingsTab, "memory");

  sandbox.window.dispatchEvent(new sandbox.CustomEvent("t3-hub-open-settings", { detail: { toggle: true } }));
  assert.equal(ui.state.hubSettingsOpen, false);

  ui.openSettings("general");
  assert.equal(ui.state.hubSettingsOpen, true);
  assert.equal(ui.state.hubSettingsTab, "general");

  const fakeMcpToggle = {
    dataset: { provider: "codex", kind: "mcp", id: "codegraph", sourceFile: "/a/mcp.json" },
    getAttribute: (k) => (k === "aria-checked" ? "false" : null),
    classList: { add() {}, remove() {} },
    isConnected: true,
    tagName: "BUTTON",
    innerHTML: "",
  };
  await ui.toggleProviderResourceItem(fakeMcpToggle);
  assert.match(nodes.get(".hub-toast").innerHTML, /已同步 2 份配置/);

  // 3. Plan pill Figure 1 markup: list-checks icon + Pending/Done status + completed/total count
  Object.assign(ui.state, { connected: true, projectRoot: "/proj", threadId: "t-1", context: { threadId: "t-1", projectRoot: "/proj" } });
  ui.cache.board = {
    steps: [
      { id: "1", text: "Step A", status: "completed" },
      { id: "2", text: "Step B", status: "in-progress" },
      { id: "3", text: "Step C", status: "pending" },
    ],
    progress: { completed: 1, total: 3 },
  };
  ui.renderLiveBoard();
  assert.match(planHandle.innerHTML, /class="hub-plan-icon"[\s\S]*<svg/);
  assert.match(planHandle.innerHTML, /<span class="hub-plan-status">待处理<\/span>/);
  assert.match(planHandle.innerHTML, /<span class="hub-plan-count">1\/3<\/span>/);

  ui.cache.board = {
    steps: [
      { id: "1", text: "Step A", status: "completed" },
      { id: "2", text: "Step B", status: "completed" },
    ],
    progress: { completed: 2, total: 2 },
  };
  ui.renderLiveBoard();
  assert.match(planHandle.innerHTML, /<span class="hub-plan-status">已完成<\/span>/);
  assert.match(planHandle.innerHTML, /<span class="hub-plan-count">2\/2<\/span>/);

  ui.cache.board = { steps: [], planMarkdown: "# Markdown Plan\nDetails" };
  ui.renderLiveBoard();
  assert.match(planHandle.innerHTML, /<span class="hub-plan-status">计划<\/span>/);
  assert.doesNotMatch(planHandle.innerHTML, /hub-plan-count/);
});

test("project-github-benchmark skill has valid YAML frontmatter", () => {
  const raw = fs.readFileSync(path.join(__dirname, "../skills/project-github-benchmark/SKILL.md"), "utf8");
  assert.match(raw, /^---\nname: project-github-benchmark\ndescription: .+\n---/);
});
