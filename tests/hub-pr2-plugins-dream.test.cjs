"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const pluginsModule = require("../src/hub-plugins.cjs");
const { createPluginsManager, BUILTIN_MARKETPLACE_CATALOG } = pluginsModule;
const { createDreamScheduler } = require("../src/hub-dream-scheduler.cjs");
const memoryVaultModule = require("../src/memory-vault.cjs");
const { createSkillsManager } = require("../src/hub-skills.cjs");
const { resolveGlobalRuleTargets } = require("../src/hub-host-rules.cjs");

const FAKE_PLACEHOLDER_IDS = [
  "t3-universal-vault",
  "t3-embedded-codex",
  "t3-claude-companion",
  "t3-muse-brisk",
  "t3-agy-pheromone",
  "t3-pi-magpie-pack",
];

function makeFixture(t, label = "hub-pr2-") {
  const homeDir = fs.mkdtempSync(path.join(os.tmpdir(), label));
  t.after(() => fs.rmSync(homeDir, { recursive: true, force: true }));
  const hubDir = path.join(homeDir, ".t3", "hub");
  const projectRoot = path.join(homeDir, "project");
  fs.mkdirSync(projectRoot, { recursive: true });
  return { homeDir, hubDir, projectRoot };
}

function writeJson(file, value) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(value, null, 2) + "\n", "utf8");
}

function fakeTimerCounter() {
  let timeoutCalls = 0;
  let intervalCalls = 0;
  const timeouts = new Map();
  const intervals = new Map();
  let seq = 0;
  return {
    get timeoutCalls() { return timeoutCalls; },
    get intervalCalls() { return intervalCalls; },
    timeouts,
    intervals,
    setTimeout(fn, delay) {
      timeoutCalls++;
      const timer = { id: ++seq, fn, delay, unref() {} };
      timeouts.set(timer.id, timer);
      return timer;
    },
    setInterval(fn, delay) {
      intervalCalls++;
      const timer = { id: ++seq, fn, delay, unref() {} };
      intervals.set(timer.id, timer);
      return timer;
    },
    clearTimeout(timer) { if (timer) timeouts.delete(timer.id); },
    clearInterval(timer) { if (timer) intervals.delete(timer.id); },
  };
}

test("BUILTIN_MARKETPLACE_CATALOG is frozen empty and listPlugins/listCatalog exclude fake placeholders while preserving real plugins", (t) => {
  assert.equal(Array.isArray(BUILTIN_MARKETPLACE_CATALOG), true);
  assert.equal(BUILTIN_MARKETPLACE_CATALOG.length, 0);
  assert.equal(Object.isFrozen(BUILTIN_MARKETPLACE_CATALOG), true);

  const f = makeFixture(t, "hub-pr2-plugins-");
  const localInstalledDir = path.join(f.hubDir, "plugins", "real-local-plugin");
  writeJson(path.join(localInstalledDir, ".claude-plugin", "plugin.json"), {
    name: "real-local-plugin",
    title: "Real Local Plugin",
    version: "1.0.0",
  });
  const localMarketDir = path.join(f.homeDir, ".codex", "plugins", "cache", "acme", "real-market-plugin", "1.0.0");
  writeJson(path.join(localMarketDir, ".codex-plugin", "plugin.json"), {
    name: "real-market-plugin",
    title: "Real Market Plugin",
    version: "1.0.0",
  });

  const mgr = createPluginsManager({ homeDir: f.homeDir, hubDir: f.hubDir });
  const listed = mgr.listPlugins();
  const catalog = mgr.listCatalog();

  assert.equal(listed.ok, true);
  assert.equal(catalog.ok, true);
  assert.deepEqual(listed.BUILTIN_MARKETPLACE_CATALOG, []);

  const listedIds = listed.items.map((item) => item.id);
  const catalogIds = [...catalog.installed, ...catalog.marketplace].map((item) => item.id);
  for (const fakeId of FAKE_PLACEHOLDER_IDS) {
    assert.equal(listedIds.includes(fakeId), false, `listPlugins must not expose fake placeholder ${fakeId}`);
    assert.equal(catalogIds.includes(fakeId), false, `listCatalog must not expose fake placeholder ${fakeId}`);
  }

  assert.equal(listedIds.includes("t3-memory-vault"), true);
  assert.equal(listedIds.includes("real-local-plugin"), true);
  assert.equal(listedIds.includes("real-market-plugin"), true);
  assert.equal(catalog.installed.some((item) => item.id === "t3-memory-vault"), true);
  assert.equal(catalog.installed.some((item) => item.id === "real-local-plugin"), true);
  assert.equal(catalog.marketplace.some((item) => item.id === "real-market-plugin"), true);
  assert.equal(catalog.counts.installed, 2);
  assert.equal(catalog.counts.marketplace, 1);

  // Clean home without discovered local plugins: marketplace is strictly empty, only t3-memory-vault exists.
  const emptyFixture = makeFixture(t, "hub-pr2-plugins-empty-");
  const emptyMgr = createPluginsManager({ homeDir: emptyFixture.homeDir, hubDir: emptyFixture.hubDir });
  const emptyCatalog = emptyMgr.listCatalog();
  assert.deepEqual(emptyCatalog.installed.map((item) => item.id), ["t3-memory-vault"]);
  assert.deepEqual(emptyCatalog.marketplace, []);
  assert.equal(emptyCatalog.counts.marketplace, 0);
});

