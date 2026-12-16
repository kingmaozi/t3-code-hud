"use strict";

const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const REPO = path.resolve(__dirname, "..");
const RENDERER_PATH = path.join(REPO, "src", "renderer-ui.js");
const source = fs.readFileSync(RENDERER_PATH, "utf8");
const DARK_INSIGHT_UNAVAILABLE_CSS_RE =
  /html\.dark\s+\.t3-insight-unavailable,\s*#t3-hud-root\[data-theme="dark"\]\s+\.t3-insight-unavailable\s*\{[^}]*border-color:\s*rgba\(251,\s*191,\s*36,\s*0\.26\);\s*\}\s*@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{[\s\S]*\}\s*\}\s*`;/;


it("closes the popover styles before the subagent stats styles", () => {
  const popoverStyles = sourceBetween("var HUD_CSS_POPOVERS = `", "var HUD_CSS_GIT = `");
  assert.match(popoverStyles, DARK_INSIGHT_UNAVAILABLE_CSS_RE);
  assert.doesNotMatch(
    popoverStyles.replace(/border-color:\s*rgba\(251,\s*191,\s*36,\s*0\.26\);/, ""),
    DARK_INSIGHT_UNAVAILABLE_CSS_RE,
    "deleting the dark .t3-insight-unavailable border-color declaration must fail the assertion",
  );
  assert.doesNotMatch(
    popoverStyles.replace(/border-color:\s*rgba\(251,\s*191,\s*36,\s*0\.26\);\s*\}/, "border-color: rgba(251, 191, 36, 0.26);"),
    DARK_INSIGHT_UNAVAILABLE_CSS_RE,
    "breaking the closing brace before @media (prefers-reduced-motion) must fail the assertion",
  );
  assert.match(source, /#t3-hud-sub-bar\.is-hidden\s*{\s*display: none !important;/);
});

function sourceBetween(start, end) {
  const first = source.indexOf(start);
  const last = source.indexOf(end, first);
  assert.ok(first >= 0 && last > first, `Expected source between ${start} and ${end}`);
  return source.slice(first, last);
}

const XSS_PAYLOADS = [
  '<img src=x onerror=alert(1)>',
  '" autofocus onfocus="alert(1)',
  "'</textarea><svg onload=alert(1)>&",
  'step" onclick="alert(1)',
];

