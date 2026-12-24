"use strict";

const assert = require("node:assert/strict");
const { execFileSync, spawn, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const REPO_ROOT = path.resolve(__dirname, "..");
const RELEASE_BIN = path.join(REPO_ROOT, "rust", "target", "release", "t3-hub");
const MCP_ROUTER_SCRIPT = path.join(REPO_ROOT, "scripts", "t3-mcp-router");
const STOP_HOOK_WRAPPER_MJS = path.join(REPO_ROOT, "scripts", "memory-stop-hook.mjs");
const REF_STOP_HOOK_MJS = path.join(os.homedir(), ".t3", "bin", "memory-stop-hook.mjs");

function cleanEnv(overrides = {}) {
  const env = { ...process.env };
  for (const key of [
    "T3_SUBAGENT_ROLE",
    "T3_PARENT_THREAD_ID",
    "T3_PROJECT_ROOT",
    "T3CODE_THREAD_ID",
    "T3_THREAD_ID",
    "T3_HUB_DIR",
    "T3_MEMORY_VAULT_DIR",
    "T3_HUB_MEMORY_DIR",
    "T3CODE_HOME",
    "T3_EMBED_URL",
  ]) {
    delete env[key];
  }
  return { ...env, ...overrides };
}

function makeTempDir(t, prefix) {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
  t.after(() => {
    fs.rmSync(dir, { recursive: true, force: true });
  });
  return dir;
}

function git(cwd, args) {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
}

function makeGitRepo(t, prefix = "t3-stop-repo-") {
  const repo = makeTempDir(t, prefix);
  git(repo, ["init", "-q"]);
  git(repo, ["config", "user.email", "parity@t3.local"]);
  git(repo, ["config", "user.name", "T3 Parity"]);
  fs.mkdirSync(path.join(repo, "src"), { recursive: true });
  fs.writeFileSync(path.join(repo, "README.md"), "# Demo\n", "utf8");
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const x = 1;\n", "utf8");
  git(repo, ["add", "-A"]);
  git(repo, ["commit", "-q", "-m", "init"]);
  return repo;
}

function writeSyncConfigs(hubDir) {
  fs.mkdirSync(hubDir, { recursive: true });
  fs.writeFileSync(
    path.join(hubDir, "subagents.json"),
    JSON.stringify(
      [
        {
          id: "explorer",
          name: "explorer",
          role: "research",
          providerInstanceId: "muse",
          model: "muse-ember-1.1",
          effort: "max",
          description: "Read-only repo explorer",
          systemPrompt: "Explore read-only.",
          enabled: true,
          builtin: true,
          memoryPolicy: "off",
          avatarColor: "teal",
        },
        {
          id: "worker",
          name: "worker",
          role: "implementation",
          providerInstanceId: "antigravity",
          model: "gemini-4-neon",
          effort: "high",
          description: "Primary implementation worker",
          systemPrompt: "Implement with tests.",
          enabled: true,
          builtin: true,
          memoryPolicy: "readwrite",
          avatarColor: "blue",
        },
      ],
      null,
      2
    ) + "\n",
    "utf8"
  );
  fs.writeFileSync(
    path.join(hubDir, "orchestration-config.json"),
    JSON.stringify(
      {
        policyVersion: 2,
        orchestratorMode: "off",
        swarmMode: "off",
        strictCommanderOnly: false,
        maxParallelAgents: 6,
        autoWorktreeIsolation: true,
      },
      null,
      2
    ) + "\n",
    "utf8"
  );
}

function sendJsonRpcBatch(cmd, args, requests, env) {
  const input = requests.map((r) => JSON.stringify(r)).join("\n") + "\n";
  const res = spawnSync(cmd, args, {
    input,
    encoding: "utf8",
    env,
  });
  assert.equal(res.status, 0, `expected exit 0, got ${res.status}: stderr=${res.stderr}`);
  const lines = res.stdout
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  return lines.map((l) => JSON.parse(l));
}

test("01. t3-hub sync & --check lifecycle, drift detection, verbatim preservation & unmanaged protection", (t) => {
  const root = makeTempDir(t, "t3-sync-parity-");
  const home = path.join(root, "home");
  const hub = path.join(home, ".t3", "hub");
  const userdata = path.join(home, ".t3", "userdata");
  const project = path.join(root, "project");
  const extraSkill = path.join(root, "extra-skills", "t3-subagent-routing", "SKILL.md");

  writeSyncConfigs(hub);
  fs.mkdirSync(path.join(home, ".codex"), { recursive: true });
  fs.mkdirSync(path.join(home, ".pi", "agent"), { recursive: true });
  fs.mkdirSync(path.join(home, ".config", "muse"), { recursive: true });
  fs.mkdirSync(path.join(home, ".claude", "agents"), { recursive: true });
  fs.mkdirSync(path.join(home, ".agents", "skills", "t3-subagent-routing"), { recursive: true });
  fs.mkdirSync(path.join(home, ".gemini", "antigravity", "rules"), { recursive: true });
  fs.mkdirSync(path.join(userdata, "providers", "antigravity", "inst-a", "config", "rules"), {
    recursive: true,
  });
  fs.mkdirSync(path.join(userdata, "providers", "antigravity", "inst-a", "config", "skills"), {
    recursive: true,
  });
  fs.mkdirSync(path.join(project, ".t3", "hub"), { recursive: true });

  // Project-level subagent override
  fs.writeFileSync(
    path.join(project, ".t3", "hub", "subagents.json"),
    JSON.stringify(
      [
        {
          id: "project-helper",
          name: "project-helper",
          role: "review",
          providerInstanceId: "codex",
          model: "gpt-6.2-sol",
          effort: "high",
          description: "Project reviewer",
          systemPrompt: "Review project diffs.",
          enabled: true,
          builtin: false,
          memoryPolicy: "readonly",
          avatarColor: "amber",
        },
      ],
      null,
      2
    ) + "\n",
    "utf8"
  );

  // Unmanaged user content that MUST be preserved verbatim
  const codexPrefix = "# User Codex Rules\nKeep my personal rule intact.\n";
  const codexFile = path.join(home, ".codex", "AGENTS.md");
  fs.writeFileSync(codexFile, codexPrefix, "utf8");

  const projectPrefix = "# Project Custom Rules\nNever drop this line.\n";
  const projectAgents = path.join(project, "AGENTS.md");
  fs.writeFileSync(projectAgents, projectPrefix, "utf8");

  // Unmanaged user skill & unmanaged user agent (no Hub marker) MUST be skipped untouched
  const unmanagedSkillPath = path.join(home, ".agents", "skills", "t3-subagent-routing", "SKILL.md");
  const unmanagedSkillText = "---\nname: user-owned-skill\n---\nHandcrafted user skill.\n";
  fs.writeFileSync(unmanagedSkillPath, unmanagedSkillText, "utf8");

  const unmanagedAgentPath = path.join(home, ".claude", "agents", "worker.md");
  const unmanagedAgentText = "---\nname: worker\n---\nHandcrafted user agent.\n";
  fs.writeFileSync(unmanagedAgentPath, unmanagedAgentText, "utf8");

  const baseArgs = [
    "sync",
    "--home",
    home,
    "--hub-dir",
    hub,
    "--t3-userdata-dir",
    userdata,
    "--project-root",
    project,
    "--extra-skill",
    extraSkill,
  ];
  const env = cleanEnv({ HOME: home });

  // 1. Initial --check reports drift (exit 1) and mutates NOTHING
  const check1 = spawnSync(RELEASE_BIN, [...baseArgs, "--check", "--json"], {
    encoding: "utf8",
    env,
  });
  assert.equal(check1.status, 1, `expected exit 1 on initial drift, stderr=${check1.stderr}`);
  const r1 = JSON.parse(check1.stdout);
  assert.equal(r1.ok, true);
  assert.equal(r1.check_only, true);
  assert.equal(r1.drifted, true);
  assert.ok(r1.drifted_count > 0);
  assert.equal(r1.skipped_unmanaged_count, 2);
  assert.equal(fs.existsSync(path.join(hub, "global-AGENTS.md")), false);
  assert.equal(fs.existsSync(path.join(hub, ".t3-sync.lock")), false);

  // 2. Run sync -> writes all managed targets (exit 0)
  const sync1 = spawnSync(RELEASE_BIN, [...baseArgs, "--json"], {
    encoding: "utf8",
    env,
  });
  assert.equal(sync1.status, 0, `expected exit 0 on sync, stderr=${sync1.stderr}`);
  const r2 = JSON.parse(sync1.stdout);
  assert.equal(r2.ok, true);
  assert.equal(r2.check_only, false);
  assert.equal(r2.drifted, false);
  assert.ok(r2.created_count > 0);
  assert.equal(r2.skipped_unmanaged_count, 2);

  // Verify unmanaged content preserved verbatim & unmanaged skill/agent untouched
  const codexAfter = fs.readFileSync(codexFile, "utf8");
  assert.ok(codexAfter.includes("Keep my personal rule intact."));
  assert.ok(codexAfter.includes("<!-- t3-hub-subagents:start -->"));

  const projectAfter = fs.readFileSync(projectAgents, "utf8");
  assert.ok(projectAfter.includes("Never drop this line."));
  assert.ok(projectAfter.includes("project-helper"));

  assert.equal(fs.readFileSync(unmanagedSkillPath, "utf8"), unmanagedSkillText);
  assert.equal(fs.readFileSync(unmanagedAgentPath, "utf8"), unmanagedAgentText);

  // Verify managed targets created
  assert.ok(fs.existsSync(path.join(hub, "global-AGENTS.md")));
  assert.ok(fs.existsSync(path.join(hub, "ACTIVE_ORCHESTRATION_MODE.md")));
  assert.ok(fs.existsSync(path.join(home, ".claude", "agents", "explorer.md")));
  assert.ok(fs.existsSync(extraSkill));

  // 3. Re-run --check -> clean (exit 0)
  const check2 = spawnSync(RELEASE_BIN, [...baseArgs, "--check", "--json"], {
    encoding: "utf8",
    env,
  });
  assert.equal(check2.status, 0, `expected exit 0 after sync, stderr=${check2.stderr}`);
  const r3 = JSON.parse(check2.stdout);
  assert.equal(r3.ok, true);
  assert.equal(r3.drifted, false);
  assert.equal(r3.drifted_count, 0);
  assert.equal(r3.skipped_unmanaged_count, 2);

  // 4. Tamper with a managed target -> --check immediately flags drift (exit 1)
  const activeModeFile = path.join(hub, "ACTIVE_ORCHESTRATION_MODE.md");
  fs.appendFileSync(activeModeFile, "\n<!-- tampered -->\n", "utf8");
  const check3 = spawnSync(RELEASE_BIN, [...baseArgs, "--check", "--json"], {
    encoding: "utf8",
    env,
  });
  assert.equal(check3.status, 1);
  const r4 = JSON.parse(check3.stdout);
  assert.equal(r4.drifted, true);
  assert.equal(r4.drifted_count, 1);
  const driftedEntry = r4.targets.find((item) => item.drifted);
  assert.ok(driftedEntry);
  assert.equal(driftedEntry.path, activeModeFile);

  // 5. Re-sync without --json (human summary) repairs drift
  const sync2 = spawnSync(RELEASE_BIN, baseArgs, { encoding: "utf8", env });
  assert.equal(sync2.status, 0);
  assert.match(sync2.stdout, /t3-hub sync: ok/);

  const check4 = spawnSync(RELEASE_BIN, [...baseArgs, "--check"], { encoding: "utf8", env });
  assert.equal(check4.status, 0);
  assert.match(check4.stdout, /t3-hub sync --check: ok/);
});

test("02. t3-hub sync fails closed on invalid args (exit 2), corrupt config (exit 1), and symlink target (exit 1)", (t) => {
  const root = makeTempDir(t, "t3-sync-failclosed-");
  const home = path.join(root, "home");
  const hub = path.join(home, ".t3", "hub");
  const env = cleanEnv({ HOME: home });

  // Invalid CLI flag -> exit 2
  const badArg = spawnSync(RELEASE_BIN, ["sync", "--does-not-exist"], { encoding: "utf8", env });
  assert.equal(badArg.status, 2);
  assert.match(badArg.stderr, /unknown argument/);

  // Corrupt subagents.json -> exit 1
  fs.mkdirSync(hub, { recursive: true });
  fs.writeFileSync(path.join(hub, "subagents.json"), "{broken json", "utf8");
  fs.writeFileSync(path.join(hub, "orchestration-config.json"), "{}", "utf8");
  const badCfg = spawnSync(RELEASE_BIN, ["sync", "--home", home, "--hub-dir", hub], {
    encoding: "utf8",
    env,
  });
  assert.equal(badCfg.status, 1);
  assert.ok(badCfg.stderr.trim().length > 0);

  // Symlink target -> exit 1 fail-closed
  writeSyncConfigs(hub);
  fs.mkdirSync(path.join(home, ".codex"), { recursive: true });
  const outside = path.join(root, "outside.md");
  fs.writeFileSync(outside, "sensitive\n", "utf8");
  fs.symlinkSync(outside, path.join(home, ".codex", "AGENTS.md"));
  const symRes = spawnSync(RELEASE_BIN, ["sync", "--home", home, "--hub-dir", hub], {
    encoding: "utf8",
    env,
  });
  assert.equal(symRes.status, 1);
  assert.ok(symRes.stderr.trim().length > 0);
  assert.equal(fs.readFileSync(outside, "utf8"), "sensitive\n");
});

test("03. t3-hub hook stop parity with memory-stop-hook.mjs across skip, block, throttle, recent memory & latency", (t) => {
  assert.ok(
    fs.existsSync(REF_STOP_HOOK_MJS),
    `reference stop hook script missing at ${REF_STOP_HOOK_MJS}`
  );

  const root = makeTempDir(t, "t3-stop-parity-");
  const repo = makeGitRepo(t, "t3-stop-git-");

  // Two isolated home/hub pairs so throttle stamps never collide between Node ref and Rust
  const refHome = path.join(root, "ref-home");
  const refHub = path.join(refHome, ".t3", "hub");
  const rustHome = path.join(root, "rust-home");
  const rustHub = path.join(rustHome, ".t3", "hub");
  for (const h of [refHub, rustHub]) {
    fs.mkdirSync(h, { recursive: true });
    fs.writeFileSync(
      path.join(h, "memory-access.json"),
      JSON.stringify({ version: 1, enabled: true }) + "\n",
      "utf8"
    );
  }

  // Prepare read-only transcript inside both isolated homes (.claude/ro.jsonl)
  const roLines = [
    JSON.stringify({
      type: "assistant",
      message: { content: [{ type: "tool_use", name: "Read" }] },
    }),
    JSON.stringify({
      type: "assistant",
      message: { content: [{ type: "tool_use", name: "mcp__t3_hub__memory_search" }] },
    }),
  ].join("\n") + "\n";

  const refRoPath = path.join(refHome, ".claude", "ro.jsonl");
  const rustRoPath = path.join(rustHome, ".claude", "ro.jsonl");
  fs.mkdirSync(path.dirname(refRoPath), { recursive: true });
  fs.mkdirSync(path.dirname(rustRoPath), { recursive: true });
  fs.writeFileSync(refRoPath, roLines, "utf8");
  fs.writeFileSync(rustRoPath, roLines, "utf8");

  function runRef(stdinText) {
    return spawnSync(process.execPath, [REF_STOP_HOOK_MJS], {
      input: stdinText,
      encoding: "utf8",
      env: cleanEnv({
        HOME: refHome,
        T3_HUB_DIR: refHub,
        T3_MEMORY_VAULT_DIR: path.join(refHub, "memory"),
      }),
    });
  }

  function runRust(stdinText) {
    return spawnSync(
      RELEASE_BIN,
      [
        "hook",
        "stop",
        "--home-dir",
        rustHome,
        "--hub-dir",
        rustHub,
        "--run-dir",
        path.join(rustHub, "run"),
        "--vault-dir",
        path.join(rustHub, "memory"),
      ],
      {
        input: stdinText,
        encoding: "utf8",
        env: cleanEnv({ HOME: rustHome }),
      }
    );
  }

  function assertStopParity(label, refStdin, rustStdin = refStdin) {
    const refRes = runRef(refStdin);
    const rustRes = runRust(rustStdin);
    assert.equal(refRes.status, 0, `${label}: ref exit=${refRes.status} stderr=${refRes.stderr}`);
    assert.equal(rustRes.status, 0, `${label}: rust exit=${rustRes.status} stderr=${rustRes.stderr}`);
    const refOut = refRes.stdout.trim();
    const rustOut = rustRes.stdout.trim();
    if (!refOut) {
      assert.equal(rustOut, "", `${label}: expected silent stdout, got ${rustOut}`);
      return null;
    }
    const refJson = JSON.parse(refOut);
    const rustJson = JSON.parse(rustOut);
    assert.deepEqual(rustJson, refJson, `${label}: JSON mismatch`);
    return rustJson;
  }

  // 3a. Clean repo (no code changes) -> skip
  assertStopParity("clean repo", JSON.stringify({ cwd: repo, session_id: "sess-clean" }));

  // 3b. Docs-only change (README.md) -> skip
  fs.writeFileSync(path.join(repo, "README.md"), "# Demo\nUpdated docs.\n", "utf8");
  assertStopParity("docs-only", JSON.stringify({ cwd: repo, session_id: "sess-docs" }));

  // Make a real code modification
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const x = 42;\n", "utf8");

  // 3c. stop_hook_active: true -> skip
  assertStopParity(
    "stop_hook_active",
    JSON.stringify({ cwd: repo, session_id: "sess-active", stop_hook_active: true })
  );

  // 3d. SubagentStop -> skip
  assertStopParity(
    "SubagentStop",
    JSON.stringify({ cwd: repo, session_id: "sess-sub", hook_event_name: "SubagentStop" })
  );

  // 3e. Read-only transcript -> skip
  assertStopParity(
    "readonly transcript",
    JSON.stringify({ cwd: repo, session_id: "sess-ro", transcript_path: refRoPath }),
    JSON.stringify({ cwd: repo, session_id: "sess-ro", transcript_path: rustRoPath })
  );

  // 3f. Malformed JSON -> fail-open exit 0, empty stdout
  assertStopParity("malformed JSON", "{not valid json");

  // 3g. Real code change -> block decision (exact parity) + 20m throttle on 2nd run
  const hitPayload = JSON.stringify({ cwd: repo, session_id: "sess-block-1" });
  const hit = assertStopParity("dirty code hit", hitPayload);
  assert.ok(hit);
  assert.equal(hit.decision, "block");
  assert.ok(hit.reason.startsWith("[T3 自动化记忆提醒]"));

  // Second run for same session within 20m window -> throttled silent skip
  const throttled = assertStopParity("20m throttle skip", hitPayload);
  assert.equal(throttled, null);

  // Confirm read-only vault check never created index.sqlite when vault didn't exist
  assert.equal(fs.existsSync(path.join(rustHub, "memory", "index.sqlite")), false);

  // 3h. Recent memory written to vault -> Rust stop hook suppresses block silently
  const saveRes = spawnSync(
    RELEASE_BIN,
    [
      "memory",
      "save",
      "--vault-dir",
      path.join(rustHub, "memory"),
      "--embed-url",
      "offline",
      "--project-root",
      repo,
      "--module",
      "pitfalls",
      "--title",
      "Parity recent memory",
      "--content",
      "Saved within 10 minute window to suppress stop hook.",
    ],
    { encoding: "utf8", env: cleanEnv({ HOME: rustHome }) }
  );
  assert.equal(saveRes.status, 0, `memory save failed: ${saveRes.stderr}`);
  const afterMemRes = runRust(JSON.stringify({ cwd: repo, session_id: "sess-after-mem" }));
  assert.equal(afterMemRes.status, 0);
  assert.equal(afterMemRes.stdout.trim(), "", "expected recent memory to suppress stop hook");

  // 3i. Release latency budget (< 20ms median on steady-state throttled & transcript-inspected runs)
  const perfHome = path.join(root, "perf-home");
  const perfHub = path.join(perfHome, ".t3", "hub");
  fs.mkdirSync(perfHub, { recursive: true });
  fs.writeFileSync(
    path.join(perfHub, "memory-access.json"),
    JSON.stringify({ version: 1, enabled: true }) + "\n",
    "utf8"
  );
  const perfRo = path.join(perfHome, ".claude", "ro.jsonl");
  fs.mkdirSync(path.dirname(perfRo), { recursive: true });
  fs.writeFileSync(perfRo, roLines, "utf8");

  const perfArgs = [
    "hook",
    "stop",
    "--home-dir",
    perfHome,
    "--hub-dir",
    perfHub,
    "--run-dir",
    path.join(perfHub, "run"),
    "--vault-dir",
    path.join(perfHub, "memory"),
  ];
  const perfEnv = cleanEnv({ HOME: perfHome });
  // Seed throttle stamp + warm up binary cache
  const warmPayload = JSON.stringify({ cwd: repo, session_id: "perf-throttled" });
  const warm = spawnSync(RELEASE_BIN, perfArgs, {
    input: warmPayload,
    encoding: "utf8",
    env: perfEnv,
  });
  assert.equal(warm.status, 0);
  assert.equal(JSON.parse(warm.stdout.trim()).decision, "block");

  for (const [label, payload] of [
    ["throttled-path", warmPayload],
    ["readonly-transcript-path", JSON.stringify({ cwd: repo, session_id: "perf-ro", transcript_path: perfRo })],
  ]) {
    const samples = [];
    for (let i = 0; i < 7; i++) {
      const t0 = performance.now();
      const res = spawnSync(RELEASE_BIN, perfArgs, {
        input: payload,
        encoding: "utf8",
        env: perfEnv,
      });
      const dt = performance.now() - t0;
      assert.equal(res.status, 0);
      assert.equal(res.stdout.trim(), "");
      samples.push(dt);
    }
    samples.sort((a, b) => a - b);
    const median = samples[Math.floor(samples.length / 2)];
    assert.ok(
      median < 20,
      `expected t3-hub hook stop (${label}) median latency < 20ms, got ${median.toFixed(2)}ms (samples: ${samples.map((n) => n.toFixed(2)).join(", ")})`
    );
  }
});

test("04. t3-hub mcp --memory-only & scripts/t3-mcp-router expose 10 tools and fail-closed on skill_read", (t) => {
  const root = makeTempDir(t, "t3-mcp-memonly-");
  const home = path.join(root, "home");
  const hub = path.join(home, ".t3", "hub");
  const vault = path.join(hub, "memory");
  const proj = path.join(root, "proj");
  fs.mkdirSync(hub, { recursive: true });
  fs.mkdirSync(proj, { recursive: true });
  fs.writeFileSync(
    path.join(hub, "memory-access.json"),
    JSON.stringify({ version: 1, enabled: true }) + "\n",
    "utf8"
  );

  // Seed a skill so skill_read would succeed if not blocked by --memory-only
  const skillDir = path.join(hub, "skills", "demo-skill");
  fs.mkdirSync(skillDir, { recursive: true });
  fs.writeFileSync(path.join(skillDir, "SKILL.md"), "# Demo Skill\n", "utf8");

  const env = cleanEnv({
    HOME: home,
    T3_HUB_BIN: RELEASE_BIN,
    T3_EMBED_URL: "offline",
    T3CODE_THREAD_ID: "main-thread-parity",
  });

  const expectedMemoryOnlyTools = [
    "memory_status",
    "memory_search",
    "memory_read",
    "memory_write",
    "memory_consolidate",
    "memory_rollback",
    "memory_export_spec",
    "memory_candidate_review",
    "memory_transcript_search",
    "context_search",
    "codegraph_search",
    "codegraph_callers",
    "codegraph_callees",
    "codegraph_impact",
    "codegraph_status",
    "plan_update",
  ];

  const batchRequests = [
    {
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "test", version: "1" } },
    },
    { jsonrpc: "2.0", method: "notifications/initialized" },
    { jsonrpc: "2.0", id: 2, method: "tools/list", params: {} },
    {
      jsonrpc: "2.0",
      id: 3,
      method: "tools/call",
      params: { name: "memory_status", arguments: {} },
    },
    {
      jsonrpc: "2.0",
      id: 4,
      method: "tools/call",
      params: {
        name: "memory_write",
        arguments: {
          projectRoot: proj,
          module: "architecture",
          title: "Memory only MCP parity",
          content: "Verified stdio JSON-RPC memory_write in --memory-only mode.",
        },
      },
    },
    {
      jsonrpc: "2.0",
      id: 5,
      method: "tools/call",
      params: {
        name: "plan_update",
        arguments: {
          title: "Parity Plan",
          steps: [{ text: "Verify memory-only", status: "completed" }],
        },
      },
    },
    {
      jsonrpc: "2.0",
      id: 6,
      method: "tools/call",
      params: { name: "skill_read", arguments: { slug: "demo-skill" } },
    },
  ];

  const mcpArgs = [
    "--memory-only",
    "--project-root",
    proj,
    "--vault-dir",
    vault,
    "--hub-dir",
    hub,
  ];

  // Test both direct `t3-hub mcp --memory-only` and thin wrapper `scripts/t3-mcp-router --memory-only`
  for (const [label, cmd, args] of [
    ["direct t3-hub mcp --memory-only", RELEASE_BIN, ["mcp", ...mcpArgs]],
    ["wrapper scripts/t3-mcp-router --memory-only", MCP_ROUTER_SCRIPT, mcpArgs],
  ]) {
    const responses = sendJsonRpcBatch(cmd, args, batchRequests, env);
    assert.equal(responses.length, 6, `${label}: expected 6 responses (notification produces none)`);

    // 1. initialize
    assert.equal(responses[0].id, 1);
    assert.equal(responses[0].result.serverInfo.name, "t3-hub");

    // 2. tools/list -> exactly 10 tools, no skill_read
    assert.equal(responses[1].id, 2);
    const toolNames = responses[1].result.tools.map((tool) => tool.name);
    assert.deepEqual(toolNames, expectedMemoryOnlyTools, `${label}: tools/list mismatch`);
    assert.equal(toolNames.includes("skill_read"), false);

    // 3. memory_status
    const statusPayload = JSON.parse(responses[2].result.content[0].text);
    assert.equal(statusPayload.projectBound, true, `${label}: expected projectBound=true`);
    assert.equal(statusPayload.projectRoot, proj);

    // 4. memory_write
    const writePayload = JSON.parse(responses[3].result.content[0].text);
    assert.equal(writePayload.ok, true, `${label}: expected memory_write ok`);

    // 5. plan_update
    const planPayload = JSON.parse(responses[4].result.content[0].text);
    assert.equal(planPayload.ok, true, `${label}: expected plan_update ok`);

    // 6. skill_read -> fail-closed JSON-RPC error
    assert.equal(responses[5].id, 6);
    assert.equal(responses[5].result, undefined, `${label}: skill_read must not return result`);
    assert.ok(responses[5].error, `${label}: skill_read must return JSON-RPC error`);
    assert.equal(responses[5].error.code, -32602);
    assert.match(responses[5].error.message, /memory-only/i);
  }

  // Verify full mode (without --memory-only) still exposes the same tools plus skill_read
  const fullResponses = sendJsonRpcBatch(
    RELEASE_BIN,
    ["mcp", "--project-root", proj, "--vault-dir", vault, "--hub-dir", hub],
    [
      { jsonrpc: "2.0", id: 1, method: "tools/list", params: {} },
      {
        jsonrpc: "2.0",
        id: 2,
        method: "tools/call",
        params: { name: "skill_read", arguments: { slug: "demo-skill" } },
      },
    ],
    env
  );
  const fullToolNames = fullResponses[0].result.tools.map((tool) => tool.name);
  assert.equal(fullToolNames.length, expectedMemoryOnlyTools.length + 1);
  assert.equal(fullToolNames.includes("skill_read"), true);
  const skillPayload = JSON.parse(fullResponses[1].result.content[0].text);
  assert.equal(skillPayload.ok, true);
  assert.match(skillPayload.content, /Demo Skill/);
});

