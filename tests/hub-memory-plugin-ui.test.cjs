"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { execFileSync } = require("node:child_process");

const REPO = path.resolve(__dirname, "..");
const drawerPath = path.join(REPO, "src/hub-drawer-ui.js");
const memoryPluginPath = path.join(REPO, "plugins/t3-hub-memory/ui.js");
const drawerSource = fs.readFileSync(drawerPath, "utf8");
const memoryPluginSource = fs.readFileSync(memoryPluginPath, "utf8");

function createMiniDom(docRef = null) {
  const byId = new Map();
  const byAction = new Map();
  const styles = [];

  function makeEl(tag = "div") {
    const attrs = new Map();
    const classes = new Set();
    const props = new Map();
    const listeners = new Map();
    let _id = "";
    let _innerHTML = "";
    const el = {
      tagName: String(tag).toUpperCase(),
      nodeType: 1,
      textContent: "",
      value: "",
      name: "",
      dataset: {},
      children: [],
      parentElement: null,
      hidden: false,
      disabled: false,
      inert: false,
      isConnected: true,
      title: "",
      innerHTMLWrites: 0,
      get id() { return _id; },
      set id(v) {
        if (_id && byId.get(_id) === el) byId.delete(_id);
        _id = String(v || "");
        if (_id) byId.set(_id, el);
      },
      get firstElementChild() { return el.children[0] || null; },
      get lastElementChild() { return el.children[el.children.length - 1] || null; },
      get previousElementSibling() {
        if (!el.parentElement) return null;
        const idx = el.parentElement.children.indexOf(el);
        return idx > 0 ? el.parentElement.children[idx - 1] : null;
      },
      get innerHTML() { return _innerHTML; },
      set innerHTML(html) {
        el.innerHTMLWrites++;
        // Detach previously parsed action-input descendants (mirrors browser innerHTML destruction killing focus)
        if (el._ownedInputs) {
          for (const prev of el._ownedInputs) {
            prev.isConnected = false;
            if (docRef && docRef.activeElement === prev) docRef.activeElement = null;
            if (prev.dataset?.action && byAction.get(prev.dataset.action) === prev) byAction.delete(prev.dataset.action);
          }
          el._ownedInputs = [];
        }
        _innerHTML = String(html ?? "");
        // Keep lightweight child lookup for static IDs embedded in template strings
        for (const match of _innerHTML.matchAll(/\bid="([^"]+)"/g)) {
          const cid = match[1];
          if (!byId.has(cid)) {
            const stub = makeEl("div");
            stub.id = cid;
            stub.parentElement = el;
            byId.set(cid, stub);
          }
        }
        // Synthesize live <input> elements for [data-action="..."] search inputs so focus/identity can be tested faithfully
        for (const match of _innerHTML.matchAll(/<input\b([^>]*)>/g)) {
          const raw = match[1];
          const act = raw.match(/\bdata-action="([^"]+)"/)?.[1];
          if (!act) continue;
          const inp = makeEl("input");
          inp.name = raw.match(/\bname="([^"]+)"/)?.[1] || "";
          inp.value = raw.match(/\bvalue="([^"]*)"/)?.[1] || "";
          inp.dataset = { action: act };
          inp.parentElement = el;
          byAction.set(act, inp);
          if (!el._ownedInputs) el._ownedInputs = [];
          el._ownedInputs.push(inp);
        }
      },
      style: {
        setProperty(k, v) { props.set(k, String(v)); },
        getPropertyValue(k) { return props.get(k) || ""; },
        removeProperty(k) { props.delete(k); },
      },
      setAttribute(k, v) { attrs.set(k, String(v)); if (k === "id") el.id = v; },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      removeAttribute(k) { attrs.delete(k); },
      appendChild(child) {
        if (child.parentElement && child.parentElement !== el) {
          child.parentElement.children = child.parentElement.children.filter((c) => c !== child);
        }
        child.parentElement = el;
        el.children = el.children.filter((c) => c !== child);
        el.children.push(child);
        if (child.id) byId.set(child.id, child);
        if (el === head && child.tagName === "STYLE") styles.push(child);
        return child;
      },
      prepend(child) {
        child.parentElement = el;
        el.children = el.children.filter((c) => c !== child);
        el.children.unshift(child);
        return child;
      },
      after(sibling) {
        if (!el.parentElement) return;
        const p = el.parentElement;
        if (sibling.parentElement && sibling.parentElement !== p) {
          sibling.parentElement.children = sibling.parentElement.children.filter((c) => c !== sibling);
        }
        sibling.parentElement = p;
        p.children = p.children.filter((c) => c !== sibling);
        const idx = p.children.indexOf(el);
        p.children.splice(idx + 1, 0, sibling);
      },
      remove() {
        if (el.parentElement) {
          el.parentElement.children = el.parentElement.children.filter((c) => c !== el);
          el.parentElement = null;
        }
        if (_id && byId.get(_id) === el) byId.delete(_id);
        const si = styles.indexOf(el);
        if (si >= 0) styles.splice(si, 1);
        el.isConnected = false;
        el.removed = true;
      },
      querySelector(sel) {
        if (sel.startsWith("#")) return byId.get(sel.slice(1)) || null;
        const actMatch = sel.match(/^\[data-action="([^"]+)"\]$/);
        if (actMatch) return byAction.get(actMatch[1]) || null;
        if (sel.startsWith(".")) {
          const cls = sel.slice(1);
          const key = `__cls_${cls}`;
          if (!el._clsNodes) el._clsNodes = new Map();
          if (!el._clsNodes.has(key)) {
            const c = makeEl("div");
            c.parentElement = el;
            el._clsNodes.set(key, c);
          }
          return el._clsNodes.get(key);
        }
        return null;
      },
      querySelectorAll() { return []; },
      contains(target) {
        if (!target) return false;
        for (let cur = target; cur; cur = cur.parentElement) if (cur === el) return true;
        return false;
      },
      closest() { return null; },
      matches() { return false; },
      getClientRects() { return [{ width: 120, height: 28 }]; },
      getBoundingClientRect() { return { left: 100, top: 20, right: 220, bottom: 48, width: 120, height: 28 }; },
      classList: {
        add(c) { classes.add(c); },
        remove(c) { classes.delete(c); },
        toggle(c, force) { if (force === undefined) { if (classes.has(c)) classes.delete(c); else classes.add(c); } else if (force) classes.add(c); else classes.delete(c); },
        contains(c) { return classes.has(c); },
      },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type).add(fn);
      },
      removeEventListener(type, fn) { listeners.get(type)?.delete(fn); },
      dispatch(type, ev = {}) { for (const fn of [...(listeners.get(type) || [])]) fn(ev); },
      focus() { if (docRef) docRef.activeElement = el; },
    };
    return el;
  }

  const head = makeEl("head");
  const body = makeEl("body");
  const headerWrap = makeEl("div");
  const heading = makeEl("h1");
  heading.textContent = "Main Thread";
  headerWrap.appendChild(heading);
  body.appendChild(headerWrap);

  return { makeEl, byId, byAction, styles, head, body, heading, headerWrap };
}