function assertInertHtml(html) {
  const s = String(html || "");
  for (const payload of XSS_PAYLOADS) {
    assert.ok(!s.includes(payload), `raw XSS payload leaked into HTML: ${payload}`);
  }
  for (const [tag] of s.matchAll(/<[A-Za-z](?:"[^"]*"|'[^']*'|[^"'<>])*>/g)) {
    assert.doesNotMatch(tag, /^<(?:img|svg|script|iframe)\b/i, `unexpected dangerous tag: ${tag}`);
    const stripped = tag.replace(/"[^"]*"|'[^']*'/g, '""');
    assert.doesNotMatch(stripped, /\s(?:on\w+|autofocus)\s*(?:=|>)/i, `unescaped event attribute in tag: ${tag}`);
  }
}

function makeMockEl(opts = {}) {
  const classes = new Set(opts.classes || []);
  const attrs = new Map(Object.entries(opts.attrs || {}).map(([k, v]) => [k, String(v)]));
  const listeners = new Map();
  let _rect = opts.rect || { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
  const children = [];
  const el = {
    nodeType: 1,
    tagName: (opts.tagName || "DIV").toUpperCase(),
    id: opts.id || "",
    hidden: Boolean(opts.hidden),
    inert: Boolean(opts.inert),
    parentElement: null,
    children,
    dataset: { ...(opts.dataset || {}) },
    style: { ...(opts.style || {}) },
    textContent: opts.textContent || "",
    innerHTML: opts.innerHTML || "",
    title: "",
    scrollHeight: opts.scrollHeight || 160,
    get className() {
      return [...classes].join(" ");
    },
    set className(val) {
      classes.clear();
      for (const c of String(val || "").split(/\s+/).filter(Boolean)) classes.add(c);
    },
    classList: {
      add: (...cs) => cs.forEach((c) => classes.add(c)),
      remove: (...cs) => cs.forEach((c) => classes.delete(c)),
      toggle: (c, force) => {
        if (force === undefined) {
          if (classes.has(c)) classes.delete(c);
          else classes.add(c);
        } else if (force) {
          classes.add(c);
        } else {
          classes.delete(c);
        }
      },
      contains: (c) => classes.has(c),
    },
    getAttribute(k) {
      return attrs.has(k) ? attrs.get(k) : null;
    },
    setAttribute(k, v) {
      attrs.set(k, String(v));
    },
    hasAttribute(k) {
      return attrs.has(k);
    },
    getBoundingClientRect() {
      if (typeof opts.getRect === "function") return opts.getRect(el);
      return _rect;
    },
    setRect(r) {
      _rect = r;
    },
    appendChild(child) {
      child.parentElement = el;
      children.push(child);
      return child;
    },
    contains(target) {
      if (!target) return false;
      if (target === el) return true;
      for (const c of children) {
        if (c === target || c.contains?.(target)) return true;
      }
      return false;
    },
    closest(sel) {
      let cur = el;
      while (cur) {
        if (matchesSimpleSelector(cur, sel)) return cur;
        cur = cur.parentElement;
      }
      return null;
    },
    matches(sel) {
      return matchesSimpleSelector(el, sel);
    },
    querySelector(sel) {
      return el.querySelectorAll(sel)[0] || null;
    },
    querySelectorAll(sel) {
      const out = [];
      const visit = (node) => {
        for (const c of node.children || []) {
          if (matchesSimpleSelector(c, sel)) out.push(c);
          visit(c);
        }
      };
      visit(el);
      return out;
    },
    get previousElementSibling() {
      if (!el.parentElement) return null;
      const idx = el.parentElement.children.indexOf(el);
      return idx > 0 ? el.parentElement.children[idx - 1] : null;
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      listeners.get(type)?.delete(fn);
    },
    dispatchMock(type, event = {}) {
      for (const fn of [...(listeners.get(type) || [])]) fn(event);
    },
    listenerCount(type) {
      return listeners.get(type)?.size || 0;
    },
    _computedStyle: opts.computedStyle || {
      display: "flex",
      visibility: "visible",
      opacity: "1",
      borderRadius: "10px",
      backgroundColor: "rgb(255, 255, 255)",
      borderTopWidth: "1px",
      borderTopStyle: "solid",
    },
  };
  return el;
}

function matchesSimpleSelector(el, selector) {
  if (!el || !selector) return false;
  const parts = String(selector).split(",").map((s) => s.trim()).filter(Boolean);
  for (const part of parts) {
    if (part.startsWith("#")) {
      if (el.id === part.slice(1)) return true;
      continue;
    }
    if (part.startsWith("[") && part.endsWith("]")) {
      const inner = part.slice(1, -1);
      const eq = inner.indexOf("=");
      if (eq < 0) {
        if (el.hasAttribute?.(inner)) return true;
      } else {
        const k = inner.slice(0, eq).trim();
        const v = inner.slice(eq + 1).trim().replace(/^["']|["']$/g, "");
        if (el.getAttribute?.(k) === v) return true;
      }
      continue;
    }
    const m = part.match(/^([a-z0-9_-]+)(?:\.([a-z0-9_-]+))?(?:\[([^=\]]+)(?:=["']?([^"'\]]+)["']?)?\])?$/i);
    if (m) {
      const [, tag, cls, attrK, attrV] = m;
      if (el.tagName !== tag.toUpperCase()) continue;
      if (cls && !el.classList?.contains(cls)) continue;
      if (attrK) {
        if (attrV === undefined) {
          if (!el.hasAttribute?.(attrK)) continue;
        } else if (el.getAttribute?.(attrK) !== attrV) {
          continue;
        }
      }
      return true;
    }
  }
  return false;
}

function createSubagentHarness(opts = {}) {
  const body = makeMockEl({ id: "body", tagName: "BODY" });
  const docEl = makeMockEl({ id: "html", tagName: "HTML" });
  docEl.appendChild(body);
  const root = makeMockEl({ id: "t3-hud-root" });
  body.appendChild(root);

  // Build subagent bar DOM with dynamic width calculation for narrow-pane fitting tests
  const subDotEl = makeMockEl({ id: "t3-hud-sub-dot", classes: ["t3-hud-dot"] });
  const subSpeedEl = makeMockEl({ id: "t3-hud-sub-speed", textContent: "-- tok/s" });
  const speedMetric = makeMockEl({ attrs: { "data-hud-metric": "speed" }, classes: ["t3-hud-metric"] });
  speedMetric.appendChild(subDotEl);
  speedMetric.appendChild(subSpeedEl);

  const sep1 = makeMockEl({ classes: ["t3-hud-sep"] });
  const subCacheLblEl = makeMockEl({ id: "t3-hud-sub-cache-lbl", classes: ["lbl"], textContent: "缓存" });
  const subCacheEl = makeMockEl({ id: "t3-hud-sub-cache", textContent: "--%" });
  const cacheMetric = makeMockEl({ attrs: { "data-hud-metric": "cache" }, classes: ["t3-hud-metric"] });
  cacheMetric.appendChild(subCacheLblEl);
  cacheMetric.appendChild(subCacheEl);

  const sep2 = makeMockEl({ classes: ["t3-hud-sep"] });
  const subTokensEl = makeMockEl({ id: "t3-hud-sub-tokens", textContent: "0 tok" });
  const tokensMetric = makeMockEl({ attrs: { "data-hud-metric": "tokens" }, classes: ["t3-hud-metric"] });
  tokensMetric.appendChild(subTokensEl);

  const sep3 = makeMockEl({ classes: ["t3-hud-sep"] });
  const subCostEl = makeMockEl({ id: "t3-hud-sub-cost", textContent: "$0.00" });
  const costMetric = makeMockEl({ attrs: { "data-hud-metric": "cost" }, classes: ["t3-hud-metric"] });
  costMetric.appendChild(subCostEl);

  const subBar = makeMockEl({
    id: "t3-hud-sub-bar",
    classes: ["is-hidden"],
    getRect(bar) {
      if (bar.classList.contains("is-hidden")) return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
      const tight = bar.classList.contains("is-tight");
      const mini = bar.classList.contains("is-mini");
      let w = mini ? 62 : tight ? 72 : 80; // speed + dot
      if (!cacheMetric.classList.contains("is-overflow-hidden")) w += mini ? 34 : tight ? 52 : 60;
      if (!tokensMetric.classList.contains("is-overflow-hidden")) w += mini ? 54 : tight ? 60 : 66;
      if (!costMetric.classList.contains("is-overflow-hidden")) w += mini ? 38 : tight ? 42 : 48;
      return { left: 0, top: 0, right: w, bottom: 27, width: w, height: 27 };
    },
  });
  for (const c of [speedMetric, sep1, cacheMetric, sep2, tokensMetric, sep3, costMetric]) subBar.appendChild(c);

  const subPlanDock = makeMockEl({ id: "t3-hud-sub-plan-dock", hidden: true });
  const subPlanHandle = makeMockEl({
    id: "t3-hud-sub-plan-handle",
    tagName: "BUTTON",
    hidden: true,
    rect: opts.planHandleRect || { left: 820, top: 648, right: 920, bottom: 672, width: 100, height: 24 },
  });
  subPlanDock.appendChild(subPlanHandle);
  const subPlanBoard = makeMockEl({
    id: "t3-hud-sub-plan-board",
    hidden: true,
    scrollHeight: 140,
    rect: { left: 0, top: 0, right: 320, bottom: 140, width: 320, height: 140 },
  });
  root.appendChild(subBar);
  root.appendChild(subPlanDock);
  root.appendChild(subPlanBoard);

  // Scheduled timers tracker
  let nextTimerId = 1;
  const timers = new Map();
  const fakeSetTimeout = (fn, delay) => {
    const id = nextTimerId++;
    timers.set(id, { id, fn, delay });
    return id;
  };
  const fakeClearTimeout = (id) => {
    timers.delete(id);
  };

  const docListeners = new Map();
  const doc = {
    body,
    documentElement: docEl,
    hidden: false,
    querySelector: (sel) => body.querySelector(sel),
    querySelectorAll: (sel) => body.querySelectorAll(sel),
    elementFromPoint: opts.elementFromPoint || null,
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, new Set());
      docListeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      docListeners.get(type)?.delete(fn);
    },
    dispatchMock(type, ev = {}) {
      for (const fn of [...(docListeners.get(type) || [])]) fn(ev);
    },
    listenerCount(type) {
      return docListeners.get(type)?.size || 0;
    },
  };

  const backendCalls = [];
  const callBackend = opts.callBackend || (async (method, ...args) => {
    backendCalls.push({ method, args });
    return { ok: false };
  });

  const ctx = vm.createContext({
    window: { innerWidth: opts.innerWidth ?? 1280, innerHeight: opts.innerHeight ?? 800 },
    document: doc,
    getComputedStyle: (el) => el?._computedStyle || { display: "block", visibility: "visible", opacity: "1" },
    setTimeout: fakeSetTimeout,
    clearTimeout: fakeClearTimeout,
    root,
    subBar,
    subDotEl,
    subSpeedEl,
    subCacheLblEl,
    subCacheEl,
    subTokensEl,
    subCostEl,
    subPlanDock,
    subPlanHandle,
    subPlanBoard,
    disposed: false,
    hudLang: opts.hudLang || "zh",
    latestStats: opts.latestStats || null,
    lastRemotePayload: opts.lastRemotePayload || null,
    hudLocalQuotaEnvironmentId: opts.hudLocalQuotaEnvironmentId ?? "env-local-1",
    readLiveT3State: opts.readLiveT3State || (() => ({ environmentId: "env-local-1" })),
    getRouteHint: opts.getRouteHint || (() => "/env-local-1/main-thread-1"),
    findComposerShell: opts.findComposerShell || (() => doc.querySelector('[data-slot="composer-shell"]')),
    t: (k) => ({ cache: "缓存", cacheSessionShort: "累计缓存" }[k] || k),
    callBackend,
    Promise,
  });

  const helpersCode =
    sourceBetween("  function extractLastThreadIdFromHint(", "  function buildProjectionPayload(") +
    sourceBetween("  function formatCompactTokens(", "  // Bilingual i18n") +
    sourceBetween("  function hudFreeIntervals(", "  function calculateHudLayout(") +
    sourceBetween("  function visibleHudRect(", "  function measureHudTitleRect(") +
    sourceBetween("  function placeHudElement(", "  function measureHudHeaderWidths(") +
    sourceBetween("  function collectHudLayoutObstacles(", "  function fitHudStatsBar(") +
    sourceBetween("  function isValidHudCacheRate(", "  function refreshHudStatsPopover(") +
    sourceBetween(
      "  // --- Subagent split-pane HUD (speed/cache/tok/cost + independent plan) ---",
      "  // --- End subagent split-pane HUD ---"
    );

  vm.runInContext(helpersCode, ctx);

  return {
    ctx,
    body,
    doc,
    root,
    timers,
    backendCalls,
    els: {
      subBar,
      subDotEl,
      subSpeedEl,
      subCacheLblEl,
      subCacheEl,
      subTokensEl,
      subCostEl,
      cacheMetric,
      tokensMetric,
      costMetric,
      subPlanDock,
      subPlanHandle,
      subPlanBoard,
    },
  };
}

function buildSplitPaneDom(body, {
  mainThreadId = "main-thread-1",
  childThreadId = "thread:delegated-task:command%3Asub-42",
  subRect = { left: 700, top: 680, right: 1200, bottom: 780, width: 500, height: 100 },
  attachRect = { left: 710, top: 744, right: 736, bottom: 770, width: 26, height: 26 },
  modelRect = { left: 1040, top: 744, right: 1160, bottom: 770, width: 120, height: 26 },
  subSelectorAttr = "data-slot",
  subSelectorVal = "composer-shell",
  attachIdVia = "data-thread-id",
} = {}) {
  const layoutRoot = makeMockEl({ id: "app-split-layout" });
  body.appendChild(layoutRoot);

  // Left main column
  const mainCol = makeMockEl({ attrs: { "data-chat-column": "true", "data-thread-id": mainThreadId } });
  const mainShell = makeMockEl({
    attrs: { "data-slot": "composer-shell" },
    rect: { left: 260, top: 680, right: 680, bottom: 780, width: 420, height: 100 },
  });
  const mainEditor = makeMockEl({ tagName: "TEXTAREA" });
  mainShell.appendChild(mainEditor);
  mainCol.appendChild(mainShell);
  layoutRoot.appendChild(mainCol);

  // Right subagent split pane
  const subPane = makeMockEl({ id: "subagent-split-pane" });
  if (attachIdVia === "data-thread-id" && childThreadId != null) {
    subPane.setAttribute("data-thread-id", childThreadId);
  } else if (attachIdVia === "data-subagent-thread-id" && childThreadId != null) {
    subPane.setAttribute("data-subagent-thread-id", childThreadId);
  } else if (attachIdVia === "fiber" && childThreadId != null) {
    subPane.__reactFiber$test = {
      stateNode: subPane,
      memoizedProps: {},
      return: {
        stateNode: null,
        memoizedProps: { subagent: { childThreadId } },
        return: {
          stateNode: layoutRoot,
          memoizedProps: { threadId: mainThreadId },
          return: null,
        },
      },
    };
  }
  const subShell = makeMockEl({
    attrs: { [subSelectorAttr]: subSelectorVal },
    rect: subRect,
  });
  const subEditor = makeMockEl({ tagName: "TEXTAREA" });
  subShell.appendChild(subEditor);

  const subFooter = makeMockEl({
    attrs: { "data-chat-composer-footer": "true" },
    rect: { left: subRect.left + 8, top: subRect.bottom - 36, right: subRect.right - 8, bottom: subRect.bottom - 4, width: subRect.width - 16, height: 32 },
  });
  if (attachRect) {
    const attachBtn = makeMockEl({ tagName: "BUTTON", attrs: { "aria-label": "Attach files" }, rect: attachRect });
    subFooter.appendChild(attachBtn);
  }
  if (modelRect) {
    const modelBtn = makeMockEl({
      tagName: "BUTTON",
      attrs: { "data-chat-provider-model-picker": "true" },
      textContent: "Ember 1.0 Max",
      rect: modelRect,
    });
    subFooter.appendChild(modelBtn);
  }
  subShell.appendChild(subFooter);
  subPane.appendChild(subShell);
  layoutRoot.appendChild(subPane);

  return { layoutRoot, mainCol, mainShell, subPane, subShell, subFooter };
}

describe("Subagent split-pane HUD: DOM markup, CSS & cleanup contract", () => {
  it("mounts monochrome #t3-hud-sub-bar (z-index 42) and independent plan dock/handle/board inside #t3-hud-root", () => {
    assert.match(source, /#t3-hud-sub-bar\s*\{[^}]*position:\s*fixed;[^}]*z-index:\s*42;/s);
    assert.match(source, /#t3-hud-sub-plan-handle\s*\{[^}]*height:\s*24px;[^}]*border-radius:\s*999px;/s);
    assert.match(source, /<div id="t3-hud-sub-bar" class="is-hidden"/);
    assert.match(source, /id="t3-hud-sub-dot" class="t3-hud-dot"/);
    assert.match(source, /id="t3-hud-sub-speed"/);
    assert.match(source, /id="t3-hud-sub-cache"/);
    assert.match(source, /id="t3-hud-sub-tokens"/);
    assert.match(source, /id="t3-hud-sub-cost"/);
    assert.match(source, /<div id="t3-hud-sub-plan-dock" hidden>/);
    assert.match(source, /<button id="t3-hud-sub-plan-handle"/);
    assert.match(source, /<div id="t3-hud-sub-plan-board" hidden/);
    // Database cylinder SVG icon appears in subagent bar before #t3-hud-sub-tokens
    const subBarHtml = source.match(/<div id="t3-hud-sub-bar"[\s\S]*?<div id="t3-hud-sub-plan-dock"/)?.[0] || "";
    assert.ok(subBarHtml.includes("<ellipse cx=\"12\" cy=\"5\" rx=\"9\" ry=\"3\"/>"));
    assert.ok(subBarHtml.indexOf("<svg") < subBarHtml.indexOf('id="t3-hud-sub-tokens"'));
    // Cleanup resets subagent state and unbinds events
    const cleanupSlice = sourceBetween("  window.__t3HudCleanup = () => {", "  // Boot: load language config");
    assert.match(cleanupSlice, /cleanupSubagentPane\(\)/);
  });
});

describe("resolveSubagentThreadId & findSubagentComposerShell isolation", () => {
  it("extracts thread:delegated-task:... from DOM attrs, React props, and Fiber return chains, preferring delegated IDs", () => {
    const h = createSubagentHarness();
    const { mainCol, subPane, subShell } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-uuid-1",
      childThreadId: null,
    });

    // 1. Generic data-thread-id on shell + higher priority thread:delegated-task on parent Fiber -> delegated wins!
    subShell.setAttribute("data-thread-id", "generic-sub-1");
    subPane.__reactFiber$1 = {
      stateNode: subPane,
      memoizedProps: {},
      return: {
        stateNode: null,
        memoizedProps: { task: { childThreadId: "thread:delegated-task:command%3A999" } },
        return: null,
      },
    };
    assert.equal(h.ctx.resolveSubagentThreadId(subShell, "main-uuid-1", mainCol), "thread:delegated-task:command%3A999");

    // 2. __reactProps$ activeSubagentThreadId
    delete subPane.__reactFiber$1;
    subShell.setAttribute("data-thread-id", "main-uuid-1"); // equal to main -> rejected!
    subPane.__reactProps$abc = { activeSubagentThreadId: "subagent-child-77" };
    assert.equal(h.ctx.resolveSubagentThreadId(subShell, "main-uuid-1", mainCol), "subagent-child-77");

    // 3. Rejects mainThreadId, __NEW__, blank, and never falls back to mainThreadId
    delete subPane.__reactProps$abc;
    subPane.setAttribute("data-thread-id", "main-uuid-1");
    subShell.setAttribute("data-subagent-thread-id", "   ");
    assert.equal(h.ctx.resolveSubagentThreadId(subShell, "main-uuid-1", mainCol), null);

    subPane.setAttribute("data-thread-id", "__NEW__");
    assert.equal(h.ctx.resolveSubagentThreadId(subShell, "main-uuid-1", mainCol), null);

    // 4. Rejects URL-encoded variant of mainThreadId
    subShell.setAttribute("data-thread-id", "");
    subPane.setAttribute("data-thread-id", "thread%3Amain%3A1");
    assert.equal(h.ctx.resolveSubagentThreadId(subShell, "thread:main:1", mainCol), null);
  });

  it("strictly stops at document.body and ancestors containing mainCol (both DOM and Fiber)", () => {
    const h = createSubagentHarness();
    const { layoutRoot, mainCol, mainShell, subPane, subShell } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-1",
      childThreadId: null,
    });

    // Put a decoy threadId on layoutRoot (which contains mainCol!) and on body
    layoutRoot.setAttribute("data-thread-id", "leaked-from-shared-layout");
    h.body.setAttribute("data-subagent-thread-id", "leaked-from-body");
    // Also link subPane fiber up into layoutRoot's fiber holding a decoy ID
    subPane.__reactFiber$1 = {
      stateNode: subPane,
      memoizedProps: {},
      return: {
        stateNode: layoutRoot,
        memoizedProps: { threadId: "leaked-from-layout-fiber", childThreadId: "thread:delegated-task:leaked" },
        return: null,
      },
    };

    // Must stop at layoutRoot (contains mainCol) and return null!
    assert.equal(h.ctx.resolveSubagentThreadId(subShell, "main-1", mainCol), null);

    // Passing mainShell (inside mainCol) must immediately return null
    mainShell.setAttribute("data-subagent-thread-id", "thread:delegated-task:should-ignore-main");
    assert.equal(h.ctx.resolveSubagentThreadId(mainShell, "main-1", mainCol), null);
  });

  it("findSubagentComposerShell distinguishes subagent composer from main composer and respects visibility & modal guards", () => {
    const h = createSubagentHarness();
    const { mainCol, mainShell, subShell } = buildSplitPaneDom(h.body, {
      subSelectorAttr: "data-composer",
      subSelectorVal: "true",
    });

    // Finds [data-composer] fallback when separate from mainCol/mainShell
    assert.equal(h.ctx.findSubagentComposerShell(mainShell, mainCol), subShell);

    // Rejects when size is too small
    subShell.setRect({ left: 700, top: 680, right: 820, bottom: 780, width: 120, height: 100 });
    assert.equal(h.ctx.findSubagentComposerShell(mainShell, mainCol), null);

    // Restore valid rect, then cover with visible modal dialog -> rejected!
    subShell.setRect({ left: 700, top: 680, right: 1200, bottom: 780, width: 500, height: 100 });
    const modal = makeMockEl({
      attrs: { role: "dialog", "aria-modal": "true" },
      rect: { left: 200, top: 100, right: 900, bottom: 600, width: 700, height: 500 },
    });
    h.body.appendChild(modal);
    assert.equal(h.ctx.findSubagentComposerShell(mainShell, mainCol), null);

    // Closed modal (data-closed) does not block
    modal.setAttribute("data-closed", "true");
    assert.equal(h.ctx.findSubagentComposerShell(mainShell, mainCol), subShell);

    // elementFromPoint occlusion by external element blocks
    const blocker = makeMockEl({ id: "external-popover" });
    h.doc.elementFromPoint = () => blocker;
    assert.equal(h.ctx.findSubagentComposerShell(mainShell, mainCol), null);
    // elementFromPoint hitting HUD root does not self-occlude
    h.doc.elementFromPoint = () => h.els.subBar;
    assert.equal(h.ctx.findSubagentComposerShell(mainShell, mainCol), subShell);
  });
});

