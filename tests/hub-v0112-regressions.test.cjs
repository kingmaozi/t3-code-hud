"use strict";

const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { DatabaseSync } = require("node:sqlite");
const { test } = require("node:test");
const vm = require("node:vm");
const { createTaskBoard } = require("../src/hub-task-board.cjs");

const source = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");
const envA = "11111111-1111-4111-8111-111111111111";
const envB = "22222222-2222-4222-8222-222222222222";
function renderer(names, globals = {}) {
  const functions = names.map((name) => {
    const match = source.match(new RegExp(`  function ${name}\\([^]*?\\n  \\}(?=\\n)`));
    assert.ok(match, name);
    return match[0];
  });
  return vm.runInNewContext(`${functions.join("\n")}\n({${names.join(",")}})`, globals);
}
const rect = (left, top, width, height) => ({ left, top, width, height, right: left + width, bottom: top + height });
const plain = (value) => JSON.parse(JSON.stringify(value));

test("draft layout uses rendered title text, reserves rename inputs and header spacers", () => {
  const header = rect(100, 0, 660, 48);
  const titleBox = rect(136, 13, 426, 22);
  const span = { getBoundingClientRect: () => rect(136, 15, 62, 18) };
  const title = { tagName: "H2", getBoundingClientRect: () => titleBox, querySelectorAll: () => [span] };
  const input = { ...title, tagName: "INPUT" };
  const spacer = {
    contains: () => false,
    matches: () => true,
    closest: (selector) => selector.includes("aria-hidden") ? spacer : null,
    getBoundingClientRect: () => rect(660, 5, 68, 32),
  };
  const titleControls = { ...spacer, matches: () => false, closest: () => null, getBoundingClientRect: () => rect(562, 5, 96, 32) };
  const offRow = { ...spacer, getBoundingClientRect: () => rect(265, 100, 100, 32) };
  const textNode = { data: "新建会话" };
  const document = {
    createRange: () => ({ selectNodeContents: (node) => assert.equal(node, textNode), getClientRects: () => [rect(126, 15, 77, 18)] }),
    createTreeWalker: () => {
      const nodes = [textNode, null].values();
      return { nextNode: () => nodes.next().value };
    },
  };
  const dom = renderer(["visibleHudRect", "measureHudTitleRect", "findHudLayoutAnchors", "collectHudLayoutObstacles", "hudFreeIntervals", "calculateHudLayout"], { document });
  assert.equal(dom.measureHudTitleRect(title).right, 203);
  assert.equal(dom.measureHudTitleRect(title).left, 136);
  assert.equal(dom.measureHudTitleRect(input), titleBox);
  document.createRange = () => { throw new Error("Range unavailable"); };
  assert.equal(dom.measureHudTitleRect(title).right, 198);
  const nativeHeader = {
    querySelector: (selector) => selector === 'input[aria-label="Thread title"]' ? input : title,
    querySelectorAll: () => [spacer, titleControls, offRow],
  };
  assert.equal(dom.findHudLayoutAnchors(nativeHeader).title, input);
  const headerObstacles = dom.collectHudLayoutObstacles(nativeHeader, "button, span", header, [], "span");
  assert.deepEqual(plain(headerObstacles).map((item) => item.left), [660, 562]);
  const layout = (titleRect) => dom.calculateHudLayout({ header, title: titleRect, headerObstacles, viewportWidth: 760 });
  const placed = layout(dom.measureHudTitleRect(title)).header;
  assert.ok(placed && placed.left + placed.width <= 559);
  assert.equal(layout(titleBox).header, null);
});

function classes() {
  const state = new Set();
  return {
    contains: (name) => state.has(name),
    add: (...names) => names.forEach((name) => state.add(name)),
    remove: (...names) => names.forEach((name) => state.delete(name)),
    toggle: (name, on) => on ? state.add(name) : state.delete(name),
  };
}

test("header compacts Git and hides only surplus rings with active provider priority", () => {
  const dom = renderer(["hudFreeIntervals", "calculateHudLayout", "fitHudQuotaRings"]);
  const headerFor = (gap) => dom.calculateHudLayout({
    header: rect(0, 0, 116 + gap, 48), title: rect(10, 14, 90, 20), viewportWidth: 1200,
    headerFullWidth: 168, headerCompactWidth: 132, headerCompactGitWidth: 24, ringCount: 3,
  }).header;
  assert.deepEqual([headerFor(168).compact, headerFor(168).maxVisibleRings], [false, 3]);
  assert.deepEqual([headerFor(132).compact, headerFor(132).maxVisibleRings], [true, 3]);
  assert.deepEqual([headerFor(96).compact, headerFor(96).maxVisibleRings, headerFor(96).width], [true, 2, 96]);
  assert.equal(headerFor(60).maxVisibleRings, 1);
  assert.equal(headerFor(24).maxVisibleRings, 0);
  assert.equal(headerFor(23), null);
  const buttons = ["codex", "agy-gemini", "agy-claude"].map((id) => ({
    id, classList: classes(),
    hasAttribute: (name) => name === "data-hud-quota-primary" ? id === "agy-claude" : id.startsWith("agy-"),
  }));
  const rings = { children: buttons };
  const visible = () => rings.children.filter((button) => !button.classList.contains("is-overflow-hidden")).map((button) => button.id);
  dom.fitHudQuotaRings(rings, 1);
  assert.deepEqual(visible(), ["agy-claude"]);
  dom.fitHudQuotaRings(rings, 2);
  assert.deepEqual(visible(), ["agy-gemini", "agy-claude"]);
  dom.fitHudQuotaRings(rings, 3);
  assert.deepEqual(visible(), ["codex", "agy-gemini", "agy-claude"]);
  assert.equal(rings.children, buttons);
});