function createPluginTestEnv(rpcHandler, opts = {}) {
  const docObj = {
    hidden: false,
    activeElement: null,
    documentElement: { lang: "zh" },
    addEventListener() {},
    removeEventListener() {},
  };
  const dom = createMiniDom(docObj);
  docObj.head = dom.head;
  docObj.body = dom.body;
  docObj.createElement = (tag) => dom.makeEl(tag);
  docObj.getElementById = (id) => dom.byId.get(id) || null;
  docObj.querySelector = (sel) => (sel.startsWith("#") ? dom.byId.get(sel.slice(1)) || null : null);
  docObj.querySelectorAll = (sel) => (sel.includes("thread-title") || sel.includes("h1") ? [dom.heading] : []);
  const storage = new Map();
  const winListeners = new Map();
  const activeTimers = new Map();
  let nextTimerId = 1;

  const sandbox = {
    window: {
      addEventListener(type, fn) {
        if (!winListeners.has(type)) winListeners.set(type, new Set());
        winListeners.get(type).add(fn);
      },
      removeEventListener(type, fn) { winListeners.get(type)?.delete(fn); },
      dispatchEvent(ev) { for (const fn of [...(winListeners.get(ev.type) || [])]) fn(ev); },
      navigator: { clipboard: { writeText: async () => {} } },
    },
    document: docObj,
    location: { pathname: "/threads/t-1", href: "https://fixture.test/threads/t-1", hash: "", search: "" },
    innerWidth: 1280,
    innerHeight: 800,
    getComputedStyle: () => ({ visibility: "visible", display: "flex", backgroundColor: "rgb(255,255,255)", borderRadius: "8px", borderTopWidth: "1px", borderTopStyle: "solid" }),
    CustomEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    MutationObserver: class { observe() {} disconnect() {} },
    ResizeObserver: class { observe() {} disconnect() {} },
    requestAnimationFrame: (fn) => { fn(); return 1; },
    cancelAnimationFrame() {},
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    setTimeout: (fn, delay) => {
      const id = nextTimerId++;
      activeTimers.set(id, { fn, delay, cleared: false });
      return id;
    },
    clearTimeout: (id) => {
      const t = activeTimers.get(id);
      if (t) t.cleared = true;
      activeTimers.delete(id);
    },
    setInterval: () => nextTimerId++,
    clearInterval() {},
    URL,
    console,
  };
  sandbox.window.__t3HubRpc = rpcHandler;
  if (opts.loadMemoryBeforeCore) {
    vm.runInNewContext(memoryPluginSource, sandbox, { filename: "plugins/t3-hub-memory/ui.js" });
  }
  vm.runInNewContext(drawerSource, sandbox, { filename: "src/hub-drawer-ui.js" });
  const api = sandbox.window.__t3SidecarHub;
  assert.ok(api, "core hub drawer must mount");
  return { sandbox, dom, storage, activeTimers, api, pluginHost: sandbox.window.__t3HubPluginHost };
}

test("size & decoupling gate: hub-drawer-ui.js <= 1500 lines, valid syntax, and zero memory UI when uninstalled", () => {
  const drawerLines = drawerSource.split("\n").length;
  assert.ok(drawerLines <= 1500, `src/hub-drawer-ui.js must be <= 1500 lines (got ${drawerLines})`);
  execFileSync("node", ["-c", drawerPath]);
  execFileSync("node", ["-c", memoryPluginPath]);

  const { dom, api, pluginHost } = createPluginTestEnv(async (action) => {
    if (action === "hub:getContext") return { ok: true, threadId: "t-1", projectRoot: "/proj" };
    return { ok: true };
  });

  assert.deepEqual([...pluginHost.listMounted()], []);
  assert.equal(pluginHost.isMounted("t3-hub-memory"), false);
  assert.equal(dom.byId.get("t3-hub-memory-handle"), undefined, "zero memory handle DOM when uninstalled");
  assert.equal(dom.byId.get("t3-hub-memory-toggle"), undefined, "zero memory toggle DOM when uninstalled");
  assert.equal(dom.byId.get("t3-hub-engine"), undefined, "zero vector engine DOM when uninstalled");
  assert.equal(dom.byId.get("t3-hub-plugin-style-t3-hub-memory"), undefined, "zero memory plugin stylesheet when uninstalled");
  assert.equal(dom.byId.get("t3-hub-title-controls").hidden, true, "#t3-hub-title-controls auto-hides when no title plugin or update pill is present");

  api.open();
  const contentHtml = dom.byId.get("t3-sidecar-hub-root").querySelector(".hub-content").innerHTML;
  assert.match(contentHtml, /尚未启用任何工作台插件/);
  assert.match(contentHtml, /data-action="open-hub-plugins-settings"/);
  api.destroy();
});

test("out-of-order loading: plugins/t3-hub-memory/ui.js loaded BEFORE hub-drawer-ui.js auto-mounts via __t3HubPendingPlugins", () => {
  const { dom, sandbox, api, pluginHost } = createPluginTestEnv(async (action) => {
    if (action === "hub:getContext") return { ok: true, threadId: "t-1", projectRoot: "/proj" };
    if (action === "memory:agentAccess:get") return { ok: true, enabled: true, setupSummary: { configured: 1, providers: [{ instanceId: "codex", displayName: "Codex", status: "configured" }] } };
    return { ok: true };
  }, { loadMemoryBeforeCore: true });

  assert.equal(sandbox.window.__t3HubPendingPlugins["t3-hub-memory"], undefined, "pending plugin queue entry is consumed on mount");
  assert.equal(pluginHost.isMounted("t3-hub-memory"), true);
  assert.deepEqual([...pluginHost.listMounted()], ["t3-hub-memory"]);
  assert.ok(dom.byId.get("t3-hub-plugin-style-t3-hub-memory"), "plugin isolated stylesheet injected");
  assert.ok(dom.byId.get("t3-hub-memory-handle"), "memory title handle mounted in title slot");
  assert.ok(dom.byId.get("t3-hub-memory-toggle"), "memory title toggle mounted in title slot");
  assert.equal(dom.byId.get("t3-hub-title-controls").hidden, false, "#t3-hub-title-controls becomes visible once title plugin mounts");
  api.destroy();
});