describe("Subagent independent polling, plan isolation, XSS escaping, anti-collision, and race guards", () => {
  it("fetches subagent stats & board independently, hides plan when subagent has none, and blocks remote sessions", async () => {
    const calls = [];
    const h = createSubagentHarness({
      latestStats: { ok: true, threadId: "main-thread-1", isRemote: false },
      callBackend: async (method, ...args) => {
        calls.push({ method, args });
        if (method === "getThreadStats") {
          return {
            ok: true,
            threadId: args[0],
            isRunning: true,
            speed: { lastDecodeTps: 112.4, prevDecodeTps: 80.0, tokPerSec: 60.0 },
            cache: { turnRate: 0.87 },
            tokens: { mainTotal: 42500, total: 99999 },
            cost: { sessionUsd: 0.145, withSubagentsUsd: 0.99 },
          };
        }
        if (method === "getGitGraph" && args[0] === "__HUB_RPC__" && args[1] === "board:get") {
          // Subagent has NO plan of its own
          return { threadId: args[2].threadId, steps: [], planMarkdown: "" };
        }
        return { ok: false };
      },
    });
    const { mainCol, mainShell } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-thread-1",
      childThreadId: "thread:delegated-task:command%3Asub-1",
      attachIdVia: "fiber",
    });

    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));

    assert.equal(calls.length, 2);
    assert.deepEqual(JSON.parse(JSON.stringify(calls[0])), {
      method: "getThreadStats",
      args: ["thread:delegated-task:command%3Asub-1"],
    });
    assert.deepEqual(JSON.parse(JSON.stringify(calls[1])), {
      method: "getGitGraph",
      args: ["__HUB_RPC__", "board:get", { threadId: "thread:delegated-task:command%3Asub-1", strictThreadMatch: true }],
    });

    // Speed bar renders subagent's own metrics (P2-2: prevDecodeTps wins over lastDecodeTps) & emerald breathing dot
    assert.equal(h.els.subBar.classList.contains("is-hidden"), false);
    assert.equal(h.els.subDotEl.className, "t3-hud-dot running");
    assert.equal(h.els.subSpeedEl.textContent, "80.0 tok/s");
    assert.equal(h.els.subCacheEl.textContent, "87%");
    assert.equal(h.els.subTokensEl.textContent, "42.5k tok");
    assert.equal(h.els.subCostEl.textContent, "$0.145");

    // Plan capsule MUST stay hidden when subagent has no plan
    assert.equal(h.els.subPlanDock.hidden, true);
    assert.equal(h.els.subPlanHandle.hidden, true);
    assert.equal(h.els.subPlanBoard.hidden, true);

    // Running state schedules a 1500ms poll timer
    assert.equal(h.timers.size, 1);
    assert.equal([...h.timers.values()][0].delay, 1500);

    // Remote session guard: switching latestStats.isRemote = true immediately hides & stops polling, no new RPCs!
    h.ctx.latestStats = { ok: true, threadId: "remote-main", isRemote: true };
    h.ctx.syncSubagentPane(mainShell, mainCol);
    assert.equal(h.els.subBar.classList.contains("is-hidden"), true);
    assert.equal(h.timers.size, 0);
    assert.equal(calls.length, 2);

    // Remote environmentId mismatch also blocks
    h.ctx.latestStats = { ok: true, threadId: "main-thread-1", isRemote: false };
    h.ctx.lastRemotePayload = { environmentId: "env-remote-vps" };
    h.ctx.hudLocalQuotaEnvironmentId = "env-local-1";
    h.ctx.syncSubagentPane(mainShell, mainCol);
    assert.equal(h.els.subBar.classList.contains("is-hidden"), true);
    assert.equal(calls.length, 2);
  });

  it("rejects mismatched board.threadId (never leaks main plan) and renders own plan with strict XSS escaping & flip-down", async () => {
    let boardResponse = {
      threadId: "main-thread-1", // Mismatched! Must be rejected
      steps: [{ text: "Main session secret plan", status: "in_progress" }],
    };
    const h = createSubagentHarness({
      latestStats: { ok: true, threadId: "main-thread-1" },
      planHandleRect: { left: 1120, top: 80, right: 1220, bottom: 104, width: 100, height: 24 }, // near top & right edge
      callBackend: async (method) => {
        if (method === "getThreadStats") {
          return {
            ok: true,
            threadId: "thread:delegated-task:command%3Asub-2",
            isRunning: false,
            speed: { lastDecodeTps: null, prevDecodeTps: null, tokPerSec: 64.2 },
            cache: { sessionRate: 0.76 },
            tokens: { total: 12000 },
            cost: { withSubagentsUsd: 0.05 },
          };
        }
        return boardResponse;
      },
    });
    const { mainCol, mainShell } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-thread-1",
      childThreadId: "thread:delegated-task:command%3Asub-2",
    });

    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));

    // Mismatched board rejected -> plan hidden; idle state schedules 4000ms poll; speed falls back to tokPerSec; dot is ready
    assert.equal(h.els.subDotEl.className, "t3-hud-dot ready");
    assert.equal(h.els.subSpeedEl.textContent, "64.2 tok/s");
    assert.equal(h.els.subPlanDock.hidden, true);
    assert.equal(h.els.subPlanHandle.hidden, true);
    assert.equal([...h.timers.values()][0].delay, 4000);

    // Now subagent has its own plan with XSS payloads in steps and malicious status
    boardResponse = {
      threadId: "thread:delegated-task:command%3Asub-2",
      steps: [
        { text: `Verify ${XSS_PAYLOADS[0]}`, status: "completed" },
        { text: `Fix ${XSS_PAYLOADS[1]} & ${XSS_PAYLOADS[2]}`, status: 'in_progress" onclick="alert(1)' },
      ],
    };
    // Trigger poll callback directly
    const pollEntry = [...h.timers.values()][0];
    h.timers.clear();
    pollEntry.fn();
    await new Promise((r) => setImmediate(r));

    assert.equal(h.els.subPlanDock.hidden, false);
    assert.equal(h.els.subPlanHandle.hidden, false);
    assert.ok(h.els.subPlanHandle.innerHTML.includes("待处理"));
    assert.ok(h.els.subPlanHandle.innerHTML.includes("1/2"));
    assert.equal(h.els.subPlanDock.style.bottom, `${800 - 680 + 8}px`);

    // Click handle to open & pin board
    h.els.subPlanHandle.dispatchMock("click", { preventDefault() {}, stopPropagation() {} });
    assert.equal(h.els.subPlanBoard.hidden, false);
    assertInertHtml(h.els.subPlanBoard.innerHTML);
    assert.ok(h.els.subPlanBoard.innerHTML.includes("&lt;img src=x onerror=alert(1)&gt;"));
    // Near top (anchor.top = 80 < 150) -> flips downward; clamped horizontally within viewport (width 360, vw 1280 -> left <= 912)
    assert.equal(h.els.subPlanBoard.dataset.placement, "bottom");
    assert.ok(parseInt(h.els.subPlanBoard.style.left, 10) <= 1280 - 360 - 8);
    assert.ok(parseInt(h.els.subPlanBoard.style.top, 10) >= 104);

    // Outside pointerdown closes board
    h.doc.dispatchMock("pointerdown", { target: h.body });
    assert.equal(h.els.subPlanBoard.hidden, true);

    // Markdown-only plan (no steps) with XSS payload in English mode + hover open/close lifecycle
    h.ctx.hudLang = "en";
    boardResponse = {
      threadId: "thread:delegated-task:command%3Asub-2",
      steps: [],
      planMarkdown: `## Plan\n- Check ${XSS_PAYLOADS[3]}`,
    };
    const poll2 = [...h.timers.values()][0];
    h.timers.clear();
    poll2.fn();
    await new Promise((r) => setImmediate(r));
    assert.equal(h.els.subPlanHandle.hidden, false);
    assert.ok(h.els.subPlanHandle.innerHTML.includes("Plan"));

    // Hover opens popover; mouseleave schedules 120ms close timer; firing it closes popover
    h.els.subPlanHandle.dispatchMock("mouseenter");
    assert.equal(h.els.subPlanBoard.hidden, false);
    assertInertHtml(h.els.subPlanBoard.innerHTML);
    assert.ok(h.els.subPlanBoard.innerHTML.includes("t3-sub-plan-doc"));
    h.els.subPlanHandle.dispatchMock("mouseleave", { relatedTarget: h.body });
    const hideTimer = [...h.timers.values()].find((t) => t.delay === 120);
    assert.ok(hideTimer, "mouseleave schedules 120ms close timer");
    hideTimer.fn();
    assert.equal(h.els.subPlanBoard.hidden, true);
  });

  it("progressively hides $cost and tok on narrow split panes to guarantee zero collision with model picker", async () => {
    const h = createSubagentHarness({
      latestStats: { ok: true, threadId: "main-1" },
      callBackend: async (method) => method === "getThreadStats"
        ? { ok: true, threadId: "thread:delegated-task:narrow", isRunning: false, speed: { lastDecodeTps: 90.0 }, cache: { turnRate: 0.9 }, tokens: { mainTotal: 5000 }, cost: { sessionUsd: 0.02 } }
        : { threadId: "thread:delegated-task:narrow", steps: [] },
    });

    // Narrow split pane: attach ends at 736, model picker ("Ember 1.0 Max") starts at 860 -> free width = (860 - 6) - (736 + 5) = 113px
    // Full bar = 254px, mini = 188px, without cost = 150px, without cost+tok = 96px <= 113px!
    const { mainCol, mainShell } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-1",
      childThreadId: "thread:delegated-task:narrow",
      subRect: { left: 700, top: 680, right: 1020, bottom: 780, width: 320, height: 100 },
      attachRect: { left: 710, top: 744, right: 736, bottom: 770, width: 26, height: 26 },
      modelRect: { left: 860, top: 744, right: 980, bottom: 770, width: 120, height: 26 },
    });

    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));

    assert.equal(h.els.subBar.classList.contains("is-hidden"), false);
    assert.equal(h.els.costMetric.classList.contains("is-overflow-hidden"), true, "$cost hidden first");
    assert.equal(h.els.tokensMetric.classList.contains("is-overflow-hidden"), true, "tok hidden second");
    assert.equal(h.els.cacheMetric.classList.contains("is-overflow-hidden"), false, "cache stays visible");
    const placedLeft = parseFloat(h.els.subBar.style.left);
    const placedWidth = h.els.subBar.getBoundingClientRect().width;
    assert.ok(placedLeft + placedWidth <= 860 - 6, `subBar (${placedLeft + placedWidth}) must never collide with model picker at 860`);

    // Ultra-narrow pane where not even speed fits (available < 42px) -> bar hides completely
    const modelBtn = h.body.querySelector('[data-chat-provider-model-picker]');
    modelBtn.setRect({ left: 770, top: 744, right: 980, bottom: 770, width: 210, height: 26 });
    h.ctx.syncSubagentPane(mainShell, mainCol);
    assert.equal(h.els.subBar.classList.contains("is-hidden"), true);
  });

  it("discards stale in-flight responses when switching subagents and clears timers & listeners on close/cleanup", async () => {
    const deferreds = new Map();
    const h = createSubagentHarness({
      latestStats: { ok: true, threadId: "main-1" },
      callBackend: (method, ...args) => new Promise((resolve) => {
        const tid = method === "getThreadStats" ? args[0] : args[2].threadId;
        const key = `${method}:${tid}`;
        deferreds.set(key, resolve);
      }),
    });
    const { mainCol, mainShell, subPane } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-1",
      childThreadId: "thread:delegated-task:sub-A",
    });

    // 1. Open subagent A (in-flight)
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await Promise.resolve();
    assert.ok(deferreds.has("getThreadStats:thread:delegated-task:sub-A"));

    // 2. Switch to subagent B BEFORE A resolves
    subPane.setAttribute("data-thread-id", "thread:delegated-task:sub-B");
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await Promise.resolve();
    assert.ok(deferreds.has("getThreadStats:thread:delegated-task:sub-B"));

    // 3. Resolve B first
    deferreds.get("getThreadStats:thread:delegated-task:sub-B")({
      ok: true,
      threadId: "thread:delegated-task:sub-B",
      isRunning: false,
      speed: { lastDecodeTps: 77.7 },
      cache: { turnRate: 0.91 },
      tokens: { mainTotal: 8000 },
      cost: { sessionUsd: 0.03 },
    });
    deferreds.get("getGitGraph:thread:delegated-task:sub-B")({
      threadId: "thread:delegated-task:sub-B",
      steps: [{ text: "B step", status: "completed" }],
    });
    await new Promise((r) => setImmediate(r));
    assert.equal(h.els.subSpeedEl.textContent, "77.7 tok/s");
    assert.ok(h.els.subPlanHandle.innerHTML.includes("已完成"));
    assert.ok(h.els.subPlanHandle.innerHTML.includes("1/1"));

    // 4. Now stale A resolves late -> MUST be discarded!
    deferreds.get("getThreadStats:thread:delegated-task:sub-A")({
      ok: true,
      threadId: "thread:delegated-task:sub-A",
      isRunning: true,
      speed: { lastDecodeTps: 999.9 },
      cache: { turnRate: 0.11 },
      tokens: { mainTotal: 999000 },
      cost: { sessionUsd: 9.99 },
    });
    deferreds.get("getGitGraph:thread:delegated-task:sub-A")({
      threadId: "thread:delegated-task:sub-A",
      steps: [{ text: "Stale A step", status: "pending" }],
    });
    await new Promise((r) => setImmediate(r));
    assert.equal(h.els.subSpeedEl.textContent, "77.7 tok/s", "stale A stats must not overwrite B");
    assert.ok(h.els.subPlanHandle.innerHTML.includes("已完成"), "stale A plan must not overwrite B");
    assert.equal(h.timers.size, 1);

    // 5. Close subagent pane -> immediately hides UI & clears timers
    subPane.hidden = true;
    h.ctx.syncSubagentPane(mainShell, mainCol);
    assert.equal(h.els.subBar.classList.contains("is-hidden"), true);
    assert.equal(h.els.subPlanDock.hidden, true);
    assert.equal(h.els.subPlanHandle.hidden, true);
    assert.equal(h.els.subPlanBoard.hidden, true);
    assert.equal(h.timers.size, 0);

    // 6. cleanupSubagentPane resets state, clears timers & unbinds listeners -> zero document pointerdown leaks
    assert.equal(h.doc.listenerCount("pointerdown"), 1);
    h.ctx.cleanupSubagentPane();
    assert.equal(h.doc.listenerCount("pointerdown"), 0);
    assert.equal(h.timers.size, 0);
  });

  it("P1-1a: skips unrelated sidebar composer & mismatched parentThreadId panes placed before the real subagent split pane", async () => {
    const calls = [];
    const h = createSubagentHarness({
      latestStats: {
        ok: true,
        threadId: "main-thread-1",
        isRemote: false,
        descendantChildThreadIds: ["descendant-child-uuid-9"],
      },
      callBackend: async (method, ...args) => {
        calls.push({ method, args });
        if (method === "getThreadStats") {
          return {
            ok: true,
            threadId: args[0],
            isRunning: false,
            speed: { prevDecodeTps: 71.5, lastDecodeTps: 40.0 },
            cache: { prevTurnRate: 0.88, turnRate: 0.5 },
            tokens: { mainTotal: 3200 },
            cost: { sessionUsd: 0.04 },
          };
        }
        return { threadId: args[2]?.threadId, steps: [] };
      },
    });

    const layoutRoot = makeMockEl({ id: "app-split-layout" });
    h.body.appendChild(layoutRoot);

    // 1. Main column
    const mainCol = makeMockEl({ attrs: { "data-chat-column": "true", "data-thread-id": "main-thread-1" } });
    const mainShell = makeMockEl({
      attrs: { "data-slot": "composer-shell" },
      rect: { left: 260, top: 680, right: 680, bottom: 780, width: 420, height: 100 },
    });
    mainShell.appendChild(makeMockEl({ tagName: "TEXTAREA" }));
    mainCol.appendChild(mainShell);
    layoutRoot.appendChild(mainCol);

    // 2. Unrelated <aside> sidebar composer BEFORE real subagent pane
    const asideSidebar = makeMockEl({ tagName: "ASIDE", attrs: { "data-thread-id": "thread-sidebar-1" } });
    const asideShell = makeMockEl({
      attrs: { "data-slot": "composer-shell", "data-thread-id": "thread-sidebar-1" },
      rect: { left: 10, top: 680, right: 240, bottom: 780, width: 230, height: 100 },
    });
    asideShell.appendChild(makeMockEl({ tagName: "TEXTAREA" }));
    asideSidebar.appendChild(asideShell);
    layoutRoot.appendChild(asideSidebar);

    // 3. Unrelated generic <div> composer with plain data-thread-id BEFORE real subagent pane
    const genericSidebar = makeMockEl({ id: "unrelated-drawer", attrs: { "data-thread-id": "thread-sidebar-1" } });
    const genericShell = makeMockEl({
      attrs: { "data-slot": "composer-shell" },
      rect: { left: 10, top: 560, right: 240, bottom: 660, width: 230, height: 100 },
    });
    genericShell.appendChild(makeMockEl({ tagName: "TEXTAREA" }));
    genericSidebar.appendChild(genericShell);
    layoutRoot.appendChild(genericSidebar);

    // 4. Pane with delegated prefix BUT mismatched data-parent-thread-id -> MUST be rejected!
    const foreignParentPane = makeMockEl({
      id: "foreign-parent-pane",
      attrs: {
        "data-thread-id": "thread:delegated-task:command%3Aforeign-99",
        "data-parent-thread-id": "other-main-thread-2",
      },
    });
    const foreignShell = makeMockEl({
      attrs: { "data-slot": "composer-shell" },
      rect: { left: 500, top: 680, right: 720, bottom: 780, width: 220, height: 100 },
    });
    foreignShell.appendChild(makeMockEl({ tagName: "TEXTAREA" }));
    foreignParentPane.appendChild(foreignShell);
    layoutRoot.appendChild(foreignParentPane);

    // 5. Real subagent split pane AFTER all decoys
    const realSubPane = makeMockEl({
      id: "real-subagent-pane",
      attrs: {
        "data-thread-id": "thread:delegated-task:command%3Areal-sub-7",
        "data-parent-thread-id": "main-thread-1",
      },
    });
    const realSubShell = makeMockEl({
      attrs: { "data-slot": "composer-shell" },
      rect: { left: 740, top: 680, right: 1220, bottom: 780, width: 480, height: 100 },
    });
    realSubShell.appendChild(makeMockEl({ tagName: "TEXTAREA" }));
    realSubPane.appendChild(realSubShell);
    layoutRoot.appendChild(realSubPane);

    const found = h.ctx.findSubagentComposerShell(mainShell, mainCol, "main-thread-1");
    assert.equal(found, realSubShell, "must skip sidebar & foreign-parent composers and select the real subagent pane");

    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));

    assert.equal(calls.length, 2);
    assert.equal(calls[0].method, "getThreadStats");
    assert.equal(calls[0].args[0], "thread:delegated-task:command%3Areal-sub-7");
    assert.equal(calls[1].method, "getGitGraph");
    assert.equal(calls[1].args[2].threadId, "thread:delegated-task:command%3Areal-sub-7");
    assert.ok(
      calls.every((c) => JSON.stringify(c).indexOf("thread-sidebar-1") < 0 && JSON.stringify(c).indexOf("foreign-99") < 0),
      "must never send RPCs for unrelated sidebar or foreign-parent threads"
    );

    // Also verify generic data-thread-id IS accepted when present in latestStats.descendantChildThreadIds
    realSubPane.setAttribute("data-thread-id", "descendant-child-uuid-9");
    assert.equal(h.ctx.resolveSubagentThreadId(realSubShell, "main-thread-1", mainCol), "descendant-child-uuid-9");
  });

  it("P1-1b: blocks all local subagent RPCs when opening a remote route before hudLocalQuotaEnvironmentId loads or local stats confirm", async () => {
    const calls = [];
    let currentRoute = "/_t3_env_/env-remote-vps/remote-main-1";
    const h = createSubagentHarness({
      hudLocalQuotaEnvironmentId: "",
      latestStats: null,
      readLiveT3State: () => ({ environmentId: "env-remote-vps" }),
      getRouteHint: () => currentRoute,
      callBackend: async (method, ...args) => {
        calls.push({ method, args });
        return { ok: true, threadId: args[0] };
      },
    });
    const { mainCol, mainShell } = buildSplitPaneDom(h.body, {
      mainThreadId: "remote-main-1",
      childThreadId: "thread:delegated-task:command%3Aremote-sub-1",
    });

    // 1. Remote /_t3_env_ route, localEnv unloaded, latestStats null -> MUST NOT call backend
    assert.equal(h.ctx.isConfirmedLocalMainSession(), false);
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));
    assert.equal(calls.length, 0, "must not fire local getThreadStats or board:get before local env is confirmed");
    assert.equal(h.els.subBar.classList.contains("is-hidden"), true);

    // 2. UUID remote route with liveEnv empty and localEnv unloaded -> still MUST NOT call backend
    currentRoute = "/11111111-2222-3333-4444-555555555555/remote-main-1";
    h.ctx.readLiveT3State = () => ({ environmentId: "" });
    assert.equal(h.ctx.isConfirmedLocalMainSession(), false);
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));
    assert.equal(calls.length, 0, "UUID env route with unloaded localEnv and unconfirmed stats must stay blocked");

    // 3. Even once localEnv loads with a different env -> stays blocked
    h.ctx.hudLocalQuotaEnvironmentId = "env-local-mac";
    assert.equal(h.ctx.isConfirmedLocalMainSession(), false);
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));
    assert.equal(calls.length, 0);

    // 4. Once route matches localEnv -> allowed!
    currentRoute = "/_t3_env_/ENV-LOCAL-MAC/remote-main-1";
    assert.equal(h.ctx.isConfirmedLocalMainSession(), true);
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await new Promise((r) => setImmediate(r));
    assert.equal(calls.length, 2, "confirmed local env route permits subagent RPCs");
  });

  it("P1-2: discards late response for A and auto-syncs B when same split pane DOM switches A -> B before layout sync runs", async () => {
    const deferreds = new Map();
    const calls = [];
    const h = createSubagentHarness({
      latestStats: { ok: true, threadId: "main-1", isRemote: false },
      callBackend: (method, ...args) => {
        calls.push({ method, args });
        return new Promise((resolve) => {
          const tid = method === "getThreadStats" ? args[0] : args[2].threadId;
          deferreds.set(`${method}:${tid}`, resolve);
        });
      },
    });
    const { mainCol, mainShell, subPane } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-1",
      childThreadId: "thread:delegated-task:sub-A",
    });

    // 1. Open A -> starts delayed RPCs
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await Promise.resolve();
    assert.ok(deferreds.has("getThreadStats:thread:delegated-task:sub-A"));

    // 2. Same split pane DOM switches to B BEFORE scheduleLayoutSync / syncSubagentPane runs!
    subPane.setAttribute("data-thread-id", "thread:delegated-task:sub-B");

    // 3. Stale A resolves late with 999.9 tok/s and A's plan -> MUST be discarded & trigger sync for B!
    deferreds.get("getThreadStats:thread:delegated-task:sub-A")({
      ok: true,
      threadId: "thread:delegated-task:sub-A",
      isRunning: true,
      speed: { prevDecodeTps: 999.9, lastDecodeTps: 999.9 },
      cache: { prevTurnRate: 0.12 },
      tokens: { mainTotal: 888000 },
      cost: { sessionUsd: 8.88 },
    });
    deferreds.get("getGitGraph:thread:delegated-task:sub-A")({
      threadId: "thread:delegated-task:sub-A",
      steps: [{ text: "Stale A secret step", status: "in_progress" }],
    });
    await new Promise((r) => setImmediate(r));

    assert.notEqual(h.els.subSpeedEl.textContent, "999.9 tok/s", "A's 999.9 tok/s must NEVER render on B");
    assert.equal(h.els.subPlanDock.hidden, true, "A's plan capsule must NEVER render on B");
    assert.ok(!h.els.subPlanBoard.innerHTML.includes("Stale A secret step"));
    assert.ok(deferreds.has("getThreadStats:thread:delegated-task:sub-B"), "must immediately trigger sync/fetch for B");

    // 4. Now B resolves -> B's own data renders cleanly
    deferreds.get("getThreadStats:thread:delegated-task:sub-B")({
      ok: true,
      threadId: "thread:delegated-task:sub-B",
      isRunning: false,
      speed: { prevDecodeTps: 65.4, lastDecodeTps: 50.0 },
      cache: { prevTurnRate: 0.93 },
      tokens: { mainTotal: 6400 },
      cost: { sessionUsd: 0.02 },
    });
    deferreds.get("getGitGraph:thread:delegated-task:sub-B")({
      threadId: "thread:delegated-task:sub-B",
      steps: [{ text: "Real B step", status: "completed" }],
    });
    await new Promise((r) => setImmediate(r));

    assert.equal(h.els.subSpeedEl.textContent, "65.4 tok/s");
    assert.equal(h.els.subCacheEl.textContent, "93%");
    assert.equal(h.els.subPlanHandle.hidden, false);
    assert.ok(h.els.subPlanHandle.innerHTML.includes("1/1"));
  });

  it("P1-3: hot-reload cleanup prevents stale in-flight refreshStats from overwriting new instance runtime or broadcasting", async () => {
    // Verify static cleanup contract in renderer-ui.js
    const cleanupSlice = sourceBetween("  window.__t3HudCleanup = () => {", "  // Boot: load language config");
    assert.match(cleanupSlice, /disposed = true;/);
    assert.match(cleanupSlice, /statsRequestSeq \+= 1;/);
    assert.match(cleanupSlice, /window\.__t3HudActiveInstanceId === hudInstanceId/);

    const dispatched = [];
    const sharedWindow = {
      innerWidth: 1280,
      __t3HudActiveInstanceId: null,
      __t3HudLastTaskRuntime: undefined,
      dispatchEvent(ev) {
        dispatched.push({ type: ev.type, detail: JSON.parse(JSON.stringify(ev.detail)) });
      },
    };

    const isCurrentCode = sourceBetween("  function isCurrentStatsSnapshot(", "  function isHiddenStreamNode(");
    const renderTopbarCode = sourceBetween('  let lastTopbarSig = "";', "  function graphLaneCount(");
    const refreshStatsCode = sourceBetween("  let statsInFlight = false;", "  function installHudSelectionObservers(");

    function makeRendererInstance(callBackendFn) {
      const makeEl = () => ({
        className: "",
        textContent: "",
        innerHTML: "",
        title: "",
        style: {},
        attrs: {},
        setAttribute(k, v) { this.attrs[k] = v; },
        classList: { contains: () => false, add() {}, remove() {} },
      });
      const ctx = vm.createContext({
        window: sharedWindow,
        document: { hidden: false, querySelector: () => null, activeElement: null },
        CustomEvent,
        Promise,
        RING_CIRC: 32.67,
        hudLang: "zh",
        currentPathHint: "/_t3_env_/env-local-1/thread-1",
        latestStats: null,
        lastRemotePayload: null,
        liveStreamTps: null,
        lastIdleMessageId: "",
        lastIdleTextLen: 0,
        currentPopoverMode: null,
        currentPopoverProvider: null,
        drawerOpen: false,
        latestGraph: null,
        lastLoadedGraphThreadId: null,
        gitListEl: { childElementCount: 0 },
        branchDiffBarEl: null,
        pendingFastRefresh: false,
        turnSpeedState: { route: "/_t3_env_/env-local-1/thread-1", active: false, baselineMessageId: "", baselineCaptured: false, baselineProvider: "" },
        sessionSpeedState: {},
        streamSampler: { samples: [], messageId: "", liveTps: null, provider: "" },
        dotEl: makeEl(),
        speedEl: makeEl(),
        speedLabelEl: makeEl(),
        cacheEl: makeEl(),
        cacheLblEl: makeEl(),
        tokensEl: makeEl(),
        costEl: makeEl(),
        contextControl: makeEl(),
        ringArcEl: makeEl(),
        branchBtnText: makeEl(),
        dirtyBadge: makeEl(),
        popover: makeEl(),
        t: (k) => k,
        formatUsd: (v) => `$${Number(v || 0).toFixed(2)}`,
        formatCompactTokens: (v) => `${v}`,
        cacheColor: () => "var(--hud-fg)",
        contextColor: () => "var(--hud-fg)",
        clearActiveStreamSamples: () => {},
        getAssistantStreamSnapshot: () => ({ messageId: "", text: "" }),
        resetLiveStreamSampler: () => {},
        resolveHudTurnSpeed: () => ({ kind: "idle", value: null, routeChanged: false, started: false }),
        resolveHudSessionSpeed: () => ({ kind: "unknown", value: null }),
        resolveHudCacheDisplay: () => ({ kind: "prevTurn", rate: 0.9 }),
        computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null, ctxPct: 20 }),
        renderQuotaRing: () => {},
        refreshExternalQuotas: () => {},
        refreshRemoteExternalQuotas: () => {},
        updateLayoutPosition: () => {},
        renderQuotaRingPopover: () => {},
        refreshHudStatsPopover: () => {},
        renderStatsPopover: () => {},
        onRouteMaybeChanged: () => false,
        readLiveT3State: () => ({ environmentId: "env-local-1", selectedProvider: "antigravity", selectedModel: "gemini-4-neon" }),
        getRouteHint: () => "/_t3_env_/env-local-1/thread-1",
        readFiberThreadProjection: () => null,
        buildLocalProjectionFallback: () => ({ ok: false }),
        callBackend: callBackendFn,
      });

      const bootCode = `
        let disposed = false;
        const hudInstanceId = "hud-" + Date.now() + "-" + Math.random().toString(36).slice(2, 8);
        window.__t3HudActiveInstanceId = hudInstanceId;
        const isActiveHudInstance = () =>
          !disposed && (!window.__t3HudActiveInstanceId || window.__t3HudActiveInstanceId === hudInstanceId);
        ${isCurrentCode}
        ${renderTopbarCode}
        ${refreshStatsCode}
        function cleanup() {
          disposed = true;
          statsRequestSeq += 1;
          if (window.__t3HudActiveInstanceId === hudInstanceId) window.__t3HudActiveInstanceId = null;
        }
        this.getInstanceId = () => hudInstanceId;
        this.cleanup = cleanup;
      `;
      vm.runInContext(bootCode, ctx);
      return ctx;
    }

    // 1. Mount old instance and kick off a delayed refreshStats()
    let resolveOldStats;
    const oldInst = makeRendererInstance(() => new Promise((r) => { resolveOldStats = r; }));
    const oldRefreshPromise = oldInst.refreshStats(false);
    await Promise.resolve();
    assert.equal(typeof resolveOldStats, "function");

    // 2. Simulate hot reload: cleanup old instance, mount new instance, broadcast completed runtime
    oldInst.cleanup();
    assert.equal(sharedWindow.__t3HudActiveInstanceId, null);

    const newInst = makeRendererInstance(async () => ({
      ok: true,
      threadId: "thread-1",
      environmentId: "env-local-1",
      provider: "antigravity",
      isRunning: false,
      taskRuntime: {
        isRunning: false,
        mainRunning: false,
        activeSubagentCount: 0,
        startedAtMs: 1_700_000_000_000,
        completedAtMs: 1_700_000_012_000,
        elapsedMs: 12_000,
      },
      tokens: { total: 5000 },
      speed: { prevDecodeTps: 88.0 },
      cache: { prevTurnRate: 0.9 },
      cost: { sessionUsd: 0.01, withSubagentsUsd: 0.01 },
    }));
    const newId = newInst.getInstanceId();
    assert.equal(sharedWindow.__t3HudActiveInstanceId, newId);

    await newInst.refreshStats(false);
    assert.equal(dispatched.length, 1);
    assert.equal(dispatched[0].detail.instanceId, newId);
    assert.equal(dispatched[0].detail.environmentId, "env-local-1");
    assert.equal(dispatched[0].detail.taskRuntime.isRunning, false);
    assert.equal(sharedWindow.__t3HudLastTaskRuntime.instanceId, newId);
    assert.equal(sharedWindow.__t3HudLastTaskRuntime.taskRuntime.isRunning, false);

    // 3. Now release old instance's stale in-flight isRunning:true response -> MUST be ignored!
    resolveOldStats({
      ok: true,
      threadId: "thread-1",
      environmentId: "env-local-1",
      provider: "antigravity",
      isRunning: true,
      taskRuntime: {
        isRunning: true,
        mainRunning: true,
        activeSubagentCount: 2,
        startedAtMs: 1_700_000_000_000,
        completedAtMs: null,
        elapsedMs: 99_000,
      },
      tokens: { total: 999999 },
      speed: { prevDecodeTps: 12.0 },
      cache: { prevTurnRate: 0.1 },
      cost: { sessionUsd: 9.99, withSubagentsUsd: 9.99 },
    });
    await oldRefreshPromise;

    assert.equal(dispatched.length, 1, "disposed old instance must emit zero events after cleanup");
    assert.equal(sharedWindow.__t3HudLastTaskRuntime.instanceId, newId, "window.__t3HudLastTaskRuntime must remain owned by new instance");
    assert.equal(sharedWindow.__t3HudLastTaskRuntime.taskRuntime.isRunning, false);
    assert.equal(sharedWindow.__t3HudLastTaskRuntime.taskRuntime.elapsedMs, 12_000);
  });

  it("P2-1: buildProjectionPayload emits subagent runtime & human taskStartedAtMs", () => {
    const toEpochMsCode = sourceBetween("  function toEpochMs(", "  function extractLastThreadIdFromHint(");
    const buildPayloadCode = sourceBetween("  function buildProjectionPayload(", "  function readFiberThreadProjection(");
    const buildProjectionPayload = vm.runInNewContext(`${toEpochMsCode}\n${buildPayloadCode}\nbuildProjectionPayload`, {});

    const T_HUMAN = Date.parse("2026-12-08T10:00:00.000Z");
    const T_HUMAN_FOLLOW = Date.parse("2026-12-08T10:00:03.000Z");
    const T_TURN_START = Date.parse("2026-12-08T10:00:04.000Z");
    const T_TURN_END = Date.parse("2026-12-08T10:00:14.000Z");
    const T_SUB_START = Date.parse("2026-12-08T10:00:08.000Z");
    const T_WAKE = Date.parse("2026-12-08T10:00:15.000Z");

    const fiberProjection = {
      thread: {
        id: "remote-thread-p21",
        title: "Remote P2-1",
        modelSelection: { provider: "codex", model: "gpt-6.2-sol" },
      },
      runs: [{ id: "run-human", driver: "codex", status: "completed", startedAt: T_TURN_START, completedAt: T_TURN_END }],
      providerSessions: [{ id: "sess-1", driver: "codex", status: "idle", updatedAt: T_TURN_END }],
      providerTurns: [
        {
          id: "turn-1",
          driver: "codex",
          status: "completed",
          startedAt: T_TURN_START,
          completedAt: T_TURN_END,
          turnTokenUsage: { inputTokens: 2000, cachedInputTokens: 1500, outputTokens: 400 },
        },
      ],
      subagents: [
        { status: "completed", startedAt: T_HUMAN + 1000, completedAt: T_TURN_START + 2000 },
        { status: "running", startedAt: T_SUB_START, completedAt: null },
      ],
      messages: [
        // Real human prompt whose text happens to start with "Delegated task " but createdBy === "user" -> MUST be kept!
        { role: "user", createdBy: "user", runId: "run-human", createdAt: T_HUMAN, text: "Delegated task audit please" },
        // Second message in same runId -> earliest timestamp in run-human (T_HUMAN) wins!
        { role: "user", createdBy: "user", runId: "run-human", createdAt: T_HUMAN_FOLLOW, text: "Also check edge cases" },
        // Internal agent wakeup -> excluded!
        { role: "user", createdBy: "agent", runId: "run-wake-1", createdAt: T_WAKE, text: "Internal wake" },
        // Delegated completion message -> excluded!
        { role: "user", delegatedCompletion: { childThreadId: "sub-1" }, runId: "run-wake-2", createdAt: T_WAKE + 1000, text: "Child done" },
        // Legacy internal wakeup without createdBy starting with "Delegated task " -> excluded!
        { role: "user", runId: "run-wake-3", createdAt: T_WAKE + 2000, text: "Delegated task sub-1 finished" },
      ],
    };

    const payload = buildProjectionPayload(fiberProjection, "env-remote-vps", null);
    assert.equal(payload.isRunning, false);
    assert.equal(payload.activeSubagentCount, 1);
    assert.equal(payload.subagents.length, 2);
    assert.equal(payload.taskStartedAtMs, T_HUMAN);
  });

  it("P2-2: main bar and subagent bar prioritize prevDecodeTps and prevTurnRate over current-turn values", () => {
    // 1. resolveHudCacheDisplay prioritizes prevTurnRate over turnRate, rejects invalid prevTurnRate, falls back when null
    const h = createSubagentHarness();
    assert.deepEqual(
      JSON.parse(JSON.stringify(h.ctx.resolveHudCacheDisplay({ ok: true, isRunning: false, cache: { prevTurnRate: 0.94, turnRate: 0.42, sessionRate: 0.77 } }))),
      { kind: "prevTurn", rate: 0.94 }
    );
    assert.deepEqual(
      JSON.parse(JSON.stringify(h.ctx.resolveHudCacheDisplay({ ok: true, isRunning: false, cache: { prevTurnRate: 1.5, turnRate: 0.42, sessionRate: 0.77 } }))),
      { kind: "unknown", rate: null }
    );
    assert.deepEqual(
      JSON.parse(JSON.stringify(h.ctx.resolveHudCacheDisplay({ ok: true, isRunning: false, cache: { prevTurnRate: null, turnRate: 0.42, sessionRate: 0.77 } }))),
      { kind: "turn", rate: 0.42 }
    );

    // 2. Subagent bar prioritizes prevDecodeTps & prevTurnRate
    h.ctx.renderSubagentBar({
      ok: true,
      isRunning: false,
      speed: { prevDecodeTps: 88.5, lastDecodeTps: 142.3, tokPerSec: 60.0 },
      cache: { prevTurnRate: 0.91, turnRate: 0.35, sessionRate: 0.5 },
      tokens: { mainTotal: 10000 },
      cost: { sessionUsd: 0.05 },
    });
    assert.equal(h.els.subSpeedEl.textContent, "88.5 tok/s");
    assert.equal(h.els.subCacheEl.textContent, "91%");

    // 3. Main topbar (renderTopbarStats) prioritizes prevDecodeTps & prevTurnRate
    const cacheCode = sourceBetween("  function isValidHudCacheRate(", "  function refreshHudStatsPopover(");
    const renderTopbarCode = sourceBetween('  let lastTopbarSig = "";', "  function graphLaneCount(");
    const makeEl = () => ({
      className: "",
      textContent: "",
      innerHTML: "",
      title: "",
      style: {},
      attrs: {},
      setAttribute(k, v) { this.attrs[k] = v; },
      classList: { contains: () => false },
    });
    const speedEl = makeEl();
    const cacheEl = makeEl();
    const topCtx = vm.createContext({
      window: { innerWidth: 1280, dispatchEvent() {} },
      document: { querySelector: () => null, activeElement: null },
      CustomEvent,
      RING_CIRC: 32.67,
      hudLang: "zh",
      currentPathHint: "/local/thread-p22",
      latestStats: null,
      liveStreamTps: null,
      lastIdleMessageId: "",
      lastIdleTextLen: 0,
      currentPopoverMode: null,
      currentPopoverProvider: null,
      turnSpeedState: { route: "/local/thread-p22", active: false, baselineMessageId: "", baselineCaptured: false, baselineProvider: "" },
      sessionSpeedState: {},
      streamSampler: { samples: [], messageId: "", liveTps: null, provider: "" },
      dotEl: makeEl(),
      speedEl,
      speedLabelEl: makeEl(),
      cacheEl,
      cacheLblEl: makeEl(),
      tokensEl: makeEl(),
      costEl: makeEl(),
      contextControl: makeEl(),
      ringArcEl: makeEl(),
      branchBtnText: makeEl(),
      dirtyBadge: makeEl(),
      popover: makeEl(),
      t: (k) => k,
      formatUsd: (v) => `$${Number(v || 0).toFixed(2)}`,
      formatCompactTokens: (v) => `${v}`,
      cacheColor: () => "var(--hud-fg)",
      contextColor: () => "var(--hud-fg)",
      clearActiveStreamSamples: () => {},
      getAssistantStreamSnapshot: () => ({ messageId: "", text: "" }),
      resetLiveStreamSampler: () => {},
      resolveHudTurnSpeed: () => ({ kind: "idle", value: null, routeChanged: false, started: false }),
      resolveHudSessionSpeed: () => ({ kind: "unknown", value: null }),
      computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null, ctxPct: 30 }),
      renderQuotaRing: () => {},
      refreshExternalQuotas: () => {},
      refreshRemoteExternalQuotas: () => {},
      updateLayoutPosition: () => {},
      renderQuotaRingPopover: () => {},
      refreshHudStatsPopover: () => {},
      renderStatsPopover: () => {},
    });
    vm.runInContext(`${cacheCode}\n${renderTopbarCode}`, topCtx);
    topCtx.renderTopbarStats({
      ok: true,
      threadId: "thread-p22",
      provider: "codex",
      isRunning: false,
      speed: { prevDecodeTps: 73.2, lastDecodeTps: 199.9, tokPerSec: 50.0 },
      cache: { prevTurnRate: 0.89, turnRate: 0.25, sessionRate: 0.5 },
      tokens: { total: 4000 },
      cost: { sessionUsd: 0.02, withSubagentsUsd: 0.02 },
    });
    assert.equal(speedEl.textContent, "73.2 tok/s");
    assert.equal(cacheEl.textContent, "89%");
  });

  it("P1-3: releases subPaneInFlight when RPC resolves while document.hidden=true and resumes polling on visibilitychange + syncSubagentPane", async () => {
    const calls = [];
    const deferreds = [];
    let layoutSyncCalls = 0;
    const h = createSubagentHarness({
      latestStats: { ok: true, threadId: "main-vis-1", isRemote: false },
      callBackend: (method, ...args) => {
        calls.push({ method, args });
        return new Promise((resolve) => {
          deferreds.push({ method, args, resolve });
        });
      },
    });
    h.ctx.invalidateAgyManualProbe = () => {};
    h.ctx.scheduleLayoutSync = () => { layoutSyncCalls += 1; };
    const visCode = sourceBetween("  function onHudVisibilityChange() {", "  let layoutSyncTimer = null;");
    vm.runInContext(visCode, h.ctx);

    const readSubState = () => vm.runInContext("({ subPaneInFlight, subPanePollTimer, subPaneThreadId })", h.ctx);
    const { mainCol, mainShell } = buildSplitPaneDom(h.body, {
      mainThreadId: "main-vis-1",
      childThreadId: "thread:delegated-task:sub-vis-1",
    });

    // 1. Kick off initial subagent fetch while visible -> subPaneInFlight is true
    h.ctx.syncSubagentPane(mainShell, mainCol);
    await Promise.resolve();
    assert.equal(calls.length, 2);
    assert.equal(readSubState().subPaneInFlight, true);

    // 2. Window becomes hidden before response arrives; response resolves while hidden
    h.doc.hidden = true;
    h.doc.dispatchMock("visibilitychange");
    for (const d of deferreds.splice(0)) {
      if (d.method === "getThreadStats") {
        d.resolve({
          ok: true,
          threadId: "thread:delegated-task:sub-vis-1",
          isRunning: true,
          speed: { prevDecodeTps: 61.0 },
          cache: { prevTurnRate: 0.85 },
          tokens: { mainTotal: 4200 },
          cost: { sessionUsd: 0.02 },
        });
      } else {
        d.resolve({ threadId: "thread:delegated-task:sub-vis-1", steps: [] });
      }
    }
    await new Promise((r) => setImmediate(r));

    // Must release subPaneInFlight via finally and schedule no poll while hidden
    assert.equal(readSubState().subPaneInFlight, false, "subPaneInFlight must be released when response returns while hidden");
    assert.equal(h.timers.size, 0, "must not schedule poll timer while document.hidden is true");

    // 3. Return to foreground -> visibilitychange + syncSubagentPane reschedule polling
    h.doc.hidden = false;
    h.doc.dispatchMock("visibilitychange");
    assert.ok(layoutSyncCalls >= 1, "visibilitychange must schedule layout sync on foreground return");
    assert.equal(h.timers.size, 1, "visibilitychange must immediately reschedule subagent poll timer");

    h.ctx.syncSubagentPane(mainShell, mainCol);
    assert.equal(readSubState().subPaneInFlight, false);
    assert.equal(h.timers.size, 1);

    // 4. Fire rescheduled poll timer -> issues fresh RPCs and updates UI
    const pollEntry = [...h.timers.values()][0];
    h.timers.clear();
    pollEntry.fn();
    await Promise.resolve();
    assert.equal(calls.length, 4, "resumed poll must issue new getThreadStats + board:get RPCs");
    for (const d of deferreds.splice(0)) {
      if (d.method === "getThreadStats") {
        d.resolve({
          ok: true,
          threadId: "thread:delegated-task:sub-vis-1",
          isRunning: false,
          speed: { prevDecodeTps: 94.6 },
          cache: { prevTurnRate: 0.92 },
          tokens: { mainTotal: 9100 },
          cost: { sessionUsd: 0.05 },
        });
      } else {
        d.resolve({ threadId: "thread:delegated-task:sub-vis-1", steps: [] });
      }
    }
    await new Promise((r) => setImmediate(r));
    assert.equal(h.els.subSpeedEl.textContent, "94.6 tok/s");
    assert.equal(readSubState().subPaneInFlight, false);
    assert.equal(h.timers.size, 1);
  });

  it("P1-4a: rejects generic [data-split-pane] ordinary chat split pane not in descendantChildThreadIds with 0 local RPCs", async () => {
    const calls = [];
    const h = createSubagentHarness({
      latestStats: {
        ok: true,
        threadId: "main-split-1",
        isRemote: false,
        descendantChildThreadIds: ["descendant-real-1"],
      },
      callBackend: async (method, ...args) => {
        calls.push({ method, args });
        return { ok: true, threadId: args[0] };
      },
    });

    const layoutRoot = makeMockEl({ id: "app-split-layout" });
    h.body.appendChild(layoutRoot);

    const mainCol = makeMockEl({ attrs: { "data-chat-column": "true", "data-thread-id": "main-split-1" } });
    const mainShell = makeMockEl({
      attrs: { "data-slot": "composer-shell" },
      rect: { left: 100, top: 680, right: 620, bottom: 780, width: 520, height: 100 },
    });
    mainShell.appendChild(makeMockEl({ tagName: "TEXTAREA" }));
    mainCol.appendChild(mainShell);
    layoutRoot.appendChild(mainCol);

    // Ordinary sibling chat split pane using generic data-split-pane + plain data-thread-id
    const otherChatPane = makeMockEl({
      id: "ordinary-chat-split-pane",
      attrs: { "data-split-pane": "true", "data-thread-id": "thread-other-chat" },
    });
    const otherChatShell = makeMockEl({
      attrs: { "data-slot": "composer-shell" },
      rect: { left: 660, top: 680, right: 1200, bottom: 780, width: 540, height: 100 },
    });
    otherChatShell.appendChild(makeMockEl({ tagName: "TEXTAREA" }));
    otherChatPane.appendChild(otherChatShell);
    layoutRoot.appendChild(otherChatPane);

    assert.equal(h.ctx.resolveSubagentThreadId(otherChatShell, "main-split-1", mainCol), null);
    assert.equal(h.ctx.findSubagentComposerShell(mainShell, mainCol, "main-split-1"), null);
    assert.equal(h.ctx.syncSubagentPane(mainShell, mainCol), null);
    await new Promise((r) => setImmediate(r));
    assert.equal(calls.length, 0, "ordinary [data-split-pane] chat must trigger 0 local RPCs");
    assert.equal(h.els.subBar.classList.contains("is-hidden"), true);

    // Even before descendantChildThreadIds loads, generic [data-split-pane] alone must not qualify as explicit subagent pane
    h.ctx.latestStats = { ok: true, threadId: "main-split-1", isRemote: false };
    assert.equal(h.ctx.syncSubagentPane(mainShell, mainCol), null);
    await new Promise((r) => setImmediate(r));
    assert.equal(calls.length, 0, "generic [data-split-pane] without subagent marker must still trigger 0 local RPCs");
  });

  it("P1-6: buildProjectionPayload forwards taskRunId and subagents[].runId to distinguish stale run_1 subagents", () => {
    const toEpochMsCode = sourceBetween("  function toEpochMs(", "  function extractLastThreadIdFromHint(");
    const buildPayloadCode = sourceBetween("  function buildProjectionPayload(", "  function readFiberThreadProjection(");
    const buildProjectionPayload = vm.runInNewContext(`${toEpochMsCode}\n${buildPayloadCode}\nbuildProjectionPayload`, {});

    const T_RUN1_USER = Date.parse("2026-12-08T10:00:00.000Z");
    const T_RUN1_SUB = Date.parse("2026-12-08T10:00:02.000Z");
    const T_RUN2_USER = Date.parse("2026-12-08T10:01:00.000Z");
    const T_RUN2_TURN_START = Date.parse("2026-12-08T10:01:00.500Z");
    const T_RUN2_TURN_END = Date.parse("2026-12-08T10:01:05.000Z");

    const fiberProjection = {
      thread: {
        id: "remote-thread-p16",
        title: "Remote P1-6",
        modelSelection: { provider: "codex", model: "gpt-6.2-sol" },
      },
      runs: [
        { id: "run_1", driver: "codex", status: "completed", startedAt: T_RUN1_USER, completedAt: T_RUN1_USER + 10000 },
        { id: "run_2", driver: "codex", status: "completed", startedAt: T_RUN2_TURN_START, completedAt: T_RUN2_TURN_END },
      ],
      providerSessions: [{ id: "sess-1", driver: "codex", status: "idle", updatedAt: T_RUN2_TURN_END }],
      providerTurns: [
        {
          id: "turn-run2",
          driver: "codex",
          status: "completed",
          startedAt: T_RUN2_TURN_START,
          completedAt: T_RUN2_TURN_END,
          turnTokenUsage: { inputTokens: 1200, cachedInputTokens: 600, outputTokens: 250 },
        },
      ],
      subagents: [
        { runId: "run_1", status: "running", startedAt: T_RUN1_SUB, completedAt: null },
      ],
      messages: [
        { role: "user", createdBy: "user", runId: "run_1", createdAt: T_RUN1_USER, text: "First prompt" },
        { role: "user", createdBy: "user", runId: "run_2", createdAt: T_RUN2_USER, text: "Second prompt" },
      ],
    };

    const payload = buildProjectionPayload(fiberProjection, "env-remote-vps", null);
    assert.equal(payload.taskRunId, "run_2");
    assert.equal(payload.subagents.length, 1);
    assert.equal(payload.subagents[0].runId, "run_1");
    assert.equal(payload.taskStartedAtMs, T_RUN2_USER);
  });
});