test("05. adversarial boundaries: open-pipe stop hook < 250ms, flag-swallow exit 2, markdown-only recent memory, and stop wrapper fallback", async (t) => {
  const root = makeTempDir(t, "t3-adversarial-");
  const repo = makeGitRepo(t, "t3-adv-repo-");
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const x = 999;\n", "utf8");

  // 5a. Stop hook returns in < 250ms when caller writes complete JSON and leaves stdin pipe OPEN
  const openHome = path.join(root, "open-home");
  const openHub = path.join(openHome, ".t3", "hub");
  fs.mkdirSync(openHub, { recursive: true });
  fs.writeFileSync(
    path.join(openHub, "memory-access.json"),
    JSON.stringify({ version: 1, enabled: true }) + "\n",
    "utf8"
  );

  const openPipeResult = await new Promise((resolve, reject) => {
    const t0 = performance.now();
    const child = spawn(
      RELEASE_BIN,
      [
        "hook",
        "stop",
        "--home-dir",
        openHome,
        "--hub-dir",
        openHub,
        "--run-dir",
        path.join(openHub, "run"),
        "--vault-dir",
        path.join(openHub, "memory"),
      ],
      {
        stdio: ["pipe", "pipe", "pipe"],
        env: cleanEnv({ HOME: openHome }),
      }
    );
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (d) => {
      stdout += d;
    });
    child.stderr.on("data", (d) => {
      stderr += d;
    });
    const killTimer = setTimeout(() => {
      child.kill("SIGKILL");
      reject(new Error("t3-hub hook stop blocked waiting for EOF on open pipe"));
    }, 2000);
    child.once("error", (err) => {
      clearTimeout(killTimer);
      reject(err);
    });
    child.once("close", (code) => {
      clearTimeout(killTimer);
      resolve({ code, stdout, stderr, elapsedMs: performance.now() - t0 });
    });

    // Write complete JSON and intentionally keep child.stdin OPEN (do NOT call .end()).
    child.stdin.write(JSON.stringify({ cwd: repo, session_id: "open-pipe-sess" }));
  });
  assert.equal(openPipeResult.code, 0, `stderr=${openPipeResult.stderr}`);
  assert.ok(
    openPipeResult.elapsedMs < 250,
    `expected stop hook with open pipe to return in < 250ms, took ${openPipeResult.elapsedMs.toFixed(1)}ms`
  );
  const openPipeJson = JSON.parse(openPipeResult.stdout.trim());
  assert.equal(openPipeJson.decision, "block");

  // 5b. CLI flag swallowing rejected before touching vault/config (exit 2)
  const missingVaultDir = path.join(root, "never-created-vault");
  const badMcp = spawnSync(
    RELEASE_BIN,
    ["mcp", "--vault-dir", missingVaultDir, "--project-root", "--memory-only"],
    { encoding: "utf8", env: cleanEnv({ HOME: openHome }) }
  );
  assert.equal(badMcp.status, 2, `expected exit 2 for swallowed flag, got ${badMcp.status}: ${badMcp.stderr}`);
  assert.match(badMcp.stderr, /missing value for --project-root/i);
  assert.equal(fs.existsSync(missingVaultDir), false, "must reject CLI args before creating vault");

  const badSync = spawnSync(
    RELEASE_BIN,
    ["sync", "--home", "--check"],
    { encoding: "utf8", env: cleanEnv({ HOME: openHome }) }
  );
  assert.equal(badSync.status, 2, `expected exit 2 for sync swallowed flag, got ${badSync.status}`);
  assert.match(badSync.stderr, /missing value for --home/i);

  // 5c. Recent project Markdown write suppresses stop hook even when SQLite index.sqlite is absent
  const mdHome = path.join(root, "md-home");
  const mdHub = path.join(mdHome, ".t3", "hub");
  const mdVault = path.join(mdHub, "memory");
  fs.mkdirSync(mdHub, { recursive: true });
  fs.writeFileSync(
    path.join(mdHub, "memory-access.json"),
    JSON.stringify({ version: 1, enabled: true }) + "\n",
    "utf8"
  );
  const { createHash } = require("node:crypto");
  const repoBaseSlug = path.basename(repo);
  const repoScopeHash = createHash("sha256").update(repo).digest("hex");
  const projMdDir = path.join(mdVault, "projects", repoBaseSlug);
  fs.mkdirSync(projMdDir, { recursive: true });
  fs.writeFileSync(
    path.join(projMdDir, "_meta.json"),
    JSON.stringify({ slug: repoBaseSlug, projectRoot: repo, scopeHash: repoScopeHash }) + "\n",
    "utf8"
  );
  fs.writeFileSync(
    path.join(projMdDir, "pitfalls.md"),
    "# Pitfalls\n\n## Fresh Markdown-only note\nWritten without SQLite index.\n",
    "utf8"
  );
  assert.equal(fs.existsSync(path.join(mdVault, "index.sqlite")), false);

  const mdOnlyRes = spawnSync(
    RELEASE_BIN,
    [
      "hook",
      "stop",
      "--home-dir",
      mdHome,
      "--hub-dir",
      mdHub,
      "--run-dir",
      path.join(mdHub, "run"),
      "--vault-dir",
      mdVault,
    ],
    {
      input: JSON.stringify({ cwd: repo, session_id: "md-only-sess" }),
      encoding: "utf8",
      env: cleanEnv({ HOME: mdHome }),
    }
  );
  assert.equal(mdOnlyRes.status, 0);
  assert.equal(
    mdOnlyRes.stdout.trim(),
    "",
    `expected recent project Markdown to suppress reminder, got: ${mdOnlyRes.stdout}`
  );
  assert.equal(
    fs.existsSync(path.join(mdVault, "index.sqlite")),
    false,
    "read-only Markdown check must not create index.sqlite"
  );

  // 5d. scripts/memory-stop-hook.mjs falls back to legacy JS Stop logic when T3_HUB_BIN is missing
  //     or points to an older binary whose `version` JSON lacks `capabilities.hookStop === true`.
  const fbMissingHome = path.join(root, "fb-missing-home");
  const fbMissingHub = path.join(fbMissingHome, ".t3", "hub");
  fs.mkdirSync(fbMissingHub, { recursive: true });
  fs.writeFileSync(
    path.join(fbMissingHub, "memory-access.json"),
    JSON.stringify({ version: 1, enabled: true }) + "\n",
    "utf8"
  );
  const fbMissing = spawnSync(process.execPath, [STOP_HOOK_WRAPPER_MJS], {
    input: JSON.stringify({ cwd: repo, session_id: "fallback-missing" }),
    encoding: "utf8",
    env: cleanEnv({
      HOME: fbMissingHome,
      T3_HUB_DIR: fbMissingHub,
      T3_MEMORY_VAULT_DIR: path.join(fbMissingHub, "memory"),
      T3_HUB_BIN: path.join(root, "nonexistent-t3-hub"),
    }),
  });
  assert.equal(fbMissing.status, 0, `stderr=${fbMissing.stderr}`);
  const fbMissingJson = JSON.parse(fbMissing.stdout.trim());
  assert.equal(fbMissingJson.decision, "block");
  assert.ok(fbMissingJson.reason.startsWith("[T3 自动化记忆提醒]"));

  // Mock legacy binary that outputs version JSON without capabilities.hookStop === true
  const legacyBin = path.join(root, "legacy-t3-hub");
  fs.writeFileSync(
    legacyBin,
    `#!/bin/sh
if [ "$1" = "version" ]; then
  echo '{"ok":true,"version":"1.0.0","capabilities":{"rustMemory":true,"hookStop":false}}'
  exit 0
fi
echo '{"decision":"SHOULD_NOT_BE_CALLED"}'
exit 0
`,
    { encoding: "utf8", mode: 0o755 }
  );
  const fbLegacyHome = path.join(root, "fb-legacy-home");
  const fbLegacyHub = path.join(fbLegacyHome, ".t3", "hub");
  fs.mkdirSync(fbLegacyHub, { recursive: true });
  fs.writeFileSync(
    path.join(fbLegacyHub, "memory-access.json"),
    JSON.stringify({ version: 1, enabled: true }) + "\n",
    "utf8"
  );
  const fbLegacy = spawnSync(process.execPath, [STOP_HOOK_WRAPPER_MJS], {
    input: JSON.stringify({ cwd: repo, session_id: "fallback-legacy" }),
    encoding: "utf8",
    env: cleanEnv({
      HOME: fbLegacyHome,
      T3_HUB_DIR: fbLegacyHub,
      T3_MEMORY_VAULT_DIR: path.join(fbLegacyHub, "memory"),
      T3_HUB_BIN: legacyBin,
    }),
  });
  assert.equal(fbLegacy.status, 0, `stderr=${fbLegacy.stderr}`);
  const fbLegacyJson = JSON.parse(fbLegacy.stdout.trim());
  assert.equal(fbLegacyJson.decision, "block");
  assert.ok(fbLegacyJson.reason.startsWith("[T3 自动化记忆提醒]"));
});