test("a 440px middle pane keeps the active quota ring when Git and the ring cannot fit together", () => {
  const dom = renderer(["hudFreeIntervals", "calculateHudLayout", "fitHudQuotaRings"]);
  const headerFor = (available, ringCount = 2) => dom.calculateHudLayout({
    header: rect(0, 0, 440, 48), title: rect(20, 12, 210, 22),
    headerObstacles: [rect(241 + available, 8, 199 - available, 32)], viewportWidth: 1400,
    headerFullWidth: 82 + ringCount * 36, headerCompactWidth: 28 + ringCount * 36,
    headerCompactGitWidth: 28, ringCount,
  }).header;
  const narrow = headerFor(45.45);
  assert.equal(narrow.quotaOnly, true);
  assert.equal(narrow.maxVisibleRings, 1);
  assert.equal(narrow.width, 32);
  assert.ok(narrow.left >= 238 && narrow.left + narrow.width <= 283.45);
  const rings = { children: ["codex", "agy"].map((id) => ({ id, classList: classes(), hasAttribute: () => id === "agy" })) };
  dom.fitHudQuotaRings(rings, narrow.maxVisibleRings);
  assert.deepEqual(rings.children.filter((button) => !button.classList.contains("is-overflow-hidden")).map((button) => button.id), ["agy"]);
  assert.equal(headerFor(45.45, 0).width, 28);
  assert.equal(headerFor(31.99).maxVisibleRings, 0);
  assert.equal(headerFor(64).quotaOnly, false);
  assert.equal(headerFor(64).maxVisibleRings, 1);
  assert.equal(headerFor(160).compact, false);
  assert.equal(headerFor(160).maxVisibleRings, 2);
  assert.match(source, /#t3-hud-header-tools\.is-quota-only #t3-hud-git-btn\s*\{\s*display: none;/);
  assert.match(source, /headerTools\.classList\.toggle\("is-quota-only", !!layout\.header\?\.quotaOnly\)/);
});

test("Composer respects the resting controls and fits only complete stats with their separators", () => {
  const dom = renderer(["visibleHudRect", "collectHudLayoutObstacles", "hudFreeIntervals", "calculateHudLayout", "fitHudStatsBar"]);
  const model = rect(320, 100, 100, 28);
  const element = (bounds, hidden = false) => ({ contains: () => false, getBoundingClientRect: () => bounds, hidden });
  const resting = [element(rect(129, 104, 14, 16)), element(rect(148, 104, 20, 16)), element(rect(173, 104, 20, 16))];
  const footer = { querySelectorAll(selector) {
    assert.match(selector, /data-resting-block/);
    assert.match(selector, /data-resting-controls-separator/);
    assert.match(selector, /data-resting-controls-overflow/);
    return [...resting, element(rect(210, 132, 20, 16)), element(rect(220, 104, 20, 16), true)];
  } };
  assert.match(source, /'button, \[role="button"\], \[data-resting-block\], \[data-resting-controls-separator\], \[data-resting-controls-overflow\]'/);
  const obstacles = dom.collectHudLayoutObstacles(footer, "[data-resting-block], [data-resting-controls-separator], [data-resting-controls-overflow]", model, []);
  assert.equal(obstacles.length, 3);
  const layout = dom.calculateHudLayout({ attach: rect(20, 100, 28, 28), model, footerObstacles: obstacles });
  assert.ok(layout.stats.left >= 196);
  assert.ok(layout.stats.left + layout.stats.width + 4 <= layout.context.left);

  const metric = (width) => ({ width, classList: classes(), previousElementSibling: { classList: classes() } });
  const parts = { cache: metric(34), tokens: metric(46), cost: metric(50) };
  const bar = {
    classList: classes(),
    querySelector: (selector) => parts[selector.match(/"(.+)"/)[1]],
    getBoundingClientRect() {
      const widths = Object.values(parts).filter((part) => !part.classList.contains("is-overflow-hidden")).map((part) => part.width + 3);
      const overhead = this.classList.contains("is-mini") ? 68 : this.classList.contains("is-tight") ? 96 : 122;
      return { width: widths.reduce((sum, width) => sum + width, overhead) };
    },
  };
  const fit = (width) => dom.fitHudStatsBar(bar, { left: 2, width });
  assert.ok(fit(280));
  assert.ok(!bar.classList.contains("is-tight"));
  assert.ok(fit(240));
  assert.ok(bar.classList.contains("is-tight") && !bar.classList.contains("is-mini"));
  assert.ok(fit(175));
  assert.ok(bar.classList.contains("is-mini"));
  assert.ok(parts.cache.previousElementSibling.classList.contains("is-overflow-hidden"));
  assert.ok(!parts.cost.classList.contains("is-overflow-hidden"));
  assert.ok(fit(122));
  assert.ok(parts.tokens.previousElementSibling.classList.contains("is-overflow-hidden"));
  assert.ok(!parts.cost.classList.contains("is-overflow-hidden"), "the entire cost still fits");
  assert.equal(fit(50), null);
  assert.ok(fit(280));
  assert.ok(Object.values(parts).every((part) => !part.classList.contains("is-overflow-hidden") && !part.previousElementSibling.classList.contains("is-overflow-hidden")));
});

test("0.1.12 committed Fiber reads source-only usage and proves the matching draft or server environment", () => {
  const usage = { model: "gemini-4-neon", providerInstanceId: "agy-one", sources: [] };
  const localDraft = { draftId: "draft-a", isServerThread: false, environmentId: envA, usage };
  const remoteThread = { threadId: "thread-b", isServerThread: true, environmentId: envB, usage: { providers: [], model: "remote" } };
  const committed = { memoizedProps: remoteThread, child: { memoizedProps: localDraft } };
  const settings = { location: { pathname: "/", hash: "#/draft/draft-a" } };
  let promotedRoute = "__NEW__";
  const dom = renderer(["readLiveT3State"], {
    window: settings,
    getRouteHint: () => promotedRoute,
    document: { getElementById: () => ({ __reactContainer: { memoizedProps: remoteThread, stateNode: { current: committed } } }) },
  });
  let state = dom.readLiveT3State();
  assert.equal(state.usage, usage);
  assert.equal(state.environmentId, envA);
  assert.equal(state.selectedModel, "gemini-4-neon");
  assert.equal(state.selectedProvider, "agy-one");
  committed.child.child = { memoizedProps: { modelSelection: { model: "picked-explicitly", instanceId: "picked-provider" } } };
  assert.equal(dom.readLiveT3State().selectedModel, "picked-explicitly");
  assert.equal(dom.readLiveT3State().selectedProvider, "picked-provider");
  settings.location.hash = `#/${envB}/thread-b`;
  assert.equal(dom.readLiveT3State().usage, remoteThread.usage);
  settings.location.hash = `#/${envB}/thread-pending`;
  state = dom.readLiveT3State();
  assert.equal(state.environmentId, envB);
  assert.equal(state.usage, null);
  settings.location.hash = "#/draft/not-mounted";
  assert.equal(dom.readLiveT3State().environmentId, null);
  promotedRoute = `/_t3_env_/${envB}/thread-b`;
  assert.equal(dom.readLiveT3State().environmentId, envB);
  assert.equal(dom.readLiveT3State().usage, null, "a promoted hint identifies the cache bucket while its committed owner is missing");
  settings.location.hash = `#/_t3_env_/${envA}/draft/draft-a`;
  assert.equal(dom.readLiveT3State().usage, usage);
  settings.location.hash = "#/new";
  committed.child = { memoizedProps: { isServerThread: false, usage: { providers: [] } } };
  assert.equal(dom.readLiveT3State().environmentId, "");
});

const quota = (usedPercent, extras = {}) => ({ id: "weekly", kind: "weekly", label: "Weekly", usedPercent, ...extras });
const provider = (id, driver, windows, checkedAt) => ({ instanceId: id, driver, usageLimits: { windows, checkedAt } });

test("adds HTTP and account-pool quotas using provider identity and newer measurements", () => {
  const dom = renderer(["toEpochMs", "mergeUsageLimitProviders"]);
  const base = [provider("agy-one", "antigravity", []), { ...provider("muse-one", "muse", [quota(15)], 20), displayName: "Muse Workspace" }];
  const sources = [
    { kind: "http", checkedAt: 30, quotaAccounts: [
      { id: "agy-account", providerInstanceId: "agy-one", label: "AGY", windows: [quota(58)] },
      { id: "invalid", windows: [quota(-5)] },
      { id: "standalone", label: "External Credits", windows: [quota(0)] },
    ] },
    { kind: "cliproxy", checkedAt: 10, accounts: [{ id: "muse-account", driver: "muse", usageLimits: { windows: [quota(70)] } }] },
    { kind: "cliproxy", checkedAt: 40, accounts: [{ id: "muse-account", driver: "muse", usageLimits: { windows: [
      quota(39), quota(42, { id: "session", kind: "session", windowDurationMins: 180 }),
    ] } }] },
  ];
  const merged = dom.mergeUsageLimitProviders(base, sources, [provider("acpRegistry_devin", "devin", [quota(17)])]);
  assert.deepEqual(plain(merged).map((p) => p.instanceId), ["agy-one", "muse-one", "standalone", "acpRegistry_devin"]);
  assert.equal(merged[0].driver, "antigravity");
  assert.equal(merged[1].displayName, "Muse Workspace");
  assert.equal(merged[1].usageLimits.windows[0].usedPercent, 39);
  assert.equal(merged[1].usageLimits.windows[1].windowDurationMins, 180);
  assert.equal(merged[2].usageLimits.windows[0].usedPercent, 0);
  const oldOnly = dom.mergeUsageLimitProviders(base, [sources[1]]);
  assert.equal(oldOnly[0].usageLimits.windows[0].usedPercent, 15);
  const preferredDevin = dom.mergeUsageLimitProviders([provider("devin", "devin", [quota(80)])], [], [merged.at(-1)]);
  assert.equal(preferredDevin.length, 1);
  assert.equal(preferredDevin[0].usageLimits.windows[0].usedPercent, 80);
});

test("a partial HTTP update refreshes only its window and preserves the native five-hour quota", () => {
  const dom = renderer(["toEpochMs", "mergeUsageLimitProviders"]);
  const session = quota(24, { id: "session", kind: "session", label: "Session", windowDurationMins: 300 });
  const codex = provider("codex-main", "codex", [quota(10, { windowDurationMins: 10080 }), session], 15);
  const http = (checkedAt, windows) => ({
    kind: "http", checkedAt, quotaAccounts: [{ id: "codex", providerInstanceId: "codex-main", windows }],
  });
  const [merged] = dom.mergeUsageLimitProviders([codex], [
    http(35, [quota(58, { id: "WEEKLY" })]),
    http(25, [quota(45)]),
  ]);
  assert.equal(merged.usageLimits.windows.length, 2);
  assert.equal(merged.usageLimits.windows[0].usedPercent, 58);
  assert.equal(merged.usageLimits.windows[0].windowDurationMins, 10080);
  assert.deepEqual(plain(merged.usageLimits.windows[1]), session);
  assert.equal(codex.usageLimits.windows[0].usedPercent, 10);
});

test("two HTTP AGY accounts with colliding window IDs and timestamps yield both quota rings", () => {
  const usage = {
    providers: [provider("agy-main", "antigravity", [])],
    sources: [{
      kind: "http", checkedAt: 30, quotaAccounts: [
        { id: "account-a", providerInstanceId: "agy-main", label: "Gemini Pool", windows: [quota(20)] },
        { id: "account-b", providerInstanceId: "agy-main", label: "Claude Pool", windows: [quota(60)] },
      ],
    }],
  };
  const dom = renderer(["toEpochMs", "selectHudFiveHourWindow", "hudUsageSources", "mergeUsageLimitProviders", "readHudQuotaProviders", "computeQuotaAndContext"], {
    hudQuotaSnapshots: new Map(), HUD_QUOTA_SNAPSHOT_TTL_MS: 30 * 60_000,
    readLiveT3State: () => ({ usage, environmentId: envA, selectedProvider: "agy-main", selectedModel: "claude-sonnet" }),
    formatResetShort: () => "",
  });
  const providers = dom.mergeUsageLimitProviders(usage.providers, usage.sources);
  assert.equal(providers.length, 1);
  assert.equal(providers[0].usageLimits.windows.length, 2);
  const result = dom.computeQuotaAndContext(null);
  assert.deepEqual(plain(result.providerQuotas).map((ring) => [ring.instanceId, ring.weekly.remainingPct]), [
    ["agy-main:gemini", 80], ["agy-main:claude", 40],
  ]);
  assert.equal(result.activeQuotaRingId, "agy-main:claude");
});

test("draft quota snapshots expire after 30 minutes and stay isolated across environment switches", () => {
  const globals = { hudQuotaSnapshots: new Map(), HUD_QUOTA_SNAPSHOT_TTL_MS: 30 * 60_000 };
  const dom = renderer(["toEpochMs", "hudUsageSources", "mergeUsageLimitProviders", "readHudQuotaProviders"], globals);
  const external = [provider("devin", "devin", [quota(20)])];
  const local = { providers: [provider("codex", "codex", [quota(10)])] };
  const read = (live, env, now) => plain(dom.readHudQuotaProviders(live, env, envA, external, now));
  assert.equal(read(local, envA, 3).length, 2);
  assert.deepEqual(read(null, null, 5), []);
  assert.deepEqual(read(null, envB, 5), []);
  const remote = { usageLimitSources: [{ kind: "http", quotaAccounts: [{ id: "remote", windows: [quota(60)] }] }] };
  assert.equal(read(remote, envB, 10)[0].instanceId, "remote");
  assert.deepEqual(read({ sources: [], providers: [] }, envB, 11).map((p) => p.instanceId), ["remote"]);
  assert.deepEqual(read(null, "", 12).map((p) => p.instanceId), ["codex", "devin"]);
  assert.equal(read({ providers: [provider("codex", "codex", [quota(33)])] }, envA, 13)[0].usageLimits.windows[0].usedPercent, 33);
  assert.equal(read(null, envA, 14)[0].usageLimits.windows[0].usedPercent, 33);
  assert.deepEqual(read(null, envB, 10 + globals.HUD_QUOTA_SNAPSHOT_TTL_MS), []);
  assert.deepEqual(read(null, envA, 13 + globals.HUD_QUOTA_SNAPSHOT_TTL_MS).map((p) => p.instanceId), ["devin"]);
  globals.hudQuotaSnapshots.clear();
  dom.readHudQuotaProviders(local, envA, "", [], 30);
  dom.readHudQuotaProviders({ providers: [provider("codex", "codex", [quota(27)])] }, "", "", [], 40);
  assert.equal(read(null, envA, 41)[0].usageLimits.windows[0].usedPercent, 27);
});

test("a failed quota source can reuse a verified same-environment snapshot without extending its lifetime", () => {
  const ttl = 30 * 60_000;
  const dom = renderer(["toEpochMs", "hudUsageSources", "mergeUsageLimitProviders", "readHudQuotaProviders"], {
    hudQuotaSnapshots: new Map(), HUD_QUOTA_SNAPSHOT_TTL_MS: ttl,
  });
  const failed = { providers: [provider("codex-main", "codex", [quota(-1)])], sources: [
    { kind: "http", checkedAt: 20, accounts: [], error: "Could not read the HTTP quota source." },
  ] };
  const read = (live, environmentId, now) => plain(dom.readHudQuotaProviders(live, environmentId, envA, [], now));
  read({ providers: [provider("codex-main", "codex", [quota(35)])] }, envA, 10);
  assert.deepEqual(read(failed, envB, 20), []);
  assert.equal(read(failed, envA, 20)[0].usageLimits.windows[0].usedPercent, 35);
  assert.equal(read(failed, envA, 10 + ttl - 1).length, 1);
  assert.deepEqual(read(failed, envA, 10 + ttl), []);
  assert.equal(read({ providers: [provider("codex-main", "codex", [quota(50)])] }, envA, 10 + ttl + 1)[0].usageLimits.windows[0].usedPercent, 50);
});

test("the external quota RPC identifies the local T3 environment without a configured Devin account", (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-hub-0112-quota-"));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  fs.writeFileSync(path.join(home, "environment-id"), envA + "\n");
  const backend = path.join(__dirname, "../src/backend.cjs");
  const run = spawnSync(process.execPath, ["-e",
    "require(process.argv[1]).hubCall('quota:external').then(result => process.stdout.write(JSON.stringify(result)))", backend], {
    env: { ...process.env, HOME: home, T3CODE_HOME: home, XDG_DATA_HOME: home }, encoding: "utf8", timeout: 10_000,
  });
  assert.equal(run.status, 0, run.stderr || String(run.error || ""));
  assert.deepEqual(JSON.parse(run.stdout), { ok: true, providers: [], t3EnvironmentId: envA, agyManualOnly: true });
});

test("native, legacy, draft and new routes retain exact thread and project identity", () => {
  let route = `/${envA}/thread%3Aone?tab=1`;
  const props = { environmentId: envA, threadId: "thread:one", isServerThread: true, gitCwd: "/remote/work" };
  const globals = {
    getRouteHint: () => route,
    document: { getElementById: () => ({ __reactContainer: { stateNode: { current: { memoizedProps: props } } } }) },
    localStorage: { getItem: () => JSON.stringify({ state: { draftThreadsByThreadKey: { promoted: { promotedTo: props } } } }) },
  };
  const dom = renderer(["extractLastThreadIdFromHint", "resolvePromotedDraftRoute", "getHudRemoteProject"], globals);
  assert.equal(dom.extractLastThreadIdFromHint(route), "thread:one");
  const remote = () => plain(dom.getHudRemoteProject({ environmentId: envA, threadId: "thread:one" }));
  assert.deepEqual(remote(), { environmentId: envA, threadId: "thread:one", projectRoot: props.gitCwd });
  route = dom.resolvePromotedDraftRoute("/draft/promoted");
  assert.equal(route, `/_t3_env_/${envA}/thread%3Aone`);
  assert.equal(remote().environmentId, envA);
  route = "/draft/unpromoted";
  assert.equal(dom.resolvePromotedDraftRoute(route), "__NEW__");
  assert.equal(remote(), null);
  route = "/new?start=1";
  assert.equal(dom.extractLastThreadIdFromHint(route), "__NEW__");
  assert.equal(remote(), null);
});

function boardFixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-hub-0112-"));
  const project = path.join(dir, "workspace");
  const plans = path.join(dir, "hub", "task-plans");
  const dbFile = path.join(dir, "statev2.sqlite");
  fs.mkdirSync(project);
  const db = new DatabaseSync(dbFile);
  db.exec(`
    CREATE TABLE projection_projects (project_id TEXT, workspace_root TEXT, deleted_at TEXT);
    CREATE TABLE orchestration_v2_projection_threads (
      thread_id TEXT, project_id TEXT, title TEXT, updated_at TEXT, created_at TEXT, deleted_at TEXT
    );
    CREATE TABLE orchestration_v2_projection_turn_items (
      thread_id TEXT, type TEXT, ordinal INTEGER, updated_at TEXT, status TEXT, parent_item_id TEXT, payload_json TEXT
    );
    INSERT INTO orchestration_v2_projection_threads VALUES ('main', 'p', 'Thread title', '2026-11-25', '2026-11-25', NULL);
  `);
  db.prepare("INSERT INTO projection_projects VALUES ('p', ?, NULL)").run(project);
  const fixedNow = Date.parse("2026-11-25T07:00:00Z");
  const board = createTaskBoard({ homeDir: dir, t3DbPath: dbFile, hubPlansDir: plans, agyBrainDirs: [], now: () => fixedNow });
  t.after(() => {
    board.disposePlanMirrors();
    db.close();
    fs.rmSync(dir, { recursive: true, force: true });
  });
  let ordinal = 0;
  function item({ threadId = "main", type = "dynamic_tool", start, updated = start, name = "t3_hub.plan_update",
    status = "completed", input, parent = null, toolSource = { key: "mcp:t3_hub", kind: "integration" } }) {
    db.prepare("INSERT INTO orchestration_v2_projection_turn_items VALUES (?, ?, ?, ?, ?, ?, ?)")
      .run(threadId, type, ++ordinal, updated, status, parent, JSON.stringify({
        threadId, type, status, startedAt: start, toolName: name, input, toolSource,
      }));
  }
  const snapshot = (threadId = "main") => board.getBoardSnapshot({
    threadId, projectRoot: project, strictThreadMatch: true, excludeSubagentInference: true,
  });
  return { db, dbFile, project, board, item, snapshot, dir };
}