it("0.1.16 blocks a native alias mismatch even while the previous local stats are cached", () => {
  const h = createSubagentHarness({
    latestStats: { ok: true, threadId: "main-thread-1", isRemote: false },
    getRouteHint: () => "/local/main-thread-1",
    readLiveT3State: () => ({ environmentId: "env-local-1" }),
  });
  assert.equal(h.ctx.isConfirmedLocalMainSession(), false);
});

it("0.1.16 side-chat pane requires a verified child of the current main thread", () => {
  const h = createSubagentHarness({latestStats:{ok:true,threadId:"main",descendantChildThreadIds:["agent"]}});
  const main = makeMockEl(), shell = makeMockEl();
  let sideId = "agent";
  const side = {getAttribute: name => name === "data-side-chat-pane" ? sideId : null};
  shell.closest = selector => selector === '[data-side-chat-pane][data-testid="side-thread-pane"]' ? side : null;
  assert.equal(h.ctx.resolveSubagentThreadId(shell, "main", main),"agent");
  sideId = "thread:delegated-task:unrelated";
  assert.equal(h.ctx.resolveSubagentThreadId(shell, "main", main),null);
  sideId = "ordinary";
  assert.equal(h.ctx.resolveSubagentThreadId(shell, "main", main),null);
  sideId = "agent";
  assert.equal(h.ctx.resolveSubagentThreadId(shell, "other", main),null);
});

