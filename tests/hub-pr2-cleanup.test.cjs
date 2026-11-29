"use strict";
const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const {
  createSubagentsManager,
  listModelCatalog,
  DEFAULT_SUBAGENTS,
  RETIRED_BUILTIN_SUBAGENT_IDS,
  AGY_MODELS,
  memoryInstruction,
  subagentInstruction,
} = require("../src/hub-subagents.cjs");

const REPO = path.resolve(__dirname, "..");

function makeFixture(t) {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-pr2a-"));
  const hub = path.join(home, ".t3", "hub");
  const project = path.join(home, "proj");
  fs.mkdirSync(hub, { recursive: true });
  fs.mkdirSync(project, { recursive: true });
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const mgr = createSubagentsManager({ homeDir: home, hubDir: hub });
  return { home, hub, project, mgr };
}

function setGlobalSwarm(f, swarmMode) {
  fs.writeFileSync(
    path.join(f.hub, "orchestration-config.json"),
    JSON.stringify({ policyVersion: 2, swarmMode, strictCommanderOnly: swarmMode === "on" }, null, 2) + "\n",
    "utf8"
  );
}

function runGuard(f, tool_input) {
  const res = spawnSync(process.execPath, [path.join(REPO, "scripts", "subagent-route-guard.mjs")], {
    input: JSON.stringify({ tool_name: "mcp__t3_code__delegate_task", cwd: f.project, tool_input }),
    encoding: "utf8",
    env: { ...process.env, HOME: f.home, T3_HUB_DIR: f.hub },
  });
  assert.equal(res.status, 0, res.stderr);
  return res.stdout.trim() ? JSON.parse(res.stdout).hookSpecificOutput : null;
}