test("AGY's structured 0.1.12 MCP plan competes by time within the current main thread", (t) => {
  const f = boardFixture(t);
  const at = (hour) => `2026-11-25T${hour}:00:00Z`;
  const steps = [{ id: "check", text: "Validated task", status: "running" }];
  f.board.updatePlan({ threadId: "main", projectRoot: f.project, steps: [{ text: "Old Hub plan", status: "pending" }] });
  f.item({ start: at("08"), input: { title: "AGY task", background: "Checklist context", steps, projectRoot: f.project } });
  for (const type of ["command_execution", "reasoning", "assistant_message"]) {
    f.item({ type, start: at("23"), input: { steps: [{ text: "Do not import", status: "completed" }] } });
  }
  f.item({ threadId: "other", start: at("23"), input: { clear: true } });
  f.item({ start: at("23"), parent: "subagent-item", input: { clear: true } });
  f.item({ start: at("23"), input: { threadId: "other", clear: true } });
  f.item({ start: at("23"), input: { projectRoot: "/other/workspace", clear: true } });
  f.item({ start: at("23"), status: "failed", input: { clear: true } });
  f.item({ start: at("23"), name: "plan_update", toolSource: null, input: { clear: true } });
  f.item({ start: at("23"), name: { toString: "unexpected projection data" }, input: { clear: true } });
  const before = fs.readFileSync(f.dbFile);
  const snapshot = f.snapshot();
  assert.equal(snapshot.source, "t3-mcp-plan-update");
  assert.equal(snapshot.title, "AGY task");
  assert.equal(snapshot.background, "Checklist context");
  assert.deepEqual(snapshot.steps, [{ ...steps[0], status: "in_progress" }]);
  assert.notEqual(f.board.getBoardSnapshot({}).source, "t3-mcp-plan-update", "an unscoped request cannot read projected tool calls");
  assert.deepEqual(fs.readFileSync(f.dbFile), before);
  f.item({ start: at("07"), updated: at("10"), input: { steps } });
  f.item({ type: "mcp_tool_call", start: at("09"), name: "mcp__t3_hub__plan_update", input: { clear: true } });
  const cleared = f.snapshot();
  assert.deepEqual(cleared.steps, []);
  assert.equal(cleared.progress.label, "0/0");
  assert.equal(cleared.emptyPlanReason, "no_explicit_plan");
  f.item({ start: at("11"), name: "plan_update", input: { steps: [{ text: "Fresh after clear", status: "completed" }] } });
  assert.deepEqual(f.snapshot().steps.map((step) => step.text), ["Fresh after clear"]);
});

