"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const repoRoot = path.resolve(__dirname, "..");

function createDockTestHarness(rpcHandler) {
  const src = fs.readFileSync(path.join(repoRoot, "src/hub-drawer-ui.js"), "utf8");
  const storage = new Map();
  const winListeners = new Map();
  const docListeners = new Map();
  const captureLog = [];
  const releaseLog = [];
  let activeCapturedNode = null;
  let activeCapturedPointerId = null;

  function makeEventBus(map) {
    return {
      addEventListener(type, fn) {
        if (!map.has(type)) map.set(type, new Set());
        map.get(type).add(fn);
      },
      removeEventListener(type, fn) {
        map.get(type)?.delete(fn);
      },
      dispatch(type, event) {
        for (const fn of [...(map.get(type) || [])]) fn(event);
      },
      count(type) {
        return map.get(type)?.size || 0;
      },
    };
  }

  const winBus = makeEventBus(winListeners);
  const docBus = makeEventBus(docListeners);

  function makeNode(tagName = "DIV", { attrs = {}, dataset = {}, parent = null } = {}) {
    const listeners = new Map();
    const classes = new Set();
    const attrMap = new Map(Object.entries(attrs));
    const childQueryCache = new Map();
    let _id = attrs.id || "";
    const node = {
      tagName: String(tagName).toUpperCase(),
      nodeType: 1,
      parentElement: parent,
      children: [],
      innerHTML: "",
      textContent: "",
      hidden: false,
      disabled: false,
      inert: false,
      isConnected: true,
      dataset: { ...dataset },
      style: {
        top: "",
        setProperty(k, v) { this[k] = v; },
      },
      get id() { return _id; },
      set id(v) { _id = String(v || ""); },
      appendChild(child) {
        child.parentElement = this;
        if (!this.children.includes(child)) this.children.push(child);
        return child;
      },
      remove() {
        if (this.parentElement) {
          this.parentElement.children = this.parentElement.children.filter((c) => c !== this);
          this.parentElement = null;
        }
      },
      setAttribute(k, v) {
        attrMap.set(k, String(v));
        if (k === "id") this.id = v;
        if (k.startsWith("data-")) {
          const camel = k.slice(5).replace(/-([a-z])/g, (_, ch) => ch.toUpperCase());
          this.dataset[camel] = String(v);
        }
      },
      getAttribute(k) { return attrMap.has(k) ? attrMap.get(k) : null; },
      removeAttribute(k) { attrMap.delete(k); },
      matches(sel) {
        if (sel === "[data-dock-drag]") return attrMap.has("data-dock-drag") || this.dataset.dockDrag != null;
        if (sel === "[data-action]") return attrMap.has("data-action") || this.dataset.action != null;
        if (sel.startsWith(".")) return classes.has(sel.slice(1));
        if (sel.startsWith("#")) return this.id === sel.slice(1);
        return false;
      },
      closest(sel) {
        for (let cur = this; cur; cur = cur.parentElement) {
          if (cur.matches?.(sel)) return cur;
        }
        return null;
      },
      contains(target) {
        if (!target) return false;
        for (let cur = target; cur; cur = cur.parentElement) {
          if (cur === this) return true;
        }
        return false;
      },
      querySelector(sel) {
        if (!childQueryCache.has(sel)) {
          const child = makeNode("DIV", { parent: this });
          if (sel.startsWith("#")) child.id = sel.slice(1);
          if (sel.startsWith(".")) child.classList.add(sel.slice(1));
          this.appendChild(child);
          childQueryCache.set(sel, child);
        }
        return childQueryCache.get(sel);
      },
      querySelectorAll() { return []; },
      getClientRects() { return this.hidden ? [] : [this.getBoundingClientRect()]; },
      getBoundingClientRect() {
        const topNum = parseFloat(this.style.top);
        const centerY = Number.isFinite(topNum) ? topNum : 352;
        const height = 84;
        return { left: 1246, top: centerY - height / 2, right: 1280, bottom: centerY + height / 2, width: 34, height };
      },
      classList: {
        add(c) { classes.add(c); },
        remove(c) { classes.delete(c); },
        toggle(c, force) {
          if (force === undefined) {
            if (classes.has(c)) classes.delete(c); else classes.add(c);
          } else if (force) classes.add(c); else classes.delete(c);
        },
        contains(c) { return classes.has(c); },
      },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type).add(fn);
      },
      removeEventListener(type, fn) {
        listeners.get(type)?.delete(fn);
      },
      _dispatchSelf(type, event) {
        for (const fn of [...(listeners.get(type) || [])]) fn(event);
      },
      setPointerCapture(pointerId) {
        captureLog.push({ node: this, pointerId });
        activeCapturedNode = this;
        activeCapturedPointerId = pointerId;
      },
      releasePointerCapture(pointerId) {
        releaseLog.push({ node: this, pointerId });
        if (activeCapturedNode === this && activeCapturedPointerId === pointerId) {
          activeCapturedNode = null;
          activeCapturedPointerId = null;
        }
      },
    };
    return node;
  }

  const head = makeNode("HEAD");
  const body = makeNode("BODY");
  const doc = {
    head,
    body,
    hidden: false,
    activeElement: null,
    documentElement: { lang: "zh" },
    createElement: (tag) => makeNode(tag),
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: () => [],
    addEventListener: docBus.addEventListener,
    removeEventListener: docBus.removeEventListener,
  };
  const win = {
    innerWidth: 1280,
    innerHeight: 800,
    addEventListener: winBus.addEventListener,
    removeEventListener: winBus.removeEventListener,
    dispatchEvent: (ev) => winBus.dispatch(ev.type, ev),
  };

  const sandbox = {
    window: win,
    document: doc,
    innerWidth: 1280,
    innerHeight: 800,
    location: { pathname: "/threads/t-1", href: "https://fixture.test/threads/t-1", hash: "" },
    getComputedStyle: () => ({ visibility: "visible" }),
    CustomEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    Event: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    MutationObserver: class { observe() {} disconnect() {} },
    ResizeObserver: class { observe() {} disconnect() {} },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
    },
    requestAnimationFrame: () => 1,
    cancelAnimationFrame() {},
    setTimeout: () => 1,
    clearTimeout() {},
    setInterval: () => 1,
    clearInterval() {},
    console,
  };

  const instrumented = src.replace(
    "    const api = {",
    "    const api = { __test: { state, cache, renderArtifactDock, setContextLoading: (v) => { contextLoading = Boolean(v); }, getArtifactDock: () => artifactDock, getRoot: () => root, getStyle: () => style },"
  );
  assert.notEqual(instrumented, src);
  vm.runInNewContext(instrumented, sandbox);

  const api = sandbox.window.__t3MountSidecarHub({
    __testHarness: true,
    hubRpc: rpcHandler || (async () => ({ ok: true })),
  });
  const testApi = api.__test;
  testApi.setContextLoading(false);
  const artifactDock = testApi.getArtifactDock();
  const root = testApi.getRoot();
  const style = testApi.getStyle();

  function dispatchBubbling(target, type, init = {}) {
    // Emulate Chromium pointer-capture retargeting: if setPointerCapture was invoked on a parent
    // during pointerdown, subsequent pointerup/click events target the capturing node instead of
    // the original child button, reproducing the exact bug we fixed.
    let actualTarget = target;
    if (
      activeCapturedNode &&
      (type === "pointermove" || type === "pointerup" || type === "pointercancel" || type === "click") &&
      (init.pointerId == null || init.pointerId === activeCapturedPointerId)
    ) {
      actualTarget = activeCapturedNode;
    }
    const event = {
      type,
      target: actualTarget,
      button: 0,
      isPrimary: true,
      pointerId: 1,
      clientX: 1260,
      clientY: 352,
      defaultPrevented: false,
      preventDefault() { this.defaultPrevented = true; },
      stopPropagation() {},
      ...init,
    };
    for (let cur = actualTarget; cur; cur = cur.parentElement) {
      cur._dispatchSelf?.(type, event);
    }
    docBus.dispatch(type, event);
    winBus.dispatch(type, event);
    return event;
  }

  function makeDockTabTree() {
    const tab = makeNode("BUTTON", {
      attrs: { "data-action": "dock-toggle", "data-dock-drag": "1" },
      dataset: { action: "dock-toggle", dockDrag: "1" },
      parent: artifactDock,
    });
    tab.classList.add("hub-arc-tab");
    const grip = makeNode("SPAN", { parent: tab });
    grip.classList.add("hub-arc-grip");
    const svg = makeNode("SVG", { parent: tab });
    const badge = makeNode("SPAN", { parent: tab });
    badge.classList.add("hub-arc-badge");
    return { tab, grip, svg, badge };
  }

  return {
    api,
    state: testApi.state,
    cache: testApi.cache,
    renderArtifactDock: testApi.renderArtifactDock,
    artifactDock,
    root,
    style,
    storage,
    captureLog,
    releaseLog,
    winBus,
    makeNode,
    makeDockTabTree,
    dispatchBubbling,
  };
}

