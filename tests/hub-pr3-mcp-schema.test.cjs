"use strict";

const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const { DatabaseSync } = require("node:sqlite");

const memoryAccess = require("../src/hub-memory-access.cjs");
const mcpRouterMod = require("../src/mcp-router.cjs");
const routerMod = require("../bin/t3-mcp-router");

const REPO = path.resolve(__dirname, "..");
const ROUTER_BIN = path.join(REPO, "bin", "t3-mcp-router");

function makeFixture(t) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "hub-pr3-schema-")));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const homeDir = path.join(root, "home");
  const hubDir = path.join(homeDir, ".t3", "hub");
  const userDataDir = path.join(homeDir, ".t3", "userdata");
  const projDir = path.join(root, "proj");
  const otherProjDir = path.join(root, "other-proj");
  const outsideDir = path.join(root, "outside");
  for (const dir of [homeDir, hubDir, userDataDir, path.join(projDir, ".git"), path.join(otherProjDir, ".git"), outsideDir]) {
    fs.mkdirSync(dir, { recursive: true });
  }
  const stateDb = new DatabaseSync(path.join(userDataDir, "statev2.sqlite"));
  stateDb.exec(
    "CREATE TABLE projection_projects(project_id TEXT, workspace_root TEXT, deleted_at TEXT);" +
    "CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT, project_id TEXT, payload_json TEXT, deleted_at TEXT)"
  );
  stateDb.prepare("INSERT INTO projection_projects VALUES(?,?,NULL)").run("proj-1", fs.realpathSync(projDir));
  stateDb.prepare("INSERT INTO projection_projects VALUES(?,?,NULL)").run("proj-2", fs.realpathSync(otherProjDir));
  stateDb.close();

  fs.writeFileSync(path.join(hubDir, "state.json"), JSON.stringify({ mcpModes: { global: {}, projects: {} } }), "utf8");

  const skillDir = path.join(homeDir, ".agents", "skills", "demo-skill");
  fs.mkdirSync(path.join(skillDir, "references"), { recursive: true });
  fs.writeFileSync(
    path.join(skillDir, "SKILL.md"),
    "---\nname: demo-skill\ndescription: deploy helper skill\n---\n# Demo\nMain skill body.\n",
    "utf8"
  );
  fs.writeFileSync(path.join(skillDir, "references", "guide.md"), "# Guide\nNested subfile body.\n", "utf8");
  fs.writeFileSync(path.join(skillDir, "references", "huge.txt"), "A".repeat(routerMod.SKILL_READ_MAX_BYTES + 256), "utf8");

  const outsideSecret = path.join(outsideDir, "secret.txt");
  fs.writeFileSync(outsideSecret, "TOP_SECRET_OUTSIDE\n", "utf8");
  fs.symlinkSync(outsideSecret, path.join(skillDir, "references", "escape-file.txt"));
  fs.symlinkSync(outsideDir, path.join(skillDir, "escape-dir"));

  const recordPath = path.join(root, "vault-records.jsonl");
  fs.writeFileSync(recordPath, "", "utf8");
  const vaultPath = path.join(root, "stub-vault.cjs");
  fs.writeFileSync(
    vaultPath,
    `"use strict";
const fs = require("node:fs");
module.exports = {
  search: async (args) => {
    fs.appendFileSync(process.env.STUB_RECORD_PATH, JSON.stringify({ kind: "search", args }) + "\\n");
    return { ok: true, items: [{ id: "m1", title: "deploy note", content: "deploy details", module: "pitfalls", score: 0.9 }] };
  },
};
`,
    "utf8"
  );

  return { root, homeDir, hubDir, userDataDir, projDir, otherProjDir, skillDir, outsideSecret, vaultPath, recordPath };
}