test("projected clear supersedes older native plans while a newer native plan can reopen the checklist", (t) => {
  const f = boardFixture(t);
  f.db.exec(`CREATE TABLE orchestration_v2_projection_plans (plan_id TEXT, thread_id TEXT, kind TEXT, status TEXT, payload_json TEXT)`);
  const native = (id, updatedAt) => f.db.prepare("INSERT INTO orchestration_v2_projection_plans VALUES (?, 'main', 'todo_list', 'active', ?)")
    .run(id, JSON.stringify({ steps: [{ text: id, status: "completed" }], updatedAt }));
  native("Old native", "2026-11-25T08:00:00Z");
  f.item({ start: "2026-11-25T09:00:00Z", input: { clear: true } });
  assert.equal(f.snapshot().progress.label, "0/0");
  native("New native", "2026-11-25T10:00:00Z");
  assert.equal(f.snapshot().steps[0].text, "New native");
});

function runPlanUpdates(f, updates, hostThreadId) {
  const messages = [
    { jsonrpc: "2.0", id: 1, method: "tools/list" },
    ...updates.map((args, i) => ({ jsonrpc: "2.0", id: i + 2, method: "tools/call", params: { name: "plan_update", arguments: args } })),
  ];
  const env = { ...process.env, HOME: f.dir, T3CODE_HOME: f.dir, T3_HUB_DIR: path.join(f.dir, "hub") };
  if (hostThreadId) env.T3_THREAD_ID = hostThreadId;
  else delete env.T3_THREAD_ID;
  const run = spawnSync(process.execPath, [path.join(__dirname, "../bin/t3-mcp-router"), "--memory-only"], {
    cwd: f.project, env,
    input: messages.map((message) => JSON.stringify(message)).join("\n") + "\n", encoding: "utf8", timeout: 10_000,
  });
  assert.equal(run.status, 0, run.stderr || String(run.error || ""));
  const replies = new Map(run.stdout.trim().split("\n").map((line) => { const reply = JSON.parse(line); return [reply.id, reply]; }));
  assert.match(replies.get(1).result.tools.find((tool) => tool.name === "plan_update").description, /threadId.*header/);
  return updates.map((_, i) => {
    const reply = replies.get(i + 2);
    assert.ok(reply?.result, JSON.stringify(reply));
    return JSON.parse(reply.result.content[0].text);
  });
}

test("stdio plan_update uses the host thread ID for updates and clears, with explicit ID taking precedence", (t) => {
  const f = boardFixture(t);
  const [bound, explicit, cleared] = runPlanUpdates(f, [
    { steps: [{ text: "Bound", status: "pending" }] },
    { threadId: "explicit", steps: [{ text: "Explicit", status: "completed" }] },
    { clear: true },
  ], "main");
  assert.equal(bound.threadId, "main");
  assert.equal(explicit.threadId, "explicit");
  assert.equal(cleared.deleted, 1);
  assert.deepEqual(f.snapshot().steps, []);
  assert.deepEqual(f.snapshot("explicit").steps.map((step) => step.text), ["Explicit"]);
});

test("stdio plan_update updates and clears only the project checklist when neither source supplies a thread ID", (t) => {
  const f = boardFixture(t);
  f.board.updatePlan({ threadId: "main", projectRoot: f.project, steps: [{ text: "Keep the thread checklist", status: "pending" }] });
  const [updated] = runPlanUpdates(f, [{ steps: [{ text: "Project checklist", status: "pending" }] }]);
  assert.equal(updated.threadId, "");
  assert.equal(updated.projectRoot, f.project);
  assert.equal(f.board.getBoardSnapshot({ projectRoot: f.project }).steps[0].text, "Project checklist");
  const [cleared] = runPlanUpdates(f, [{ clear: true }]);
  assert.equal(cleared.deleted, 1);
  assert.deepEqual(f.board.getBoardSnapshot({ projectRoot: f.project }).steps, []);
  assert.equal(f.snapshot().steps[0].text, "Keep the thread checklist");
});

test("parseRemoteQuotaMirror validates schema, environmentId, TTL, clock skew, and whitelists AGY windows", () => {
  const ttl = 30 * 60_000;
  const now = Date.parse("2026-11-28T12:00:00.000Z");
  const dom = renderer(["parseRemoteQuotaMirror"], { HUD_QUOTA_SNAPSHOT_TTL_MS: ttl });
  const makeMirror = (overrides = {}) => JSON.stringify({
    schemaVersion: 1,
    source: "hub-quota-mirror",
    environmentId: envB.toUpperCase(),
    updatedAt: new Date(now - 60_000).toISOString(),
    providers: [
      {
        instanceId: "antigravity",
        driver: "antigravity",
        displayName: "Antigravity",
        injected: "<script>alert(1)</script>",
        usageLimits: {
          checkedAt: new Date(now - 30_000).toISOString(),
          windows: [
            {
              id: "gemini-5h",
              kind: "session",
              label: "Gemini 5h",
              usedPercent: 42,
              resetsAt: new Date(now + 3600_000).toISOString(),
              windowDurationMins: 300,
              evilField: "drop-me",
            },
            { id: "bad-pct", usedPercent: 150 },
            { id: "neg-pct", usedPercent: -5 },
          ],
        },
      },
      {
        instanceId: "codex-main",
        driver: "codex",
        usageLimits: { windows: [{ id: "weekly", usedPercent: 10 }] },
      },
    ],
    ...overrides,
  });

  const valid = plain(dom.parseRemoteQuotaMirror(makeMirror(), envB, now));
  assert.equal(valid.length, 1, "only antigravity driver is accepted");
  assert.equal(valid[0].driver, "antigravity");
  assert.equal(valid[0].instanceId, "antigravity");
  assert.equal(valid[0].injected, undefined, "unknown provider fields are stripped");
  assert.equal(valid[0].usageLimits.windows.length, 1, "invalid usedPercent windows are dropped");
  assert.deepEqual(Object.keys(valid[0].usageLimits.windows[0]).sort(), ["id", "kind", "label", "resetsAt", "usedPercent", "windowDurationMins"]);
  assert.equal(valid[0].usageLimits.windows[0].usedPercent, 42);
  assert.equal(valid[0].usageLimits.windows[0].windowDurationMins, 300);

  // Reject cross-environment leak, wrong schema/source, expired TTL, future skew, oversized payload, bad checkedAt
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror(), envA, now)), [], "must block cross-environment quota leak");
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror({ schemaVersion: 2 }), envB, now)), []);
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror({ source: "other" }), envB, now)), []);
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror({ updatedAt: new Date(now - ttl).toISOString() }), envB, now)), [], "expired updatedAt must be rejected");
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror({ updatedAt: new Date(now + 5 * 60_000 + 1000).toISOString() }), envB, now)), [], "future skew >5m must be rejected");
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror({
    providers: [{
      instanceId: "antigravity", driver: "antigravity",
      usageLimits: { checkedAt: new Date(now - ttl).toISOString(), windows: [{ id: "w1", usedPercent: 20 }] },
    }],
  }), envB, now)), [], "expired checkedAt must be rejected");
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror({
    providers: [{
      instanceId: "antigravity", driver: "antigravity",
      usageLimits: { checkedAt: new Date(now + 6 * 60_000).toISOString(), windows: [{ id: "w1", usedPercent: 20 }] },
    }],
  }), envB, now)), [], "future checkedAt must be rejected");
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror("x".repeat(65537), envB, now)), [], "oversized snapshot must be rejected");
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror("{not json", envB, now)), []);
  assert.deepEqual(plain(dom.parseRemoteQuotaMirror(makeMirror(), "", now)), []);
});

