"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const source = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");

function sourceBetween(start, end) {
  const first = source.indexOf(start);
  const last = source.indexOf(end, first);
  assert.ok(first >= 0 && last > first, `Expected source between ${start} and ${end}`);
  return source.slice(first, last);
}

function createPopover({ lang = "en", stats = null, version, height = 800 } = {}) {
  const classes = new Set();
  const listeners = new Map();
  const events = [];
  const controls = {
    '[data-t3-hud-update="check"]': { setAttribute() {} },
    '[data-t3-hud-update="apply"]': { setAttribute() {} },
    "[data-t3-hud-update-status]": {},
    "[data-t3-hud-update-release]": {},
  };
  const popover = {
    style: {},
    innerHTML: "",
    classList: { add: classes.add.bind(classes), contains: classes.has.bind(classes), remove: classes.delete.bind(classes) },
    querySelector(selector) {
      return this.innerHTML.includes(selector.slice(1, -1)) ? controls[selector] : null;
    },
    addEventListener(type, listener) { listeners.set(type, listener); },
  };
  const fixture = vm.createContext({
    hudLang: lang,
    latestStats: stats,
    liveStreamTps: null,
    currentPopoverMode: "stats",
    hudUpdateState: {},
    popoverHideTimer: null,
    popover,
    document: { activeElement: null },
    window: {
      __t3HudReleaseVersion: version,
      innerWidth: 640,
      innerHeight: height,
      dispatchEvent(event) {
        events.push({ type: event.type, detail: { ...event.detail }, visible: classes.has("visible") });
      },
    },
    CustomEvent,
    clearTimeout,
    langSwitchLabel: () => "EN",
    computeQuotaAndContext: () => ({ currentWindows: [], otherWindows: [] }),
    formatUsd: () => "$0.00",
    formatCompactTokens: () => "0",
    cacheColor: () => "var(--hud-fg)",
    contextColor: () => "var(--hud-fg)",
    isValidHudCacheRate: () => false,
    resolveHudCacheDisplay: () => ({}),
  });
  vm.runInContext(
    sourceBetween("  function escapeHtml(", "  // Bilingual i18n") +
    sourceBetween("  const I18N = {", "  let hudLang = null;") +
    sourceBetween("  function t(key)", "  function detectLangFromDom(") +
    sourceBetween("  function resolveModelAvgSpeed(", "  function renderQuotaRingCardHtml(") +
    sourceBetween("  function showPopoverAbove(", '  root.querySelectorAll("[data-hud-hover]")') +
    sourceBetween('  popover.addEventListener("click", (event) => {', '  statsTrigger.addEventListener("click",'),
    fixture,
  );
  return { fixture, popover, controls, listeners, events };
}

for (const [lang, versionLabel, label, title, updateLabel] of [
  ["zh", "HUD 版本", "设置", "打开 T3 Hub 设置", "检查更新"],
  ["en", "HUD version", "Settings", "Open T3 Hub Settings", "Check for updates"],
]) {
  for (const hasStats of [false, true]) {
    for (const version of [undefined, "", "1.2.2"]) {
      test(`${lang} stats=${hasStats} version=${JSON.stringify(version)} renders settings beside the HUD version`, () => {
        const stats = hasStats ? { ok: true, turnCount: 1, cost: {}, tokens: {}, speed: {}, cache: {} } : null;
        const { fixture, popover, controls } = createPopover({ lang, version, stats });
        fixture.renderStatsPopover();

        const row = popover.innerHTML.match(/<div data-t3-hud-version>\s*<div class="t3-pop-sec-hdr">([\s\S]*?)<\/div>/)?.[1];
        assert.ok(row);
        const [versionGroup, updateGroup] = row.split('<span class="t3-hud-version-actions">');
        assert.ok(versionGroup.includes('<span class="t3-hud-version-label">'));
        const labelIndex = versionGroup.indexOf(`<span>${versionLabel}</span>`);
        assert.ok(labelIndex >= 0 && labelIndex < versionGroup.indexOf('data-t3-hud-settings="open"'));
        assert.ok(versionGroup.includes(`data-t3-hud-settings="open" title="${title}"`));
        assert.ok(versionGroup.includes('<svg width="12" height="12"'));
        assert.ok(versionGroup.includes(`<span>${label}</span></button>`));
        assert.equal(updateGroup.includes("<span>v1.2.2</span>"), Boolean(version));
        assert.doesNotMatch(updateGroup, /v(?:undefined|null)<\/span>/);
        assert.equal(updateGroup.includes(`data-t3-hud-update="check">${updateLabel}</button>`), Boolean(version));
        if (version) assert.equal(controls['[data-t3-hud-update="apply"]'].hidden, true);
      });
    }
  }
}