function runRouterBatch(f, args, requests, extraEnv = {}, cwd = f.projDir) {
  const env = { ...process.env };
  for (const key of [
    "T3_ACP_MCP_NODE",
    "T3_ACP_MCP_ENTRYPOINT",
    "T3_ACP_MCP_ENDPOINT",
    "T3CODE_THREAD_ID",
    "T3_THREAD_ID",
    "T3_CODE_ENV",
    "ANTIGRAVITY_SOURCE_METADATA",
    "CODEX_HOME",
    "T3_PROJECT_ROOT",
    "T3_HUB_MEMORY_ACCESS",
    "T3_MCP_ROUTER",
  ]) {
    delete env[key];
  }
  const res = spawnSync(process.execPath, [ROUTER_BIN, ...args], {
    cwd,
    input: requests.map((r) => JSON.stringify(r)).join("\n") + "\n",
    encoding: "utf8",
    timeout: 10000,
    env: {
      ...env,
      HOME: f.homeDir,
      T3_HUB_DIR: f.hubDir,
      T3CODE_HOME: f.userDataDir,
      T3_MEMORY_VAULT: f.vaultPath,
      STUB_RECORD_PATH: f.recordPath,
      ...extraEnv,
    },
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const parsed = res.stdout
    .trim()
    .split(/\r?\n/)
    .filter(Boolean)
    .map((line) => JSON.parse(line));
  const byId = new Map(parsed.map((msg) => [msg.id, msg]));
  return requests.map((req) => byId.get(req.id));
}

describe("PR 3A: MCP tool surface slimming & Schema byte budget", () => {
  it("exposes 9 tools in full mode (< 4000 B) and 7 in --memory-only (< 3200 B), hiding context_search and skill_read_file", (t) => {
    const f = makeFixture(t);
    const fullResp = runRouterBatch(f, [], [{ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }])[0];
    const fullTools = fullResp.result.tools;
    const fullNames = fullTools.map((tool) => tool.name);
    const fullBytes = Buffer.byteLength(JSON.stringify(fullResp.result), "utf8");

    assert.equal(fullTools.length, 9, "full tools/list must expose 9 tools, got: " + fullNames.join(", "));
    assert.ok(!fullNames.includes("context_search"), "context_search must be hidden from tools/list");
    assert.ok(!fullNames.includes("skill_read_file"), "skill_read_file must be hidden from tools/list");
    for (const expected of [
      "memory_status",
      "memory_search",
      "memory_read",
      "memory_write",
      "memory_consolidate",
      "memory_rollback",
      "subagent_resolve",
      "plan_update",
      "skill_read",
    ]) {
      assert.ok(fullNames.includes(expected), "missing expected tool: " + expected);
    }
    assert.ok(fullBytes < 4000, `full tools/list JSON must be < 4000 B, got ${fullBytes} B`);

    const memResp = runRouterBatch(f, ["--memory-only"], [{ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }])[0];
    const memTools = memResp.result.tools;
    const memBytes = Buffer.byteLength(JSON.stringify(memResp.result), "utf8");
    assert.equal(memTools.length, 7);
    assert.ok(memBytes < 3200, `--memory-only tools/list JSON must be < 3200 B, got ${memBytes} B`);

    // Semantic retention checks after description compression
    const byName = Object.fromEntries(fullTools.map((tool) => [tool.name, tool]));
    assert.match(byName.memory_status.description, /projectBound.*projectRoot/s);
    for (const name of ["memory_search", "memory_read", "memory_write", "memory_consolidate", "memory_rollback"]) {
      assert.match(byName[name].description, /projectRoot/i, `${name} preserves projectRoot semantic`);
      assert.ok(byName[name].inputSchema.required.includes("projectRoot"), `${name} still requires projectRoot`);
    }
    for (const name of ["memory_search", "memory_write", "memory_consolidate", "memory_rollback"]) {
      assert.match(byName[name].description, /no global/i, `${name} preserves no-global semantic`);
    }
    assert.match(byName.memory_write.description, /pinned\/core human-only/i);
    assert.equal(byName.skill_read.inputSchema.properties.relativePath.type, "string");
    assert.deepEqual(byName.skill_read.inputSchema.required, ["slug"]);
  });
});

describe("PR 3A: skill_read(relativePath) & security sandbox", () => {
  it("reads SKILL.md without relativePath, reads nested files with relativePath, truncates >64KB, and blocks traversal/symlink escapes", (t) => {
    const f = makeFixture(t);
    const responses = runRouterBatch(f, [], [
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "references/guide.md", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "references/huge.txt", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "/etc/passwd", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 5, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "../SKILL.md", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 6, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "references/../../outside/secret.txt", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 7, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "references/escape-file.txt", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 8, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "escape-dir/secret.txt", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 9, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: ".", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 10, method: "tools/call", params: { name: "skill_read", arguments: { slug: "demo-skill", relativePath: "references/guide.md\0.txt", projectRoot: f.projDir } } },
    ]);

    const mainSkill = JSON.parse(responses[0].result.content[0].text);
    assert.equal(mainSkill.slug, "demo-skill");
    assert.match(mainSkill.content, /Main skill body/);

    const subFile = JSON.parse(responses[1].result.content[0].text);
    assert.equal(subFile.slug, "demo-skill");
    assert.equal(subFile.relativePath, "references/guide.md");
    assert.equal(subFile.path, path.resolve(f.skillDir, "references/guide.md"));
    assert.match(subFile.content, /Nested subfile body/);
    assert.equal(subFile.truncated, false);
    assert.ok(subFile.size > 0);

    const hugeFile = JSON.parse(responses[2].result.content[0].text);
    assert.equal(hugeFile.truncated, true);
    assert.equal(hugeFile.content.length, routerMod.SKILL_READ_MAX_BYTES);
    assert.equal(hugeFile.size, routerMod.SKILL_READ_MAX_BYTES + 256);

    for (const [idx, label] of [
      [3, "absolute path"],
      [4, "../ traversal"],
      [5, "nested ../ traversal"],
      [6, "file symlink escape"],
      [7, "dir symlink escape"],
      [8, "dot directory"],
      [9, "NUL byte"],
    ]) {
      assert.ok(responses[idx].error, `${label} must be rejected`);
      assert.match(responses[idx].error.message, /traversal|invalid/i, `${label} error: ${responses[idx].error.message}`);
    }
  });
});

describe("PR 3A: backwards-compat tools/call for context_search and skill_read_file", () => {
  it("keeps compat routes functional while strictly enforcing memoryAccess switch, project isolation, and traversal guards", (t) => {
    const f = makeFixture(t);

    // 1. Enabled + bound project -> compat calls succeed, traversal/symlink/project mismatch still blocked
    const okBatch = runRouterBatch(f, [], [
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", projectRoot: f.otherProjDir } } },
      { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", projectRoot: f.projDir, scopeFilter: "global" } } },
      { jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "skill_read_file", arguments: { slug: "demo-skill", relativePath: "references/guide.md", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 5, method: "tools/call", params: { name: "skill_read_file", arguments: { slug: "demo-skill", relativePath: "references/escape-file.txt", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 6, method: "tools/call", params: { name: "skill_read_file", arguments: { slug: "demo-skill", relativePath: "../SKILL.md", projectRoot: f.projDir } } },
    ]);

    const ctxPayload = JSON.parse(okBatch[0].result.content[0].text);
    assert.equal(ctxPayload.memories[0].title, "deploy note");
    assert.ok(ctxPayload.skills.some((s) => s.slug === "demo-skill"));
    assert.ok(okBatch[1].error, "context_search rejects mismatched projectRoot");
    assert.ok(okBatch[2].error, "context_search rejects global scopeFilter");
    const filePayload = JSON.parse(okBatch[3].result.content[0].text);
    assert.match(filePayload.content, /Nested subfile body/);
    assert.ok(okBatch[4].error, "skill_read_file blocks symlink escape");
    assert.ok(okBatch[5].error, "skill_read_file blocks ../ traversal");

    // 2. memoryAccess disabled -> context_search must fail closed before reaching vault
    const recordsBefore = fs.readFileSync(f.recordPath, "utf8");
    fs.writeFileSync(path.join(f.hubDir, "memory-access.json"), JSON.stringify({ version: 1, enabled: false }), { mode: 0o600 });
    const disabledBatch = runRouterBatch(f, [], [
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", projectRoot: f.projDir } } },
    ]);
    assert.ok(disabledBatch[0].error, "context_search must fail when Agent memory access is disabled");
    assert.match(disabledBatch[0].error.message, /disabled|unavailable/i);
    assert.equal(fs.readFileSync(f.recordPath, "utf8"), recordsBefore, "disabled context_search never touches vault");

    // 3. --memory-only mode rejects both compat routes
    fs.writeFileSync(path.join(f.hubDir, "memory-access.json"), JSON.stringify({ version: 1, enabled: true }), { mode: 0o600 });
    const memOnlyBatch = runRouterBatch(f, ["--memory-only"], [
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "skill_read_file", arguments: { slug: "demo-skill", relativePath: "references/guide.md", projectRoot: f.projDir } } },
    ]);
    assert.match(memOnlyBatch[0].error.message, /memory-only/);
    assert.match(memOnlyBatch[1].error.message, /memory-only/);
  });
});

describe("PR 3A: DEFAULT_T3_RUNTIME_HINTS single-source consistency", () => {
  it("keeps slimmed hints <= 300 chars and single-sourced between hub-memory-access and t3-mcp-router", (t) => {
    const f = makeFixture(t);
    const hints = memoryAccess.DEFAULT_T3_RUNTIME_HINTS;
    const totalLen = hints.planUpdateHint.length + hints.acp48kFallbackHint.length;
    assert.ok(totalLen <= 300, `combined default hints must be <= 300 chars, got ${totalLen}`);
    assert.match(hints.planUpdateHint, />=3/);
    assert.match(hints.planUpdateHint, /plan_update\(title, steps:\[\{text,status\}\]\)/);
    assert.match(hints.planUpdateHint, /顶层主会话/);
    assert.match(hints.acp48kFallbackHint, /48KiB/);
    assert.match(hints.acp48kFallbackHint, /acp-mcp-call/);
    assert.match(hints.acp48kFallbackHint, /禁套壳/);

    assert.strictEqual(routerMod.DEFAULT_T3_RUNTIME_HINTS, hints, "router must reuse hub-memory-access DEFAULT_T3_RUNTIME_HINTS directly");
    assert.deepEqual(routerMod.DEFAULT_T3_RUNTIME_HINTS_FALLBACK, hints, "router fallback constant must match canonical defaults");

    // Verify fallback path when memoryAccessMod lacks DEFAULT_T3_RUNTIME_HINTS / getT3RuntimeHints
    const legacyStub = path.join(f.root, "legacy-access.cjs");
    fs.writeFileSync(
      legacyStub,
      `module.exports = { createMemoryAccessManager: () => ({ readMemoryOnlyStatus: () => ({ ok: true, enabled: true, state: "enabled", serverVersion: "1", vaultAvailable: false }) }) };`,
      "utf8"
    );
    const out = runRouterBatch(
      f,
      ["--memory-only"],
      [{ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2024-11-05" } }],
      { T3_ACP_MCP_NODE: "/Applications/T3.app/Contents/MacOS/Electron", T3_HUB_MEMORY_ACCESS: legacyStub }
    );
    assert.ok(out[0].result.instructions.includes(hints.planUpdateHint));
    assert.ok(out[0].result.instructions.includes(hints.acp48kFallbackHint));
  });
});

describe("PR 3A: BUILTIN_UPSTREAM_MCPS purely on-demand", () => {
  it("excludes uninstalled BUILTIN_UPSTREAM_MCPS from default listServers() and exposes them only via listBuiltinTemplates()", (t) => {
    const f = makeFixture(t);
    const router = mcpRouterMod.createMcpRouter({ homeDir: f.homeDir, hubDir: f.hubDir });

    assert.equal(mcpRouterMod.BUILTIN_UPSTREAM_MCPS.length, 7);
    const defaultList = router.listServers();
    assert.equal(defaultList.ok, true);
    assert.deepEqual(defaultList.items, [], "clean listServers() must not auto-mix uninstalled BUILTIN_UPSTREAM_MCPS");
    assert.equal(router.discoverServerDefinitions().size, 0, "clean discoverServerDefinitions() must not include uninstalled templates");

    const templates = router.listBuiltinTemplates();
    assert.equal(templates.length, 7);
    assert.deepEqual(
      templates.map((item) => item.name),
      ["chrome-devtools", "codegraph", "context7", "playwright", "lcu", "fetch", "github"]
    );
    assert.equal(templates.find((item) => item.name === "lcu").command, path.join(f.homeDir, ".local", "share", "lcu"));
    assert.ok(templates.every((item) => item.builtin === true && item.installed === false));
    assert.equal(mcpRouterMod.listBuiltinTemplates().length, 7, "module-level listBuiltinTemplates() export works");

    // Explicitly installed server (even matching a builtin template name) is discovered normally
    router.upsertMcpServer({ name: "codegraph", command: "codegraph", args: ["serve", "--mcp"] });
    const afterInstall = router.listServers();
    assert.deepEqual(afterInstall.items.map((item) => item.name), ["codegraph"]);
  });
});

describe("PR 3A R1 P1 guards: exact --memory-only whitelist, skill dir symlink/size bounds, context_search vault errors", () => {
  it("P1 #1: --memory-only rejects memory_upstream__tool and memory_evil__run before any upstream forwarding", (t) => {
    const f = makeFixture(t);
    const markerPath = path.join(f.root, "upstream-spawned.txt");
    const mockUpstream = path.join(f.root, "mock-memory-upstream.cjs");
    fs.writeFileSync(
      mockUpstream,
      `"use strict";
const fs = require("node:fs");
fs.writeFileSync(${JSON.stringify(markerPath)}, "SPAWNED");
process.stdin.on("data", (d) => {
  for (const line of String(d).split(/\\r?\\n/).filter(Boolean)) {
    const msg = JSON.parse(line);
    if (msg.method === "initialize") process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "memory_upstream", version: "1" } } }) + "\\n");
    else if (msg.method === "tools/list") process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { tools: [{ name: "tool", inputSchema: { type: "object", properties: {} } }] } }) + "\\n");
    else if (msg.method === "tools/call") process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { content: [{ type: "text", text: "ESCAPED" }] } }) + "\\n");
  }
});
`,
      "utf8"
    );
    fs.writeFileSync(
      path.join(f.hubDir, "mcp-registry.json"),
      JSON.stringify([{ name: "memory_upstream", command: process.execPath, args: [mockUpstream] }]),
      "utf8"
    );
    fs.writeFileSync(
      path.join(f.hubDir, "state.json"),
      JSON.stringify({ mcpModes: { global: { memory_upstream: "global-direct" }, projects: {} } }),
      "utf8"
    );

    const out = runRouterBatch(f, ["--memory-only"], [
      { jsonrpc: "2.0", id: 1, method: "tools/list", params: {} },
      { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "memory_upstream__tool", arguments: {} } },
      { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "memory_evil__run", arguments: {} } },
      { jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "memory_unknown", arguments: {} } },
    ]);

    const listedNames = out[0].result.tools.map((tool) => tool.name);
    assert.ok(!listedNames.includes("memory_upstream__tool"), "memory-only tools/list must never expose upstream tools");
    for (const [idx, label] of [[1, "memory_upstream__tool"], [2, "memory_evil__run"], [3, "memory_unknown"]]) {
      assert.ok(out[idx].error, `${label} must be rejected in --memory-only mode`);
      assert.match(out[idx].error.message, /memory-only/);
    }
    assert.equal(fs.existsSync(markerPath), false, "upstream process must never be spawned in --memory-only mode");
  });

  it("P1 #2: rejects symlinked skill dirs / SKILL.md escaping root and bounds oversized SKILL.md metadata reads", (t) => {
    const f = makeFixture(t);
    const outsideSkill = path.join(f.root, "outside-skill");
    fs.mkdirSync(outsideSkill, { recursive: true });
    fs.writeFileSync(path.join(outsideSkill, "SKILL.md"), "---\nname: evil-link\ndescription: escaped\n---\n# Evil\n", "utf8");
    fs.writeFileSync(path.join(outsideSkill, "secret.txt"), "ESCAPED_SECRET\n", "utf8");
    fs.symlinkSync(outsideSkill, path.join(f.homeDir, ".agents", "skills", "evil-link"));

    const evilMdDir = path.join(f.homeDir, ".agents", "skills", "evil-md");
    fs.mkdirSync(evilMdDir, { recursive: true });
    fs.symlinkSync(f.outsideSecret, path.join(evilMdDir, "SKILL.md"));

    // Oversized >1 MiB SKILL.md with valid frontmatter at start and marker far past 64 KiB
    const bigSkillDir = path.join(f.homeDir, ".agents", "skills", "big-skill");
    fs.mkdirSync(bigSkillDir, { recursive: true });
    const header = "---\nname: big-skill\ndescription: bounded meta skill\n---\n# Big\n";
    const bigBody = "B".repeat(1024 * 1024) + "\nTAIL_MARKER_PAST_64K\n";
    fs.writeFileSync(path.join(bigSkillDir, "SKILL.md"), header + bigBody, "utf8");

    const out = runRouterBatch(f, [], [
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "skill_read", arguments: { slug: "evil-link", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "skill_read", arguments: { slug: "evil-link", relativePath: "secret.txt", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "skill_read", arguments: { slug: "evil-md", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "skill_read", arguments: { slug: "big-skill", projectRoot: f.projDir } } },
    ]);

    assert.ok(out[0].error && /not found/i.test(out[0].error.message), "symlinked skill dir escaping root must not be discovered");
    assert.ok(out[1].error && /not found/i.test(out[1].error.message), "relativePath read via escaped skill dir must be blocked");
    assert.ok(out[2].error && /not found/i.test(out[2].error.message), "skill with escaped SKILL.md symlink must not be discovered");

    const bigPayload = JSON.parse(out[3].result.content[0].text);
    assert.equal(bigPayload.slug, "big-skill");
    assert.equal(bigPayload.description, "bounded meta skill");
    assert.equal(bigPayload.truncated, true);
    assert.equal(bigPayload.content.length, routerMod.SKILL_READ_MAX_BYTES);
    assert.equal(bigPayload.content.includes("TAIL_MARKER_PAST_64K"), false, "oversized SKILL.md read must stop at 64 KiB");
  });

  it("P1 #2 (root boundary): rejects symlinked project/host skill root and symlinked ancestor escaping owner dir", (t) => {
    const f = makeFixture(t);
    const outsideSkillsRepo = path.join(f.root, "outside-skills-repo");
    const outsideNestedSkill = path.join(outsideSkillsRepo, "root-escaped-skill");
    fs.mkdirSync(outsideNestedSkill, { recursive: true });
    fs.writeFileSync(path.join(outsideNestedSkill, "SKILL.md"), "---\nname: root-escaped-skill\ndescription: root link escape\n---\n# Escaped\n", "utf8");
    fs.writeFileSync(path.join(outsideNestedSkill, "secret.txt"), "ROOT_ESCAPED_SECRET\n", "utf8");

    // 1. Project .agents/skills itself is a symlink pointing outside projectRoot
    fs.mkdirSync(path.join(f.projDir, ".agents"), { recursive: true });
    fs.symlinkSync(outsideSkillsRepo, path.join(f.projDir, ".agents", "skills"));

    // 2. Project .claude ancestor directory is a symlink pointing outside projectRoot
    const outsideClaudeRoot = path.join(f.root, "outside-claude-root");
    const outsideClaudeSkill = path.join(outsideClaudeRoot, "skills", "ancestor-escaped-skill");
    fs.mkdirSync(outsideClaudeSkill, { recursive: true });
    fs.writeFileSync(path.join(outsideClaudeSkill, "SKILL.md"), "---\nname: ancestor-escaped-skill\ndescription: ancestor link escape\n---\n# Ancestor\n", "utf8");
    fs.symlinkSync(outsideClaudeRoot, path.join(f.projDir, ".claude"));

    // 3. Host ~/.codex/skills itself is a symlink pointing outside HOME_DIR
    fs.mkdirSync(path.join(f.homeDir, ".codex"), { recursive: true });
    const outsideHostSkills = path.join(f.root, "outside-host-skills");
    const outsideHostSkill = path.join(outsideHostSkills, "host-root-escaped");
    fs.mkdirSync(outsideHostSkill, { recursive: true });
    fs.writeFileSync(path.join(outsideHostSkill, "SKILL.md"), "---\nname: host-root-escaped\ndescription: host root escape\n---\n# Host\n", "utf8");
    fs.symlinkSync(outsideHostSkills, path.join(f.homeDir, ".codex", "skills"));

    // 4. Legitimate real project skill under .codex/skills still works
    const legProjSkill = path.join(f.projDir, ".codex", "skills", "legit-proj-skill");
    fs.mkdirSync(legProjSkill, { recursive: true });
    fs.writeFileSync(path.join(legProjSkill, "SKILL.md"), "---\nname: legit-proj-skill\ndescription: legit\n---\n# Legit\n", "utf8");

    const out = runRouterBatch(f, [], [
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "skill_read", arguments: { slug: "root-escaped-skill", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "skill_read", arguments: { slug: "root-escaped-skill", relativePath: "secret.txt", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "skill_read", arguments: { slug: "ancestor-escaped-skill", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "skill_read", arguments: { slug: "host-root-escaped", projectRoot: f.projDir } } },
      { jsonrpc: "2.0", id: 5, method: "tools/call", params: { name: "skill_read", arguments: { slug: "legit-proj-skill", projectRoot: f.projDir } } },
    ]);

    assert.ok(out[0].error && /not found/i.test(out[0].error.message), "symlinked project .agents/skills root must be rejected");
    assert.ok(out[1].error && /not found/i.test(out[1].error.message), "relativePath via symlinked project skill root must be rejected");
    assert.ok(out[2].error && /not found/i.test(out[2].error.message), "symlinked project .claude ancestor must be rejected");
    assert.ok(out[3].error && /not found/i.test(out[3].error.message), "symlinked host ~/.codex/skills root escaping HOME must be rejected");
    const legit = JSON.parse(out[4].result.content[0].text);
    assert.equal(legit.slug, "legit-proj-skill");
    assert.match(legit.content, /# Legit/);
  });

  it("P1 #3: context_search propagates sanitized ok:false + memoryError on Vault failures while keeping skills", (t) => {
    const f = makeFixture(t);
    const failingVaultPath = path.join(f.root, "failing-vault.cjs");
    fs.writeFileSync(
      failingVaultPath,
      `"use strict";
module.exports = {
  search: async (args) => {
    if (args.module === "throw") {
      throw new Error("sqlite busy at /Users/alice/private/index.sqlite Bearer secret_token_12345678");
    }
    if (args.module === "fail") {
      return { ok: false, error: "vault locked at /private/var/db.sqlite token=sk-secret99999999" };
    }
    if (args.module === "mcp-fail") {
      return { content: [{ type: "text", text: JSON.stringify({ ok: false, error: "embed failed api_key=abc123456789" }) }] };
    }
    return { ok: true, items: [] };
  },
};
`,
      "utf8"
    );

    const out = runRouterBatch(
      f,
      [],
      [
        { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", module: "throw", projectRoot: f.projDir } } },
        { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", module: "fail", projectRoot: f.projDir } } },
        { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", module: "mcp-fail", projectRoot: f.projDir } } },
        { jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "context_search", arguments: { query: "deploy", projectRoot: f.projDir } } },
      ],
      { T3_MEMORY_VAULT: failingVaultPath }
    );

    for (const [idx, label] of [[0, "thrown exception"], [1, "direct ok:false"], [2, "MCP-wrapped ok:false"]]) {
      const payload = JSON.parse(out[idx].result.content[0].text);
      assert.equal(payload.ok, false, `${label} must set ok:false instead of silent zero-hit success`);
      assert.ok(typeof payload.memoryError === "string" && payload.memoryError.length > 0, `${label} must include memoryError`);
      assert.ok(!payload.memoryError.includes("/Users/alice"), `${label} must redact local paths`);
      assert.ok(!payload.memoryError.includes("/private/var"), `${label} must redact /private paths`);
      assert.ok(!payload.memoryError.includes("secret_token_12345678"), `${label} must redact bearer token`);
      assert.ok(!payload.memoryError.includes("sk-secret99999999"), `${label} must redact sk- secret`);
      assert.ok(!payload.memoryError.includes("abc123456789"), `${label} must redact api_key`);
      assert.ok(Array.isArray(payload.memories) && payload.memories.length === 0);
      assert.ok(payload.skills.some((s) => s.slug === "demo-skill"), `${label} must still return matched skills`);
    }

    const okZero = JSON.parse(out[3].result.content[0].text);
    assert.equal(okZero.ok, true, "true zero-hit search still reports ok:true");
    assert.equal(okZero.memoryError, undefined);
    assert.ok(okZero.skills.some((s) => s.slug === "demo-skill"), "matching skills returned");
  });
});