test("readHudQuotaProviders merges remote mirror AGY on remote envs, yields to native AGY, and stays isolated", () => {
  const ttl = 30 * 60_000;
  const now = 1_700_000_000_000;
  const remoteMap = new Map();
  const globals = {
    hudQuotaSnapshots: new Map(),
    remoteExternalQuotaByEnv: remoteMap,
    hudLocalQuotaEnvironmentId: envA,
    HUD_QUOTA_SNAPSHOT_TTL_MS: ttl,
  };
  const dom = renderer(["toEpochMs", "hudUsageSources", "mergeUsageLimitProviders", "readHudQuotaProviders", "getValidRemoteExternalQuotas"], globals);
  const localExt = [provider("antigravity", "antigravity", [quota(15, { id: "gemini-wk", label: "Local AGY" })])];
  const remoteMirrorAgy = [provider("antigravity", "antigravity", [quota(72, { id: "gemini-wk", label: "Remote AGY" })])];
  remoteMap.set(envB.toLowerCase(), { providers: remoteMirrorAgy, fetchedAt: now, observedAt: now });

  // getValidRemoteExternalQuotas enforces env isolation and TTL
  assert.deepEqual(plain(dom.getValidRemoteExternalQuotas(envA, now)), [], "local env must never read remote cache");
  assert.equal(plain(dom.getValidRemoteExternalQuotas(envB, now)).length, 1);
  assert.deepEqual(plain(dom.getValidRemoteExternalQuotas(envB, now + ttl)), [], "expired remote cache must be purged");

  // Remote env without native AGY merges remote mirror alongside remote native codex (never local external)
  const remoteCodex = { providers: [provider("codex-remote", "codex", [quota(30)])] };
  const mergedRemote = plain(dom.readHudQuotaProviders(remoteCodex, envB, envA, localExt, now, remoteMirrorAgy));
  assert.deepEqual(mergedRemote.map((p) => [p.instanceId, p.usageLimits.windows[0].usedPercent]), [
    ["codex-remote", 30],
    ["antigravity", 72],
  ]);

  // Native remote AGY (even under a different instanceId) takes precedence and remote mirror yields
  const remoteWithNativeAgy = { providers: [provider("agy-main", "antigravity", [quota(25, { id: "gemini-wk", label: "Native Remote AGY" })])] };
  const nativePreferred = plain(dom.readHudQuotaProviders(remoteWithNativeAgy, envB, envA, localExt, now, remoteMirrorAgy));
  assert.deepEqual(nativePreferred.map((p) => [p.instanceId, p.usageLimits.windows[0].usedPercent]), [
    ["agy-main", 25],
  ]);

  // Local env ignores remoteExternalProviders and keeps 5-arg behavior
  const localResult = plain(dom.readHudQuotaProviders({ providers: [provider("codex", "codex", [quota(10)])] }, envA, envA, localExt, now, remoteMirrorAgy));
  assert.deepEqual(localResult.map((p) => [p.instanceId, p.usageLimits.windows[0].usedPercent]), [
    ["codex", 10],
    ["antigravity", 15],
  ]);
});

test("refreshExternalQuotas skips local quota:external on confirmed remote envs and never polls remote mirror via projects.readFile", async () => {
  let currentEnv = envB;
  let currentRoute = `/${envB}/thread-remote`;
  const localRpcCalls = [];
  const remoteRpcCalls = [];
  let renderRingCount = 0;
  let layoutSyncCount = 0;

  const globals = {
    disposed: false,
    document: { hidden: false },
    latestStats: null,
    externalQuotaProviders: [],
    hudLocalQuotaEnvironmentId: "",
    externalQuotaFetchedAt: 0,
    externalQuotaInFlight: null,
    externalQuotaNeedsRecheck: false,
    externalQuotaPendingTimer: null,
    externalQuotaPendingRetries: 0,
    agyManualState: { canProbe: false, cooldownUntil: null, latched: false, probing: false },
    agyManualPendingTimer: null,
    agyManualPendingRetries: 0,
    lastExternalQuotaEnvId: "",
    lastLocalHasNativeAgy: false,
    externalQuotaSkippedLocalAgy: false,
    remoteExternalQuotaByEnv: new Map(),
    remoteExternalQuotaInFlight: new Set(),
    remoteExternalQuotaLastFetchAt: new Map(),
    REMOTE_EXTERNAL_QUOTA_POLL_MS: 60_000,
    EXTERNAL_QUOTA_PENDING_MAX_RETRIES: 3,
    EXTERNAL_QUOTA_PENDING_DELAY_MS: 6_000,
    HUD_QUOTA_SNAPSHOT_TTL_MS: 30 * 60_000,
    hudQuotaSnapshots: new Map(),
    getRouteHint: () => currentRoute,
    readLiveT3State: () => ({ environmentId: currentEnv, usage: null }),
    getHudRemoteProject: ({ environmentId, threadId }) => ({ environmentId, threadId, projectRoot: "/studio/project" }),
    computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null }),
    renderQuotaRing: () => { renderRingCount += 1; },
    scheduleLayoutSync: () => { layoutSyncCount += 1; },
    setTimeout,
    clearTimeout,
    window: {
      __t3HubRpc: async (action, payload) => {
        localRpcCalls.push({ action, payload: plain(payload) });
        return { ok: true, providers: [], t3EnvironmentId: envA, agyCanProbe: true, agyCooldownUntil: null, agyLatched: false };
      },
      __t3HudRemoteRpc: async (envId, tag, payload, timeoutMs) => {
        remoteRpcCalls.push({ envId, tag, payload, timeoutMs });
        return { ok: true, value: { contents: "" } };
      },
    },
  };

  const dom = renderer([
    "toEpochMs",
    "extractLastThreadIdFromHint",
    "hudUsageSources",
    "mergeUsageLimitProviders",
    "clearExternalQuotaPendingTimer",
    "clearAgyManualPendingTimer",
    "syncAgyManualStateFromResponse",
    "isConfirmedLocalQuotaEnv",
    "parseRemoteQuotaMirror",
    "getValidRemoteExternalQuotas",
    "refreshRemoteExternalQuotas",
    "hasNativeAgyQuotaWindows",
    "readExternalQuotaObservation",
    "quotaObservationChanged",
    "refreshExternalQuotas",
  ], globals);

  // First call with unknown local env discovers envA via quota:external; remote mirror polling via projects.readFile is disabled
  dom.refreshExternalQuotas();
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(localRpcCalls.length, 1);
  assert.equal(localRpcCalls[0].payload.manualAgyProbe, undefined, "regular refreshExternalQuotas must NEVER send manualAgyProbe:true");
  assert.equal(remoteRpcCalls.length, 0, "remote env must NOT poll .t3-hub/quota/snapshot.json via projects.readFile");
  assert.deepEqual(plain(dom.getValidRemoteExternalQuotas(envB)), []);
  assert.ok(renderRingCount >= 1 && layoutSyncCount >= 1);

  // Subsequent calls (including direct refreshRemoteExternalQuotas) while on remote envB must make ZERO local or remote RPCs
  dom.refreshExternalQuotas();
  dom.refreshExternalQuotas(true);
  dom.refreshRemoteExternalQuotas(true);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(localRpcCalls.length, 1, "must NOT call local quota:external while on confirmed remote env");
  assert.equal(remoteRpcCalls.length, 0, "must NEVER invoke projects.readFile for remote quota mirror");

  // Switching back to local envA immediately triggers local quota:external (still without manualAgyProbe:true) and syncs agyManualState
  currentEnv = envA;
  currentRoute = `/${envA}/thread-local`;
  dom.refreshExternalQuotas();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(localRpcCalls.length, 2, "switching back to local must trigger local refresh immediately");
  assert.equal(localRpcCalls[1].payload.manualAgyProbe, undefined, "local refreshExternalQuotas must NEVER send manualAgyProbe:true");
  assert.equal(globals.agyManualState.canProbe, true);
});