test("a delegated settings click closes the stats popover before dispatching one settings event", () => {
  const { popover, listeners, events } = createPopover();
  popover.classList.add("visible");
  const selector = '[data-t3-hud-settings="open"]';
  let stopped = 0;
  const click = {
    target: { closest: (query) => query === selector ? {} : null },
    stopPropagation() { stopped++; },
  };
  listeners.get("click")(click);
  listeners.get("click")(click);
  assert.equal(stopped, 1);
  assert.equal(popover.classList.contains("visible"), false);
  assert.deepEqual(events, [
    { type: "t3-hud-popover-change", detail: { visible: false }, visible: false },
    { type: "t3-hub-open-settings", detail: { tab: "general", toggle: true }, visible: false },
  ]);
});

test("popover keeps a positive scroll area within the viewport at extreme anchor positions", () => {
  for (const { height, anchorTop, placement } of [
    { height: 800, anchorTop: 740, placement: "above" },
    { height: 440, anchorTop: 60, placement: "below" },
    { height: 200, anchorTop: 160, placement: "above" },
    { height: 150, anchorTop: 63, placement: "inside" },
    { height: 48, anchorTop: 60, placement: "inside" },
  ]) {
    const { fixture, popover } = createPopover({ height });
    const anchor = { getBoundingClientRect: () => ({ left: 500, width: 20, top: anchorTop, bottom: anchorTop + 20 }) };
    fixture.showPopoverAbove(anchor, "stats");
    const { maxHeight, height: fixedHeight, top, bottom } = popover.style;
    const visibleHeight = parseFloat(fixedHeight || maxHeight);
    const inset = parseFloat(placement === "above" ? bottom : top);
    assert.ok(parseFloat(maxHeight) >= 120);
    assert.ok(visibleHeight > 0);
    assert.ok(inset >= 0 && inset + visibleHeight <= height);
    if (placement === "above") assert.ok(height - inset < anchorTop);
    if (placement === "below") assert.ok(inset > anchorTop + 20);
    assert.equal(popover.classList.contains("visible"), true);
  }
});

test("composer lookup reuses connected nodes and rescans after a composer remount", () => {
  const rect = { width: 400, height: 80 };
  let shellReads = 0;
  let editorReads = 0;
  let styleReads = 0;
  function mountComposer() {
    const surface = { isConnected: true, getBoundingClientRect: () => rect };
    const editor = { isConnected: true, parentElement: surface };
    surface.contains = node => node === editor;
    const shell = {
      isConnected: true,
      querySelector() { editorReads++; return editor; },
      contains: node => node === surface,
    };
    return { shell, surface, editor };
  }
  let current = mountComposer();
  const sandbox = vm.createContext({
    document: { querySelector() { shellReads++; return current.shell; } },
    getComputedStyle() { styleReads++; return { borderRadius: "8px", backgroundColor: "white" }; },
  });
  vm.runInContext(sourceBetween("  let composerShell = null;", "  // Audit: NEVER cover Settings"), sandbox);
  assert.equal(sandbox.findComposerSurface(sandbox.findComposerShell()), current.surface);
  assert.equal(sandbox.findComposerSurface(sandbox.findComposerShell()), current.surface);
  assert.deepEqual([shellReads, editorReads, styleReads], [1, 1, 1]);

  current.shell.isConnected = false;
  current.surface.isConnected = false;
  current.editor.isConnected = false;
  current = mountComposer();
  assert.equal(sandbox.findComposerSurface(sandbox.findComposerShell()), current.surface);
  assert.deepEqual([shellReads, editorReads, styleReads], [2, 2, 2]);
});