describe("Issue #30 PR 2A: detox model catalog, 5 core roles, lean memory & non-overwriting guard", () => {
  it("DEFAULT_SUBAGENTS has exactly 5 core roles with zero -contributor and zero legacy/virtual roles", (t) => {
    const f = makeFixture(t);
    assert.equal(DEFAULT_SUBAGENTS.length, 5);
    assert.deepEqual(
      DEFAULT_SUBAGENTS.map((a) => a.id),
      ["explorer", "worker", "frontend", "qa", "code-review"]
    );

    const expected = {
      explorer: { role: "research", providerInstanceId: "muse", model: "muse-ember-1.0", effort: "max", memoryPolicy: "off" },
      worker: { role: "implementation", providerInstanceId: "muse", model: "muse-ember-1.0", effort: "max", memoryPolicy: "readwrite" },
      frontend: { role: "design", providerInstanceId: "antigravity", model: "gemini-4-neon", effort: "high", memoryPolicy: "readwrite" },
      qa: { role: "test", providerInstanceId: "codex", model: "gpt-6.2-sol", effort: "high", memoryPolicy: "off" },
      "code-review": { role: "review", providerInstanceId: "codex", model: "gpt-6.2-sol", effort: "high", memoryPolicy: "off" },
    };

    for (const [id, spec] of Object.entries(expected)) {
      const item = DEFAULT_SUBAGENTS.find((a) => a.id === id);
      assert.ok(item, `missing builtin role ${id}`);
      assert.equal(item.role, spec.role);
      assert.equal(item.providerInstanceId, spec.providerInstanceId);
      assert.equal(item.model, spec.model);
      assert.equal(item.effort, spec.effort);
      assert.equal(item.memoryPolicy, spec.memoryPolicy);
      assert.equal(item.model.includes("-contributor"), false);
    }

    // Catalog detox: zero -contributor in default catalogs, updated models present
    const cat = listModelCatalog(f.home);
    assert.equal(cat.muse.models[0], "muse-ember-1.0");
    assert.deepEqual(cat.muse.models, ["muse-ember-1.0", "muse-spark-1.3", "muse-wonder-1.0", "muse-wonder-full-1.0", "muse-spark-1.2"]);
    assert.deepEqual(cat.codex.models, ["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra", "gpt-6.1-sol"]);
    assert.deepEqual(cat.antigravity.models, ["gemini-4-neon", "gemini-4-carbon", "gemini-4-hydrogen", "claude-opus-5-5", "claude-sonnet-5-5"]);
    assert.deepEqual(cat.claudeAgent.models, ["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-2", "claude-haiku-5-5"]);
    for (const provider of Object.values(cat)) {
      for (const m of provider.models) {
        assert.equal(m.includes("-contributor"), false, `catalog must never ship -contributor model: ${m}`);
      }
    }

    // listSubagents does not silently append virtual review-fast / review-pro or removed default / worker-pro
    const listed = f.mgr.listSubagents({});
    assert.deepEqual(listed.globalItems.map((i) => i.id).sort(), ["code-review", "explorer", "frontend", "qa", "worker"]);
    assert.deepEqual(listed.effectiveItems.map((i) => i.id).sort(), ["code-review", "explorer", "frontend", "qa", "worker"]);
    for (const removed of ["default", "worker-pro", "review-fast", "review-pro"]) {
      assert.equal(listed.globalItems.some((i) => i.id === removed), false, `must not expose ${removed}`);
      assert.equal(listed.effectiveItems.some((i) => i.id === removed), false, `must not expose ${removed}`);
    }

    // User-saved custom roles in subagents.json (including legacy IDs) are still 100% preserved
    const customList = [
      ...DEFAULT_SUBAGENTS.map((x) => ({ ...x })),
      { id: "review-fast", name: "review-fast", role: "review", providerInstanceId: "claudeAgent", model: "claude-haiku-5-5", effort: "high", enabled: true },
      { id: "coding", name: "coding", role: "implementation", providerInstanceId: "antigravity", model: "gemini-4-neon", effort: "high", enabled: true },
    ];
    fs.writeFileSync(path.join(f.hub, "subagents.json"), JSON.stringify(customList, null, 2) + "\n", "utf8");
    const afterCustom = f.mgr.listSubagents({});
    assert.ok(afterCustom.globalItems.some((i) => i.id === "review-fast"));
    assert.ok(afterCustom.globalItems.some((i) => i.id === "coding"));
    const resolvedFast = f.mgr.resolveSubagentRoute({ idOrTitle: "review-fast" });
    assert.equal(resolvedFast.matched, true);
    assert.equal(resolvedFast.target.model, "claude-haiku-5-5");
  });

  it("explorer/qa/code-review default to memoryPolicy=off with empty memoryInstruction; readonly/readwrite are on-demand", (t) => {
    const f = makeFixture(t);
    // Simulate subagents.json entries missing memoryPolicy
    const rawMissingPolicy = [
      { id: "explorer", role: "research", providerInstanceId: "muse", model: "muse-ember-1.0", effort: "max", enabled: true },
      { id: "qa", role: "test", providerInstanceId: "codex", model: "gpt-6.2-sol", effort: "high", enabled: true },
      { id: "code-review", role: "review", providerInstanceId: "codex", model: "gpt-6.2-sol", effort: "high", enabled: true },
      { id: "worker", role: "implementation", providerInstanceId: "muse", model: "muse-ember-1.0", effort: "max", enabled: true },
      { id: "frontend", role: "design", providerInstanceId: "antigravity", model: "gemini-4-neon", effort: "high", enabled: true },
      { id: "custom-dev", role: "implementation", providerInstanceId: "muse", model: "muse-ember-1.0", effort: "max", enabled: true },
    ];
    fs.writeFileSync(path.join(f.hub, "subagents.json"), JSON.stringify(rawMissingPolicy, null, 2) + "\n", "utf8");
    const listed = f.mgr.listSubagents({}).globalItems;

    for (const offId of ["explorer", "qa", "code-review"]) {
      const item = listed.find((i) => i.id === offId);
      assert.equal(item.memoryPolicy, "off", `${offId} missing memoryPolicy must default to off`);
      assert.equal(memoryInstruction(item), "", `${offId} memoryInstruction must be empty string`);
    }
    for (const rwId of ["worker", "frontend", "custom-dev"]) {
      const item = listed.find((i) => i.id === rwId);
      assert.equal(item.memoryPolicy, "readwrite", `${rwId} missing memoryPolicy must default to readwrite`);
      const rwText = memoryInstruction(item);
      assert.match(rwText, /按需/);
      assert.match(rwText, /memory_search/);
      assert.match(rwText, /memory_write/);
      assert.doesNotMatch(rwText, /开工先调用/);
    }

    const roText = memoryInstruction({ id: "custom-ro", memoryPolicy: "readonly" });
    assert.match(roText, /按需/);
    assert.match(roText, /memory_search/);
    assert.match(roText, /禁止.*memory_write|不.*写/);
    assert.doesNotMatch(roText, /开工先调用/);
  });

  it("builtin systemPrompt no longer duplicates ANTI_SWARM_IRON_LAW; subagentInstruction has a single anti-recursion line", () => {
    for (const item of DEFAULT_SUBAGENTS) {
      assert.equal(item.systemPrompt.includes("严禁进入蜂窝"), false, `${item.id} systemPrompt must not duplicate ANTI_SWARM_IRON_LAW`);
      assert.equal(item.systemPrompt.includes("严禁递归派发"), false, `${item.id} systemPrompt must not duplicate ANTI_SWARM_IRON_LAW`);
      const instr = subagentInstruction(item);
      const recursionMatches = instr.match(/递归调用|严禁递归/g) || [];
      assert.equal(recursionMatches.length, 1, `${item.id} subagentInstruction must contain exactly one anti-recursion constraint: ${instr}`);
      if (item.memoryPolicy === "off") {
        assert.equal(instr.includes("memory_search"), false, `${item.id} (off) subagentInstruction must not mention memory_search`);
        assert.equal(instr.includes("memory_write"), false, `${item.id} (off) subagentInstruction must not mention memory_write`);
      }
    }
  });

  it("retires v1 orchestratorMode/agyModels persistence while remaining read-compatible and fail-closed", (t) => {
    const f = makeFixture(t);
    assert.deepEqual(AGY_MODELS, {});

    const host = path.join(f.home, "AGENTS.md");
    fs.writeFileSync(host, "# user rules\n", "utf8");

    // Unmigrated v1 file is still readable and recognized as policyVersion 0
    const cfgPath = path.join(f.hub, "orchestration-config.json");
    fs.writeFileSync(cfgPath, JSON.stringify({ orchestratorMode: "carbon", swarmMode: "auto", agyModels: { carbon: { id: "gemini-4-carbon" } } }) + "\n", "utf8");
    const legacyCfg = f.mgr.getOrchestrationConfig();
    assert.equal(legacyCfg.policyVersion, 0);
    assert.equal(legacyCfg.orchestratorMode, "carbon");
    assert.equal(Object.hasOwn(legacyCfg, "agyModels"), false);

    // Explicit non-off orchestratorMode is still rejected fail-closed
    const st0 = f.mgr.getOrchestrationState({ hosts: [host] });
    assert.throws(
      () => f.mgr.updateOrchestrationConfig({ swarmMode: "on", orchestratorMode: "carbon", expectedRevision: st0.modeRevision }, { hostRulePaths: [host] }),
      /请选择/
    );

    // Saving v2 config does NOT persist orchestratorMode or agyModels
    const up = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: st0.modeRevision }, { hostRulePaths: [host] });
    assert.equal(up.ok, true, JSON.stringify(up));
    assert.equal(up.modeApplied, true);
    const persisted = JSON.parse(fs.readFileSync(cfgPath, "utf8"));
    assert.equal(persisted.policyVersion, 2);
    assert.equal(persisted.swarmMode, "on");
    assert.equal(Object.hasOwn(persisted, "orchestratorMode"), false, "persisted v2 config must not write orchestratorMode");
    assert.equal(Object.hasOwn(persisted, "agyModels"), false, "persisted v2 config must not write agyModels");

    // Clean v2 config without orchestratorMode reads back cleanly
    const stAfter = f.mgr.getOrchestrationState({ hosts: [host] });
    assert.equal(stAfter.policyVersion, 2);
    assert.equal(stAfter.swarmMode, "on");
    assert.equal(stAfter.modeApplied, true);

    // Corrupted v2 file with non-off orchestratorMode still fails closed
    fs.writeFileSync(cfgPath, JSON.stringify({ policyVersion: 2, swarmMode: "on", orchestratorMode: "argon" }) + "\n", "utf8");
    assert.throws(() => f.mgr.getOrchestrationConfig(), /无效/);
  });

  it("subagent-route-guard never overwrites explicit target provider/model/options and only fills missing fields", (t) => {
    const f = makeFixture(t);
    f.mgr.listSubagents({}); // seed 5 core defaults
    setGlobalSwarm(f, "on");

    // 1. Explicit claudeAgent / opencode-go/deepseek-v4.1-flash[1m] effort:max on code-review -> preserved verbatim
    const dsTarget = {
      providerInstanceId: "claudeAgent",
      model: "opencode-go/deepseek-v4.1-flash[1m]",
      options: { effort: "max" },
    };
    const dsOut = runGuard(f, {
      title: "code-review · PR 2A",
      role: "review",
      target: dsTarget,
      task: "Review diff carefully",
    });
    assert.ok(dsOut);
    assert.deepEqual(dsOut.updatedInput.target, dsTarget, "explicit claudeAgent/DS target & options must never be tampered with");
    assert.match(dsOut.updatedInput.task, /Review diff carefully$/);
    assert.equal(runGuard(f, dsOut.updatedInput), null, "second pass must be idempotent no-op");

    // 2. Explicit codex / gpt-6.2-sol reasoningEffort:max on code-review (default is high) -> stays max!
    const solMaxTarget = {
      providerInstanceId: "codex",
      model: "gpt-6.2-sol",
      options: { reasoningEffort: "max" },
    };
    const solOut = runGuard(f, {
      title: "code-review · release",
      role: "review",
      target: solMaxTarget,
      task: "Audit release",
    });
    assert.ok(solOut);
    assert.deepEqual(solOut.updatedInput.target, solMaxTarget, "explicit reasoningEffort:max must never be downgraded to default high");

    // 3. Explicit provider+model with NO options -> must NOT inject foreign role options
    const noOptTarget = { providerInstanceId: "claudeAgent", model: "claude-opus-5-5" };
    const noOptOut = runGuard(f, {
      title: "code-review · audit",
      role: "review",
      target: noOptTarget,
      task: "Check auth",
    });
    assert.ok(noOptOut);
    assert.deepEqual(noOptOut.updatedInput.target, noOptTarget, "explicit provider+model without options must stay untouched");

    // 4. Missing provider/model with explicit option -> fills provider/model, preserves explicit option key
    const partialOptOut = runGuard(f, {
      title: "worker · fix",
      role: "implementation",
      target: { options: { reasoningEffort: "medium", customFlag: true } },
      task: "Fix bug",
    });
    assert.ok(partialOptOut);
    assert.deepEqual(partialOptOut.updatedInput.target, {
      providerInstanceId: "muse",
      model: "muse-ember-1.0",
      options: { reasoningEffort: "medium", customFlag: true },
    });

    // 5. Partial target with mismatched explicit provider (no model) -> never mixes foreign role's model/options
    const mismatchPartialTarget = { providerInstanceId: "claudeAgent", options: { effort: "max" } };
    const mismatchOut = runGuard(f, {
      title: "worker · task",
      role: "implementation",
      target: mismatchPartialTarget,
      task: "Do task",
    });
    assert.ok(mismatchOut);
    assert.deepEqual(mismatchOut.updatedInput.target, mismatchPartialTarget, "mismatched explicit provider must not be polluted with muse model");

    // 6. Empty target {} -> fills full default route for matched role
    const emptyTargetOut = runGuard(f, {
      title: "frontend · UI",
      role: "design",
      target: {},
      task: "Build panel",
    });
    assert.ok(emptyTargetOut);
    assert.deepEqual(emptyTargetOut.updatedInput.target, {
      providerInstanceId: "antigravity",
      model: "gemini-4-neon",
      options: { thinking_level: "high" },
    });
  });

  it("P1 #1: project-scoped orchestration update fails closed on any non-off orchestratorMode without modifying project files", (t) => {
    const f = makeFixture(t);
    const projAgents = path.join(f.project, "AGENTS.md");
    const originalAgents = "# Project rules\nKeep untouched\n";
    fs.writeFileSync(projAgents, originalAgents, "utf8");

    // Seed a valid project override first so both missing and existing revision paths are tested
    const st0 = f.mgr.getOrchestrationState({ projectRoot: f.project, hosts: [] });
    const seedRes = f.mgr.updateOrchestrationConfig(
      { swarmMode: "off", expectedRevision: st0.projectModeRevision },
      { scope: "project", projectRoot: f.project }
    );
    assert.equal(seedRes.ok, true, JSON.stringify(seedRes));
    const projBeforeAgents = fs.readFileSync(projAgents, "utf8");
    const projDir = path.join(f.hub, "project-subagents");
    const projOrchFile = fs.readdirSync(projDir)
      .map((d) => path.join(projDir, d, "orchestration.json"))
      .find((p) => fs.existsSync(p));
    assert.ok(projOrchFile, "seeded project orchestration.json must exist");
    const projBeforeJson = fs.readFileSync(projOrchFile, "utf8");
    const st1 = f.mgr.getOrchestrationState({ projectRoot: f.project, hosts: [] });

    for (const badPatch of [
      { swarmMode: "on", orchestratorMode: "argon", expectedRevision: st1.projectModeRevision },
      { swarmMode: "on", orchestratorMode: "carbon", expectedRevision: st1.projectModeRevision },
      { swarmMode: "on", orchestratorMode: "", expectedRevision: st1.projectModeRevision },
      { swarmMode: "on", orchestratorMode: null, expectedRevision: st1.projectModeRevision },
      { swarmMode: "on", config: { orchestratorMode: "argon" }, expectedRevision: st1.projectModeRevision },
      { swarmMode: "on", patch: { orchestratorMode: "" }, expectedRevision: st1.projectModeRevision },
    ]) {
      assert.throws(
        () => f.mgr.updateOrchestrationConfig(badPatch, { scope: "project", projectRoot: f.project }),
        /请选择/,
        `project update must reject illegal orchestratorMode: ${JSON.stringify(badPatch)}`
      );
      assert.equal(fs.readFileSync(projOrchFile, "utf8"), projBeforeJson, "project orchestration.json must remain unchanged");
      assert.equal(fs.readFileSync(projAgents, "utf8"), projBeforeAgents, "project AGENTS.md must remain unchanged");
    }

    // Global update also rejects falsy illegal orchestratorMode values ("" / null)
    const host = path.join(f.home, "AGENTS.md");
    fs.writeFileSync(host, "# global\n", "utf8");
    const stGlobal = f.mgr.getOrchestrationState({ hosts: [host] });
    for (const badVal of ["", null, "argon"]) {
      assert.throws(
        () => f.mgr.updateOrchestrationConfig({ swarmMode: "on", orchestratorMode: badVal, expectedRevision: stGlobal.modeRevision }, { hostRulePaths: [host] }),
        /请选择/
      );
    }
    assert.equal(fs.readFileSync(host, "utf8"), "# global\n");
  });

  it("P1 #2: explicitly naming a retired builtin ID never silently falls back to generic role; user-saved custom ID still matches", (t) => {
    const f = makeFixture(t);
    assert.deepEqual([...RETIRED_BUILTIN_SUBAGENT_IDS], ["default", "worker-pro", "review-fast", "review-pro"]);
    f.mgr.listSubagents({}); // seed 5 core defaults only
    setGlobalSwarm(f, "on");

    // 1. resolveSubagentRoute returns explicitUnavailable:true + requestedId for every retired ID
    for (const [id, role] of [
      ["review-pro", "review"],
      ["review-fast", "review"],
      ["worker-pro", "implementation"],
      ["default", "general"],
    ]) {
      for (const title of [id, `${id} · urgent task`, `${id}: check`]) {
        const res = f.mgr.resolveSubagentRoute({ idOrTitle: title, role, projectRoot: f.project });
        assert.equal(res.matched, false, `${title} must not match when ${id} is retired and unsaved`);
        assert.equal(res.explicitUnavailable, true, `${title} must set explicitUnavailable:true`);
        assert.equal(res.requestedId, id, `${title} must report requestedId=${id}`);
      }
      // 2. subagent-route-guard with omitted target must return null (no-op pass-through, never rerouted to code-review/worker)
      assert.equal(
        runGuard(f, { title: id, role, task: `Run ${id}` }),
        null,
        `guard must not reroute retired ${id} to generic ${role} when target is omitted`
      );
      assert.equal(
        runGuard(f, { title: `${id} · check`, role, task: `Run ${id}` }),
        null,
        `guard must not reroute retired ${id} prefix to generic ${role}`
      );
    }

    // 3. When user explicitly saves a custom review-pro in subagents.json, it matches that custom config
    const saved = f.mgr.saveSubagent({
      scope: "global",
      item: {
        id: "review-pro",
        role: "review",
        providerInstanceId: "codex",
        model: "gpt-6.2-sol",
        effort: "max",
        description: "User custom review-pro",
        systemPrompt: "CUSTOM_REVIEW_PRO_PROMPT",
        enabled: true,
      },
    });
    assert.equal(saved.ok, true);
    const resolvedCustom = f.mgr.resolveSubagentRoute({ idOrTitle: "review-pro · release", role: "review", projectRoot: f.project });
    assert.equal(resolvedCustom.matched, true);
    assert.equal(resolvedCustom.explicitUnavailable, undefined);
    assert.equal(resolvedCustom.item.id, "review-pro");
    assert.equal(resolvedCustom.target.options.reasoningEffort, "max");

    const guardCustom = runGuard(f, { title: "review-pro · release", role: "review", task: "Check release" });
    assert.ok(guardCustom);
    assert.deepEqual(guardCustom.updatedInput.target, {
      providerInstanceId: "codex",
      model: "gpt-6.2-sol",
      options: { reasoningEffort: "max" },
    });
    assert.match(guardCustom.updatedInput.task, /CUSTOM_REVIEW_PRO_PROMPT/);
  });
});