test("cold-start unknown route sends skipLocalAgy:true and rechecks immediately on local switch; cold-start remote preserves agySkippedRemote without mirror polling", async () => {
  // Case 1: Cold start with unrecognized route (environmentId: "") -> sends skipLocalAgy: true, then resolves while switched to local envA -> immediate recheck without skipLocalAgy
  let currentEnv1 = "";
  const localCalls1 = [];
  let resolveFirst;
  const globals1 = {
    disposed: false,
    document: { hidden: false },
    latestStats: null,
    externalQuotaProviders: [],
    hudLocalQuotaEnvironmentId: "",
    externalQuotaFetchedAt: 0,
    externalQuotaInFlight: null,
    externalQuotaNeedsRecheck: false,
    externalQuotaPendingTimer: null,
    externalQuotaPendingRetries: 0,
    agyManualState: { canProbe: false, cooldownUntil: null, latched: false, probing: false },
    agyManualPendingTimer: null,
    agyManualPendingRetries: 0,
    lastExternalQuotaEnvId: "",
    lastLocalHasNativeAgy: false,
    externalQuotaSkippedLocalAgy: false,
    remoteExternalQuotaByEnv: new Map(),
    remoteExternalQuotaInFlight: new Set(),
    remoteExternalQuotaLastFetchAt: new Map(),
    REMOTE_EXTERNAL_QUOTA_POLL_MS: 60_000,
    EXTERNAL_QUOTA_PENDING_MAX_RETRIES: 3,
    EXTERNAL_QUOTA_PENDING_DELAY_MS: 6_000,
    HUD_QUOTA_SNAPSHOT_TTL_MS: 30 * 60_000,
    hudQuotaSnapshots: new Map(),
    getRouteHint: () => currentEnv1 ? `/${currentEnv1}/thread-1` : "/new",
    readLiveT3State: () => ({ environmentId: currentEnv1, usage: null }),
    getHudRemoteProject: () => null,
    computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null }),
    renderQuotaRing: () => {},
    scheduleLayoutSync: () => {},
    setTimeout,
    clearTimeout,
    window: {
      __t3HubRpc: (action, payload) => {
        localCalls1.push({ action, payload: plain(payload) });
        if (localCalls1.length === 1) {
          return new Promise((resolve) => { resolveFirst = resolve; });
        }
        return Promise.resolve({
          ok: true,
          t3EnvironmentId: envA,
          agyCanProbe: true,
          providers: [provider("antigravity", "antigravity", [quota(12, { id: "gemini-5h", windowDurationMins: 300 })])],
        });
      },
      __t3HudRemoteRpc: async () => ({ ok: true, value: { contents: null } }),
    },
  };
  const dom1 = renderer([
    "toEpochMs",
    "extractLastThreadIdFromHint",
    "hudUsageSources",
    "mergeUsageLimitProviders",
    "clearExternalQuotaPendingTimer",
    "clearAgyManualPendingTimer",
    "syncAgyManualStateFromResponse",
    "isConfirmedLocalQuotaEnv",
    "parseRemoteQuotaMirror",
    "getValidRemoteExternalQuotas",
    "refreshRemoteExternalQuotas",
    "hasNativeAgyQuotaWindows",
    "readExternalQuotaObservation",
    "quotaObservationChanged",
    "refreshExternalQuotas",
  ], globals1);

  dom1.refreshExternalQuotas();
  assert.equal(localCalls1.length, 1);
  assert.equal(localCalls1[0].payload.skipLocalAgy, true, "cold start with empty environmentId must send skipLocalAgy: true");
  assert.equal(localCalls1[0].payload.manualAgyProbe, undefined);
  // Route resolves to local envA before identity probe completes
  currentEnv1 = envA;
  resolveFirst({ ok: true, providers: [], t3EnvironmentId: envA });
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(localCalls1.length, 2, "must immediately recheck local quota after skipLocalAgy cold start lands on local env");
  assert.equal(localCalls1[1].payload.skipLocalAgy, undefined);
  assert.equal(localCalls1[1].payload.manualAgyProbe, undefined);
  assert.equal(localCalls1[1].payload.environmentId, envA);

  // Case 2: Cold start directly on remote envB -> sends environmentId: envB (no skipLocalAgy, no manualAgyProbe), preserves local AGY on agySkippedRemote: true, and makes ZERO remote mirror readFile calls
  const existingLocalAgy = provider("antigravity", "antigravity", [quota(10, { id: "gemini-weekly" })]);
  const localCalls2 = [];
  const remoteCalls2 = [];
  const globals2 = {
    disposed: false,
    document: { hidden: false },
    latestStats: null,
    externalQuotaProviders: [existingLocalAgy],
    hudLocalQuotaEnvironmentId: "",
    externalQuotaFetchedAt: 0,
    externalQuotaInFlight: null,
    externalQuotaNeedsRecheck: false,
    externalQuotaPendingTimer: null,
    externalQuotaPendingRetries: 0,
    agyManualState: { canProbe: false, cooldownUntil: null, latched: false, probing: false },
    agyManualPendingTimer: null,
    agyManualPendingRetries: 0,
    lastExternalQuotaEnvId: "",
    lastLocalHasNativeAgy: false,
    externalQuotaSkippedLocalAgy: false,
    remoteExternalQuotaByEnv: new Map(),
    remoteExternalQuotaInFlight: new Set(),
    remoteExternalQuotaLastFetchAt: new Map(),
    REMOTE_EXTERNAL_QUOTA_POLL_MS: 60_000,
    EXTERNAL_QUOTA_PENDING_MAX_RETRIES: 3,
    EXTERNAL_QUOTA_PENDING_DELAY_MS: 6_000,
    HUD_QUOTA_SNAPSHOT_TTL_MS: 30 * 60_000,
    hudQuotaSnapshots: new Map(),
    getRouteHint: () => `/${envB}/thread-remote`,
    readLiveT3State: () => ({ environmentId: envB, usage: null }),
    getHudRemoteProject: ({ environmentId, threadId }) => (
      environmentId === envB && threadId === "thread-remote"
        ? { environmentId, threadId, projectRoot: "/studio/workspace" }
        : null
    ),
    computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null }),
    renderQuotaRing: () => {},
    scheduleLayoutSync: () => {},
    setTimeout,
    clearTimeout,
    window: {
      __t3HubRpc: async (action, payload) => {
        localCalls2.push({ action, payload: plain(payload) });
        return {
          ok: true,
          t3EnvironmentId: envA,
          agySkippedRemote: true,
          providers: [provider("devin", "devin", [quota(5)])],
        };
      },
      __t3HudRemoteRpc: async (envId, tag, payload) => {
        remoteCalls2.push({ envId, tag, payload: plain(payload) });
        return { ok: true, value: { contents: "" } };
      },
    },
  };
  const dom2 = renderer([
    "toEpochMs",
    "extractLastThreadIdFromHint",
    "hudUsageSources",
    "mergeUsageLimitProviders",
    "clearExternalQuotaPendingTimer",
    "clearAgyManualPendingTimer",
    "syncAgyManualStateFromResponse",
    "isConfirmedLocalQuotaEnv",
    "parseRemoteQuotaMirror",
    "getValidRemoteExternalQuotas",
    "refreshRemoteExternalQuotas",
    "hasNativeAgyQuotaWindows",
    "readExternalQuotaObservation",
    "quotaObservationChanged",
    "refreshExternalQuotas",
  ], globals2);

  dom2.refreshExternalQuotas();
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(localCalls2.length, 1);
  assert.equal(localCalls2[0].payload.environmentId, envB);
  assert.equal(localCalls2[0].payload.skipLocalAgy, undefined);
  assert.equal(localCalls2[0].payload.manualAgyProbe, undefined);
  assert.ok(globals2.externalQuotaProviders.some((p) => p.driver === "antigravity"), "agySkippedRemote: true must preserve cached local AGY state");
  assert.equal(remoteCalls2.length, 0, "remote env must NOT poll .t3-hub/quota/snapshot.json via projects.readFile");
  assert.deepEqual(plain(dom2.getValidRemoteExternalQuotas(envB)), []);
});