function remoteSidePane(descendants = []) {
  const env = "env-remote-vps", main = "main-thread-1", child = "verified-child";
  const h = createSubagentHarness({
    latestStats: { ok: true, isRemote: true, threadId: main, environmentId: env, descendantChildThreadIds: descendants },
    getRouteHint: () => "/_t3_env_/" + env + "/" + main,
    readLiveT3State: () => ({ environmentId: env }),
  });
  vm.runInContext(sourceBetween("  function toEpochMs(", "  // src/renderer/backend-rpc.ts"), h.ctx);
  const dom = buildSplitPaneDom(h.body, { childThreadId: child });
  dom.subPane.setAttribute("data-side-chat-pane", child);
  dom.subPane.setAttribute("data-testid", "side-thread-pane");
  const closest = dom.subShell.closest.bind(dom.subShell);
  dom.subShell.closest = sel => sel === '[data-side-chat-pane][data-testid="side-thread-pane"]' ? dom.subPane : closest(sel);
  const projection = {
    thread: { id: child, parentThreadId: main, environmentId: env, modelSelection: { provider: "codex", model: "gpt-6" } },
    providerTurns: [{ id: "turn", driver: "codex", status: "completed",
      startedAt: "2026-12-13T00:00:00Z", completedAt: "2026-12-13T00:00:05Z",
      turnTokenUsage: { inputTokens: 10000, outputTokens: 500, cachedInputTokens: 8000 } }],
    plans: [{ threadId: main, kind: "todo_list", steps: ["main secret"] },
      { threadId: child, kind: "todo_list", status: "superseded", steps: ["old secret"] }],
  };
  const sync = () => h.ctx.syncSubagentPane(dom.mainShell, dom.mainCol);
  return { h, dom, projection, sync, env, main, child };
}