test("createDreamScheduler registers zero timers when dream.enabled === false and preserves mock-vault compatibility", () => {
  // Direct { enabled: false } from getDreamConfig()
  const timersDisabled = fakeTimerCounter();
  const disabledScheduler = createDreamScheduler({
    getVault: () => ({
      getDreamConfig: () => ({ enabled: false }),
      checkAndRunDueDream: async () => ({ ok: true, reason: "disabled" }),
    }),
    ...timersDisabled,
    isDisabled: () => false,
  });
  assert.equal(disabledScheduler.start(), false);
  assert.equal(timersDisabled.timeoutCalls, 0);
  assert.equal(timersDisabled.intervalCalls, 0);
  assert.equal(disabledScheduler.getStatus().started, false);
  assert.equal(disabledScheduler.getStatus().nextCheckAt, null);

  // Wrapped { config: { enabled: false } } shape
  const timersWrapped = fakeTimerCounter();
  const wrappedScheduler = createDreamScheduler({
    getVault: () => ({
      getDreamConfig: () => ({ config: { enabled: false } }),
      checkAndRunDueDream: async () => ({ ok: true, reason: "disabled" }),
    }),
    ...timersWrapped,
    isDisabled: () => false,
  });
  assert.equal(wrappedScheduler.start(), false);
  assert.equal(timersWrapped.timeoutCalls, 0);
  assert.equal(timersWrapped.intervalCalls, 0);

  // Toggling enabled false -> true later allows start() to succeed cleanly
  let dreamEnabled = false;
  const timersFlip = fakeTimerCounter();
  const flipScheduler = createDreamScheduler({
    getVault: () => ({
      getDreamConfig: () => ({ enabled: dreamEnabled }),
      checkAndRunDueDream: async () => ({ ok: true, reason: "not-due" }),
    }),
    ...timersFlip,
    isDisabled: () => false,
  });
  assert.equal(flipScheduler.start(), false);
  assert.equal(timersFlip.timeoutCalls + timersFlip.intervalCalls, 0);
  dreamEnabled = true;
  assert.equal(flipScheduler.start(), true);
  assert.equal(timersFlip.timeoutCalls, 1);
  assert.equal(timersFlip.intervalCalls, 1);
  flipScheduler.stop();

  // Compatibility: mock vault without getDreamConfig/getDreamStatus/getAutoDreamStatus/getDreamState still starts normally
  const timersCompat = fakeTimerCounter();
  const compatScheduler = createDreamScheduler({
    getVault: () => ({ checkAndRunDueDream: async () => ({ ok: true, reason: "not-due" }) }),
    ...timersCompat,
    isDisabled: () => false,
  });
  assert.equal(compatScheduler.start(), true);
  assert.equal(timersCompat.timeoutCalls, 1);
  assert.equal(timersCompat.intervalCalls, 1);
  compatScheduler.stop();

  // Compatibility: vault exposing only getDreamStatus (enabled: false) still registers zero timers
  const timersStatusOnly = fakeTimerCounter();
  const statusOnlyScheduler = createDreamScheduler({
    getVault: () => ({
      getDreamStatus: () => ({ scheduler: { enabled: false } }),
      checkAndRunDueDream: async () => ({ ok: true, reason: "disabled" }),
    }),
    ...timersStatusOnly,
    isDisabled: () => false,
  });
  assert.equal(statusOnlyScheduler.start(), false);
  assert.equal(timersStatusOnly.timeoutCalls, 0);
  assert.equal(timersStatusOnly.intervalCalls, 0);
});