test("only triggerManualAgyQuotaProbe sends manualAgyProbe:true, enforces guards, and runs bounded 4x4000ms read-only follow-ups on pending", async () => {
  let currentEnv = envA;
  let currentUsage = { providers: [] };
  const rpcCalls = [];
  const timers = [];
  const popoverRenders = [];
  let nextResponse = { ok: true, providers: [], t3EnvironmentId: envA, agyCanProbe: true, agyCooldownUntil: null, agyLatched: false };

  const globals = {
    disposed: false,
    document: { hidden: false },
    latestStats: null,
    externalQuotaProviders: [],
    hudLocalQuotaEnvironmentId: envA,
    externalQuotaFetchedAt: 0,
    externalQuotaInFlight: null,
    externalQuotaNeedsRecheck: false,
    externalQuotaPendingTimer: null,
    externalQuotaPendingRetries: 0,
    agyManualState: { canProbe: true, cooldownUntil: null, latched: false, probing: false, lastError: null },
    agyManualProbeSeq: 0,
    agyManualPendingTimer: null,
    agyManualPendingRetries: 0,
    lastExternalQuotaEnvId: "",
    lastLocalHasNativeAgy: false,
    externalQuotaSkippedLocalAgy: false,
    EXTERNAL_QUOTA_PENDING_MAX_RETRIES: 3,
    EXTERNAL_QUOTA_PENDING_DELAY_MS: 6_000,
    AGY_MANUAL_PENDING_MAX_RETRIES: 4,
    AGY_MANUAL_PENDING_DELAY_MS: 4_000,
    currentPopoverMode: "quota",
    currentPopoverProvider: "antigravity:manual",
    popover: { classList: { contains: (cls) => cls === "visible" } },
    renderQuotaRingPopover: (id) => { popoverRenders.push({ id, probing: globals.agyManualState.probing }); },
    readLiveT3State: () => ({ environmentId: currentEnv, usage: currentUsage }),
    computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null }),
    renderQuotaRing: () => {},
    scheduleLayoutSync: () => {},
    setTimeout: (fn, ms) => {
      const entry = { id: timers.length + 1, fn, ms, cleared: false };
      timers.push(entry);
      return entry.id;
    },
    clearTimeout: (id) => {
      const entry = timers.find((t) => t.id === id);
      if (entry) entry.cleared = true;
    },
    window: {
      __t3HubRpc: (action, payload) => {
        rpcCalls.push({ action, payload: plain(payload) });
        return Promise.resolve(typeof nextResponse === "function" ? nextResponse(payload) : nextResponse);
      },
    },
  };

  const dom = renderer([
    "toEpochMs",
    "hudUsageSources",
    "mergeUsageLimitProviders",
    "clearExternalQuotaPendingTimer",
    "clearAgyManualPendingTimer",
    "invalidateAgyManualProbe",
    "isCurrentAgyManualProbe",
    "syncAgyManualStateFromResponse",
    "isConfirmedLocalQuotaEnv",
    "refreshRemoteExternalQuotas",
    "hasNativeAgyQuotaWindows",
    "readExternalQuotaObservation",
    "quotaObservationChanged",
    "refreshExternalQuotas",
    "scheduleAgyManualPendingPoll",
    "triggerManualAgyQuotaProbe",
  ], globals);

  // Regular refreshExternalQuotas(true) must NEVER send manualAgyProbe:true
  dom.refreshExternalQuotas(true);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(rpcCalls.length, 1);
  assert.equal(rpcCalls[0].payload.manualAgyProbe, undefined);

  // Guard 1: remote environment -> no RPC
  currentEnv = envB;
  dom.triggerManualAgyQuotaProbe();
  assert.equal(rpcCalls.length, 1, "remote env must block manual AGY probe");

  // Guard 2: native AGY quota already present -> no RPC
  currentEnv = envA;
  currentUsage = { providers: [provider("antigravity", "antigravity", [quota(25)])] };
  dom.triggerManualAgyQuotaProbe();
  assert.equal(rpcCalls.length, 1, "native AGY must block manual AGY probe");

  // Guard 3: cooldown active -> no RPC
  currentUsage = { providers: [] };
  globals.agyManualState.cooldownUntil = Date.now() + 120_000;
  dom.triggerManualAgyQuotaProbe();
  assert.equal(rpcCalls.length, 1, "active cooldown must block manual AGY probe");
  globals.agyManualState.cooldownUntil = null;

  // Eligible manual click with pending:true -> sends manualAgyProbe:true, re-renders popover as probing immediately,
  // then runs bounded read-only follow-ups at 4000ms WITHOUT manualAgyProbe:true and stops as soon as new data arrives
  let pollCount = 0;
  const freshAgy = provider("antigravity", "antigravity", [quota(33, { id: "gem-wk", label: "Gemini · Weekly" })], Date.now());
  nextResponse = (payload) => {
    if (payload.manualAgyProbe === true) {
      return { ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true, agyCooldownUntil: Date.now() + 300_000, agyLatched: false };
    }
    pollCount += 1;
    if (pollCount === 1) {
      return { ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true, agyCooldownUntil: Date.now() + 300_000, agyLatched: false };
    }
    return { ok: true, providers: [freshAgy], pending: false, t3EnvironmentId: envA, agyCanProbe: true, agyCooldownUntil: Date.now() + 300_000, agyLatched: false };
  };

  popoverRenders.length = 0;
  dom.triggerManualAgyQuotaProbe();
  assert.equal(globals.agyManualState.probing, true);
  assert.equal(popoverRenders.length, 1);
  assert.equal(popoverRenders[0].probing, true, "popover must re-render immediately in probing state");
  // Guard 4: second click while probing -> ignored
  dom.triggerManualAgyQuotaProbe();
  assert.equal(rpcCalls.length, 2, "duplicate click while probing must be ignored");
  assert.deepEqual(rpcCalls[1].payload, { environmentId: envA, manualAgyProbe: true });

  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(timers.length, 1);
  assert.equal(timers[0].ms, 4000);

  // Tick 1: still pending -> schedules tick 2 without manualAgyProbe:true
  timers[0].fn();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(rpcCalls.length, 3);
  assert.equal(rpcCalls[2].payload.manualAgyProbe, undefined, "follow-up poll must be read-only (no manualAgyProbe:true)");
  assert.equal(rpcCalls[2].payload.force, undefined);
  assert.equal(timers.length, 2);
  assert.equal(timers[1].ms, 4000);

  // Tick 2: returns fresh AGY data & pending:false -> stops timer and clears probing
  timers[1].fn();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(rpcCalls.length, 4);
  assert.equal(rpcCalls[3].payload.manualAgyProbe, undefined);
  assert.equal(timers.length, 2, "must stop scheduling follow-up timers once pending ends or data arrives");
  assert.equal(globals.agyManualState.probing, false);
  assert.equal(globals.externalQuotaProviders.length, 1);

  // Persistent pending:true stops cleanly after max 4 read-only follow-ups (1 manual + 4 read-only)
  globals.agyManualState.cooldownUntil = null;
  globals.externalQuotaProviders = [];
  const startCalls = rpcCalls.length;
  const startTimers = timers.length;
  nextResponse = () => ({ ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true, agyCooldownUntil: null, agyLatched: false });
  dom.triggerManualAgyQuotaProbe();
  await new Promise((resolve) => setImmediate(resolve));
  for (let i = 0; i < 4; i++) {
    const t = timers[startTimers + i];
    assert.ok(t && t.ms === 4000, `follow-up timer #${i + 1} must use 4000ms interval`);
    t.fn();
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.equal(timers.length - startTimers, 4, "must cap manual pending follow-up at 4 timers");
  assert.equal(rpcCalls.length - startCalls, 5, "1 manual probe + 4 read-only follow-ups");
  assert.equal(rpcCalls[startCalls].payload.manualAgyProbe, true);
  for (let i = 1; i <= 4; i++) {
    assert.equal(rpcCalls[startCalls + i].payload.manualAgyProbe, undefined);
  }
  assert.equal(globals.agyManualState.probing, false);

  // Source contract: popover click listener routes [data-hud-agy-probe] to triggerManualAgyQuotaProbe(),
  // and visibilitychange invalidates in-flight manual probes and cleans up on dispose.
  assert.match(source, /closest\?\.\("\[data-hud-agy-probe\]"\)/);
  assert.match(source, /triggerManualAgyQuotaProbe\(\)/);
  assert.match(source, /document\.addEventListener\("visibilitychange", onHudVisibilityChange\)/);
  assert.match(source, /document\.removeEventListener\("visibilitychange", onHudVisibilityChange\)/);
});