it("Connect split pane uses only committed child Fiber data and prices locally on failure", async () => {
  const { h, dom, projection, sync, env, child } = remoteSidePane();
  projection.plans.push({ threadId: child, kind: "proposed_plan", markdown: "own plan" });
  const committed = { memoizedState: { memoizedState: { environmentId: env, projection } } };
  const root = { stateNode: { current: null } };
  const current = { stateNode: dom.subPane, child: committed, return: root };
  root.stateNode.current = root;
  dom.subPane.__reactFiber$fixture = { stateNode: dom.subPane, alternate: current,
    return: { stateNode: root.stateNode, alternate: root }, memoizedProps: { threadId: child, parentThreadId: "wrong" } };
  assert.equal(sync(), dom.subShell);
  await new Promise(setImmediate);
  assert.deepEqual(h.backendCalls.map(c => c.method), ["priceRemoteProjection"]);
  assert.equal(h.backendCalls[0].args[0].threadId, child);
  assert.equal(h.backendCalls[0].args[0].environmentId, env);
  assert.equal(h.els.subTokensEl.textContent, "10.5k tok");
  assert.notEqual(h.els.subCostEl.textContent, "$0.00");
  assert.equal(h.els.subCacheEl.textContent, "80%");
  assert.equal(h.els.subPlanDock.hidden, false);
  h.ctx.setSubagentPlanOpen(true);
  assert.match(h.els.subPlanBoard.innerHTML, /own plan/);
  assert.doesNotMatch(h.els.subPlanBoard.innerHTML, /secret/);
  committed.memoizedState.memoizedState.environmentId = "other";
  assert.equal(sync(), null);
  assert.equal(h.timers.size, 0);
  assert.equal(h.els.subBar.classList.contains("is-hidden"), true);
  assert.equal(h.backendCalls.length, 1);
});