test("real createMemoryVault instance with fake timers enforces zero timers when dream.enabled === false and starts after enabled: true", (t) => {
  const f = makeFixture(t, "hub-pr2-real-vault-dream-");
  const vault = memoryVaultModule.createMemoryVault({ homeDir: f.homeDir, hubDir: f.hubDir });
  assert.equal(vault.getDreamConfig().enabled, false);

  const timers = fakeTimerCounter();
  const scheduler = createDreamScheduler({
    getVault: () => vault,
    ...timers,
    isDisabled: () => false,
  });
  // Default enabled: false -> strictly 0 timers registered
  assert.equal(scheduler.start(), false);
  assert.equal(timers.timeoutCalls, 0);
  assert.equal(timers.intervalCalls, 0);
  assert.equal(scheduler.getStatus().started, false);
  assert.equal(scheduler.getStatus().nextCheckAt, null);

  // Enable config in isolated temp hub -> start() registers fake timers without executing any Dream model call, and stop() clears them
  const upd = vault.updateDreamConfig({ enabled: true });
  assert.equal(upd.ok, true);
  assert.equal(vault.getDreamConfig().enabled, true);
  assert.equal(scheduler.start(), true);
  assert.equal(timers.timeoutCalls, 1);
  assert.equal(timers.intervalCalls, 1);
  assert.equal(scheduler.getStatus().started, true);
  assert.equal(scheduler.stop(), true);
  assert.equal(timers.timeouts.size, 0);
  assert.equal(timers.intervals.size, 0);
  assert.equal(scheduler.getStatus().started, false);
});

test("memory-vault presets replace retired claude-sonnet-4-6 with claude-sonnet-5-5", (t) => {
  const f = makeFixture(t, "hub-pr2-presets-");
  const exportedPresets = memoryVaultModule.DREAM_AGENT_PRESETS;
  assert.ok(Array.isArray(exportedPresets) && exportedPresets.length > 0);
  assert.equal(JSON.stringify(exportedPresets).includes("claude-sonnet-4-6"), false);
  const exportedSonnet = exportedPresets.find((p) => p.id === "claude-sonnet");
  assert.ok(exportedSonnet);
  assert.equal(exportedSonnet.model, "claude-sonnet-5-5");
  assert.match(exportedSonnet.label, /claude-sonnet-5-5/);

  const vault = memoryVaultModule.createMemoryVault({ homeDir: f.homeDir, hubDir: f.hubDir });
  const state = vault.getDreamState();
  assert.equal(JSON.stringify(state.presets).includes("claude-sonnet-4-6"), false);
  const instanceSonnet = state.presets.find((p) => p.id === "claude-sonnet");
  assert.ok(instanceSonnet);
  assert.equal(instanceSonnet.model, "claude-sonnet-5-5");
  assert.match(instanceSonnet.label, /claude-sonnet-5-5/);
});

