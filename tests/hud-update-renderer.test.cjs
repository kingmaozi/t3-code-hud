"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const source = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");

function sourceBetween(start, end) {
  const first = source.indexOf(start);
  const last = source.indexOf(end, first);
  assert.ok(first >= 0 && last > first);
  return source.slice(first, last);
}

function createFooter(rpc, lang = "zh") {
  const document = { activeElement: null };
  const events = [];
  const window = { __t3HubRpc: rpc, __t3HudReleaseVersion: "1.0.9", dispatchEvent: event => events.push(event) };
  const controls = {};
  const makeButton = action => ({
    hidden: action === "apply",
    attributes: {},
    closest: () => controls[action],
    getAttribute: () => action,
    setAttribute(name, value) { this.attributes[name] = value; },
    focus() { document.activeElement = this; },
  });
  const popover = {
    style: {},
    classList: { contains: key => key === "visible" },
    set innerHTML(value) {
      this.markup = value;
      controls.check = value.includes('data-t3-hud-update="check"') ? makeButton("check") : null;
      controls.apply = value.includes('data-t3-hud-update="apply"') ? makeButton("apply") : null;
      controls.status = value.includes("data-t3-hud-update-status") ? { textContent: "" } : null;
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
  const sandbox = {
    document, window, popover, hudLang: lang,
    CustomEvent: class { constructor(type, { detail }) { this.type = type; this.detail = detail; } },
    latestStats: null, disposed: false, currentPopoverMode: "stats", hudUpdateState: {},
    langSwitchLabel: () => "EN",
    computeQuotaAndContext: () => ({ currentWindows: [], otherWindows: [] }),
  };
  vm.runInNewContext(
    sourceBetween("  function escapeHtml(", "  // Bilingual i18n") +
    sourceBetween("  const I18N = {", "  let hudLang = null;") +
    sourceBetween("  function t(key)", "  function detectLangFromDom(") +
    sourceBetween("  function syncHudUpdateFooter(", "  function showPopoverAbove("),
    sandbox,
  );
  return {
    controls,
    events,
    receive: sandbox.onExternalHudUpdateState,
    window,
    popover,
    render: sandbox.renderStatsPopover,
    click: (action) => sandbox.onHudUpdateClick({ target: controls[action], stopPropagation() {} }),
  };
}

test("the stats footer reports the injected version without making a network request on render", () => {
  const calls = [];
  const footer = createFooter((...args) => calls.push(args), "en");
  footer.render();
  assert.match(footer.popover.markup, /HUD version/);
  assert.match(footer.popover.markup, /v1\.0\.9/);
  assert.match(footer.popover.markup, /Check for updates/);
  assert.equal(footer.controls.apply.hidden, true);
  assert.equal(footer.controls.releases.hidden, true);
  assert.deepEqual(calls, []);

  delete footer.window.__t3HudReleaseVersion;
  footer.render();
  assert.equal(footer.controls.check, null);
  assert.deepEqual(calls, []);
});

test("checking and applying require separate clicks and ignore repeat activation while requests are pending", async () => {
  const calls = [];
  const checkResult = Promise.withResolvers();
  const applyResult = Promise.withResolvers();
  const footer = createFooter((action, payload) => {
    calls.push([action, { ...payload }]);
    return action.endsWith(":check") ? checkResult.promise : applyResult.promise;
  });
  footer.render();

  const pendingCheck = footer.click("check");
  assert.equal(footer.controls.status.textContent, "正在检查更新…");
  assert.equal(footer.controls.check.attributes["aria-disabled"], "true");
  await footer.click("check");
  await footer.click("apply");
  assert.deepEqual(calls, [["hub:update:check", {}]]);
  checkResult.resolve({ ok: true, status: "available", currentVersion: "1.0.9", availableVersion: "1.0.10" });
  await pendingCheck;

  footer.render();
  assert.equal(footer.controls.apply.hidden, false);
  assert.equal(footer.controls.apply.textContent, "更新至 v1.0.10");
  assert.equal(footer.controls.check.attributes["aria-disabled"], "false");
  assert.deepEqual(calls, [["hub:update:check", {}]]);

  const pendingApply = footer.click("apply");
  footer.render();
  assert.equal(footer.controls.status.textContent, "正在安装更新…");
  assert.equal(footer.controls.apply.attributes["aria-disabled"], "true");
  await footer.click("apply");
  await footer.click("check");
  assert.deepEqual(calls, [["hub:update:check", {}], ["hub:update:apply", { expectedVersion: "1.0.10" }]]);
  applyResult.resolve({ ok: true, status: "updated", currentVersion: "1.0.10" });
  await pendingApply;
  assert.equal(footer.controls.status.textContent, "已更新至 v1.0.10");
  assert.equal(footer.controls.apply.hidden, true);
  assert.equal(footer.window.__t3HudReleaseVersion, "1.0.9", "only the injected renderer controls its version label");
});

test("staging a full package broadcasts the pending version without claiming it is installed", async () => {
  for (const [locale, message] of [
    ["zh", /已下载并暂存 v1\.0\.10 全量包，将在 T3 空闲时自动升级，无需手动操作。/],
    ["en", /full v1\.0\.10 package.*staged.*automatically when T3 is idle/],
  ]) {
    const calls = [];
    const footer = createFooter(async action => {
      calls.push(action);
      return action === "hub:update:check"
        ? { ok: true, status: "available", availableVersion: "1.0.10" }
        : { ok: true, status: "staged", stagedVersion: "1.0.10" };
    }, locale);
    footer.render();
    await footer.click("check");
    await footer.click("apply");
    footer.render();
    assert.match(footer.controls.status.textContent, message);
    assert.equal(footer.controls.apply.hidden, true);
    const event = footer.events.at(-1);
    assert.equal(event.type, "t3-hud-update-state");
    assert.equal(event.detail.source, "renderer");
    assert.equal(event.detail.status, "staged");
    assert.equal(event.detail.currentVersion, "1.0.9");
    assert.equal(event.detail.availableVersion, "1.0.10");
    assert.equal(event.detail.errorCode, "");
    assert.equal(event.detail.failedAction, "");
    await footer.click("apply");
    assert.deepEqual(calls, ["hub:update:check", "hub:update:apply"]);

    const peer = createFooter(() => assert.fail("sync must not send an RPC"), locale);
    peer.render();
    peer.receive({ detail: { ...event.detail, source: "drawer", status: "available" } });
    assert.equal(peer.controls.apply.hidden, false);
    peer.receive({ detail: { ...event.detail, source: "drawer" } });
    assert.match(peer.controls.status.textContent, message);
    assert.equal(peer.controls.apply.hidden, true);
    assert.equal(peer.events.length, 0);
  }
});

test("staging the wrong version remains unconfirmed", async () => {
  const footer = createFooter(async action => action === "hub:update:check"
    ? { ok: true, status: "available", availableVersion: "1.0.10" }
    : { ok: true, status: "staged", stagedVersion: "1.0.11" }, "en");
  footer.render();
  await footer.click("check");
  await footer.click("apply");
  assert.match(footer.controls.status.textContent, /Update result unconfirmed/);
  assert.equal(footer.events.at(-1).detail.status, "error");
});

test("current, unsupported and unknown install results do not leave an active update button", async () => {
  const replies = [
    { ok: true, status: "current", currentVersion: "1.0.9" },
    { ok: true, status: "unsupported", currentVersion: "1.0.9" },
    { ok: true, status: "available", currentVersion: "1.0.9", availableVersion: "1.0.10" },
  ];
  const footer = createFooter(async (action) => {
    if (action === "hub:update:apply") throw new TypeError("connection dropped");
    return replies.shift();
  }, "en");
  footer.render();
  await footer.click("check");
  assert.equal(footer.controls.status.textContent, "Up to date");
  assert.equal(footer.controls.apply.hidden, true);

  await footer.click("check");
  assert.match(footer.controls.status.textContent, /no compatible update package/);
  assert.equal(footer.controls.apply.hidden, true);
  assert.equal(footer.controls.releases.hidden, false);
  assert.match(footer.popover.markup, /href="https:\/\/github\.com\/kingmaozi\/t3-code-hud\/releases"/);

  await footer.click("check");
  await footer.click("apply");
  assert.match(footer.controls.status.textContent, /Update result unconfirmed/);
  assert.equal(footer.controls.apply.hidden, true);
  await footer.click("apply");
  assert.match(footer.controls.status.textContent, /Update result unconfirmed/);
});

test("an interrupted update offers a localized recovery and applies only the reported version on click", async () => {
  for (const [locale, actionLabel, resultLabel] of [
    ["zh", "恢复上次更新", "已恢复上次更新。"],
    ["en", "Recover interrupted update", "The interrupted update was recovered."],
  ]) {
    const calls = [];
    const footer = createFooter(async (action, payload) => {
      calls.push([action, { ...payload }]);
      if (action.endsWith(":check")) {
        return { ok: true, status: "recoverable", currentVersion: "1.0.9", availableVersion: "1.0.9" };
      }
      return { ok: true, status: "current", currentVersion: "1.0.9" };
    }, locale);
    footer.render();
    await footer.click("check");
    assert.equal(footer.controls.apply.hidden, false);
    assert.equal(footer.controls.apply.textContent, actionLabel);
    assert.deepEqual(calls, [["hub:update:check", {}]]);

    await footer.click("apply");
    assert.deepEqual(calls, [["hub:update:check", {}], ["hub:update:apply", { expectedVersion: "1.0.9" }]]);
    assert.equal(footer.controls.status.textContent, resultLabel);
    assert.equal(footer.controls.apply.hidden, true);
  }
});

test("the mutating RPC sends one authenticated local request even if a response is lost", async () => {
  const requests = [];
  const window = {
    __t3HudHttpConfig: { url: "http://127.0.0.1:43210", token: "fixture" },
    __t3HudOverrideRpc: { url: "http://127.0.0.1:43211", token: "override" },
    __t3HubSidecarBridge: { url: "http://127.0.0.1:43212", token: "sidecar" },
  };
  vm.runInNewContext(sourceBetween("  window.__t3HubRpc = async", "  function formatCompactTokens("), {
    window,
    callRpc: () => assert.fail("applying must not call the generic RPC transport"),
    fetch: async (url, options) => {
      requests.push({ url, ...options });
      throw new TypeError("connection dropped");
    },
  });
  await assert.rejects(window.__t3HubRpc("hub:update:apply", { expectedVersion: "1.0.10" }), /connection dropped/);
  assert.equal(requests.length, 1);
  const [{ url, method, headers, body, redirect }] = requests;
  // Issue #44: hub:update:apply goes ONLY through the sidecar /hub-rpc bridge,
  // never through __t3HudHttpConfig /rpc, and is never retried.
  assert.equal(url, "http://127.0.0.1:43212/hub-rpc");
  assert.equal(method, "POST");
  assert.equal(headers["X-T3-Hud-Token"], "sidecar");
  assert.equal(redirect, "error");
  assert.deepEqual(JSON.parse(body), { action: "hub:update:apply", payload: { expectedVersion: "1.0.10" } });

  window.__t3HubSidecarBridge.url = "https://example.com";
  const unavailable = await window.__t3HubRpc("hub:update:apply", { expectedVersion: "1.0.10" });
  assert.equal(unavailable.ok, false);
  assert.equal(unavailable.code, "HUD_UNAVAILABLE");
  assert.equal(requests.length, 1);

  window.__t3HubSidecarBridge.url = "http://127.0.0.1:43212";
  window.__t3HubSidecarBridge.token = "";
  const noToken = await window.__t3HubRpc("hub:update:apply", { expectedVersion: "1.0.10" });
  assert.equal(noToken.ok, false);
  assert.equal(noToken.code, "HUD_UNAVAILABLE");
  assert.equal(requests.length, 1);
});

test("hub:update:apply rejects out-of-range ports and whitespace-only sidecar tokens", async () => {
  const requests = [];
  const window = {
    __t3HudHttpConfig: { url: "http://127.0.0.1:43210", token: "fixture" },
    __t3HubSidecarBridge: { url: "http://127.0.0.1:99999", token: "sidecar" },
  };
  vm.runInNewContext(sourceBetween("  window.__t3HubRpc = async", "  function formatCompactTokens("), {
    window,
    callRpc: () => assert.fail("applying must not call the generic RPC transport"),
    fetch: async (url, options) => {
      requests.push({ url, ...options });
      return { ok: true, json: async () => ({ ok: true, status: "updated" }) };
    },
  });

  for (const badUrl of ["http://127.0.0.1:99999", "http://127.0.0.1:65536", "http://127.0.0.1:0"]) {
    window.__t3HubSidecarBridge.url = badUrl;
    window.__t3HubSidecarBridge.token = "sidecar";
    const res = await window.__t3HubRpc("hub:update:apply", { expectedVersion: "1.0.10" });
    assert.equal(res.ok, false, `${badUrl} must be rejected`);
    assert.equal(res.code, "HUD_UNAVAILABLE");
  }
  assert.equal(requests.length, 0, "no request sent for invalid ports");

  window.__t3HubSidecarBridge.url = "http://127.0.0.1:43212";
  for (const badToken of ["", "   ", "\t\n"]) {
    window.__t3HubSidecarBridge.token = badToken;
    const res = await window.__t3HubRpc("hub:update:apply", { expectedVersion: "1.0.10" });
    assert.equal(res.ok, false, "whitespace-only token must be rejected");
    assert.equal(res.code, "HUD_UNAVAILABLE");
  }
  assert.equal(requests.length, 0, "no request sent for blank tokens");

  window.__t3HubSidecarBridge.token = "  sidecar  ";
  const ok = await window.__t3HubRpc("hub:update:apply", { expectedVersion: "1.0.10" });
  assert.equal(ok.ok, true, "valid port + non-blank token proceeds");
  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, "http://127.0.0.1:43212/hub-rpc");
});

test("renderer update footer syncs bidirectionally via t3-hud-update-state without extra RPCs", async () => {
  const dispatched = [];
  const calls = [];
  const document = { activeElement: null };
  const window = {
    __t3HubRpc: async (action, payload) => {
      calls.push([action, { ...payload }]);
      return {
        ok: true, status: "available", currentVersion: "1.0.9", availableVersion: "1.0.11",
        releaseUrl: "https://github.com/kingmaozi/t3-code-hud/releases/tag/v1.0.11",
      };
    },
    __t3HudReleaseVersion: "1.0.9",
    dispatchEvent(evt) { dispatched.push(evt); },
  };
  const controls = {};
  const makeButton = action => ({
    hidden: action === "apply",
    attributes: {},
    closest: () => controls[action],
    getAttribute: () => action,
    setAttribute(name, value) { this.attributes[name] = value; },
    focus() { document.activeElement = this; },
  });
  const popover = {
    style: {},
    classList: { contains: key => key === "visible" },
    set innerHTML(value) {
      this.markup = value;
      controls.check = value.includes('data-t3-hud-update="check"') ? makeButton("check") : null;
      controls.apply = value.includes('data-t3-hud-update="apply"') ? makeButton("apply") : null;
      controls.status = value.includes("data-t3-hud-update-status") ? { textContent: "" } : null;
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
  const sandbox = {
    document, window, popover, hudLang: "zh",
    latestStats: null, disposed: false, currentPopoverMode: "stats", hudUpdateState: {},
    CustomEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
    langSwitchLabel: () => "EN",
    computeQuotaAndContext: () => ({ currentWindows: [], otherWindows: [] }),
  };
  vm.runInNewContext(
    sourceBetween("  function escapeHtml(", "  // Bilingual i18n") +
    sourceBetween("  const I18N = {", "  let hudLang = null;") +
    sourceBetween("  function t(key)", "  function detectLangFromDom(") +
    sourceBetween("  function syncHudUpdateFooter(", "  function showPopoverAbove("),
    sandbox,
  );
  sandbox.renderStatsPopover();
  assert.equal(calls.length, 0);

  // Incoming state from drawer updates footer without RPC
  sandbox.onExternalHudUpdateState({
    detail: { source: "drawer", busy: false, status: "available", availableVersion: "1.0.10", currentVersion: "1.0.9" },
  });
  assert.equal(controls.apply.hidden, false);
  assert.equal(controls.apply.textContent, "更新至 v1.0.10");
  assert.equal(controls.status.textContent, "有可用更新");
  assert.equal(calls.length, 0);

  // Own-source events are ignored
  sandbox.onExternalHudUpdateState({
    detail: { source: "renderer", busy: false, status: "current", currentVersion: "1.0.9" },
  });
  assert.equal(controls.apply.hidden, false);

  // Clicking check broadcasts busy + final state with source: "renderer"
  await sandbox.onHudUpdateClick({ target: controls.check, stopPropagation() {} });
  assert.equal(dispatched.length, 2);
  assert.equal(dispatched[0].type, "t3-hud-update-state");
  assert.equal(dispatched[0].detail.source, "renderer");
  assert.equal(dispatched[0].detail.busy, true);
  assert.equal(dispatched[1].detail.source, "renderer");
  assert.equal(dispatched[1].detail.busy, false);
  assert.equal(dispatched[1].detail.status, "available");
  assert.equal(dispatched[1].detail.availableVersion, "1.0.11");
});

function companionTimers() {
  const scheduled = [];
  let nextId = 1;
  return {
    scheduled,
    setTimeout(cb, ms) {
      const entry = { id: nextId++, cb, ms, cleared: false };
      scheduled.push(entry);
      return entry.id;
    },
    clearTimeout(id) {
      const entry = scheduled.find((t) => t.id === id);
      if (entry) entry.cleared = true;
    },
    fireAll() {
      for (const entry of scheduled) if (!entry.cleared) entry.cb();
    },
  };
}

function companionDispatcher({ bridge, callRpc, fetch, timers }) {
  const window = {};
  if (bridge !== undefined) window.__t3HubSidecarBridge = bridge;
  vm.runInNewContext(sourceBetween("  window.__t3HubRpc = async", "  function formatCompactTokens("), {
    window,
    callRpc,
    fetch,
    AbortController,
    setTimeout: timers.setTimeout,
    clearTimeout: timers.clearTimeout,
  });
  return window.__t3HubRpc;
}

test("companion long actions route directly to the sidecar /hub-rpc without callRpc or an 8s deadline", async () => {
  for (const action of ["companion:analyze", "companion:rewrite", "companion:advisor:run"]) {
    const timers = companionTimers();
    const requests = [];
    let mainCalls = 0;
    const rpc = companionDispatcher({
      bridge: { url: "http://127.0.0.1:43212", token: "sidecar" },
      timers,
      callRpc: async () => { mainCalls++; return { ok: true, via: "main" }; },
      fetch: async (url, options) => {
        requests.push({ url, ...options });
        return { ok: true, status: 200, json: async () => ({ ok: true, via: "sidecar", action }) };
      },
    });
    const result = await rpc(action, { threadId: "t1" });
    assert.equal(result.via, "sidecar", `${action} must use the sidecar`);
    assert.equal(mainCalls, 0, `${action} must not call callRpc`);
    assert.equal(requests.length, 1);
    assert.equal(requests[0].url, "http://127.0.0.1:43212/hub-rpc");
    assert.equal(requests[0].method, "POST");
    assert.equal(requests[0].headers["X-T3-Hud-Token"], "sidecar");
    assert.equal(requests[0].redirect, "error");
    assert.deepEqual(JSON.parse(requests[0].body), { action, payload: { threadId: "t1" } });
    assert.equal(requests[0].signal, undefined, `${action} must not carry an AbortSignal`);
    assert.equal(timers.scheduled.length, 0, `${action} must not schedule the 8s read deadline`);
  }
});

test("companion:status keeps the 8s read deadline and aborts on timeout without callRpc", async () => {
  const timers = companionTimers();
  const requests = [];
  let mainCalls = 0;
  const rpc = companionDispatcher({
    bridge: { url: "http://127.0.0.1:43212", token: "sidecar" },
    timers,
    callRpc: async () => { mainCalls++; return { ok: true, via: "main" }; },
    fetch: async (url, options) => {
      requests.push({ url, ...options });
      return new Promise(() => {}); // sidecar never responds
    },
  });
  const pending = rpc("companion:status", {});
  const assertion = assert.rejects(pending, /HUD RPC timed out: companion:status/);
  assert.equal(timers.scheduled.length, 1);
  assert.equal(timers.scheduled[0].ms, 8000);
  assert.ok(requests[0].signal, "read-only companion must carry an AbortSignal");
  timers.fireAll();
  await assertion;
  assert.equal(requests[0].signal.aborted, true, "timeout must abort the fetch");
  assert.equal(timers.scheduled[0].cleared, true, "finally must clear the timer");
  assert.equal(mainCalls, 0);
});

test("invalid companion sidecar bridge never fetches and falls back to callRpc", async () => {
  const cases = [
    { bridge: { url: "https://evil.example", token: "sidecar" }, label: "non-loopback url" },
    { bridge: { url: "http://127.0.0.1:70000", token: "sidecar" }, label: "out-of-range port" },
    { bridge: { url: "http://127.0.0.1:43212", token: "   " }, label: "blank token" },
    { bridge: undefined, label: "missing bridge" },
  ];
  for (const { bridge, label } of cases) {
    const timers = companionTimers();
    let fetchCalls = 0;
    let mainCalls = 0;
    const rpc = companionDispatcher({
      bridge,
      timers,
      callRpc: async (method, tunnel, action) => {
        mainCalls++;
        assert.equal(method, "getGitGraph");
        assert.equal(tunnel, "__HUB_RPC__");
        assert.equal(action, "companion:analyze");
        return { ok: true, via: "main" };
      },
      fetch: async () => { fetchCalls++; throw new Error("must not fetch"); },
    });
    const result = await rpc("companion:analyze", { threadId: "t1" });
    assert.equal(result.via, "main", `${label} must fall back to callRpc`);
    assert.equal(mainCalls, 1, label);
    assert.equal(fetchCalls, 0, `${label} must never fetch (no token leak)`);
  }
  for (const fallbackRes of [{ ok: false, error: "Unknown method" }, { ok: false, error: "unknown action: companion:rewrite" }, null]) {
    const timers = companionTimers();
    let fetchCalls = 0;
    const rpc = companionDispatcher({
      bridge: { url: "https://evil.example", token: "sidecar" },
      timers,
      callRpc: async () => fallbackRes,
      fetch: async () => { fetchCalls++; throw new Error("must not enter generic bridge fallback"); },
    });
    const result = await rpc("companion:rewrite", { text: "hi" });
    assert.deepEqual(result, fallbackRes);
    assert.equal(fetchCalls, 0, "invalid bridge must never hit generic HTTP fallback even on Unknown method/null");
  }
});

test("companion sidecar HTTP errors keep their code and network failures fail closed without callRpc replay", async () => {
  {
    const timers = companionTimers();
    let mainCalls = 0;
    let fetchCalls = 0;
    const rpc = companionDispatcher({
      bridge: { url: "http://127.0.0.1:43212", token: "sidecar" },
      timers,
      callRpc: async () => { mainCalls++; return { ok: true, via: "main" }; },
      fetch: async () => {
        fetchCalls++;
        return { ok: false, status: 500, json: async () => ({ ok: false, code: "DEADLINE_EXCEEDED", error: "deadline" }) };
      },
    });
    const result = await rpc("companion:analyze", {});
    assert.equal(result.ok, false);
    assert.equal(result.code, "DEADLINE_EXCEEDED", "sidecar error code must be preserved");
    assert.equal(fetchCalls, 1);
    assert.equal(mainCalls, 0, "HTTP error must not replay through callRpc");
  }
  {
    const timers = companionTimers();
    let mainCalls = 0;
    let fetchCalls = 0;
    const rpc = companionDispatcher({
      bridge: { url: "http://127.0.0.1:43212", token: "sidecar" },
      timers,
      callRpc: async () => { mainCalls++; return { ok: true, via: "main" }; },
      fetch: async () => { fetchCalls++; throw new TypeError("Failed to fetch"); },
    });
    const result = await rpc("companion:rewrite", {});
    assert.equal(result.ok, false);
    assert.equal(result.code, "COMPANION_UNAVAILABLE");
    assert.equal(fetchCalls, 1);
    assert.equal(mainCalls, 0, "network failure must fail closed without callRpc replay");
  }
});
