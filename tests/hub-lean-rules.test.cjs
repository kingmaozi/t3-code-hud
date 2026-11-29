"use strict";
const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const {
  createSubagentsManager,
  buildOrchestrationDirective,
  renderRoutingSkillMarkdown,
  DEFAULT_SUBAGENTS,
  ORCHESTRATOR_START,
  ORCHESTRATOR_END,
} = require("../src/hub-subagents.cjs");
const {
  DEFAULT_GLOBAL_RULE_RELATIVE_PATHS,
  resolveGlobalRuleTargets,
  detectAgyDuplicateRuleLoading,
} = require("../src/hub-host-rules.cjs");

function makeFixture(t) {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "t3-lean-rules-"));
  const hub = path.join(home, ".t3", "hub");
  const agyBase = path.join(home, ".t3", "userdata", "providers", "antigravity");
  fs.mkdirSync(hub, { recursive: true });
  fs.mkdirSync(path.join(agyBase, "inst1", "config", "skills"), { recursive: true });
  fs.mkdirSync(path.join(agyBase, "inst1", "config", "rules"), { recursive: true });
  const host = path.join(home, "AGENTS.md");
  fs.writeFileSync(host, "# User custom header\n", "utf8");
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const mgr = createSubagentsManager({ homeDir: home, hubDir: hub });
  return { home, hub, agyBase, host, mgr };
}