test("injectSoftRoute is read-only deprecated no-op and preserves validation and symlink guards", (t) => {
  const f = makeFixture(t, "hub-pr2-soft-route-");
  const mgr = createSkillsManager({ homeDir: f.homeDir, hubDir: f.hubDir });

  // Parameter validation still fails closed
  assert.throws(() => mgr.injectSoftRoute({}), /projectRoot required/);
  assert.throws(() => mgr.injectSoftRoute({ projectRoot: "" }), /projectRoot required/);
  assert.throws(() => mgr.injectSoftRoute({ projectRoot: path.join(f.homeDir, "missing-dir") }), /projectRoot required/);
  const plainFile = path.join(f.homeDir, "not-a-dir.txt");
  fs.writeFileSync(plainFile, "hello", "utf8");
  assert.throws(() => mgr.injectSoftRoute({ projectRoot: plainFile }), /projectRoot required/);

  // Existing directory without AGENTS.md: does not create AGENTS.md or backup
  const emptyRes = mgr.injectSoftRoute({ projectRoot: f.projectRoot });
  assert.deepEqual(emptyRes, {
    ok: true,
    deprecated: true,
    skipped: true,
    reason: "soft-route-deprecated",
    content: "",
    tokens: 0,
  });
  assert.equal(fs.existsSync(path.join(f.projectRoot, "AGENTS.md")), false);
  assert.equal(fs.existsSync(path.join(f.projectRoot, "AGENTS.md.bak-t3hub")), false);

  // Existing AGENTS.md: untouched bytes, zero backup, no memory-route injection
  const agentsPath = path.join(f.projectRoot, "AGENTS.md");
  const original = "# Project Rules\nKeep it clean.\n";
  fs.writeFileSync(agentsPath, original, "utf8");
  const res = mgr.injectSoftRoute({ projectRoot: f.projectRoot });
  assert.equal(res.ok, true);
  assert.equal(res.deprecated, true);
  assert.equal(res.skipped, true);
  assert.equal(res.reason, "soft-route-deprecated");
  assert.equal(res.content, original);
  assert.ok(res.tokens > 0);
  assert.equal(fs.readFileSync(agentsPath, "utf8"), original);
  assert.equal(fs.existsSync(agentsPath + ".bak-t3hub"), false);

  // Relative path is rejected
  assert.throws(() => mgr.injectSoftRoute({ projectRoot: "." }), /projectRoot required/);

  // Symlinked AGENTS.md (leaf symlink) is rejected safely without following or writing
  const symlinkProj = path.join(f.homeDir, "symlink-proj");
  fs.mkdirSync(symlinkProj, { recursive: true });
  const secretFile = path.join(f.homeDir, "outside-secret.md");
  fs.writeFileSync(secretFile, "OUTSIDE_LEAF_SECRET", "utf8");
  fs.symlinkSync(secretFile, path.join(symlinkProj, "AGENTS.md"));
  assert.throws(() => mgr.injectSoftRoute({ projectRoot: symlinkProj }), /规则文件不可安全读取/);
  assert.throws(() => mgr.getAgentsMd({ projectRoot: symlinkProj }), /规则文件不可安全读取/);
  assert.equal(fs.readFileSync(secretFile, "utf8"), "OUTSIDE_LEAF_SECRET");

  // Parent directory symlink pointing to outside directory with AGENTS.md must be rejected without leaking secret
  const outsideDir = path.join(f.homeDir, "outside-dir");
  fs.mkdirSync(outsideDir, { recursive: true });
  fs.writeFileSync(path.join(outsideDir, "AGENTS.md"), "OUTSIDE_PARENT_SECRET", "utf8");
  const parentSymlinkProj = path.join(f.homeDir, "parent-link-proj");
  fs.symlinkSync(outsideDir, parentSymlinkProj, "dir");
  assert.throws(() => mgr.injectSoftRoute({ projectRoot: parentSymlinkProj }), /规则文件不可安全读取/);
  assert.throws(() => mgr.getAgentsMd({ projectRoot: parentSymlinkProj }), /规则文件不可安全读取/);
  assert.equal(fs.readFileSync(path.join(outsideDir, "AGENTS.md"), "utf8"), "OUTSIDE_PARENT_SECRET");
});