it("Connect split pane requires parent proof or descendants and isolates the child's completed plan updates", async () => {
  const { h, dom, projection, sync, env, main, child } = remoteSidePane();
  const calls = [];
  const tool = { type: "mcp_tool_call", threadId: child, status: "completed", toolName: "mcp__t3_hub__plan_update",
    input: { steps: [{ text: "child step", status: "in_progress" }] } };
  const secret = { steps: ["secret"] };
  projection.turnItems = [tool, { ...tool, input: secret, threadId: main },
    { ...tool, input: secret, status: "running" }, { ...tool, input: { ...secret, threadId: main } },
    { ...tool, input: secret, output: { isError: true } }, { threadId: main, item: { ...tool, input: secret } }];
  h.ctx.window.__t3HudRemoteRpc = async (id, tag, input, timeout) => {
    calls.push([id, tag, input.threadId, timeout]);
    return { ok: true, value: projection };
  };
  assert.equal(sync(), null);
  dom.subPane.__reactProps$fixture = { threadId: "different", parentThreadId: main };
  assert.equal(sync(), null);
  dom.subPane.__reactProps$fixture = { threadId: child, parentThreadId: main };
  assert.equal(sync(), dom.subShell);
  await new Promise(setImmediate);
  assert.deepEqual(calls, [[env, "orchestration.getThreadProjection", child, 4500]]);
  assert.deepEqual(h.backendCalls.map(c => c.method), ["priceRemoteProjection"]);
  h.ctx.setSubagentPlanOpen(true);
  assert.match(h.els.subPlanBoard.innerHTML, /child step/);
  assert.doesNotMatch(h.els.subPlanBoard.innerHTML, /secret/);
  dom.subPane.setAttribute("data-parent-thread-id", "other");
  assert.equal(sync(), null);
  assert.equal(h.els.subPlanDock.hidden, true);
  assert.equal(h.timers.size, 0);
});