describe("Issue #29 PR 1: lean rules, custom templates, explicit opt-out & AGY duplicate detection", () => {
  it("dual blocks (directive ON + compact 5-col table) stay <= 3584 bytes with unique markers and no legacy hardcoding", (t) => {
    const f = makeFixture(t);
    const directiveOn = buildOrchestrationDirective({ policyVersion: 2, orchestratorMode: "off", swarmMode: "on" });
    const directiveOff = buildOrchestrationDirective({ policyVersion: 2, orchestratorMode: "off", swarmMode: "off" });
    const roleBlock7 = f.mgr.renderMarkdownBlock(DEFAULT_SUBAGENTS, false);
    const roleBlock9 = f.mgr.renderMarkdownBlock(f.mgr.listSubagents({}).effectiveItems, false);

    const bytes7 = Buffer.byteLength(directiveOn + roleBlock7, "utf8");
    const bytes9 = Buffer.byteLength(directiveOn + roleBlock9, "utf8");
    assert.ok(bytes7 <= 3584, `expected 7-agent dual block <= 3584 B, got ${bytes7} B`);
    assert.ok(bytes9 <= 3584, `expected 9-agent dual block <= 3584 B, got ${bytes9} B`);

    // Unique markers
    assert.equal((directiveOn.match(/<!-- T3_HUB_ORCHESTRATOR_START -->/g) || []).length, 1);
    assert.equal((directiveOn.match(/<!-- T3_HUB_ORCHESTRATOR_END -->/g) || []).length, 1);
    assert.equal((roleBlock7.match(/<!-- t3-hub-subagents:start -->/g) || []).length, 1);
    assert.equal((roleBlock7.match(/<!-- t3-hub-subagents:end -->/g) || []).length, 1);

    // Compact 5-col table header & no ### id / memoryInstruction / systemPrompt dump
    assert.match(roleBlock7, /\| id \| role \| target \| memoryPolicy \| summary \|/);
    assert.doesNotMatch(roleBlock7, /^### /m);
    assert.doesNotMatch(roleBlock7, /systemPrompt:/);
    assert.doesNotMatch(roleBlock7, /第一现场记忆联动/);
    assert.match(roleBlock7, /~\/\.t3\/hub\/subagents\.json/);
    assert.match(roleBlock7, /t3-subagent-routing/);

    // Old hardcoding removed from directive and clean custom agent table / routing skill
    for (const text of [directiveOn, directiveOff]) {
      for (const banned of [
        "muse-wonder-full-1.0-contributor",
        "worker-pro",
        "review-fast",
        "review-pro",
        "subagent_resolve",
        "resolveSubagentRoute",
      ]) {
        assert.equal(text.includes(banned), false, `directive must not hardcode ${banned}`);
      }
      assert.match(text, /<SUBAGENT-STOP>/);
      assert.match(text, /派单六要素/);
      assert.match(text, /t3-subagent-routing/);
    }

    const cleanAgents = [
      {
        id: "coding",
        name: "coding",
        role: "implementation",
        providerInstanceId: "antigravity",
        model: "gemini-4-neon",
        effort: "high",
        description: "Core implementation",
        systemPrompt: "SECRET_LONG_SYSTEM_PROMPT_SHOULD_NOT_BE_IN_TABLE",
        enabled: true,
      },
    ];
    const cleanBlock = f.mgr.renderMarkdownBlock(cleanAgents, false);
    const cleanSkill = renderRoutingSkillMarkdown(cleanAgents, { policyVersion: 2, orchestratorMode: "off", swarmMode: "on" });
    for (const banned of ["-contributor", "worker-pro", "review-fast", "review-pro", "resolveSubagentRoute"]) {
      assert.equal(cleanBlock.includes(banned), false, `renderBlock must not hardcode ${banned}`);
    }
    for (const banned of ["-contributor", "worker-pro"]) {
      assert.equal(cleanSkill.includes(banned), false, `renderRoutingSkillMarkdown must not hardcode ${banned}`);
    }
    assert.equal(cleanBlock.includes("SECRET_LONG_SYSTEM_PROMPT_SHOULD_NOT_BE_IN_TABLE"), false);
  });

  it("prioritizes tableSummary, normalizes/trims <= 120 chars in subagents.json, truncates fallback description <= 80 chars, and never expands systemPrompt", (t) => {
    const f = makeFixture(t);
    const longTableSummary = "  " + "摘".repeat(135) + "\n第二行  ";
    const longDesc = "描".repeat(95) + "\n换行内容";
    const secretPrompt = "PRIVATE_SYSTEM_PROMPT_BODY_NEVER_IN_AGENTS_MD";

    const saved1 = f.mgr.saveSubagent({
      scope: "global",
      extraSyncPaths: [f.host],
      item: {
        id: "alpha-summary",
        role: "implementation",
        providerInstanceId: "muse",
        model: "muse-ember-1.0",
        effort: "max",
        description: longDesc,
        tableSummary: longTableSummary,
        systemPrompt: secretPrompt,
        enabled: true,
      },
    });
    assert.equal(saved1.ok, true);
    assert.equal([...saved1.item.tableSummary].length, 120, "tableSummary must be trimmed and capped at 120 chars");
    assert.equal(saved1.item.tableSummary.includes("\n"), false);

    // Persisted in subagents.json and preserved across partial update
    const savedPartial = f.mgr.saveSubagent({
      scope: "global",
      extraSyncPaths: [f.host],
      item: { id: "alpha-summary", effort: "high" },
    });
    assert.equal(savedPartial.item.tableSummary, saved1.item.tableSummary);

    // Fallback agent without tableSummary -> description single-line truncated <= 80 chars
    const saved2 = f.mgr.saveSubagent({
      scope: "global",
      extraSyncPaths: [f.host],
      item: {
        id: "beta-desc",
        role: "research",
        providerInstanceId: "muse",
        model: "muse-ember-1.0",
        effort: "max",
        description: longDesc,
        systemPrompt: secretPrompt,
        enabled: true,
      },
    });
    assert.equal(saved2.ok, true);
    assert.equal(saved2.item.tableSummary, undefined);

    const block = saved2.renderedMarkdownBlock;
    assert.equal(block.includes(secretPrompt), false, "systemPrompt must never be dumped into renderBlock");
    const alphaRow = block.split("\n").find((l) => l.startsWith("| alpha-summary |"));
    const betaRow = block.split("\n").find((l) => l.startsWith("| beta-desc |"));
    assert.ok(alphaRow, "alpha-summary row present");
    assert.ok(betaRow, "beta-desc row present");
    const alphaSummaryCell = alphaRow.split("|")[5].trim();
    const betaSummaryCell = betaRow.split("|")[5].trim();
    assert.equal(alphaSummaryCell, saved1.item.tableSummary, "tableSummary must take priority over description");
    assert.ok([...betaSummaryCell].length <= 80, `fallback description must be <= 80 chars, got ${[...betaSummaryCell].length}`);
    assert.equal(betaSummaryCell.endsWith("…"), true);
    assert.equal(betaSummaryCell.includes("\n"), false);

    // Reject non-string tableSummary
    assert.throws(
      () =>
        f.mgr.saveSubagent({
          scope: "global",
          extraSyncPaths: [f.host],
          item: {
            id: "bad-ts",
            role: "general",
            providerInstanceId: "muse",
            model: "muse-ember-1.0",
            effort: "max",
            tableSummary: 12345,
          },
        }),
      /tableSummary must be string/
    );
  });

  it("supports custom directive & routing-skill templates with zero rebound, auto-wrapping, modeApplied=true, and rejects unsafe templates", (t) => {
    const f = makeFixture(t);
    const customDirFile = path.join(f.hub, "orchestrator-directive.custom.md");
    const customSkillFile = path.join(f.hub, "routing-skill.custom.md");

    // Before custom files exist
    const st0 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    assert.deepEqual(st0.customTemplates, { directive: false, routingSkill: false });

    // Unwrapped directive -> auto-wrapped with ORCHESTRATOR_START..ORCHESTRATOR_END
    const customDirectiveBody = "<SUBAGENT-STOP>\n[T3_TOP_LEVEL_MAIN_SESSION_ONLY] 精简红线\n</SUBAGENT-STOP>\n## 我的自定义指挥官模板\n规则A";
    const customSkillBody = "---\nname: t3-subagent-routing\ndescription: \"Custom routing\"\nt3_hub_managed: true\n---\n\n# 我的自定义路由 Skill\n永不反弹\n";
    fs.writeFileSync(customDirFile, customDirectiveBody + "\n", "utf8");
    fs.writeFileSync(customSkillFile, customSkillBody, "utf8");

    const builtDir = f.mgr.buildOrchestrationDirective({ swarmMode: "on" });
    assert.ok(builtDir.startsWith(ORCHESTRATOR_START + "\n"));
    assert.ok(builtDir.endsWith("\n" + ORCHESTRATOR_END + "\n"));
    assert.ok(builtDir.includes("我的自定义指挥官模板"));
    assert.equal(f.mgr.renderRoutingSkillMarkdown([], { swarmMode: "on" }), customSkillBody);

    // First sync writes custom templates to hosts and skill targets
    const st1 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    assert.deepEqual(st1.customTemplates, { directive: true, routingSkill: true });
    const up1 = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: st1.modeRevision }, { hostRulePaths: [f.host] });
    assert.equal(up1.ok, true, JSON.stringify(up1));
    assert.equal(up1.modeApplied, true);
    assert.equal(up1.skillsApplied, true);

    const hostAfter1 = fs.readFileSync(f.host, "utf8");
    assert.match(hostAfter1, /# User custom header/);
    assert.match(hostAfter1, /我的自定义指挥官模板/);
    const hubSkill = path.join(f.hub, "skills", "t3-subagent-routing", "SKILL.md");
    const agySkill = path.join(f.agyBase, "inst1", "config", "skills", "t3-subagent-routing", "SKILL.md");
    assert.equal(fs.readFileSync(hubSkill, "utf8"), customSkillBody);
    assert.equal(fs.readFileSync(agySkill, "utf8"), customSkillBody);

    const stAfter1 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    assert.equal(stAfter1.modeApplied, true);
    assert.equal(stAfter1.skillsApplied, true);
    assert.deepEqual(stAfter1.customTemplates, { directive: true, routingSkill: true });

    // Second sync (re-click sync / upgrade) => zero rebound, content unchanged, modeApplied remains true
    const up2 = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: stAfter1.modeRevision }, { hostRulePaths: [f.host] });
    assert.equal(up2.ok, true);
    assert.equal(up2.modeApplied, true);
    assert.equal(up2.hostResults.find((h) => h.path === f.host).changed, false);
    assert.equal(fs.readFileSync(f.host, "utf8"), hostAfter1);
    assert.equal(fs.readFileSync(hubSkill, "utf8"), customSkillBody);

    // Already-wrapped custom directive does not double-wrap
    fs.writeFileSync(customDirFile, `${ORCHESTRATOR_START}\n## 已包裹自定义模板\n${ORCHESTRATOR_END}\n`, "utf8");
    const builtWrapped = f.mgr.buildOrchestrationDirective({ swarmMode: "on" });
    assert.equal((builtWrapped.match(/T3_HUB_ORCHESTRATOR_START/g) || []).length, 1);
    assert.equal((builtWrapped.match(/T3_HUB_ORCHESTRATOR_END/g) || []).length, 1);

    // Reject > 64KB custom template
    fs.writeFileSync(customDirFile, "x".repeat(64 * 1024 + 1), "utf8");
    assert.throws(() => f.mgr.buildOrchestrationDirective({ swarmMode: "on" }), /64KB/);
    const stOversize = f.mgr.getOrchestrationState({ hosts: [f.host] });
    assert.equal(stOversize.modeApplied, false);
    const upOversize = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: stOversize.modeRevision }, { hostRulePaths: [f.host] });
    assert.equal(upOversize.ok, false);

    // Reject symlink custom template
    const outside = path.join(f.home, "outside-template.md");
    fs.writeFileSync(outside, "## outside\n", "utf8");
    fs.unlinkSync(customDirFile);
    fs.symlinkSync(outside, customDirFile);
    assert.throws(() => f.mgr.buildOrchestrationDirective({ swarmMode: "on" }), /symlink|符号链接/i);

    // Reject invalid UTF-8 bytes in custom routing skill
    fs.unlinkSync(customDirFile);
    fs.writeFileSync(customSkillFile, Buffer.from([0xff, 0xfe, 0x00, 0x61]));
    assert.throws(() => f.mgr.renderRoutingSkillMarkdown([], { swarmMode: "on" }), /UTF-8/);
  });

  it("allows explicit t3_hub_managed: false opt-out with modeApplied=true while legacy unmanaged without frontmatter stays false", (t) => {
    const f = makeFixture(t);
    const agentsSkill = path.join(f.home, ".agents", "skills", "t3-subagent-routing", "SKILL.md");
    fs.mkdirSync(path.dirname(agentsSkill), { recursive: true });

    // Case 1: explicit frontmatter t3_hub_managed: false
    const optOutSkill = "---\nname: t3-subagent-routing\ndescription: \"User owned\"\nt3_hub_managed: false\n---\n# My hand-crafted skill\n";
    fs.writeFileSync(agentsSkill, optOutSkill, "utf8");

    const st0 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    const up1 = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: st0.modeRevision }, { hostRulePaths: [f.host] });
    assert.equal(up1.ok, true, JSON.stringify(up1));
    assert.equal(fs.readFileSync(agentsSkill, "utf8"), optOutSkill, "explicit opt-out skill must never be overwritten");
    assert.ok(up1.skillSync.skippedUnmanaged.includes(agentsSkill));
    const optOutUpdateEntry = up1.skillResults.find((r) => r.path === agentsSkill);
    assert.deepEqual(optOutUpdateEntry, { path: agentsSkill, state: "unmanaged", explicitOptOut: true });
    assert.equal(up1.skillsApplied, true);
    assert.equal(up1.modeApplied, true);

    const stAfterOptOut = f.mgr.getOrchestrationState({ hosts: [f.host] });
    const optOutStateEntry = stAfterOptOut.skillResults.find((r) => r.path === agentsSkill);
    assert.deepEqual(optOutStateEntry, { path: agentsSkill, state: "unmanaged", explicitOptOut: true });
    assert.equal(stAfterOptOut.skillsApplied, true);
    assert.equal(stAfterOptOut.modeApplied, true);

    // Case 2: legacy unmanaged skill without frontmatter -> stays modeApplied: false (L3-15 contract)
    const legacyUnmanaged = "# Legacy unmanaged skill without frontmatter\n";
    fs.writeFileSync(agentsSkill, legacyUnmanaged, "utf8");

    const stLegacy = f.mgr.getOrchestrationState({ hosts: [f.host] });
    const legacyStateEntry = stLegacy.skillResults.find((r) => r.path === agentsSkill);
    assert.deepEqual(legacyStateEntry, { path: agentsSkill, state: "unmanaged" });
    assert.equal(stLegacy.skillsApplied, false);
    assert.equal(stLegacy.modeApplied, false);

    const up2 = f.mgr.updateOrchestrationConfig({ swarmMode: "off", expectedRevision: stLegacy.modeRevision }, { hostRulePaths: [f.host] });
    assert.equal(up2.ok, true);
    assert.equal(fs.readFileSync(agentsSkill, "utf8"), legacyUnmanaged);
    const legacyUpdateEntry = up2.skillResults.find((r) => r.path === agentsSkill);
    assert.deepEqual(legacyUpdateEntry, { path: agentsSkill, state: "unmanaged" });
    assert.equal(up2.skillsApplied, false);
    assert.equal(up2.modeApplied, false);
  });

  it("detects AGY ~/.gemini/GEMINI.md duplicate loading via symlink or duplicate managed blocks strictly read-only", (t) => {
    const f = makeFixture(t);
    const agyRule = path.join(f.agyBase, "inst1", "config", "rules", "AGENTS.md");
    const geminiPath = path.join(f.home, ".gemini", "GEMINI.md");
    fs.mkdirSync(path.dirname(geminiPath), { recursive: true });

    // Check resolveGlobalRuleTargets exports
    assert.ok(Array.isArray(DEFAULT_GLOBAL_RULE_RELATIVE_PATHS) && DEFAULT_GLOBAL_RULE_RELATIVE_PATHS.length === 4);
    const resolvedTargets = resolveGlobalRuleTargets({ homeDir: f.home, hubDir: f.hub, agyRuleTargets: [agyRule] });
    assert.ok(resolvedTargets.includes(path.join(f.home, ".codex", "AGENTS.md")));
    assert.ok(resolvedTargets.includes(path.join(f.hub, "global-AGENTS.md")));
    assert.ok(resolvedTargets.includes(agyRule));

    // Sync AGY rule first so it contains managed orchestrator block
    fs.writeFileSync(agyRule, "# AGY rule\n", "utf8");
    const stInit = f.mgr.getOrchestrationState();
    assert.equal(stInit.agyDuplicateWarning.duplicated, false);
    assert.equal(stInit.agyDuplicateWarning.reason, null);
    assert.equal(stInit.agyDuplicateWarning.geminiPath, geminiPath);

    const up = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: stInit.modeRevision });
    assert.equal(up.ok, true);
    const agyRuleContent = fs.readFileSync(agyRule, "utf8");
    assert.match(agyRuleContent, /T3_HUB_ORCHESTRATOR_START/);

    // Scenario A: GEMINI.md is a symlink to AGY AGENTS.md -> symlink-same-target
    fs.symlinkSync(agyRule, geminiPath);
    const symWarn = detectAgyDuplicateRuleLoading({ homeDir: f.home, agyRuleTargets: [agyRule] });
    assert.equal(symWarn.duplicated, true);
    assert.equal(symWarn.reason, "symlink-same-target");
    assert.equal(symWarn.geminiPath, geminiPath);
    assert.equal(symWarn.matchedRulePath, agyRule);
    assert.ok(typeof symWarn.suggestion === "string" && symWarn.suggestion.length > 0);
    // Wired into getOrchestrationState()
    const stSym = f.mgr.getOrchestrationState();
    assert.equal(stSym.agyDuplicateWarning.duplicated, true);
    assert.equal(stSym.agyDuplicateWarning.reason, "symlink-same-target");
    // Read-only guarantee: symlink untouched
    assert.equal(fs.lstatSync(geminiPath).isSymbolicLink(), true);

    // Scenario B: GEMINI.md is a regular file duplicating managed block -> duplicate-managed-block
    fs.unlinkSync(geminiPath);
    const dupContent = "# Private notes\n" + buildOrchestrationDirective({ swarmMode: "on" });
    fs.writeFileSync(geminiPath, dupContent, "utf8");
    const dupWarn = f.mgr.getOrchestrationState().agyDuplicateWarning;
    assert.equal(dupWarn.duplicated, true);
    assert.equal(dupWarn.reason, "duplicate-managed-block");
    assert.equal(dupWarn.matchedRulePath, agyRule);
    assert.ok(typeof dupWarn.suggestion === "string" && dupWarn.suggestion.length > 0);
    // Read-only guarantee: GEMINI.md and AGY AGENTS.md untouched
    assert.equal(fs.readFileSync(geminiPath, "utf8"), dupContent);
    assert.equal(fs.readFileSync(agyRule, "utf8"), agyRuleContent);

    // Scenario C: GEMINI.md has only user prose (no managed block) -> duplicated: false
    fs.writeFileSync(geminiPath, "# Pure personal Gemini notes\nNo hub markers here.\n", "utf8");
    const cleanWarn = f.mgr.getOrchestrationState().agyDuplicateWarning;
    assert.deepEqual(cleanWarn, {
      duplicated: false,
      reason: null,
      geminiPath,
      matchedRulePath: null,
      suggestion: null,
    });
  });

  it("P1-1: symlink GEMINI.md pointing outside never opens/reads target, and symlinked ancestor/rule target fails closed", (t) => {
    const f = makeFixture(t);
    const agyRule = path.join(f.agyBase, "inst1", "config", "rules", "AGENTS.md");
    const geminiPath = path.join(f.home, ".gemini", "GEMINI.md");
    const outsideSecret = path.join(f.home, "outside-secret.md");
    fs.mkdirSync(path.dirname(geminiPath), { recursive: true });
    fs.writeFileSync(agyRule, "# agy\n" + buildOrchestrationDirective({ swarmMode: "on" }), "utf8");
    fs.writeFileSync(outsideSecret, "# secret\n" + buildOrchestrationDirective({ swarmMode: "on" }), "utf8");
    fs.symlinkSync(outsideSecret, geminiPath);

    const origOpen = fs.openSync;
    const origReadFile = fs.readFileSync;
    const openedPaths = [];
    fs.openSync = function (p, ...rest) {
      openedPaths.push(String(p));
      return origOpen.call(this, p, ...rest);
    };
    fs.readFileSync = function (p, ...rest) {
      openedPaths.push(String(p));
      return origReadFile.call(this, p, ...rest);
    };
    let res;
    try {
      res = detectAgyDuplicateRuleLoading({ homeDir: f.home, agyRuleTargets: [agyRule] });
    } finally {
      fs.openSync = origOpen;
      fs.readFileSync = origReadFile;
    }
    assert.equal(res.duplicated, false);
    assert.equal(res.reason, null);
    assert.equal(openedPaths.some((p) => p === geminiPath || p === outsideSecret), false, "must never open or read symlink GEMINI.md or its external target");

    // Symlinked AGY rule target pointing to the same outside file must NOT match
    const symlinkRule = path.join(f.home, "linked-agy-rule.md");
    fs.symlinkSync(outsideSecret, symlinkRule);
    const resSymRule = detectAgyDuplicateRuleLoading({ homeDir: f.home, agyRuleTargets: [symlinkRule] });
    assert.equal(resSymRule.duplicated, false);

    // Symlinked ~/.gemini parent directory must fail closed without reading
    fs.rmSync(path.join(f.home, ".gemini"), { recursive: true, force: true });
    const extGemDir = path.join(f.home, "ext-gemini-dir");
    fs.mkdirSync(extGemDir, { recursive: true });
    fs.writeFileSync(path.join(extGemDir, "GEMINI.md"), buildOrchestrationDirective({ swarmMode: "on" }), "utf8");
    fs.symlinkSync(extGemDir, path.join(f.home, ".gemini"));
    const resSymDir = detectAgyDuplicateRuleLoading({ homeDir: f.home, agyRuleTargets: [agyRule] });
    assert.equal(resSymDir.duplicated, false);
  });

  it("P1-2: routing-skill.custom.md requires valid name & boolean t3_hub_managed: true, preserves future sync eligibility", (t) => {
    const f = makeFixture(t);
    const customSkillFile = path.join(f.hub, "routing-skill.custom.md");
    const hubSkill = path.join(f.hub, "skills", "t3-subagent-routing", "SKILL.md");

    for (const badContent of [
      "# No frontmatter at all\n",
      "---\nname: other-skill\nt3_hub_managed: true\n---\n# wrong name\n",
      "---\nname: t3-subagent-routing\nt3_hub_managed: false\n---\n# opt out\n",
      "---\nname: t3-subagent-routing\nt3_hub_managed: \"true\"\n---\n# string true\n",
    ]) {
      fs.writeFileSync(customSkillFile, badContent, "utf8");
      assert.throws(() => f.mgr.renderRoutingSkillMarkdown([], { swarmMode: "on" }), /frontmatter|t3_hub_managed/);
      const stBad = f.mgr.getOrchestrationState({ hosts: [f.host] });
      assert.equal(stBad.customTemplates.routingSkill, false);
      assert.equal(stBad.skillsApplied, false);
      assert.equal(stBad.modeApplied, false);
      const upBad = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: stBad.modeRevision }, { hostRulePaths: [f.host] });
      assert.equal(upBad.ok, false);
    }

    // Valid custom skill v1 -> sync -> edit to v2 -> sync again succeeds without losing sync eligibility
    const v1 = "---\nname: t3-subagent-routing\ndescription: \"Custom v1\"\nt3_hub_managed: true\n---\n# Custom Skill v1\n";
    const v2 = "---\nname: t3-subagent-routing\ndescription: \"Custom v2\"\nt3_hub_managed: true\n---\n# Custom Skill v2\n";
    fs.writeFileSync(customSkillFile, v1, "utf8");
    const st1 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    assert.equal(st1.customTemplates.routingSkill, true);
    const up1 = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: st1.modeRevision }, { hostRulePaths: [f.host] });
    assert.equal(up1.ok, true);
    assert.equal(up1.modeApplied, true);
    assert.equal(fs.readFileSync(hubSkill, "utf8"), v1);

    fs.writeFileSync(customSkillFile, v2, "utf8");
    const stBeforeV2 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    assert.equal(stBeforeV2.skillsApplied, false, "edited custom skill must detect drift before re-sync");
    const up2 = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: stBeforeV2.modeRevision }, { hostRulePaths: [f.host] });
    assert.equal(up2.ok, true);
    assert.equal(up2.modeApplied, true);
    assert.equal(fs.readFileSync(hubSkill, "utf8"), v2, "v2 custom skill must overwrite v1 cleanly");
    assert.equal(f.mgr.getOrchestrationState({ hosts: [f.host] }).modeApplied, true);
  });

  it("P1-3: mid-transaction mutation of custom directive or routing-skill template aborts and rolls back atomically", (t) => {
    const f = makeFixture(t);
    const customDirFile = path.join(f.hub, "orchestrator-directive.custom.md");
    const customSkillFile = path.join(f.hub, "routing-skill.custom.md");
    const activePath = path.join(f.hub, "ACTIVE_ORCHESTRATION_MODE.md");
    const v1Dir = "## Custom Directive v1\nRule 1\n";
    const v2Dir = "## Custom Directive v2 MUTATED MID TX\nRule 2\n";
    const v1Skill = "---\nname: t3-subagent-routing\ndescription: \"v1\"\nt3_hub_managed: true\n---\n# v1\n";
    const v2Skill = "---\nname: t3-subagent-routing\ndescription: \"v2\"\nt3_hub_managed: true\n---\n# v2\n";

    // Seed initial OFF state cleanly (with default templates) so v1 custom templates trigger real writes
    const st0 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    assert.equal(f.mgr.updateOrchestrationConfig({ swarmMode: "off", expectedRevision: st0.modeRevision }, { hostRulePaths: [f.host] }).ok, true);
    const beforeHost = fs.readFileSync(f.host, "utf8");
    const beforeActive = fs.readFileSync(activePath, "utf8");

    fs.writeFileSync(customDirFile, v1Dir, "utf8");
    fs.writeFileSync(customSkillFile, v1Skill, "utf8");

    // Mutate orchestrator-directive.custom.md right after ACTIVE_ORCHESTRATION_MODE.md is published (before host/config finish)
    const st1 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    const origLink = fs.linkSync;
    let mutatedDir = false;
    fs.linkSync = function (src, dest) {
      const out = origLink.apply(this, arguments);
      if (!mutatedDir && String(dest) === activePath) {
        mutatedDir = true;
        fs.writeFileSync(customDirFile, v2Dir, "utf8");
      }
      return out;
    };
    let resDir;
    try {
      resDir = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: st1.modeRevision }, { hostRulePaths: [f.host] });
    } finally {
      fs.linkSync = origLink;
    }
    assert.equal(mutatedDir, true);
    assert.equal(resDir.ok, false, "mid-tx custom directive mutation must abort");
    assert.equal(resDir.rolledBack, true, JSON.stringify(resDir));
    assert.equal(fs.readFileSync(f.host, "utf8"), beforeHost, "host must be rolled back");
    assert.equal(fs.readFileSync(activePath, "utf8"), beforeActive, "ACTIVE must be rolled back (no split version)");

    // Mutate routing-skill.custom.md mid-transaction
    fs.writeFileSync(customDirFile, v1Dir, "utf8");
    const st2 = f.mgr.getOrchestrationState({ hosts: [f.host] });
    let mutatedSkill = false;
    fs.linkSync = function (src, dest) {
      const out = origLink.apply(this, arguments);
      if (!mutatedSkill && String(dest) === activePath) {
        mutatedSkill = true;
        fs.writeFileSync(customSkillFile, v2Skill, "utf8");
      }
      return out;
    };
    let resSkill;
    try {
      resSkill = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: st2.modeRevision }, { hostRulePaths: [f.host] });
    } finally {
      fs.linkSync = origLink;
    }
    assert.equal(mutatedSkill, true);
    assert.equal(resSkill.ok, false, "mid-tx custom routing skill mutation must abort");
    assert.equal(resSkill.rolledBack, true, JSON.stringify(resSkill));
    assert.equal(fs.readFileSync(f.host, "utf8"), beforeHost);
    assert.equal(fs.readFileSync(activePath, "utf8"), beforeActive);
  });

  it("P1-4: blocks reserved role markers in custom directive, rejects nested host blocks, and neutralizes marker injection in table cells", (t) => {
    const f = makeFixture(t);
    const customDirFile = path.join(f.hub, "orchestrator-directive.custom.md");

    for (const badMarker of [
      "<!-- t3-hub-subagents:start -->",
      "<!-- t3-hub-subagents:end -->",
      "<!-- t3-hub-project-subagents:start -->",
      "<!-- t3-hub-project-subagents:end -->",
    ]) {
      fs.writeFileSync(customDirFile, `## Custom\n${badMarker}\n`, "utf8");
      assert.throws(() => f.mgr.buildOrchestrationDirective({ swarmMode: "on" }), /保留标记/);
      const st = f.mgr.getOrchestrationState({ hosts: [f.host] });
      assert.equal(st.modeApplied, false);
      const up = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: st.modeRevision }, { hostRulePaths: [f.host] });
      assert.equal(up.ok, false);
    }
    fs.unlinkSync(customDirFile);

    // Nested/overlapping managed blocks in host file must be rejected in preflight
    const nestedHost = path.join(f.home, "nested-AGENTS.md");
    const nestedContent = [
      "<!-- t3-hub-subagents:start -->",
      "<!-- T3_HUB_ORCHESTRATOR_START -->",
      "nested",
      "<!-- T3_HUB_ORCHESTRATOR_END -->",
      "<!-- t3-hub-subagents:end -->",
      "",
    ].join("\n");
    fs.writeFileSync(nestedHost, nestedContent, "utf8");
    const stNested = f.mgr.getOrchestrationState({ hosts: [nestedHost] });
    const upNested = f.mgr.updateOrchestrationConfig({ swarmMode: "on", expectedRevision: stNested.modeRevision }, { hostRulePaths: [nestedHost] });
    assert.equal(upNested.ok, false, "nested managed blocks must fail closed");
    assert.equal(fs.readFileSync(nestedHost, "utf8"), nestedContent);

    // Marker strings inside model / tableSummary / description are escaped in renderBlock so block markers remain unique
    const injectedSaved = f.mgr.saveSubagent({
      scope: "global",
      extraSyncPaths: [f.host],
      item: {
        id: "marker-inject",
        role: "general",
        providerInstanceId: "muse",
        model: "muse-ember-1.0 <!-- t3-hub-subagents:end -->",
        effort: "max",
        description: "desc <!-- T3_HUB_ORCHESTRATOR_START -->",
        tableSummary: "sum <!-- t3-hub-subagents:end --> <!-- t3-hub-project-subagents:start -->",
        systemPrompt: "safe",
        enabled: true,
      },
    });
    assert.equal(injectedSaved.ok, true);
    const block = injectedSaved.renderedMarkdownBlock;
    assert.equal((block.match(/<!-- t3-hub-subagents:start -->/g) || []).length, 1);
    assert.equal((block.match(/<!-- t3-hub-subagents:end -->/g) || []).length, 1);
    assert.equal(block.includes("<!-- T3_HUB_ORCHESTRATOR_START -->"), false);
    assert.equal(block.includes("<!-- t3-hub-project-subagents:start -->"), false);
    assert.ok(block.includes("&lt;!--"));
  });
});