test("manual AGY probe counterexamples: stale request A never disrupts B, hidden/remote drops late pending, and RPC/follow-up errors surface cleanly while preserving cached quota", async () => {
  let currentEnv = envA;
  let currentUsage = { providers: [] };
  const rpcCalls = [];
  const timers = [];
  const popoverRenders = [];
  let rpcHandler = () => Promise.resolve({ ok: true, providers: [], t3EnvironmentId: envA });

  const cachedAgy = provider("antigravity", "antigravity", [
    quota(22, { id: "gem-wk", label: "Gemini · Weekly", windowDurationMins: 10080 }),
  ], Date.now() - 120_000);

  const globals = {
    disposed: false,
    document: { hidden: false },
    hudLang: "zh",
    latestStats: null,
    externalQuotaProviders: [cachedAgy],
    hudLocalQuotaEnvironmentId: envA,
    externalQuotaFetchedAt: 0,
    externalQuotaInFlight: null,
    externalQuotaNeedsRecheck: false,
    externalQuotaPendingTimer: null,
    externalQuotaPendingRetries: 0,
    agyManualState: { canProbe: true, cooldownUntil: null, latched: false, probing: false, lastError: null },
    agyManualProbeSeq: 0,
    agyManualPendingTimer: null,
    agyManualPendingRetries: 0,
    lastExternalQuotaEnvId: "",
    lastLocalHasNativeAgy: false,
    externalQuotaSkippedLocalAgy: false,
    EXTERNAL_QUOTA_PENDING_MAX_RETRIES: 3,
    EXTERNAL_QUOTA_PENDING_DELAY_MS: 6_000,
    AGY_MANUAL_PENDING_MAX_RETRIES: 4,
    AGY_MANUAL_PENDING_DELAY_MS: 4_000,
    currentPopoverMode: "quota",
    currentPopoverProvider: "antigravity:gemini",
    popover: { classList: { contains: (cls) => cls === "visible" } },
    renderQuotaRingPopover: (id) => {
      popoverRenders.push({
        id,
        probing: globals.agyManualState.probing,
        lastError: globals.agyManualState.lastError ? { ...globals.agyManualState.lastError } : null,
      });
    },
    readLiveT3State: () => ({ environmentId: currentEnv, usage: currentUsage }),
    computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null }),
    renderQuotaRing: () => {},
    scheduleLayoutSync: () => {},
    setTimeout: (fn, ms) => {
      const entry = { id: timers.length + 1, fn, ms, cleared: false };
      timers.push(entry);
      return entry.id;
    },
    clearTimeout: (id) => {
      const entry = timers.find((t) => t.id === id);
      if (entry) entry.cleared = true;
    },
    window: {
      __t3HubRpc: (action, payload) => {
        rpcCalls.push({ action, payload: plain(payload) });
        return rpcHandler(payload);
      },
    },
  };

  const dom = renderer([
    "toEpochMs",
    "hudUsageSources",
    "mergeUsageLimitProviders",
    "clearExternalQuotaPendingTimer",
    "clearAgyManualPendingTimer",
    "invalidateAgyManualProbe",
    "isCurrentAgyManualProbe",
    "syncAgyManualStateFromResponse",
    "isConfirmedLocalQuotaEnv",
    "refreshRemoteExternalQuotas",
    "hasNativeAgyQuotaWindows",
    "readExternalQuotaObservation",
    "quotaObservationChanged",
    "refreshExternalQuotas",
    "scheduleAgyManualPendingPoll",
    "triggerManualAgyQuotaProbe",
  ], globals);

  // Counterexample 1: Local request A -> switch remote -> back to local request B (pending:true) -> stale A resolves/rejects late
  let resolveA;
  rpcHandler = () => new Promise((resolve) => { resolveA = resolve; });
  dom.triggerManualAgyQuotaProbe();
  assert.equal(globals.agyManualState.probing, true);

  // Switch to remote invalidates A
  currentEnv = envB;
  dom.refreshExternalQuotas();
  assert.equal(globals.agyManualState.probing, false);

  // Return to local and start B (returns pending:true -> schedules follow-up timer)
  currentEnv = envA;
  rpcHandler = () => Promise.resolve({ ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true });
  dom.triggerManualAgyQuotaProbe();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(globals.agyManualState.probing, true);
  assert.equal(timers.length, 1);
  const timerB = timers[0];
  assert.equal(timerB.cleared, false);

  // Stale A resolves late (even with ok:false or ok:true pending:false) -> MUST NOT cancel B's timer or clear probing!
  resolveA({ ok: false, code: "STALE_A", error: "should be ignored" });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(timerB.cleared, false, "stale request A must NOT cancel B's pending follow-up timer");
  assert.equal(globals.agyManualState.probing, true, "stale request A must NOT prematurely unlock B's probing state");
  assert.equal(globals.agyManualState.lastError, null, "stale request A error must be dropped silently");

  // Also test stale rejection before finishing B
  let rejectStale;
  dom.invalidateAgyManualProbe();
  assert.equal(timerB.cleared, true);
  rpcHandler = () => new Promise((_, reject) => { rejectStale = reject; });
  dom.triggerManualAgyQuotaProbe();
  dom.invalidateAgyManualProbe();
  const timersBeforeB2 = timers.length;
  rpcHandler = () => Promise.resolve({ ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true });
  dom.triggerManualAgyQuotaProbe();
  await new Promise((resolve) => setImmediate(resolve));
  const timerB2 = timers[timersBeforeB2];
  assert.ok(timerB2 && !timerB2.cleared);
  rejectStale(new Error("stale timeout"));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(timerB2.cleared, false, "stale rejected A must NOT cancel B2's timer");
  assert.equal(globals.agyManualState.probing, true);
  assert.equal(globals.agyManualState.lastError, null);
  dom.invalidateAgyManualProbe();

  // Counterexample 2: Window becomes hidden (or switches to remote) while probe is in flight -> late pending:true schedules 0 timers & 0 read-only polls
  let resolveHidden;
  const timersBeforeHidden = timers.length;
  const callsBeforeHidden = rpcCalls.length;
  rpcHandler = () => new Promise((resolve) => { resolveHidden = resolve; });
  dom.triggerManualAgyQuotaProbe();
  assert.equal(rpcCalls.length, callsBeforeHidden + 1);
  globals.document.hidden = true;
  resolveHidden({ ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(timers.length, timersBeforeHidden, "hidden window must NOT schedule any follow-up timer");
  assert.equal(rpcCalls.length, callsBeforeHidden + 1, "hidden window must trigger 0 extra read-only polls");
  assert.equal(globals.agyManualState.probing, false);
  globals.document.hidden = false;

  // Same check when switching directly to remote envB before late pending:true response
  let resolveRemoteSwitch;
  const timersBeforeRemote = timers.length;
  const callsBeforeRemote = rpcCalls.length;
  rpcHandler = () => new Promise((resolve) => { resolveRemoteSwitch = resolve; });
  dom.triggerManualAgyQuotaProbe();
  currentEnv = envB;
  resolveRemoteSwitch({ ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true });
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(timers.length, timersBeforeRemote, "switched remote env must NOT schedule follow-up timers");
  assert.equal(rpcCalls.length, callsBeforeRemote + 1);
  assert.equal(globals.agyManualState.probing, false);
  currentEnv = envA;

  // Counterexample 3: { ok: false, code, error } and .catch(err) surface lastError, preserve cached AGY snapshot, and clear on next click
  globals.externalQuotaProviders = [cachedAgy];
  popoverRenders.length = 0;
  rpcHandler = () => Promise.resolve({ ok: false, code: "CLI_FAILED", error: "usage timeout <script>" });
  dom.triggerManualAgyQuotaProbe();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(globals.agyManualState.probing, false);
  assert.deepEqual(plain(globals.agyManualState.lastError), { code: "CLI_FAILED", message: "usage timeout <script>" });
  assert.equal(globals.externalQuotaProviders.length, 1, "cached AGY snapshot must be preserved on error");
  assert.equal(globals.externalQuotaProviders[0].usageLimits.windows[0].usedPercent, 22);
  assert.deepEqual(popoverRenders.at(-1).lastError, { code: "CLI_FAILED", message: "usage timeout <script>" });

  // Next click immediately clears old error before RPC completes, then .catch(err) surfaces transport timeout
  popoverRenders.length = 0;
  let rejectTimeout;
  rpcHandler = () => new Promise((_, reject) => { rejectTimeout = reject; });
  dom.triggerManualAgyQuotaProbe();
  assert.equal(globals.agyManualState.lastError, null, "next click must immediately clear previous error");
  assert.equal(popoverRenders[0].lastError, null);
  assert.equal(popoverRenders[0].probing, true);

  rejectTimeout(new Error("HUD RPC timed out"));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(globals.agyManualState.probing, false);
  assert.deepEqual(plain(globals.agyManualState.lastError), { code: null, message: "HUD RPC timed out" });
  assert.equal(globals.externalQuotaProviders.length, 1, "cached AGY snapshot must be preserved on rejected RPC");

  // Follow-up read-only poll returning { ok: false } also surfaces error, stops retries, and preserves cached snapshot
  const timersBeforePollErr = timers.length;
  rpcHandler = (payload) => payload.manualAgyProbe
    ? Promise.resolve({ ok: true, providers: [], pending: true, t3EnvironmentId: envA, agyCanProbe: true })
    : Promise.resolve({ ok: false, code: "POLL_FAILED", error: "backend unavailable" });
  dom.triggerManualAgyQuotaProbe();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(timers.length, timersBeforePollErr + 1);
  timers[timersBeforePollErr].fn();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(globals.agyManualState.probing, false);
  assert.equal(timers.length, timersBeforePollErr + 1, "failed follow-up must stop scheduling further retries");
  assert.deepEqual(plain(globals.agyManualState.lastError), { code: "POLL_FAILED", message: "backend unavailable" });
  assert.equal(globals.externalQuotaProviders.length, 1);

  // Subsequent successful probe clears lastError
  const refreshedAgy = provider("antigravity", "antigravity", [
    quota(18, { id: "gem-wk", label: "Gemini · Weekly", windowDurationMins: 10080 }),
  ], Date.now());
  rpcHandler = () => Promise.resolve({ ok: true, providers: [refreshedAgy], pending: false, t3EnvironmentId: envA, agyCanProbe: true });
  dom.triggerManualAgyQuotaProbe();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(globals.agyManualState.lastError, null);
  assert.equal(globals.agyManualState.probing, false);
  assert.equal(globals.externalQuotaProviders[0].usageLimits.windows[0].usedPercent, 18);
});