it("Connect side pane drops foreign and late projections without local stats or board calls", async () => {
  for (const mode of ["thread", "env", "switched"]) {
    const { h, projection, sync, dom } = remoteSidePane(["verified-child"]);
    let release;
    h.ctx.window.__t3HudRemoteRpc = () => new Promise(resolve => { release = resolve; });
    assert.equal(sync(), dom.subShell);
    if (mode === "thread") projection.thread.id = "foreign";
    if (mode === "env") projection.thread.environmentId = "foreign";
    if (mode === "switched") h.ctx.getRouteHint = () => "/_t3_env_/other/main-thread-1";
    release({ ok: true, value: projection });
    await new Promise(setImmediate);
    assert.equal(h.backendCalls.length, 0, mode);
    assert.equal(h.els.subPlanDock.hidden, true, mode);
    if (mode === "switched") assert.equal(h.els.subBar.classList.contains("is-hidden"), true);
  }
});

it("Connect reads a missing child plan by RPC without replacing usable Fiber telemetry", async () => {
  const { h, dom, projection, sync, env, child } = remoteSidePane(["verified-child"]);
  dom.subPane.__reactFiber$fixture = { stateNode: dom.subPane,
    memoizedState: { memoizedState: { projection, environmentId: env } } };
  const calls = [];
  h.ctx.window.__t3HudRemoteRpc = async (_id, method) => {
    calls.push(method);
    return { ok: true, value: { thread: projection.thread, providerTurns: [],
      plans: [{ threadId: child, kind: "todo_list", steps: ["own task"] }] } };
  };
  h.ctx.callBackend = async (method, payload) => {
    calls.push(method, payload.threadId, payload.turns.length);
    return { ok: true, environmentId: env, threadId: child, taskRuntime: { isRunning: true },
      tokens: { mainTotal: 10500 }, cost: { sessionUsd: 0.123 }, speed: { lastDecodeTps: 100 } };
  };
  sync();
  await new Promise(setImmediate);
  assert.deepEqual(calls, ["orchestration.getThreadProjection", "priceRemoteProjection", child, 1]);
  assert.equal(h.els.subSpeedEl.textContent, "100.0 tok/s");
  assert.equal(h.els.subTokensEl.textContent, "10.5k tok");
  assert.equal(h.els.subCostEl.textContent, "$0.123");
  assert.match(h.els.subDotEl.className, /running/);
  assert.equal([...h.timers.values()][0].delay, 1500);
  h.ctx.setSubagentPlanOpen(true);
  assert.match(h.els.subPlanBoard.innerHTML, /own task/);
});