test("artifact dock avoids mid-click DOM resets, collapses on outside click, and supports persisted vertical dragging", () => {
  const src = fs.readFileSync(path.join(repoRoot, "src/hub-drawer-ui.js"), "utf8");
  assert.match(src, /if \(nextSig === artifactDockSig\)/, "renderArtifactDock must short-circuit when signature is unchanged");
  assert.match(src, /state\.artifactDockOpen && artifactDock && !artifactDock\.contains\(event\.target\)/, "outside pointerdown must collapse expanded artifact dock");
  assert.match(src, /t3-hub-artifact-dock-top-v1/, "artifact dock vertical position must persist in storage");
  assert.match(src, /function startArtifactDockDrag\(/);
  assert.match(src, /function moveArtifactDockDrag\(/);
  assert.match(src, /function endArtifactDockDrag\(/);
  assert.match(src, /function applyArtifactDockPosition\(/);
  assert.match(src, /data-dock-drag="1"/, "handle and header must expose drag target");
  assert.match(src, /Date\.now\(\) < dockSuppressClickUntil/, "drag release must suppress accidental toggle click");
});

test("artifact dock expands on first click with 4-6px touchpad jitter without premature setPointerCapture", () => {
  const rpcCalls = [];
  const h = createDockTestHarness(async (action, payload) => {
    rpcCalls.push({ action, payload });
    return { ok: true };
  });

  try {
    Object.assign(h.state, {
      connected: true,
      projectRoot: "/proj",
      threadId: "t-1",
      context: { threadId: "t-1", projectRoot: "/proj" },
    });
    h.cache.board = {
      artifacts: [
        { name: "report.md", path: "/brain/t-1/report.md", sizeBytes: 4096 },
        { name: "summary.pdf", path: "/brain/t-1/summary.pdf", sizeBytes: 12000 },
      ],
      steps: [],
      progress: { completed: 0, total: 0 },
    };
    h.renderArtifactDock();
    assert.equal(h.artifactDock.hidden, false);
    assert.equal(h.state.artifactDockOpen, false);

    // 1. Click child <svg> inside .hub-arc-tab with 5px vertical touchpad jitter -> expands on 1st click
    const { tab, svg, badge } = h.makeDockTabTree();
    h.dispatchBubbling(svg, "pointerdown", { pointerId: 11, clientX: 1260, clientY: 352 });
    assert.equal(h.captureLog.length, 0, "pointerdown must NOT call setPointerCapture");
    h.dispatchBubbling(svg, "pointermove", { pointerId: 11, clientX: 1262, clientY: 357 });
    assert.equal(h.captureLog.length, 0, "5px jitter must NOT trigger drag or setPointerCapture");
    assert.equal(h.artifactDock.classList.contains("is-dragging"), false);
    h.dispatchBubbling(svg, "pointerup", { pointerId: 11, clientX: 1262, clientY: 357 });
    assert.equal(h.winBus.count("pointermove"), 0, "window pointermove listener must detach on pointerup");
    assert.equal(h.winBus.count("pointerup"), 0, "window pointerup listener must detach on pointerup");
    h.dispatchBubbling(svg, "click", { pointerId: 11, clientX: 1262, clientY: 357 });

    assert.equal(h.state.artifactDockOpen, true, "first click on SVG child with 5px jitter must expand dock");
    assert.match(h.artifactDock.innerHTML, /report\.md/, "expanded dock must render artifact list");
    assert.match(h.artifactDock.innerHTML, /summary\.pdf/);
    assert.match(h.artifactDock.innerHTML, /data-action="dock-open-default"/);
    assert.match(h.artifactDock.innerHTML, /data-action="dock-toggle-menu"/);
    assert.match(h.artifactDock.innerHTML, /data-action="dock-reveal"/);

    // Clicking an expanded item action button must NOT trigger outside close
    const openBtn = h.makeNode("BUTTON", {
      attrs: { "data-action": "dock-open-default", "data-index": "0" },
      dataset: { action: "dock-open-default", index: "0" },
      parent: h.artifactDock,
    });
    h.dispatchBubbling(openBtn, "pointerdown", { pointerId: 12, clientX: 1080, clientY: 360 });
    assert.equal(h.state.artifactDockOpen, true, "pointerdown on expanded action button must not collapse dock");
    h.dispatchBubbling(openBtn, "click", { pointerId: 12, clientX: 1080, clientY: 360 });
    assert.ok(rpcCalls.some((c) => c.action === "artifact:openDefault"), "expanded action button must dispatch RPC");

    // 2. Click child .hub-arc-badge with 6px vertical jitter -> collapses on single click
    h.dispatchBubbling(badge, "pointerdown", { pointerId: 13, clientX: 1260, clientY: 352 });
    h.dispatchBubbling(badge, "pointermove", { pointerId: 13, clientX: 1261, clientY: 358 });
    h.dispatchBubbling(badge, "pointerup", { pointerId: 13, clientX: 1261, clientY: 358 });
    h.dispatchBubbling(badge, "click", { pointerId: 13, clientX: 1261, clientY: 358 });
    assert.equal(h.captureLog.length, 0, "6px jitter must NOT call setPointerCapture");
    assert.equal(h.state.artifactDockOpen, false, "single click on badge child with 6px jitter must collapse dock");

    // 3. Click .hub-arc-tab directly with 4px vertical jitter -> expands again on single click
    h.dispatchBubbling(tab, "pointerdown", { pointerId: 14, clientX: 1260, clientY: 352 });
    h.dispatchBubbling(tab, "pointermove", { pointerId: 14, clientX: 1262, clientY: 356 });
    h.dispatchBubbling(tab, "pointerup", { pointerId: 14, clientX: 1262, clientY: 356 });
    h.dispatchBubbling(tab, "click", { pointerId: 14, clientX: 1262, clientY: 356 });
    assert.equal(h.captureLog.length, 0, "4px jitter must NOT call setPointerCapture");
    assert.equal(h.state.artifactDockOpen, true, "single click on tab button with 4px jitter must expand dock");

    // 4. Horizontal-dominant jitter (dx=12, dy=9) must NOT activate vertical drag or pointer capture
    h.dispatchBubbling(tab, "pointerdown", { pointerId: 15, clientX: 1260, clientY: 352 });
    h.dispatchBubbling(tab, "pointermove", { pointerId: 15, clientX: 1272, clientY: 361 });
    assert.equal(h.captureLog.length, 0, "horizontal-dominant movement must NOT activate vertical drag");
    assert.equal(h.artifactDock.classList.contains("is-dragging"), false);
    h.dispatchBubbling(tab, "pointerup", { pointerId: 15, clientX: 1272, clientY: 361 });
  } finally {
    h.api.destroy();
  }
});

test("artifact dock vertical drag >= 14px updates position, suppresses trailing click, and cleans up on destroy", () => {
  const h = createDockTestHarness();
  try {
    Object.assign(h.state, {
      connected: true,
      projectRoot: "/proj",
      threadId: "t-1",
      context: { threadId: "t-1", projectRoot: "/proj" },
    });
    h.cache.board = {
      artifacts: [{ name: "plan.md", path: "/brain/t-1/plan.md", sizeBytes: 1024 }],
      steps: [],
      progress: { completed: 0, total: 0 },
    };
    h.renderArtifactDock();
    const initialTop = h.artifactDock.style.top;
    assert.equal(initialTop, "352px");
    assert.equal(h.state.artifactDockOpen, false);

    const { tab } = h.makeDockTabTree();
    h.dispatchBubbling(tab, "pointerdown", { pointerId: 21, clientX: 1260, clientY: 352 });
    assert.equal(h.captureLog.length, 0, "pointerdown must not capture before threshold");

    // Drag vertically by 20px (>= 14px)
    h.dispatchBubbling(tab, "pointermove", { pointerId: 21, clientX: 1261, clientY: 372 });
    assert.equal(h.artifactDock.classList.contains("is-dragging"), true, "dragging >= 8px vertically adds .is-dragging");
    assert.equal(h.captureLog.length, 1, "setPointerCapture is only called after vertical drag activates");
    assert.notEqual(h.artifactDock.style.top, initialTop, "vertical position must update during drag");
    assert.equal(h.artifactDock.style.top, "372px");

    h.dispatchBubbling(tab, "pointerup", { pointerId: 21, clientX: 1261, clientY: 372 });
    assert.equal(h.artifactDock.classList.contains("is-dragging"), false, ".is-dragging removed on drag end");
    assert.equal(h.releaseLog.length, 1, "releasePointerCapture called on drag end");
    assert.equal(h.winBus.count("pointermove"), 0, "window listeners detached on drag end");
    assert.equal(h.storage.get("t3-hub-artifact-dock-top-v1"), "46.5", "updated vertical top% persisted");

    // Trailing click immediately after drag must be suppressed and NOT toggle open state
    h.dispatchBubbling(tab, "click", { pointerId: 21, clientX: 1261, clientY: 372 });
    assert.equal(h.state.artifactDockOpen, false, "trailing click after vertical drag must not toggle dock open");

    // Mid-drag destroy must detach window listeners cleanly without leaking
    h.dispatchBubbling(tab, "pointerdown", { pointerId: 22, clientX: 1260, clientY: 372 });
    assert.equal(h.winBus.count("pointermove"), 1);
    h.api.destroy();
    assert.equal(h.winBus.count("pointermove"), 0, "destroy must remove active window pointermove listener");
    assert.equal(h.winBus.count("pointerup"), 0, "destroy must remove active window pointerup listener");
    assert.equal(h.winBus.count("pointercancel"), 0, "destroy must remove active window pointercancel listener");
  } finally {
    h.api.destroy();
  }
});

test("artifact dock collapsed tab has >= 32px hit width, >= 80px height, pointer cursor, and hover feedback", () => {
  const src = fs.readFileSync(path.join(repoRoot, "src/hub-drawer-ui.js"), "utf8");
  const tabRuleMatch = src.match(/\.hub-arc-tab\{([^}]+)\}/);
  assert.ok(tabRuleMatch, ".hub-arc-tab CSS rule must exist");
  const tabRule = tabRuleMatch[1];

  const widthMatch = tabRule.match(/width:(\d+)px/);
  assert.ok(widthMatch, ".hub-arc-tab must define pixel width");
  assert.ok(Number(widthMatch[1]) >= 32, `expected .hub-arc-tab width >= 32px, got ${widthMatch[1]}px`);

  const heightMatch = tabRule.match(/height:(\d+)px/);
  assert.ok(heightMatch, ".hub-arc-tab must define pixel height");
  assert.ok(Number(heightMatch[1]) >= 80, `expected .hub-arc-tab height >= 80px, got ${heightMatch[1]}px`);

  assert.match(tabRule, /cursor:pointer\b/, ".hub-arc-tab must use cursor:pointer");
  assert.doesNotMatch(tabRule, /cursor:grab\b/, ".hub-arc-tab must not default to cursor:grab");
  assert.match(src, /\.hub-arc-grip\{[^}]*cursor:grab\b/, ".hub-arc-grip must expose cursor:grab");
  assert.match(src, /#t3-hub-artifact-dock\.is-dragging[^{]*\{[^}]*cursor:grabbing!important/, "dragging state must show cursor:grabbing");
  assert.match(src, /\.hub-arc-tab:hover\{[^}]*transform:translateX\(-/, ".hub-arc-tab:hover must provide subtle left shift feedback");
});

test("renderer projection and live context match acpRegistry_devin with acpRegistry", () => {
  const src = fs.readFileSync(path.join(repoRoot, "src/renderer-ui.js"), "utf8");
  assert.match(src, /normalizeProjDriver/, "projection payload must normalize acpRegistry provider instance");
  assert.match(src, /driversMatch/, "projection payload must match acpRegistry with acpRegistry_*");
  assert.match(src, /rawLiveCtxDrv === "acpregistry"/, "live context window matcher must not drop acpRegistry_devin");
});

test("install.sh bundles every Rust single-track host runtime module", () => {
  const installer = fs.readFileSync(path.join(repoRoot, "install.sh"), "utf8");
  for (const mod of [
    "bootstrap.cjs",
    "main-hook.cjs",
    "preload-bridge.cjs",
    "hud-cdp-host.cjs",
    "hub-bridge.cjs",
    "rust-daemon-bridge.cjs",
    "hud-runtime.cjs",
    "hud-config.cjs",
    "hud-health.cjs",
    "hud-release.cjs",
    "rust-memory-bridge.cjs",
    "renderer-ui.js",
    "hub-drawer-ui.js",
  ]) {
    assert.ok(installer.includes(mod), `install.sh must copy ${mod}`);
  }
});