test("Magpie Settings & Marketplace: empty state, XSS-safe catalog, 1-click install hot-load, disable/uninstall zero residue, and memory tab redirect", async () => {
  const calls = [];
  let memInstalled = false;
  let memEnabled = false;
  const officialEntry = () => ({
    id: "t3-hub-memory",
    name: "T3 Hub Memory",
    displayName: "T3 Hub 记忆引擎",
    version: "1.0.0",
    author: "T3 Hub Official",
    category: "memory",
    official: true,
    description: "项目级跨会话长期记忆与本地向量检索。",
    descriptionEn: "Project-scoped long-term memory and local vector search.",
    icon: "memory",
    repoUrl: "https://github.com/kingmaozi/t3-code-hud/tree/main/plugins/t3-hub-memory",
    slots: ["title-bar", "drawer", "settings-tab"],
    installed: memInstalled,
    enabled: memEnabled,
    source: "official",
    hasUi: true,
    hasBackend: true,
  });
  const evilEntry = {
    id: "evil-xss",
    name: "Evil",
    displayName: '<img src=x onerror=alert(1)>',
    version: "0.1.0",
    author: "BadActor",
    category: "test",
    official: false,
    description: '<script>alert("xss")</script>',
    icon: "puzzle",
    repoUrl: "javascript:alert(1)",
    installed: false,
    enabled: false,
  };

  let envRef;
  const env = createPluginTestEnv(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hubPlugins:list") {
      const catalog = [officialEntry(), evilEntry];
      return { ok: true, pluginsDir: "/fake/.t3/hub/plugins", installed: catalog.filter((p) => p.installed), catalog };
    }
    if (action === "hubPlugins:install") {
      memInstalled = true;
      memEnabled = true;
      // Simulate backend CDP Runtime.evaluate injecting ui.js
      if (payload?.id === "t3-hub-memory") {
        vm.runInNewContext(memoryPluginSource, envRef.sandbox, { filename: "plugins/t3-hub-memory/ui.js" });
      }
      return { ok: true, id: payload?.id || "local-plugin", plugin: officialEntry(), injected: payload?.id === "t3-hub-memory" };
    }
    if (action === "hubPlugins:setEnabled") {
      memEnabled = payload.enabled;
      return { ok: true, id: payload.id, enabled: memEnabled, plugin: officialEntry(), injected: false };
    }
    if (action === "hubPlugins:uninstall") {
      memInstalled = false;
      memEnabled = false;
      return { ok: true, id: payload.id, dataPreserved: true };
    }
    if (action === "hubPlugins:openDir") return { ok: true, pluginsDir: "/fake/.t3/hub/plugins", opened: false };
    if (action === "providerResources:list") {
      return {
        ok: true,
        providers: [
          {
            id: "codex",
            label: "Codex",
            counts: { mcp: 2, skills: 1, plugins: 0 },
            mcp: [
              { id: "alpha-mcp", name: "alpha-mcp", description: "/bin/alpha", enabled: true, provider: "codex", kind: "mcp" },
              { id: "beta-mcp", name: "beta-mcp", description: "/bin/beta", enabled: false, provider: "codex", kind: "mcp" },
            ],
            skills: [{ id: "pdf", name: "pdf", description: "PDF helper", enabled: true, provider: "codex", kind: "skills" }],
            plugins: [],
          },
        ],
      };
    }
    if (action === "hub:getContext") return { ok: true, threadId: "t-1", projectRoot: "/proj" };
    if (action === "memory:agentAccess:get") return { ok: true, enabled: true, setupSummary: { configured: 1, providers: [] } };
    if (action === "memory:runtimeHints:get") return { ok: true, trusted: true, enabled: true, planUpdateHint: "p", acp48kFallbackHint: "a" };
    if (action === "embed:status") return { ok: true, mode: "fts5", running: false };
    if (action === "memory:connections") return { ok: true, agents: [] };
    return { ok: true };
  });
  envRef = env;
  const { dom, api, pluginHost } = env;
  const rootEl = dom.byId.get("t3-sidecar-hub-root");
  const clickAction = (action, dataset = {}, extra = {}) => {
    const btn = dom.makeEl("button");
    btn.dataset = { action, ...dataset };
    btn.closest = (sel) => (sel === "[data-action]" ? btn : null);
    Object.assign(btn, extra);
    btn.parentElement = rootEl;
    rootEl.dispatch("click", { target: btn });
  };

  // 1. Opening Settings with tab="memory" when uninstalled redirects to "plugins" with highlight banner
  api.openSettings("memory");
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  const sidebarBefore = dom.byId.get("t3-hub-settings-sidebar").innerHTML;
  const topbarBefore = dom.byId.get("t3-hub-settings-topbar").innerHTML;
  const pluginsPaneBefore = dom.byId.get("t3-hub-settings-plugins-pane").innerHTML;
  assert.match(sidebarBefore, /使用/);
  assert.match(sidebarBefore, /常规设置/);
  assert.match(sidebarBefore, /资源库/);
  assert.match(sidebarBefore, /扩展/);
  assert.match(sidebarBefore, /插件/);
  assert.doesNotMatch(sidebarBefore, /记忆与向量/, "Uninstalled plugin must not appear in Extensions sidebar");
  assert.match(topbarBefore, /设置.*\/.*插件/);
  assert.match(topbarBefore, /data-action="hub-plugins-open-dir"/);
  assert.match(pluginsPaneBefore, /hub-plug-banner/, "Highlight banner guides 1-click install of Memory Engine");
  assert.match(pluginsPaneBefore, /hub-plug-empty-box[\s\S]*还没有已安装插件/);
  assert.match(pluginsPaneBefore, /T3 Hub 官方市场/);
  assert.match(pluginsPaneBefore, /data-catalog-plugin="t3-hub-memory"/);
  assert.match(pluginsPaneBefore, /is-highlighted/);
  assert.match(pluginsPaneBefore, /href="https:\/\/github\.com\/kingmaozi\/t3-code-hud\/tree\/main\/plugins\/t3-hub-memory"/);
  assert.doesNotMatch(pluginsPaneBefore, /javascript:/i, "Unsafe repoUrl must be stripped");
  assert.doesNotMatch(pluginsPaneBefore, /<img src=x onerror=alert\(1\)>/, "Malicious plugin name must be escaped");
  assert.doesNotMatch(pluginsPaneBefore, /<script>alert/, "Malicious description must be escaped");

  // 2. Click [安装] on official card -> RPC install + hot-load mounts title combo + sidebar nav + hides empty state
  clickAction("hub-plugin-install", { id: "t3-hub-memory" });
  await new Promise((r) => setTimeout(r, 10));
  assert.ok(calls.some((c) => c.action === "hubPlugins:install" && c.payload?.id === "t3-hub-memory"));
  assert.equal(pluginHost.isMounted("t3-hub-memory"), true);
  assert.ok(dom.byId.get("t3-hub-plugin-style-t3-hub-memory"), "plugin stylesheet mounted");
  assert.ok(dom.byId.get("t3-hub-memory-handle"), "title memory button hot-mounted");
  assert.equal(dom.byId.get("t3-hub-title-controls").hidden, false);
  const sidebarInstalled = dom.byId.get("t3-hub-settings-sidebar").innerHTML;
  assert.match(sidebarInstalled, /记忆与向量[\s\S]*hub-set-nav-dot/, "Mounted plugin appears in sidebar with green dot");
  const pluginsPaneInstalled = dom.byId.get("t3-hub-settings-plugins-pane").innerHTML;
  assert.doesNotMatch(pluginsPaneInstalled, /还没有已安装插件/);
  assert.match(pluginsPaneInstalled, /data-action="hub-plugin-open-settings" data-tab="memory"/);
  assert.match(pluginsPaneInstalled, /data-action="hub-plugin-uninstall" data-id="t3-hub-memory"/);

  // 3. openSettings("memory") now lands directly on the Memory & Vector settings tab
  api.openSettings("memory");
  await new Promise((r) => setTimeout(r, 10));
  assert.match(dom.byId.get("t3-hub-settings-topbar").innerHTML, /记忆与向量/);
  assert.match(dom.byId.get("t3-hub-settings-memory-quickbar").innerHTML, /查看记忆与历史/);

  // 4. Switch to Resources tab -> independent from General, supports search filtering
  api.openSettings("resources");
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(dom.byId.get("t3-hub-settings-general-pane").hidden, true);
  assert.equal(dom.byId.get("t3-hub-settings-resources-pane").hidden, false);
  assert.match(dom.byId.get("t3-hub-settings-resources-pane").innerHTML, /alpha-mcp/);
  assert.match(dom.byId.get("t3-hub-settings-resources-pane").innerHTML, /beta-mcp/);
  rootEl.dispatch("input", { target: { name: "providerResQuery", value: "beta" } });
  assert.doesNotMatch(dom.byId.get("t3-hub-resources-list").innerHTML, /alpha-mcp/);
  assert.match(dom.byId.get("t3-hub-resources-list").innerHTML, /beta-mcp/);

  // 5. Disable plugin -> immediate unmount with ZERO DOM/style/sidebar residue
  api.openSettings("plugins");
  await new Promise((r) => setTimeout(r, 10));
  clickAction("hub-plugin-toggle", { id: "t3-hub-memory" }, { getAttribute: (k) => (k === "aria-checked" ? "true" : null) });
  await new Promise((r) => setTimeout(r, 10));
  assert.ok(calls.some((c) => c.action === "hubPlugins:setEnabled" && c.payload?.id === "t3-hub-memory" && c.payload?.enabled === false));
  assert.equal(pluginHost.isMounted("t3-hub-memory"), false);
  assert.equal(dom.byId.get("t3-hub-plugin-style-t3-hub-memory"), undefined, "plugin stylesheet removed on disable");
  assert.equal(dom.byId.get("t3-hub-plugin-title-slot").children.length, 0, "title slot emptied on disable");
  assert.equal(dom.byId.get("t3-hub-title-controls").hidden, true, "#t3-hub-title-controls auto-hides after disabling sole title plugin");
  assert.doesNotMatch(dom.byId.get("t3-hub-settings-sidebar").innerHTML, /记忆与向量/, "sidebar entry removed on disable");

  // 6. Re-enable plugin -> remounts smoothly from factory without restart
  clickAction("hub-plugin-enable", { id: "t3-hub-memory" });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(pluginHost.isMounted("t3-hub-memory"), true);
  assert.match(dom.byId.get("t3-hub-settings-sidebar").innerHTML, /记忆与向量/);

  // 7. Uninstall plugin -> unmounts cleanly, drops factory, returns empty dashed state, preserves data notice
  clickAction("hub-plugin-uninstall", { id: "t3-hub-memory" });
  await new Promise((r) => setTimeout(r, 10));
  assert.ok(calls.some((c) => c.action === "hubPlugins:uninstall" && c.payload?.id === "t3-hub-memory"));
  assert.equal(pluginHost.isMounted("t3-hub-memory"), false);
  assert.equal(pluginHost.mount("t3-hub-memory"), null, "uninstalled plugin factory is purged from memory");
  assert.match(dom.byId.get("t3-hub-settings-plugins-pane").innerHTML, /还没有已安装插件/);
  assert.match(rootEl.querySelector(".hub-toast").innerHTML, /本地数据已完整保留/);

  // 8. Local folder install input bar dispatches sourcePath
  rootEl.dispatch("input", { target: { name: "hubPluginInstallInput", value: "~/my-custom-plugin" } });
  clickAction("hub-plugin-install-input");
  await new Promise((r) => setTimeout(r, 10));
  assert.ok(calls.some((c) => c.action === "hubPlugins:install" && c.payload?.sourcePath === "~/my-custom-plugin"));

  api.destroy();
});