test("hub-skills globalRulesTargets reuses hub-host-rules resolveGlobalRuleTargets", (t) => {
  const f = makeFixture(t, "hub-pr2-global-rules-");
  const agyRules = path.join(f.homeDir, ".t3", "userdata", "providers", "antigravity", "inst-a", "config", "rules", "AGENTS.md");
  for (const dir of [
    path.join(f.homeDir, ".codex"),
    path.join(f.homeDir, ".pi", "agent"),
    path.join(f.homeDir, ".config", "muse"),
    path.join(f.homeDir, ".claude"),
    path.dirname(agyRules),
  ]) {
    fs.mkdirSync(dir, { recursive: true });
  }
  const mgr = createSkillsManager({ homeDir: f.homeDir, hubDir: f.hubDir });
  const saved = mgr.saveAgentsMd({ target: "global", content: "# Shared Rule\n", expectedContent: "" });
  assert.equal(saved.ok, true);
  const expected = resolveGlobalRuleTargets({ homeDir: f.homeDir, hubDir: null, agyRuleTargets: [agyRules] });
  assert.deepEqual(saved.syncedTargets, expected);
});

test("UI and backend retire legacy worker-pro, inject-soft-route, and orchestratorMode passthrough while staying fail-closed", (t) => {
  const drawerSource = fs.readFileSync(path.resolve(__dirname, "../src/hub-drawer-ui.js"), "utf8");
  assert.match(drawerSource, /const builtinSubagents = new Set\(\["explorer", "worker", "frontend", "qa", "code-review"\]\);/);
  assert.equal(drawerSource.includes("worker-pro"), false, "drawer UI should remove retired worker-pro residue");
  assert.equal(drawerSource.includes("inject-soft-route"), false, "drawer UI should remove inject-soft-route button/action");
  assert.equal(drawerSource.includes("agentsMd:injectSoftRoute"), false, "drawer UI should remove injectSoftRoute RPC call");
  assert.equal(drawerSource.includes("orchestratorMode"), false, "drawer UI should remove retired orchestratorMode parsing/writing");

  // Run backend subagents:orchestration:update & agentsMd:injectSoftRoute in an isolated child process
  const f = makeFixture(t, "hub-pr2-backend-orch-");
  const backendPath = path.resolve(__dirname, "../src/backend.cjs");
  const script = `
    const assert = require("node:assert/strict");
    const fs = require("node:fs");
    const path = require("node:path");
    const backend = require(${JSON.stringify(backendPath)});
    const projectRoot = ${JSON.stringify(f.projectRoot)};
    const homeDir = ${JSON.stringify(f.homeDir)};
    (async () => {
      const initial = await backend.hubCall("subagents:orchestration:get", {});
      // Explicit non-off top-level orchestratorMode -> fail-closed
      const r1 = await backend.hubCall("subagents:orchestration:update", { orchestratorMode: "carbon", swarmMode: "on", expectedRevision: initial.modeRevision });
      assert.equal(r1.ok, false);
      assert.match(r1.error, /请选择/);

      // Nested bypass attempt: top-level non-off + nested patch -> still fail-closed
      const r2 = await backend.hubCall("subagents:orchestration:update", { orchestratorMode: "argon", patch: { swarmMode: "on" }, expectedRevision: initial.modeRevision });
      assert.equal(r2.ok, false);
      assert.match(r2.error, /请选择/);

      // Empty-string and null non-off orchestratorMode -> still fail-closed
      const r3 = await backend.hubCall("subagents:orchestration:update", { orchestratorMode: "", swarmMode: "on", expectedRevision: initial.modeRevision });
      assert.equal(r3.ok, false);
      assert.match(r3.error, /请选择/);
      const r3b = await backend.hubCall("subagents:orchestration:update", { orchestratorMode: null, swarmMode: "on", expectedRevision: initial.modeRevision });
      assert.equal(r3b.ok, false);
      assert.match(r3b.error, /请选择/);

      // P1 #1: Project-scoped update with valid expectedRevision + config.orchestratorMode="argon" AND patch.orchestratorMode="off"
      // Must fail-closed BEFORE merging config/patch and leave project config & AGENTS.md untouched
      const projAgents = path.join(projectRoot, "AGENTS.md");
      fs.writeFileSync(projAgents, "# Existing Project Rules\\n", "utf8");
      const projBefore = await backend.hubCall("subagents:orchestration:get", { scope: "project", projectRoot });
      const projCfgPath = path.join(projectRoot, ".t3-hub", "orchestration.json");
      const projCfgBefore = fs.existsSync(projCfgPath) ? fs.readFileSync(projCfgPath, "utf8") : null;
      const rProjConflict = await backend.hubCall("subagents:orchestration:update", {
        scope: "project",
        projectRoot,
        expectedRevision: projBefore.modeRevision,
        config: { orchestratorMode: "argon" },
        patch: { orchestratorMode: "off", swarmMode: "on" },
      });
      assert.equal(rProjConflict.ok, false, JSON.stringify(rProjConflict));
      assert.match(rProjConflict.error, /请选择/);
      assert.equal(fs.readFileSync(projAgents, "utf8"), "# Existing Project Rules\\n");
      assert.equal(fs.existsSync(projCfgPath) ? fs.readFileSync(projCfgPath, "utf8") : null, projCfgBefore);
      const projAfter = await backend.hubCall("subagents:orchestration:get", { scope: "project", projectRoot });
      assert.equal(projAfter.modeRevision, projBefore.modeRevision);

      // Legacy orchestratorMode: "off" is stripped and does not block valid swarmMode update
      const r4 = await backend.hubCall("subagents:orchestration:update", { orchestratorMode: "off", swarmMode: "off", expectedRevision: initial.modeRevision });
      assert.equal(r4.ok, true, JSON.stringify(r4));
      assert.equal((r4.config || r4).swarmMode, "off");
      assert.ok((r4.config || r4).orchestratorMode === undefined || (r4.config || r4).orchestratorMode === "off");

      // P1 #3 via backend RPC agentsMd:injectSoftRoute: both parent-dir symlink and leaf symlink must fail-closed without leaking external content
      const outsideDir = path.join(homeDir, "rpc-outside");
      fs.mkdirSync(outsideDir, { recursive: true });
      fs.writeFileSync(path.join(outsideDir, "AGENTS.md"), "RPC_PARENT_SECRET_TOKEN", "utf8");
      const parentLink = path.join(homeDir, "rpc-parent-link");
      fs.symlinkSync(outsideDir, parentLink, "dir");
      const rpcParent = await backend.hubCall("agentsMd:injectSoftRoute", { projectRoot: parentLink });
      assert.equal(rpcParent.ok, false, JSON.stringify(rpcParent));
      assert.equal(JSON.stringify(rpcParent).includes("RPC_PARENT_SECRET_TOKEN"), false);

      const leafLinkProj = path.join(homeDir, "rpc-leaf-proj");
      fs.mkdirSync(leafLinkProj, { recursive: true });
      const outsideLeaf = path.join(homeDir, "rpc-outside-leaf.md");
      fs.writeFileSync(outsideLeaf, "RPC_LEAF_SECRET_TOKEN", "utf8");
      fs.symlinkSync(outsideLeaf, path.join(leafLinkProj, "AGENTS.md"));
      const rpcLeaf = await backend.hubCall("agentsMd:injectSoftRoute", { projectRoot: leafLinkProj });
      assert.equal(rpcLeaf.ok, false, JSON.stringify(rpcLeaf));
      assert.equal(JSON.stringify(rpcLeaf).includes("RPC_LEAF_SECRET_TOKEN"), false);
    })().catch((err) => { console.error(err); process.exit(1); });
  `;
  const run = spawnSync(process.execPath, ["-e", script], {
    encoding: "utf8",
    timeout: 15000,
    env: {
      HOME: f.homeDir,
      T3_HUB_DIR: f.hubDir,
      T3CODE_HOME: path.join(f.homeDir, "userdata"),
      NODE_ENV: "test",
      NODE_TEST_CONTEXT: "1",
      PATH: process.env.PATH || "/usr/bin:/bin",
    },
  });
  assert.equal(run.error, undefined, run.stderr);
  assert.equal(run.status, 0, run.stderr);
});