test("pluginHost.unmount cleans up plugin timers, event listeners, action handlers, and custom DOM with zero leaks", () => {
  const { dom, api, pluginHost, activeTimers } = createPluginTestEnv(async () => ({ ok: true }));
  let disposeCount = 0;
  let routeEvents = 0;
  let customClicks = 0;
  let pluginTimerFired = false;

  pluginHost.register("sample-ext", (ctx) => {
    ctx.injectStyle(".sample-ext-pill{color:red}");
    ctx.titleSlot.innerHTML = '<button id="sample-ext-btn" data-action="sample-ping">Ping</button>';
    ctx.registerDrawerApp({ id: "sample-app", label: "Sample", render: (el) => { el.innerHTML = "<div>Sample Drawer</div>"; } });
    ctx.registerSettingsTab({ id: "sample-set", pluginId: "sample-ext", label: "Sample Settings", render: (el) => { el.innerHTML = "<div>Sample Pane</div>"; } });
    ctx.registerActions({ click: { "sample-ping": () => { customClicks++; } } });
    ctx.on("route", () => { routeEvents++; });
    ctx.on("dispose", () => { disposeCount++; });
    ctx.later(() => { pluginTimerFired = true; }, 5000);
    return { ping: () => "pong" };
  });

  assert.equal(pluginHost.isMounted("sample-ext"), true);
  assert.equal(pluginHost.getPlugin("sample-ext").ping(), "pong");
  assert.ok(dom.byId.get("t3-hub-plugin-style-sample-ext"));

  const rootEl = dom.byId.get("t3-sidecar-hub-root");
  const fakeBtn = dom.makeEl("button");
  fakeBtn.dataset = { action: "sample-ping" };
  fakeBtn.closest = (s) => (s === "[data-action]" ? fakeBtn : null);
  fakeBtn.parentElement = rootEl;
  rootEl.dispatch("click", { target: fakeBtn });
  assert.equal(customClicks, 1);

  const timersBeforeUnmount = activeTimers.size;
  assert.equal(pluginHost.unmount("sample-ext"), true);
  assert.equal(disposeCount, 1);
  assert.equal(pluginHost.isMounted("sample-ext"), false);
  assert.equal(pluginHost.getPlugin("sample-ext"), null);
  assert.equal(dom.byId.get("t3-hub-plugin-style-sample-ext"), undefined);
  assert.equal(dom.byId.get("t3-hub-plugin-title-slot").children.length, 0);
  assert.ok(activeTimers.size < timersBeforeUnmount, "plugin timers cleared on unmount");

  // Action handler is completely gone after unmount
  rootEl.dispatch("click", { target: fakeBtn });
  assert.equal(customClicks, 1, "unmounted plugin action handler must not fire");
  assert.equal(pluginTimerFired, false);
  assert.equal(routeEvents, 0);

  api.destroy();
});

test("counterexample #1 (CSP): hub-drawer-ui.js contains zero eval() / new Function() / getUiBundle fallback", () => {
  assert.doesNotMatch(drawerSource, /\beval\s*\(/, "t3code://app CSP forbids eval()");
  assert.doesNotMatch(drawerSource, /\(\s*0\s*,\s*eval\s*\)/, "indirect (0, eval) is forbidden");
  assert.doesNotMatch(drawerSource, /\bnew\s+Function\b/, "t3code://app CSP forbids new Function()");
  assert.doesNotMatch(drawerSource, /evalPluginCode/, "page-level evalPluginCode hook must be removed");
  assert.doesNotMatch(drawerSource, /hubPlugins:getUiBundle/, "frontend must not fetch & eval raw plugin bundles");
});

test("counterexample #2 (honest mount & retry + admin guard): failed CDP injection shows error + [重试加载], never fake success, and handles LOCAL_INSTALL_REQUIRES_ADMIN", async () => {
  const calls = [];
  let memInstalled = false;
  let memEnabled = false;
  let shouldInjectOnEnable = false;
  const entry = () => ({
    id: "t3-hub-memory",
    name: "T3 Hub Memory",
    displayName: "T3 Hub 记忆引擎",
    version: "1.0.0",
    author: "T3 Hub Official",
    category: "memory",
    official: true,
    description: "项目级长期记忆",
    icon: "memory",
    installed: memInstalled,
    enabled: memEnabled,
    hasUi: true,
    hasBackend: true,
  });

  let envRef;
  const env = createPluginTestEnv(async (action, payload) => {
    calls.push({ action, payload });
    if (action === "hubPlugins:list") {
      const cat = [entry()];
      return { ok: true, installed: cat.filter((p) => p.installed), catalog: cat };
    }
    if (action === "hubPlugins:install") {
      if (payload?.sourcePath) {
        return { ok: false, code: "LOCAL_INSTALL_REQUIRES_ADMIN", error: "LOCAL_INSTALL_REQUIRES_ADMIN" };
      }
      // Installed on disk, but CDP injection failed/timed out (not mounted!)
      memInstalled = true;
      memEnabled = true;
      return {
        ok: true,
        id: "t3-hub-memory",
        installed: true,
        enabled: true,
        injected: false,
        mounted: false,
        injectError: "CDP 注入超时 <img src=x onerror=alert(1)>",
        plugin: entry(),
      };
    }
    if (action === "hubPlugins:setEnabled") {
      memEnabled = payload.enabled;
      if (shouldInjectOnEnable && payload.enabled) {
        vm.runInNewContext(memoryPluginSource, envRef.sandbox, { filename: "plugins/t3-hub-memory/ui.js" });
        return { ok: true, id: payload.id, enabled: true, injected: true, mounted: true, plugin: entry() };
      }
      return { ok: true, id: payload.id, enabled: memEnabled, injected: false, mounted: false, injectError: "CDP 尚未就绪", plugin: entry() };
    }
    if (action === "hub:getContext") return { ok: true, threadId: "t-1", projectRoot: "/proj" };
    if (action === "memory:agentAccess:get") return { ok: true, enabled: true, setupSummary: { configured: 1, providers: [] } };
    return { ok: true };
  });
  envRef = env;
  const { dom, api, pluginHost } = env;
  const rootEl = dom.byId.get("t3-sidecar-hub-root");
  const clickAction = (action, dataset = {}) => {
    const btn = dom.makeEl("button");
    btn.dataset = { action, ...dataset };
    btn.closest = (sel) => (sel === "[data-action]" ? btn : null);
    btn.parentElement = rootEl;
    rootEl.dispatch("click", { target: btn });
  };

  api.openSettings("plugins");
  await new Promise((r) => setTimeout(r, 10));

  // 1. Local directory install blocked with LOCAL_INSTALL_REQUIRES_ADMIN -> clear guidance toast
  rootEl.dispatch("input", { target: { name: "hubPluginInstallInput", value: "~/untrusted-local-plugin" } });
  clickAction("hub-plugin-install-input");
  await new Promise((r) => setTimeout(r, 10));
  const adminToast = rootEl.querySelector(".hub-toast");
  assert.equal(adminToast.classList.contains("is-error"), true);
  assert.match(adminToast.innerHTML, /请从官方市场一键安装，或通过本机可信 CLI 安装自定义目录插件/);

  // 2. Official install where CDP fails -> NO fake success toast; card shows escaped error + [重试加载] button
  clickAction("hub-plugin-install", { id: "t3-hub-memory" });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(pluginHost.isMounted("t3-hub-memory"), false, "plugin must not be mounted when CDP failed");
  const failToast = rootEl.querySelector(".hub-toast");
  assert.equal(failToast.classList.contains("is-error"), true, "failed hot-load must emit an error toast");
  assert.doesNotMatch(failToast.innerHTML, /已安装并热加载/, "must never falsely claim hot-load success");
  assert.match(failToast.innerHTML, /CDP 注入超时/);
  assert.doesNotMatch(failToast.innerHTML, /<img src=x onerror=alert\(1\)>/, "injectError in toast must be escaped");

  const paneAfterFail = dom.byId.get("t3-hub-settings-plugins-pane").innerHTML;
  assert.match(paneAfterFail, /CDP 注入超时/, "installed card displays error reason");
  assert.doesNotMatch(paneAfterFail, /<img src=x onerror=alert\(1\)>/, "injectError on card must be escaped");
  assert.match(paneAfterFail, /data-action="retry-hub-plugin" data-plugin-id="t3-hub-memory"[^>]*>重试加载</, "installed card renders [重试加载] recovery button");

  // 3. Clicking [重试加载] recovers cleanly once CDP injection succeeds
  shouldInjectOnEnable = true;
  clickAction("retry-hub-plugin", { pluginId: "t3-hub-memory" });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(pluginHost.isMounted("t3-hub-memory"), true, "retry successfully mounts plugin");
  const paneAfterRetry = dom.byId.get("t3-hub-settings-plugins-pane").innerHTML;
  assert.doesNotMatch(paneAfterRetry, /data-action="retry-hub-plugin"/, "retry button disappears once mounted");
  assert.doesNotMatch(paneAfterRetry, /CDP 注入超时/, "error banner clears once mounted");
  const okToast = rootEl.querySelector(".hub-toast");
  assert.equal(okToast.classList.contains("is-error"), false);
  assert.match(okToast.innerHTML, /并热加载/);

  api.destroy();
});

test("counterexample #3 (per-plugin-ID mutex): plugin-op:${id} blocks concurrent enable & uninstall race and disables all buttons for that plugin", async () => {
  assert.match(drawerSource, /`plugin-op:\$\{/);
  assert.doesNotMatch(drawerSource, /hub-plugin-(?:install|toggle|uninstall):/);

  let memInstalled = true;
  let memEnabled = false;
  let enableCalls = 0;
  let uninstallCalls = 0;
  let resolveEnable;
  const entry = () => ({
    id: "t3-hub-memory",
    name: "T3 Hub Memory",
    displayName: "T3 Hub 记忆引擎",
    version: "1.0.0",
    installed: memInstalled,
    enabled: memEnabled,
    hasUi: true,
  });

  let envRef;
  const env = createPluginTestEnv(async (action, payload) => {
    if (action === "hubPlugins:list") {
      const cat = [entry()];
      return { ok: true, installed: cat.filter((p) => p.installed), catalog: cat };
    }
    if (action === "hubPlugins:setEnabled") {
      enableCalls++;
      return new Promise((resolve) => {
        resolveEnable = () => {
          memEnabled = payload.enabled;
          if (memEnabled) vm.runInNewContext(memoryPluginSource, envRef.sandbox, { filename: "plugins/t3-hub-memory/ui.js" });
          resolve({ ok: true, id: payload.id, enabled: memEnabled, injected: true, mounted: memEnabled, plugin: entry() });
        };
      });
    }
    if (action === "hubPlugins:uninstall") {
      uninstallCalls++;
      memInstalled = false;
      memEnabled = false;
      return { ok: true, id: payload.id, dataPreserved: true };
    }
    if (action === "hub:getContext") return { ok: true, threadId: "t-1", projectRoot: "/proj" };
    if (action === "memory:agentAccess:get") return { ok: true, enabled: true, setupSummary: { configured: 1, providers: [] } };
    return { ok: true };
  });
  envRef = env;
  const { dom, api, pluginHost } = env;
  const rootEl = dom.byId.get("t3-sidecar-hub-root");
  const clickAction = (action, dataset = {}, extra = {}) => {
    const btn = dom.makeEl("button");
    btn.dataset = { action, ...dataset };
    btn.closest = (sel) => (sel === "[data-action]" ? btn : null);
    Object.assign(btn, extra);
    btn.parentElement = rootEl;
    rootEl.dispatch("click", { target: btn });
  };

  api.openSettings("plugins");
  await new Promise((r) => setTimeout(r, 10));

  // Start enable RPC (stays in-flight)
  clickAction("hub-plugin-enable", { id: "t3-hub-memory" });
  await new Promise((r) => setImmediate(r));
  assert.equal(enableCalls, 1);

  // All buttons for t3-hub-memory must be disabled while plugin-op:t3-hub-memory is locked
  const paneBusy = dom.byId.get("t3-hub-settings-plugins-pane").innerHTML;
  assert.match(paneBusy, /data-action="hub-plugin-toggle" data-id="t3-hub-memory"[^>]*disabled/);
  assert.match(paneBusy, /data-action="hub-plugin-uninstall" data-id="t3-hub-memory"[^>]*disabled/);
  assert.match(paneBusy, /data-action="hub-plugin-enable" data-id="t3-hub-memory"[^>]*disabled/);

  // Concurrent uninstall and duplicate toggle on the same plugin ID MUST be blocked by plugin-op:t3-hub-memory
  clickAction("hub-plugin-uninstall", { id: "t3-hub-memory" });
  clickAction("hub-plugin-toggle", { id: "t3-hub-memory" }, { getAttribute: (k) => (k === "aria-checked" ? "false" : null) });
  await new Promise((r) => setImmediate(r));
  assert.equal(uninstallCalls, 0, "concurrent uninstall must be blocked while enable is in-flight");
  assert.equal(enableCalls, 1, "concurrent toggle must be blocked while enable is in-flight");
  // Blocked calls must NOT prematurely clear the busy disabled state
  const paneStillBusy = dom.byId.get("t3-hub-settings-plugins-pane").innerHTML;
  assert.match(paneStillBusy, /data-action="hub-plugin-uninstall" data-id="t3-hub-memory"[^>]*disabled/);

  // Complete enable RPC -> lock releases -> subsequent uninstall proceeds cleanly
  resolveEnable();
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(pluginHost.isMounted("t3-hub-memory"), true);

  clickAction("hub-plugin-uninstall", { id: "t3-hub-memory" });
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(uninstallCalls, 1, "uninstall succeeds once plugin-op lock is released");
  assert.equal(pluginHost.isMounted("t3-hub-memory"), false);

  api.destroy();
});

test("counterexample #4 (search focus & Chinese IME): plugin market & resources search update only result containers without destroying inputs or focus", async () => {
  const env = createPluginTestEnv(async (action) => {
    if (action === "hubPlugins:list") {
      return {
        ok: true,
        installed: [],
        catalog: [
          { id: "t3-hub-memory", name: "Memory", displayName: "T3 Hub 记忆引擎", author: "Official", category: "memory", description: "项目记忆", installed: false, enabled: false },
          { id: "t3-hub-notes", name: "Notes", displayName: "快捷笔记插件", author: "Community", category: "notes", description: "Markdown notes", installed: false, enabled: false },
        ],
      };
    }
    if (action === "providerResources:list") {
      return {
        ok: true,
        providers: [
          {
            id: "codex",
            label: "Codex",
            counts: { mcp: 2, skills: 0, plugins: 0 },
            mcp: [
              { id: "memory-mcp", name: "记忆同步 MCP", description: "/bin/mem", enabled: true, provider: "codex", kind: "mcp" },
              { id: "alpha-mcp", name: "alpha-mcp", description: "/bin/alpha", enabled: false, provider: "codex", kind: "mcp" },
            ],
            skills: [],
            plugins: [],
          },
        ],
      };
    }
    return { ok: true };
  });
  const { dom, sandbox, api } = env;
  const rootEl = dom.byId.get("t3-sidecar-hub-root");
  const settingsPanel = dom.byId.get("t3-hub-settings-panel");

  // --- Part A: Plugin Marketplace Search ([data-action="plugin-market-search"] -> #t3-hub-plugins-market-grid) ---
  api.openSettings("plugins");
  await new Promise((r) => setTimeout(r, 10));
  const pluginsPane = dom.byId.get("t3-hub-settings-plugins-pane");
  const marketInput = settingsPanel.querySelector('[data-action="plugin-market-search"]');
  assert.ok(marketInput, "plugin market search input must exist with data-action=plugin-market-search");
  marketInput.focus();
  assert.equal(sandbox.document.activeElement, marketInput);
  const pluginWritesBefore = pluginsPane.innerHTMLWrites;

  // IME compositionstart -> composing input does NOT filter prematurely or destroy pane
  rootEl.dispatch("compositionstart", { target: marketInput });
  marketInput.value = "jiyi";
  rootEl.dispatch("input", { target: marketInput, isComposing: true });
  assert.equal(pluginsPane.innerHTMLWrites, pluginWritesBefore, "IME composing input must not re-render outer plugins pane");
  assert.equal(sandbox.document.activeElement, marketInput, "focus must remain on market search input during IME");
  assert.equal(marketInput.isConnected, true);

  // IME compositionend -> updates ONLY #t3-hub-plugins-market-grid, keeps exact input node & focus
  marketInput.value = "记忆";
  rootEl.dispatch("compositionend", { target: marketInput });
  assert.equal(pluginsPane.innerHTMLWrites, pluginWritesBefore, "compositionend must update only #t3-hub-plugins-market-grid, not outer pane");
  assert.equal(settingsPanel.querySelector('[data-action="plugin-market-search"]'), marketInput, "search input element identity must be preserved");
  assert.equal(sandbox.document.activeElement, marketInput, "focus must not be lost after compositionend");
  const marketGridAfterIme = dom.byId.get("t3-hub-plugins-market-grid").innerHTML;
  assert.match(marketGridAfterIme, /t3-hub-memory/);
  assert.doesNotMatch(marketGridAfterIme, /t3-hub-notes/);

  // Plain non-IME input -> updates ONLY #t3-hub-plugins-market-grid
  marketInput.value = "Notes";
  rootEl.dispatch("input", { target: marketInput, isComposing: false });
  assert.equal(pluginsPane.innerHTMLWrites, pluginWritesBefore, "plain input must not re-render outer plugins pane");
  assert.equal(sandbox.document.activeElement, marketInput);
  const marketGridAfterPlain = dom.byId.get("t3-hub-plugins-market-grid").innerHTML;
  assert.match(marketGridAfterPlain, /t3-hub-notes/);
  assert.doesNotMatch(marketGridAfterPlain, /t3-hub-memory/);

  // --- Part B: Resources Search ([data-action="provider-res-search"] -> #t3-hub-resources-list) ---
  api.openSettings("resources");
  await new Promise((r) => setTimeout(r, 10));
  const resourcesPane = dom.byId.get("t3-hub-settings-resources-pane");
  const resInput = settingsPanel.querySelector('[data-action="provider-res-search"]');
  assert.ok(resInput, "resources search input must exist with data-action=provider-res-search");
  resInput.focus();
  assert.equal(sandbox.document.activeElement, resInput);
  const resWritesBefore = resourcesPane.innerHTMLWrites;

  // IME compositionstart -> composing input does NOT disturb input or pane
  rootEl.dispatch("compositionstart", { target: resInput });
  resInput.value = "jiyi";
  rootEl.dispatch("input", { target: resInput, isComposing: true });
  assert.equal(resourcesPane.innerHTMLWrites, resWritesBefore, "IME composing input must not re-render outer resources pane");
  assert.equal(sandbox.document.activeElement, resInput);

  // IME compositionend -> filters ONLY #t3-hub-resources-list while keeping input & focus intact
  resInput.value = "记忆";
  rootEl.dispatch("compositionend", { target: resInput });
  assert.equal(resourcesPane.innerHTMLWrites, resWritesBefore, "compositionend must update only #t3-hub-resources-list");
  assert.equal(settingsPanel.querySelector('[data-action="provider-res-search"]'), resInput, "resources search input reference preserved");
  assert.equal(sandbox.document.activeElement, resInput, "resources search focus preserved");
  assert.equal(resInput.isConnected, true);
  const resListAfterIme = dom.byId.get("t3-hub-resources-list").innerHTML;
  assert.match(resListAfterIme, /memory-mcp/);
  assert.doesNotMatch(resListAfterIme, /alpha-mcp/);

  // Plain input -> filters ONLY #t3-hub-resources-list
  resInput.value = "alpha";
  rootEl.dispatch("input", { target: resInput, isComposing: false });
  assert.equal(resourcesPane.innerHTMLWrites, resWritesBefore);
  assert.equal(sandbox.document.activeElement, resInput);
  const resListAfterPlain = dom.byId.get("t3-hub-resources-list").innerHTML;
  assert.match(resListAfterPlain, /alpha-mcp/);
  assert.doesNotMatch(resListAfterPlain, /memory-mcp/);

  api.destroy();
});

test("R2 P1 #2 & #9 UI: hasUi:false plugin never writes pluginLoadErrors or reports hot-reload failure, and hotReload:restart_required shows friendly restart toast", async () => {
  let noUiInstalled = false;
  let restartPluginInstalled = false;
  const noUiEntry = () => ({
    id: "backend-only-ext",
    name: "Backend Only",
    displayName: "纯后端插件",
    version: "1.0.0",
    author: "T3 Hub",
    category: "tools",
    official: true,
    installed: noUiInstalled,
    enabled: noUiInstalled,
    hasUi: false,
    hasBackend: true,
  });
  const restartEntry = () => ({
    id: "legacy-cdp-ext",
    name: "Legacy CDP Ext",
    displayName: "旧版 CDP 插件",
    version: "1.0.0",
    author: "T3 Hub",
    category: "tools",
    official: true,
    installed: restartPluginInstalled,
    enabled: restartPluginInstalled,
    hasUi: true,
    hasBackend: true,
  });

  const env = createPluginTestEnv(async (action, payload) => {
    if (action === "hubPlugins:list") {
      const cat = [noUiEntry(), restartEntry()];
      return { ok: true, installed: cat.filter((p) => p.installed), catalog: cat };
    }
    if (action === "hubPlugins:install" && payload?.id === "backend-only-ext") {
      noUiInstalled = true;
      return {
        ok: true,
        id: "backend-only-ext",
        installed: true,
        enabled: true,
        revision: 1,
        hotReload: "not_required",
        injected: false,
        mounted: null,
        injectError: null,
        targets: [],
        plugin: noUiEntry(),
      };
    }
    if (action === "hubPlugins:install" && payload?.id === "legacy-cdp-ext") {
      restartPluginInstalled = true;
      return {
        ok: true,
        id: "legacy-cdp-ext",
        installed: true,
        enabled: true,
        revision: 1,
        hotReload: "restart_required",
        injected: false,
        mounted: null,
        injectError: null,
        targets: [],
        plugin: restartEntry(),
      };
    }
    return { ok: true };
  });

  const { dom, api } = env;
  const rootEl = dom.byId.get("t3-sidecar-hub-root");
  const clickAction = (action, dataset = {}) => {
    const btn = dom.makeEl("button");
    btn.dataset = { action, ...dataset };
    btn.closest = (sel) => (sel === "[data-action]" ? btn : null);
    btn.parentElement = rootEl;
    rootEl.dispatch("click", { target: btn });
  };

  api.openSettings("plugins");
  await new Promise((r) => setTimeout(r, 10));

  // 1. Install hasUi:false plugin -> friendly non-error toast, ZERO pluginLoadErrors / hot-reload failure UI
  clickAction("hub-plugin-install", { id: "backend-only-ext" });
  await new Promise((r) => setTimeout(r, 15));
  const noUiToast = rootEl.querySelector(".hub-toast");
  assert.equal(noUiToast.classList.contains("is-error"), false, "hasUi:false install must not emit an error toast");
  assert.doesNotMatch(noUiToast.innerHTML, /热加载失败/);
  assert.match(noUiToast.innerHTML, /已安装/);
  const paneAfterNoUi = dom.byId.get("t3-hub-settings-plugins-pane").innerHTML;
  assert.doesNotMatch(paneAfterNoUi, /热加载未完成/);
  assert.doesNotMatch(paneAfterNoUi, /data-action="retry-hub-plugin" data-plugin-id="backend-only-ext"/);

  // 2. Install when CDP returns hotReload: "restart_required" -> friendly restart prompt, NOT hot-reload failure
  clickAction("hub-plugin-install", { id: "legacy-cdp-ext" });
  await new Promise((r) => setTimeout(r, 15));
  const restartToast = rootEl.querySelector(".hub-toast");
  assert.equal(restartToast.classList.contains("is-error"), false, "restart_required must not emit an error toast");
  assert.match(restartToast.innerHTML, /已安装，需重启 T3 或刷新窗口生效/);
  assert.doesNotMatch(restartToast.innerHTML, /热加载失败/);

  api.destroy();
});

test("primary button contrast CSS uses zero-specificity :where() reset and light/dark themes keep distinct foreground/background", () => {
  const env = createPluginTestEnv(async (action) => {
    if (action === "hub:getContext") return { ok: true, threadId: "t-1", projectRoot: "/proj" };
    if (action === "memory:agentAccess:get") return { ok: true, enabled: true, setupSummary: { configured: 1, providers: [] } };
    return { ok: true };
  }, { loadMemoryBeforeCore: true });

  const { dom, sandbox } = env;
  const styleText = dom.byId.get("t3-sidecar-hub-styles")?.textContent || "";
  assert.match(styleText, /:where\(#t3-sidecar-hub-root :is\(button,input,select,textarea\)\)\{font:inherit;letter-spacing:inherit;color:inherit\}/);
  assert.doesNotMatch(styleText, /(?:^|\})#t3-sidecar-hub-root :is\(button,input,select,textarea\)\{font:inherit;letter-spacing:inherit;color:inherit\}/);
  assert.match(styleText, /\.hub-arc-btn\.is-primary\{border-color:var\(--hub-active\);background:var\(--hub-active\);color:var\(--hub-on-active\);font-weight:560\}/);

  // Light theme: .hub-arc-btn.is-primary resolves distinct background (--hub-active) vs foreground (--hub-on-active)
  // while inline #t3-hub-artifact-dock stays isolated from Hub inline theme tokens (follows host sidebar theme)
  const rootEl = dom.byId.get("t3-sidecar-hub-root");
  const dockEl = dom.byId.get("t3-hub-artifact-dock");
  assert.equal(rootEl.style.getPropertyValue("--hub-active"), "#111111");
  assert.equal(rootEl.style.getPropertyValue("--hub-on-active"), "#ffffff");
  assert.notEqual(rootEl.style.getPropertyValue("--hub-active"), rootEl.style.getPropertyValue("--hub-on-active"));
  assert.equal(dockEl.style.getPropertyValue("--hub-active"), "");

  // Dark theme: .hub-arc-btn.is-primary flips to high-contrast light fill + dark text
  sandbox.window.dispatchEvent(new sandbox.CustomEvent("t3-hub-theme-change", { detail: { theme: "dark" } }));
  assert.equal(rootEl.style.getPropertyValue("--hub-active"), "#fafafa");
  assert.equal(rootEl.style.getPropertyValue("--hub-on-active"), "#0a0a0a");
  assert.notEqual(rootEl.style.getPropertyValue("--hub-active"), rootEl.style.getPropertyValue("--hub-on-active"));
  assert.equal(dockEl.style.getPropertyValue("--hub-active"), "");

  // Drawer hot-reload must NOT replay unverified plugin factories on its own; host verifies & re-injects enabled plugins
  assert.equal(sandbox.window.__t3HubPluginHost.isMounted("t3-hub-memory"), true);
  sandbox.window.__t3HubDrawerLoading = false;
  vm.runInNewContext(drawerSource, sandbox, { filename: "src/hub-drawer-ui.js" });
  assert.equal(sandbox.window.__t3HubPluginHost.isMounted("t3-hub-memory"), false, "drawer hot-reload must not bypass host trust checks by replaying old factories");

  sandbox.window.__t3SidecarHub.destroy();
  assert.equal(sandbox.window.__t3HubPluginHost, undefined);
});
