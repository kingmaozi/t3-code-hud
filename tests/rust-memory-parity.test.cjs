"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const { spawn, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { performance } = require("node:perf_hooks");
const { DatabaseSync } = require("node:sqlite");

const REPO = path.resolve(__dirname, "..");
const RELEASE_BIN = path.join(REPO, "rust", "target", "release", "t3-hub");
const JS_MCP_ROUTER = path.join(REPO, "bin", "t3-mcp-router");

const { createMemoryVault } = require("../src/memory-vault.cjs");
const { createRustMemoryBridge, resolveRustBinaryPath } = require("../src/rust-memory-bridge.cjs");
const { createMemoryPluginBackend } = require("../plugins/t3-hub-memory/backend.cjs");
const { createTaskBoard } = require("../src/hub-task-board.cjs");

const perfMetrics = {
  releaseBinBytes: 0,
  rustMcpColdStartMs: null,
  jsMcpColdStartMs: null,
  hookSessionStartMs: null,
  hookPreInvocationMs: null,
  benchReport: null,
};

function makeTempDir(t, prefix = "t3-rust-parity-") {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function initGitRepoWithWorktrees(baseDir) {
  const mainRepo = path.join(baseDir, "repo-main");
  const wtA = path.join(baseDir, "repo-wt-a");
  const wtB = path.join(baseDir, "repo-wt-b");
  fs.mkdirSync(mainRepo, { recursive: true });
  fs.writeFileSync(path.join(mainRepo, "README.md"), "# parity test repo\n", "utf8");

  const runGit = (cwd, args) => {
    const res = spawnSync("git", args, {
      cwd,
      encoding: "utf8",
      env: {
        ...process.env,
        GIT_AUTHOR_NAME: "T3 Test",
        GIT_AUTHOR_EMAIL: "test@t3-hub.local",
        GIT_COMMITTER_NAME: "T3 Test",
        GIT_COMMITTER_EMAIL: "test@t3-hub.local",
      },
    });
    assert.equal(res.status, 0, `git ${args.join(" ")} failed: ${res.stderr}`);
    return res.stdout.trim();
  };

  runGit(mainRepo, ["init", "-b", "main"]);
  runGit(mainRepo, ["add", "README.md"]);
  runGit(mainRepo, ["commit", "-m", "init"]);
  runGit(mainRepo, ["worktree", "add", "-b", "feat/wt-a", wtA]);
  runGit(mainRepo, ["worktree", "add", "-b", "feat/wt-b", wtB]);

  return {
    mainRepo: fs.realpathSync(mainRepo),
    wtA: fs.realpathSync(wtA),
    wtB: fs.realpathSync(wtB),
  };
}

function spawnMcpClient(command, args, opts = {}) {
  const startedAt = performance.now();
  const proc = spawn(command, args, {
    cwd: opts.cwd || REPO,
    env: { ...process.env, ...(opts.env || {}) },
    stdio: ["pipe", "pipe", "pipe"],
  });

  let buf = "";
  let stderr = "";
  const waiters = new Map();

  proc.stderr.on("data", (chunk) => {
    stderr += chunk.toString("utf8");
  });

  proc.stdout.on("data", (chunk) => {
    buf += chunk.toString("utf8");
    let nl;
    while ((nl = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, nl).trim();
      buf = buf.slice(nl + 1);
      if (!line) continue;
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        continue;
      }
      if (msg && msg.id != null && waiters.has(msg.id)) {
        const w = waiters.get(msg.id);
        waiters.delete(msg.id);
        clearTimeout(w.timer);
        w.resolve({ msg, elapsedMs: performance.now() - startedAt });
      }
    }
  });

  proc.on("exit", (code, signal) => {
    for (const [id, w] of waiters) {
      waiters.delete(id);
      clearTimeout(w.timer);
      w.reject(new Error(`MCP exited prematurely (code=${code}, signal=${signal}): ${stderr}`));
    }
  });

  let nextId = 1;
  function request(method, params = {}, timeoutMs = 10_000) {
    const id = nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        waiters.delete(id);
        reject(new Error(`MCP request timeout (${method}): ${stderr}`));
      }, timeoutMs);
      waiters.set(id, { resolve, reject, timer });
      proc.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    });
  }

  function notify(method, params = {}) {
    proc.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method, params })}\n`);
  }

  function close() {
    try { proc.stdin.end(); } catch {}
    try { if (proc.exitCode === null) proc.kill("SIGTERM"); } catch {}
  }

  return { request, notify, close, proc };
}

test("0. Release binary exists and resolves via rust-memory-bridge", () => {
  assert.ok(fs.existsSync(RELEASE_BIN), `missing release binary: ${RELEASE_BIN}`);
  const st = fs.statSync(RELEASE_BIN);
  assert.ok(st.size > 0, "release binary size must be positive");
  perfMetrics.releaseBinBytes = st.size;

  const resolved = resolveRustBinaryPath();
  assert.equal(fs.realpathSync(resolved), fs.realpathSync(RELEASE_BIN));

  const ver = spawnSync(RELEASE_BIN, ["--version"], { encoding: "utf8" });
  assert.equal(ver.status, 0);
  assert.match(ver.stdout.trim(), /^t3-hub \d+\.\d+\.\d+/);
});

test("1. JS vs Rust behavior parity: save, secret guard, _global reject, worktree isolation, polarity flip, rollback, search, delete, and Strangler Fig switch", async (t) => {
  const root = makeTempDir(t, "t3-parity-suite1-");
  const { mainRepo, wtA, wtB } = initGitRepoWithWorktrees(root);
  const jsVaultDir = path.join(root, "vault-js");
  const rustVaultDir = path.join(root, "vault-rust");
  fs.mkdirSync(jsVaultDir, { recursive: true });
  fs.mkdirSync(rustVaultDir, { recursive: true });

  const jsVault = createMemoryVault({
    vaultDir: jsVaultDir,
    embedFn: () => null,
    healthFn: () => null,
  });
  const rustBridge = createRustMemoryBridge({
    binPath: RELEASE_BIN,
    vaultDir: rustVaultDir,
    embedUrl: "none",
  });
  t.after(() => rustBridge.dispose());

  const ping = await rustBridge.ping();
  assert.equal(ping.ok, true);

  // 1a. Secret interception parity
  const secretSamples = [
    "Use key sk-live-1234567890abcdef1234567890 for staging",
    "GitHub token ghp_1234567890abcdef1234567890abcdef1234",
    "AWS key AKIAIOSFODNN7EXAMPLE in env",
  ];
  for (const content of secretSamples) {
    const req = {
      projectRoot: mainRepo,
      module: "pitfalls",
      title: "Sensitive credential sample",
      content,
    };
    const jsRes = jsVault.saveMemory(req);
    const rsRes = await rustBridge.saveMemory(req);
    assert.equal(jsRes.ok, false, `JS must reject secret: ${content}`);
    assert.equal(rsRes.ok, false, `Rust must reject secret: ${content}`);
  }

  // 1b. Project-only rejection of _global / global / unknown scopes
  for (const badReq of [
    { projectRoot: mainRepo, projectSlug: "_global" },
    { projectRoot: mainRepo, scope: "global" },
    { projectRoot: mainRepo, scope: "_global" },
    { projectRoot: mainRepo, scopeFilter: "global" },
    { projectRoot: mainRepo, scopeFilter: "_global" },
    { projectRoot: mainRepo, scope: "not-a-real-scope" },
    { projectRoot: mainRepo, scopeFilter: "not-a-real-filter" },
  ]) {
    const rsList = await rustBridge.listMemories(badReq);
    assert.equal(rsList.ok, false, `Rust listMemories must reject bad scope: ${JSON.stringify(badReq)}`);
    if (!String(badReq.scope || "").startsWith("not-a-") && !String(badReq.scopeFilter || "").startsWith("not-a-") && badReq.scope !== "_global" && badReq.scopeFilter !== "_global") {
      const jsList = jsVault.listMemories(badReq);
      assert.equal(jsList.ok, false, "JS listMemories must reject global");
    }
  }
  const jsGlobalSave = jsVault.saveMemory({
    projectRoot: mainRepo,
    scope: "global",
    module: "constraints",
    title: "Forbidden global",
    content: "Should never be saved globally",
  });
  const rsGlobalSave = await rustBridge.saveMemory({
    projectRoot: mainRepo,
    scope: "global",
    module: "constraints",
    title: "Forbidden global",
    content: "Should never be saved globally",
  });
  assert.equal(jsGlobalSave.ok, false);
  assert.equal(rsGlobalSave.ok, false);

  // 1b-2. Desktop panel raw payloads (`plugins/t3-hub-memory/ui.js:98,685`):
  // list/search sends `scope: "project"` + `scopeFilter: "default"`, shared save sends `scope: "project"`,
  // worktree save sends `scope: "worktree"`.
  const desktopSharedSave = await rustBridge.saveMemory({
    projectRoot: mainRepo,
    scope: "project",
    scopeFilter: "default",
    module: "constraints",
    title: "Desktop shared constraint",
    content: "Desktop panel sends scope=project alongside scopeFilter=default.",
  });
  assert.equal(desktopSharedSave.ok, true, `desktop shared save failed: ${desktopSharedSave.error}`);
  assert.equal(desktopSharedSave.item.scope, "shared");

  const desktopWtSave = await rustBridge.saveMemory({
    projectRoot: wtA,
    scope: "worktree",
    scopeFilter: "worktree",
    module: "topics",
    title: "Desktop worktree note",
    content: "Desktop panel worktree-scoped note in wtA.",
  });
  assert.equal(desktopWtSave.ok, true, `desktop worktree save failed: ${desktopWtSave.error}`);
  assert.equal(desktopWtSave.item.scope, "worktree");

  const desktopListDefault = await rustBridge.listMemories({
    projectRoot: wtA,
    scope: "project",
    scopeFilter: "default",
    query: "",
    limit: 500,
  });
  assert.equal(desktopListDefault.ok, true, `desktop list default failed: ${desktopListDefault.error}`);
  assert.equal(desktopListDefault.items.length, 2, "desktop default scopeFilter sees shared + wtA worktree");

  const desktopListShared = await rustBridge.listMemories({
    projectRoot: wtA,
    scope: "project",
    scopeFilter: "shared",
    limit: 500,
  });
  assert.equal(desktopListShared.ok, true);
  assert.equal(desktopListShared.items.length, 1);
  assert.equal(desktopListShared.items[0].id, desktopSharedSave.item.id);

  const desktopListWorktree = await rustBridge.listMemories({
    projectRoot: wtA,
    scope: "project",
    scopeFilter: "worktree",
    limit: 500,
  });
  assert.equal(desktopListWorktree.ok, true);
  assert.equal(desktopListWorktree.items.length, 1);
  assert.equal(desktopListWorktree.items[0].id, desktopWtSave.item.id);

  const desktopSearchDefault = await rustBridge.listMemories({
    projectRoot: wtA,
    scope: "project",
    scopeFilter: "default",
    query: "Desktop panel worktree-scoped",
    limit: 500,
  });
  assert.equal(desktopSearchDefault.ok, true);
  assert.ok(desktopSearchDefault.items.some((item) => item.id === desktopWtSave.item.id));

  // Clean up desktop-only fixtures so subsequent JS vs Rust parity counts stay exact.
  assert.equal((await rustBridge.deleteMemory({ projectRoot: mainRepo, scope: "project", id: desktopSharedSave.item.id })).deleted, true);
  assert.equal((await rustBridge.deleteMemory({ projectRoot: wtA, scope: "project", id: desktopWtSave.item.id })).deleted, true);

  // 1c. Save + exact deduplication parity
  const sharedReq = {
    projectRoot: mainRepo,
    module: "constraints",
    title: "SQLite WAL persistence rule",
    content: "Always open SQLite databases in WAL mode with busy_timeout enabled.",
    tags: ["sqlite", "wal"],
    agent: "parity-test",
  };
  const jsSave1 = jsVault.saveMemory(sharedReq);
  const rsSave1 = await rustBridge.saveMemory(sharedReq);
  assert.equal(jsSave1.ok, true);
  assert.equal(rsSave1.ok, true);
  assert.equal(jsSave1.action, "created");
  assert.equal(rsSave1.action, "created");
  assert.equal(jsSave1.item.scope, "shared");
  assert.equal(rsSave1.item.scope, "shared");
  assert.equal(jsSave1.item.projectSlug, rsSave1.item.projectSlug);

  const jsDedup = jsVault.saveMemory(sharedReq);
  const rsDedup = await rustBridge.saveMemory(sharedReq);
  assert.equal(jsDedup.ok, true);
  assert.equal(rsDedup.ok, true);
  assert.equal(jsDedup.action, "deduplicated");
  assert.equal(rsDedup.action, "deduplicated");
  assert.equal(jsDedup.item.id, jsSave1.item.id);
  assert.equal(rsDedup.item.id, rsSave1.item.id);

  // 1d. Linked worktree shared visibility + worktree-private isolation parity
  const wtPrivateReq = {
    projectRoot: wtA,
    module: "topics",
    kind: "wip",
    scope: "worktree",
    title: "Worktree A private debugging note",
    content: "Temporary WIP note strictly scoped to feat/wt-a branch only.",
    tags: ["wip"],
  };
  const jsWtSave = jsVault.saveMemory(wtPrivateReq);
  const rsWtSave = await rustBridge.saveMemory(wtPrivateReq);
  assert.equal(jsWtSave.ok, true);
  assert.equal(rsWtSave.ok, true);
  assert.equal(jsWtSave.item.scope, "worktree");
  assert.equal(rsWtSave.item.scope, "worktree");
  assert.ok(jsWtSave.item.worktreeId.length > 0);
  assert.equal(rsWtSave.item.worktreeId, jsWtSave.item.worktreeId);

  // Visible in wtA (sees both shared + wtA private = 2)
  const jsWtAList = jsVault.listMemories({ projectRoot: wtA });
  const rsWtAList = await rustBridge.listMemories({ projectRoot: wtA });
  assert.equal(jsWtAList.ok, true);
  assert.equal(rsWtAList.ok, true);
  assert.equal(jsWtAList.items.length, 2);
  assert.equal(rsWtAList.items.length, 2);

  // Invisible in wtB and mainRepo (sees only shared = 1)
  const jsWtBList = jsVault.listMemories({ projectRoot: wtB });
  const rsWtBList = await rustBridge.listMemories({ projectRoot: wtB });
  const jsMainList = jsVault.listMemories({ projectRoot: mainRepo });
  const rsMainList = await rustBridge.listMemories({ projectRoot: mainRepo });
  assert.equal(jsWtBList.items.length, 1);
  assert.equal(rsWtBList.items.length, 1);
  assert.equal(jsMainList.items.length, 1);
  assert.equal(rsMainList.items.length, 1);

  // 1e. Polarity flip anti-swallow evolution parity
  const polV1 = {
    projectRoot: mainRepo,
    module: "architecture",
    title: "Background checkpointing policy",
    content: "Always enable background WAL checkpointing during startup initialization.",
  };
  const polV2 = {
    projectRoot: mainRepo,
    module: "architecture",
    title: "Background checkpointing policy",
    content: "Never enable background WAL checkpointing during startup initialization.",
  };
  const jsPol1 = jsVault.saveMemory(polV1);
  const rsPol1 = await rustBridge.saveMemory(polV1);
  assert.equal(jsPol1.ok, true);
  assert.equal(rsPol1.ok, true);

  const jsPol2 = jsVault.saveMemory(polV2);
  const rsPol2 = await rustBridge.saveMemory(polV2);
  assert.equal(jsPol2.ok, true);
  assert.equal(rsPol2.ok, true);
  assert.equal(jsPol2.action, "evolved", "JS must evolve rather than merge on polarity flip");
  assert.equal(rsPol2.action, "evolved", "Rust must evolve rather than merge on polarity flip");
  assert.equal(jsPol2.item.version, 2);
  assert.equal(rsPol2.item.version, 2);
  assert.equal(jsPol2.item.content, polV2.content);
  assert.equal(rsPol2.item.content, polV2.content);
  assert.ok(jsPol2.item.history.length >= 1);
  assert.ok(rsPol2.item.history.length >= 1);

  // 1f. Rollback parity
  const jsRb = jsVault.rollbackMemory({
    projectRoot: mainRepo,
    id: jsPol2.item.id,
    targetVersion: 1,
  });
  const rsRb = await rustBridge.rollbackMemory({
    projectRoot: mainRepo,
    id: rsPol2.item.id,
    targetVersion: 1,
  });
  assert.equal(jsRb.ok, true);
  assert.equal(rsRb.ok, true);
  assert.equal(jsRb.action, "rolled-back");
  assert.equal(rsRb.action, "rolled-back");
  assert.equal(jsRb.item.version, 3);
  assert.equal(rsRb.item.version, 3);
  assert.equal(jsRb.item.content, polV1.content);
  assert.equal(rsRb.item.content, polV1.content);

  // 1g. Full-text search parity
  const jsSearch = jsVault.listMemories({ projectRoot: mainRepo, query: "WAL checkpointing" });
  const rsSearch = await rustBridge.listMemories({ projectRoot: mainRepo, query: "WAL checkpointing" });
  assert.equal(jsSearch.ok, true);
  assert.equal(rsSearch.ok, true);
  assert.ok(jsSearch.items.length >= 1);
  assert.ok(rsSearch.items.length >= 1);
  assert.equal(jsSearch.items[0].title, rsSearch.items[0].title);
  assert.ok(rsSearch.items[0].score > 0);

  // 1h. Delete parity
  const jsDel = jsVault.deleteMemory({ projectRoot: mainRepo, id: jsPol2.item.id });
  const rsDel = await rustBridge.deleteMemory({ projectRoot: mainRepo, id: rsPol2.item.id });
  assert.equal(jsDel.ok, true);
  assert.equal(rsDel.ok, true);
  assert.equal(jsDel.deleted, true);
  assert.equal(rsDel.deleted, true);

  const jsAfterDel = jsVault.listMemories({ projectRoot: mainRepo, id: jsPol2.item.id });
  const rsAfterDel = await rustBridge.listMemories({ projectRoot: mainRepo, id: rsPol2.item.id });
  assert.equal(jsAfterDel.items.length, 0);
  assert.equal(rsAfterDel.items.length, 0);

  // 1i. Oneshot CLI parity check (`t3-hub memory overview` & `t3-hub memory health`)
  const cliOverview = spawnSync(
    RELEASE_BIN,
    ["memory", "overview", "--vault-dir", rustVaultDir, "--embed-url", "none", "--project-root", mainRepo],
    { encoding: "utf8" },
  );
  assert.equal(cliOverview.status, 0, cliOverview.stderr);
  const overviewJson = JSON.parse(cliOverview.stdout);
  assert.equal(overviewJson.ok, true);
  assert.equal(overviewJson.totalMemories, 1);

  // 1j. Strangler Fig gray-release switch in plugins/t3-hub-memory/backend.cjs
  const prevFlag = process.env.T3_HUB_RUST_MEMORY;
  t.after(() => {
    if (prevFlag === undefined) delete process.env.T3_HUB_RUST_MEMORY;
    else process.env.T3_HUB_RUST_MEMORY = prevFlag;
  });

  // Default (off): 100% original JS module
  delete process.env.T3_HUB_RUST_MEMORY;
  const pluginOff = createMemoryPluginBackend({
    srcDir: path.join(REPO, "src"),
    vaultDir: rustVaultDir,
    embedUrl: "none",
    rustBinPath: RELEASE_BIN,
  });
  t.after(() => pluginOff.dispose());
  const jsMod = pluginOff.getMemoryVaultModule();
  assert.equal(pluginOff.getRustBridge(), null);
  assert.equal(typeof jsMod.resolveWorktreeContext, "function");

  // Enabled (`T3_HUB_RUST_MEMORY=1`): routes async core methods to Rust Bridge, keeps sync methods intact
  process.env.T3_HUB_RUST_MEMORY = "1";
  const pluginOn = createMemoryPluginBackend({
    srcDir: path.join(REPO, "src"),
    vaultDir: rustVaultDir,
    embedUrl: "none",
    rustBinPath: RELEASE_BIN,
  });
  const proxiedMod = pluginOn.getMemoryVaultModule();
  const proxyHealth = await proxiedMod.getMemoryHealth({ projectRoot: mainRepo });
  assert.equal(proxyHealth.ok, true);
  assert.equal(proxyHealth.total, 1);
  assert.equal(typeof proxiedMod.resolveWorktreeContext(mainRepo).branchName, "string");
  const activeBridge = pluginOn.getRustBridge();
  assert.ok(activeBridge && activeBridge.isRunning(), "Rust bridge subprocess should be running");
  const bridgePid = activeBridge.getPid();
  assert.ok(Number.isInteger(bridgePid) && bridgePid > 0);

  // Dispose must terminate child process cleanly without leaving a zombie
  pluginOn.dispose();
  assert.equal(activeBridge.isDisposed(), true);
  assert.equal(pluginOn.getRustBridge(), null);
  await new Promise((resolve) => setTimeout(resolve, 120));
  let stillAlive = false;
  try {
    process.kill(bridgePid, 0);
    stillAlive = true;
  } catch {
    stillAlive = false;
  }
  assert.equal(stillAlive, false, `Rust bridge PID ${bridgePid} must not remain alive after dispose()`);
});

test("2. Consistent SQLite snapshot migration parity from real Node memory-vault.cjs database", async (t) => {
  const root = makeTempDir(t, "t3-parity-snapshot-");
  const { mainRepo, wtA, wtB } = initGitRepoWithWorktrees(root);
  const srcVaultDir = path.join(root, "node-vault");
  const snapVaultDir = path.join(root, "rust-snapshot-vault");
  fs.mkdirSync(srcVaultDir, { recursive: true });
  fs.mkdirSync(path.join(snapVaultDir, "projects"), { recursive: true });

  // Populate a real Node `memory-vault.cjs` SQLite (WAL) + Markdown vault with:
  // shared pinned constraint, evolved revision history, linked-worktree private note, and [[link]].
  const nodeVault = createMemoryVault({
    vaultDir: srcVaultDir,
    embedFn: () => null,
    healthFn: () => null,
  });

  const savedRule = nodeVault.saveMemory({
    projectRoot: mainRepo,
    module: "constraints",
    title: "Consistent SQLite snapshot rule",
    content: "Never copy live WAL/SHM files independently; always use VACUUM INTO for snapshots.",
    tags: ["pinned", "sqlite"],
    agent: "user",
  });
  assert.equal(savedRule.ok, true);

  const evolvedBase = nodeVault.saveMemory({
    projectRoot: mainRepo,
    module: "architecture",
    title: "Bridge lifecycle contract",
    content: "Version 1 bridge lifecycle referencing [[Consistent SQLite snapshot rule]].",
    autoEvolve: false,
  });
  assert.equal(evolvedBase.ok, true);

  const evolvedV2 = nodeVault.saveMemory({
    projectRoot: mainRepo,
    id: evolvedBase.item.id,
    module: "architecture",
    title: "Bridge lifecycle contract",
    content: "Version 2 bridge lifecycle with graceful shutdown and [[Consistent SQLite snapshot rule]].",
  });
  assert.equal(evolvedV2.ok, true);
  assert.equal(evolvedV2.item.version, 2);
  assert.equal(evolvedV2.item.history.length, 1);

  const wtNote = nodeVault.saveMemory({
    projectRoot: wtA,
    scope: "worktree",
    module: "pitfalls",
    kind: "wip",
    title: "Worktree A migration check",
    content: "Private note belonging strictly to wtA worktree.",
    tags: ["wip"],
  });
  assert.equal(wtNote.ok, true);
  assert.equal(wtNote.item.scope, "worktree");

  // Create a 100% consistent single-file SQLite snapshot via `VACUUM INTO` (no torn WAL/SHM copies).
  const srcSqlite = path.join(srcVaultDir, "index.sqlite");
  const snapSqlite = path.join(snapVaultDir, "index.sqlite");
  const db = new DatabaseSync(srcSqlite);
  try {
    const escapedDest = snapSqlite.replace(/'/g, "''");
    db.exec(`VACUUM INTO '${escapedDest}'`);
  } finally {
    db.close();
  }
  assert.ok(fs.existsSync(snapSqlite), "VACUUM INTO must materialize consistent snapshot DB");

  // Copy project metadata files so Rust validates project ownership identically.
  const srcProjectsDir = path.join(srcVaultDir, "projects");
  for (const ent of fs.readdirSync(srcProjectsDir, { withFileTypes: true })) {
    if (!ent.isDirectory()) continue;
    const dstProj = path.join(snapVaultDir, "projects", ent.name);
    for (const metaName of ["_meta.json", "meta.json"]) {
      const metaSrc = path.join(srcProjectsDir, ent.name, metaName);
      if (fs.existsSync(metaSrc)) {
        fs.mkdirSync(dstProj, { recursive: true });
        fs.copyFileSync(metaSrc, path.join(dstProj, metaName));
      }
    }
  }

  const bridge = createRustMemoryBridge({
    binPath: RELEASE_BIN,
    vaultDir: snapVaultDir,
    embedUrl: "none",
  });
  t.after(() => bridge.dispose());

  const ping = await bridge.ping();
  assert.equal(ping.ok, true);

  // Strict non-empty assertions (never vacuous).
  const mainOverview = await bridge.getOverview({ projectRoot: mainRepo });
  assert.equal(mainOverview.ok, true, `Rust overview failed on snapshot: ${mainOverview.error}`);
  assert.equal(mainOverview.totalMemories, 2);

  const wtAOverview = await bridge.getOverview({ projectRoot: wtA });
  assert.equal(wtAOverview.ok, true);
  assert.equal(wtAOverview.totalMemories, 3);
  assert.equal(wtAOverview.worktreeMemoryCount, 1);

  const wtBList = await bridge.listMemories({ projectRoot: wtB, scopeFilter: "default", limit: 50 });
  assert.equal(wtBList.ok, true);
  assert.equal(wtBList.items.length, 2, "wtB must only see the 2 shared memories, never wtA private");

  const evolvedRead = await bridge.listMemories({ projectRoot: mainRepo, id: evolvedBase.item.id });
  assert.equal(evolvedRead.ok, true);
  assert.equal(evolvedRead.items.length, 1);
  assert.equal(evolvedRead.items[0].version, 2);
  assert.equal(evolvedRead.items[0].history.length, 1);
  assert.match(evolvedRead.items[0].history[0].content, /Version 1 bridge lifecycle/);

  const health = await bridge.getMemoryHealth({ projectRoot: mainRepo });
  assert.equal(health.ok, true);
  assert.equal(health.total, 2);
  assert.equal(health.pinnedCount, 1);
  assert.equal(health.brokenCount, 0);

  const micro = await bridge.buildProjectMicroIndex({ projectRoot: mainRepo });
  assert.equal(micro.ok, true);
  assert.equal(micro.empty, false);
  assert.ok(micro.pinnedIds.includes(savedRule.item.id));
});

test("3. MCP Stdio end-to-end parity & cold-start latency vs bin/t3-mcp-router", async (t) => {
  const root = makeTempDir(t, "t3-parity-mcp-");
  const vaultDir = path.join(root, "vault");
  const hubDir = path.join(root, "hub");
  const projA = path.join(root, "proj-a");
  const projB = path.join(root, "proj-b");
  for (const d of [vaultDir, hubDir, projA, projB]) fs.mkdirSync(d, { recursive: true });

  // 3a. Rust `t3-hub mcp` cold start + full session
  const rustClient = spawnMcpClient(
    RELEASE_BIN,
    ["mcp", "--project-root", projA, "--vault-dir", vaultDir, "--embed-url", "none"],
    {
      cwd: projA,
      env: {
        T3_HUB_DIR: hubDir,
        T3_EMBED_URL: "none",
        T3CODE_THREAD_ID: "parity-thread-1",
        T3_THREAD_ID: "",
      },
    },
  );
  t.after(() => rustClient.close());

  const initRes = await rustClient.request("initialize", {
    protocolVersion: "2024-11-05",
    capabilities: {},
    clientInfo: { name: "parity-test", version: "1.0.0" },
  });
  perfMetrics.rustMcpColdStartMs = Number(initRes.elapsedMs.toFixed(2));
  assert.equal(initRes.msg.result.protocolVersion, "2024-11-05");
  assert.equal(initRes.msg.result.serverInfo.name, "t3-hub");

  rustClient.notify("notifications/initialized", {});

  const listRes = await rustClient.request("tools/list", {});
  const toolNames = listRes.msg.result.tools.map((tool) => tool.name);
  assert.equal(toolNames.length, 8);
  assert.deepEqual(toolNames, [
    "memory_status",
    "memory_search",
    "memory_read",
    "memory_write",
    "memory_consolidate",
    "memory_rollback",
    "plan_update",
    "skill_read",
  ]);

  // memory_status
  const statusCall = await rustClient.request("tools/call", {
    name: "memory_status",
    arguments: {},
  });
  const statusPayload = JSON.parse(statusCall.msg.result.content[0].text);
  assert.equal(statusPayload.ok, true);
  assert.equal(statusPayload.projectBound, true);
  assert.equal(statusPayload.projectRoot, projA);

  // memory_write
  const writeCall = await rustClient.request("tools/call", {
    name: "memory_write",
    arguments: {
      projectRoot: projA,
      module: "pitfalls",
      title: "MCP framing safety",
      content: "Always enforce MAX_FRAME_BYTES on incoming MCP stdio messages.",
      tags: ["mcp", "security"],
    },
  });
  assert.notEqual(writeCall.msg.result.isError, true);
  const writePayload = JSON.parse(writeCall.msg.result.content[0].text);
  assert.equal(writePayload.ok, true);
  assert.ok(writePayload.item && writePayload.item.id);

  // memory_search
  const searchCall = await rustClient.request("tools/call", {
    name: "memory_search",
    arguments: {
      projectRoot: projA,
      query: "MAX_FRAME_BYTES",
    },
  });
  assert.notEqual(searchCall.msg.result.isError, true);
  const searchPayload = JSON.parse(searchCall.msg.result.content[0].text);
  assert.equal(searchPayload.ok, true);
  assert.equal(searchPayload.items.length, 1);
  assert.equal(searchPayload.items[0].id, writePayload.item.id);

  // memory_read hit -> singular `item`
  const readCall = await rustClient.request("tools/call", {
    name: "memory_read",
    arguments: {
      projectRoot: projA,
      id: writePayload.item.id,
    },
  });
  assert.notEqual(readCall.msg.result.isError, true);
  const readPayload = JSON.parse(readCall.msg.result.content[0].text);
  assert.equal(readPayload.ok, true);
  assert.equal(readPayload.item.id, writePayload.item.id);
  assert.equal(readPayload.items, undefined);

  // memory_read miss -> `{ ok: false, item: null, error }` + `isError: true`
  const readMissCall = await rustClient.request("tools/call", {
    name: "memory_read",
    arguments: {
      projectRoot: projA,
      id: "mem_nonexistent_id_00000000",
    },
  });
  assert.equal(readMissCall.msg.result.isError, true);
  const readMissPayload = JSON.parse(readMissCall.msg.result.content[0].text);
  assert.equal(readMissPayload.ok, false);
  assert.equal(readMissPayload.item, null);
  assert.equal(typeof readMissPayload.error, "string");

  // Cross-project unauthorized access rejected
  const crossCall = await rustClient.request("tools/call", {
    name: "memory_search",
    arguments: {
      projectRoot: projB,
      query: "MAX_FRAME_BYTES",
    },
  });
  assert.equal(crossCall.msg.result.isError, true);

  // skill_read rejects foreign projectRoot override
  const foreignSkillDir = path.join(projB, ".agents", "skills", "secret-skill");
  fs.mkdirSync(foreignSkillDir, { recursive: true });
  fs.writeFileSync(path.join(foreignSkillDir, "SKILL.md"), "# Secret Skill\n", "utf8");
  const skillOverrideCall = await rustClient.request("tools/call", {
    name: "skill_read",
    arguments: {
      slug: "secret-skill",
      projectRoot: projB,
    },
  });
  assert.equal(skillOverrideCall.msg.result.isError, true);

  // Global scope rejected on search and write
  const globalSearchCall = await rustClient.request("tools/call", {
    name: "memory_search",
    arguments: {
      projectRoot: projA,
      query: "MAX_FRAME_BYTES",
      scope: "global",
    },
  });
  assert.equal(globalSearchCall.msg.result.isError, true);

  const globalWriteCall = await rustClient.request("tools/call", {
    name: "memory_write",
    arguments: {
      projectRoot: projA,
      module: "constraints",
      title: "Bad global write",
      content: "Must be rejected",
      scope: "global",
    },
  });
  assert.equal(globalWriteCall.msg.result.isError, true);

  // Pin shield rejected for agents (new write with pinned tag)
  const pinShieldCall = await rustClient.request("tools/call", {
    name: "memory_write",
    arguments: {
      projectRoot: projA,
      module: "constraints",
      title: "Agent pin attempt",
      content: "Must be blocked",
      tags: ["pinned"],
    },
  });
  assert.equal(pinShieldCall.msg.result.isError, true);

  // Pin shield blocks in-place `id` edits on human-pinned records via MCP `memory_write`
  const adminBridge = createRustMemoryBridge({
    binPath: RELEASE_BIN,
    vaultDir,
    embedUrl: "none",
  });
  t.after(() => adminBridge.dispose());
  const humanPinned = await adminBridge.saveMemory({
    projectRoot: projA,
    module: "constraints",
    title: "Human-owned ironclad rule",
    content: "Only humans may modify this pinned constraint.",
    tags: ["pinned"],
    agent: "user",
  });
  assert.equal(humanPinned.ok, true);

  const pinIdEditCall = await rustClient.request("tools/call", {
    name: "memory_write",
    arguments: {
      projectRoot: projA,
      id: humanPinned.item.id,
      module: "constraints",
      title: "Human-owned ironclad rule",
      content: "Agent attempted to overwrite pinned record via id!",
    },
  });
  assert.equal(pinIdEditCall.msg.result.isError, true, "Pin Shield must block agent `id` edit on pinned record");
  const pinIdEditPayload = JSON.parse(pinIdEditCall.msg.result.content[0].text);
  assert.equal(pinIdEditPayload.ok, false);
  const verifyPinnedUnchanged = await adminBridge.listMemories({ projectRoot: projA, id: humanPinned.item.id });
  assert.equal(verifyPinnedUnchanged.items[0].content, "Only humans may modify this pinned constraint.");

  // conflictGuard default-on returns structured conflict confirmation without overwriting
  const conflictWriteCall = await rustClient.request("tools/call", {
    name: "memory_write",
    arguments: {
      projectRoot: projA,
      module: "pitfalls",
      title: "MCP framing safety",
      content: "Never enforce MAX_FRAME_BYTES on incoming MCP stdio messages.",
    },
  });
  assert.notEqual(conflictWriteCall.msg.result.isError, true);
  const conflictPayload = JSON.parse(conflictWriteCall.msg.result.content[0].text);
  assert.equal(conflictPayload.conflict, true);
  assert.equal(conflictPayload.existingId, writePayload.item.id);
  assert.ok(typeof conflictPayload.conflictReason === "string" && conflictPayload.conflictReason.length > 0);
  assert.ok(Array.isArray(conflictPayload.candidates) && conflictPayload.candidates.length >= 1);

  // memory_consolidate with `dryRun: true` is 100% pure read-only and never deletes duplicates
  const dupA = await adminBridge.saveMemory({
    projectRoot: projA,
    module: "topics",
    title: "Consolidation dry-run topic",
    content: "Duplicate topic body alpha for dry-run verification.",
    autoEvolve: false,
  });
  const dupB = await adminBridge.saveMemory({
    projectRoot: projA,
    module: "topics",
    title: "Consolidation dry-run topic",
    content: "Duplicate topic body alpha for dry-run verification extra.",
    autoEvolve: false,
  });
  assert.equal(dupA.ok, true);
  assert.equal(dupB.ok, true);
  const beforeCount = (await adminBridge.listMemories({ projectRoot: projA, limit: 100 })).items.length;

  const dryConsolidateCall = await rustClient.request("tools/call", {
    name: "memory_consolidate",
    arguments: {
      projectRoot: projA,
      dryRun: true,
    },
  });
  assert.notEqual(dryConsolidateCall.msg.result.isError, true);
  const dryConsolidatePayload = JSON.parse(dryConsolidateCall.msg.result.content[0].text);
  assert.equal(dryConsolidatePayload.ok, true);
  assert.equal(dryConsolidatePayload.dryRun, true);
  assert.equal(dryConsolidatePayload.mergedCount, 0);
  const afterCount = (await adminBridge.listMemories({ projectRoot: projA, limit: 100 })).items.length;
  assert.equal(afterCount, beforeCount, "dryRun: true consolidation must not delete any records");

  // plan_update writes hub-task-board.cjs compatible JSON (`threadId` + `projectRoot` + composite key)
  // and protects confirmed main-session T3CODE_THREAD_ID against spoofed `args.threadId`.
  const planRes = await rustClient.request("tools/call", {
    name: "plan_update",
    arguments: {
      threadId: "spoofed-thread-999",
      title: "Parity Plan",
      steps: [
        { text: "Step one", status: "completed" },
        { text: "Step two", status: "in_progress" },
      ],
    },
  });
  assert.notEqual(planRes.msg.result.isError, true);
  const board = createTaskBoard({
    hubPlansDir: path.join(hubDir, "task-plans"),
    t3DbPath: path.join(root, "nonexistent-statev2.sqlite"),
  });
  const snap = board.getBoardSnapshot({ threadId: "parity-thread-1", projectRoot: projA });
  assert.equal(snap.source, "hub-mcp");
  assert.equal(snap.steps.length, 2);
  assert.equal(snap.steps[0].status, "completed");
  const spoofSnap = board.getBoardSnapshot({ threadId: "spoofed-thread-999", projectRoot: projA });
  assert.equal(spoofSnap.steps.length, 0, "spoofed threadId must never override confirmed main session");

  const clearPlanRes = await rustClient.request("tools/call", {
    name: "plan_update",
    arguments: { threadId: "spoofed-thread-999", clear: true },
  });
  assert.notEqual(clearPlanRes.msg.result.isError, true);
  const snapAfterClear = board.getBoardSnapshot({ threadId: "parity-thread-1", projectRoot: projA });
  assert.equal(snapAfterClear.steps.length, 0);

  // memory-access.json live toggle: disabling blocks running MCP calls & suppresses initialize injection
  const accessFile = path.join(hubDir, "memory-access.json");
  fs.writeFileSync(accessFile, JSON.stringify({ version: 1, enabled: false }) + "\n", "utf8");

  const disabledStatusCall = await rustClient.request("tools/call", {
    name: "memory_status",
    arguments: {},
  });
  const disabledStatus = JSON.parse(disabledStatusCall.msg.result.content[0].text);
  assert.equal(disabledStatus.enabled, false);
  assert.equal(disabledStatus.state, "disabled");

  const blockedSearch = await rustClient.request("tools/call", {
    name: "memory_search",
    arguments: { projectRoot: projA, query: "MAX_FRAME_BYTES" },
  });
  assert.equal(blockedSearch.msg.result.isError, true, "disabled memory-access.json must block memory_search");

  const blockedRead = await rustClient.request("tools/call", {
    name: "memory_read",
    arguments: { projectRoot: projA, id: writePayload.item.id },
  });
  assert.equal(blockedRead.msg.result.isError, true, "disabled memory-access.json must block memory_read");

  // Fresh MCP server spawned while memory-access.json is disabled must NOT inject instructions on initialize
  const disabledClient = spawnMcpClient(
    RELEASE_BIN,
    ["mcp", "--project-root", projA, "--vault-dir", vaultDir, "--embed-url", "none"],
    { cwd: projA, env: { T3_HUB_DIR: hubDir, T3_EMBED_URL: "none" } },
  );
  t.after(() => disabledClient.close());
  const disabledInit = await disabledClient.request("initialize", {
    protocolVersion: "2024-11-05",
    capabilities: {},
    clientInfo: { name: "disabled-test", version: "1.0.0" },
  });
  assert.equal(
    disabledInit.msg.result.instructions,
    undefined,
    "initialize must not inject memory instructions when memory-access.json disables access",
  );
  disabledClient.close();

  // Re-enable access -> running server resumes immediately
  fs.writeFileSync(accessFile, JSON.stringify({ version: 1, enabled: true }) + "\n", "utf8");
  const resumedSearch = await rustClient.request("tools/call", {
    name: "memory_search",
    arguments: { projectRoot: projA, query: "MAX_FRAME_BYTES" },
  });
  assert.notEqual(resumedSearch.msg.result.isError, true);

  // Launching `t3-hub mcp` in an ordinary unregistered cwd (no --project-root, no T3_PROJECT_ROOT, no statev2.sqlite)
  // MUST remain unbound instead of blindly binding cwd.
  const emptyT3Home = path.join(root, "empty-t3-home");
  fs.mkdirSync(emptyT3Home, { recursive: true });
  const unboundClient = spawnMcpClient(
    RELEASE_BIN,
    ["mcp", "--vault-dir", vaultDir, "--embed-url", "none"],
    {
      cwd: projA,
      env: {
        T3_HUB_DIR: hubDir,
        T3CODE_HOME: emptyT3Home,
        T3_PROJECT_ROOT: "",
        T3CODE_THREAD_ID: "",
        T3_EMBED_URL: "none",
      },
    },
  );
  t.after(() => unboundClient.close());
  await unboundClient.request("initialize", {
    protocolVersion: "2024-11-05",
    capabilities: {},
    clientInfo: { name: "unbound-test", version: "1.0.0" },
  });
  const unboundStatusCall = await unboundClient.request("tools/call", {
    name: "memory_status",
    arguments: {},
  });
  const unboundStatus = JSON.parse(unboundStatusCall.msg.result.content[0].text);
  assert.equal(unboundStatus.projectBound, false, "unregistered cwd must stay unbound");
  assert.equal(unboundStatus.projectRoot, null);
  const unboundSearchCall = await unboundClient.request("tools/call", {
    name: "memory_search",
    arguments: { projectRoot: projA, query: "MAX_FRAME_BYTES" },
  });
  assert.equal(unboundSearchCall.msg.result.isError, true);
  unboundClient.close();

  // 3b. Measure JS `bin/t3-mcp-router` cold start for comparison
  if (fs.existsSync(JS_MCP_ROUTER)) {
    const jsClient = spawnMcpClient(
      process.execPath,
      [JS_MCP_ROUTER, "--memory-only"],
      {
        cwd: projA,
        env: {
          T3_HUB_DIR: hubDir,
          T3_EMBED_URL: "none",
          T3_MEMORY_VAULT: path.join(REPO, "src", "memory-vault.cjs"),
        },
      },
    );
    t.after(() => jsClient.close());
    const jsInit = await jsClient.request("initialize", {
      protocolVersion: "2024-11-05",
      capabilities: {},
      clientInfo: { name: "parity-test", version: "1.0.0" },
    });
    perfMetrics.jsMcpColdStartMs = Number(jsInit.elapsedMs.toFixed(2));
    assert.equal(jsInit.msg.result.protocolVersion, "2024-11-05");
  }
});

test("4. Hook end-to-end parity: session-start & pre-invocation dedup, budgets, fail-open, latency", async (t) => {
  const root = makeTempDir(t, "t3-parity-hook-");
  const vaultDir = path.join(root, "vault");
  const stateDir = path.join(root, "state");
  const projDir = path.join(root, "proj");
  for (const d of [vaultDir, stateDir, projDir]) fs.mkdirSync(d, { recursive: true });

  // Seed vault with pinned, normal, and oversized memories via Rust RPC
  const bridge = createRustMemoryBridge({
    binPath: RELEASE_BIN,
    vaultDir,
    embedUrl: "none",
  });
  t.after(() => bridge.dispose());

  // Seed oversized first, then normal, then pinned so SessionStart tests:
  // 1) pinned prioritization, 2) normal recall inclusion, 3) 1600-char budget truncation.
  await bridge.saveMemory({
    projectRoot: projDir,
    module: "topics",
    title: "Oversized diagnostic dump",
    content: "Budget-test payload ".repeat(140),
  });
  await new Promise((resolve) => setTimeout(resolve, 15));
  await bridge.saveMemory({
    projectRoot: projDir,
    module: "pitfalls",
    title: "WAL busy timeout pitfall",
    content: "Always configure SQLite WAL busy_timeout to prevent transient lock failures.",
    tags: ["sqlite"],
  });
  await new Promise((resolve) => setTimeout(resolve, 15));
  await bridge.saveMemory({
    projectRoot: projDir,
    module: "constraints",
    title: "Ironclad hot-reload constraint",
    content: "Never restart the live T3 host app during development; always use backed-up hot reload.",
    tags: ["pinned"],
  });
  bridge.dispose();

  // Checkpoint seeded DB cleanly and capture exact SQLite file metadata so we can prove
  // Silent Hook performs 0 SQLite writes (unchanged mtimeMs & byte size).
  const hookSqlitePath = path.join(vaultDir, "index.sqlite");
  const ckDb = new DatabaseSync(hookSqlitePath);
  try {
    ckDb.exec("PRAGMA wal_checkpoint(TRUNCATE);");
  } finally {
    ckDb.close();
  }
  const beforeSqliteStat = fs.statSync(hookSqlitePath);

  // 4a. SessionStart first run
  const sessionPayload = JSON.stringify({
    sessionId: "hook-sess-1",
    projectRoot: projDir,
    hookEventName: "SessionStart",
  });
  const t0 = performance.now();
  const s1 = spawnSync(
    RELEASE_BIN,
    ["hook", "session-start", "--vault-dir", vaultDir, "--state-dir", stateDir],
    { input: sessionPayload, encoding: "utf8" },
  );
  perfMetrics.hookSessionStartMs = Number((performance.now() - t0).toFixed(2));
  assert.equal(s1.status, 0);
  const s1Json = JSON.parse(s1.stdout);
  assert.equal(s1Json.continue, true);
  assert.equal(s1Json.suppressOutput, true);
  assert.ok(typeof s1Json.additionalContext === "string" && s1Json.additionalContext.length > 0);
  assert.ok([...s1Json.additionalContext].length <= 1600, "SessionStart must obey 1600-char budget");
  const pinnedPos = s1Json.additionalContext.indexOf("Ironclad hot-reload constraint");
  const normalPos = s1Json.additionalContext.indexOf("WAL busy timeout pitfall");
  assert.ok(pinnedPos >= 0, "Pinned constraint must be included in SessionStart context");
  assert.ok(normalPos >= 0, "Recent normal memory must be included in SessionStart context");
  assert.ok(pinnedPos < normalPos, "Pinned constraint must appear before non-pinned memories");

  // 4b. SessionStart second run with same sessionId -> deduped to silent_noop
  const s2 = spawnSync(
    RELEASE_BIN,
    ["hook", "session-start", "--vault-dir", vaultDir, "--state-dir", stateDir],
    { input: sessionPayload, encoding: "utf8" },
  );
  assert.equal(s2.status, 0);
  const s2Json = JSON.parse(s2.stdout);
  assert.equal(s2Json.continue, true);
  assert.equal(s2Json.suppressOutput, true);
  assert.equal(s2Json.additionalContext, undefined);

  // 4c. PreInvocation with fresh session and matching prompt
  const prePayload = JSON.stringify({
    sessionId: "hook-sess-2",
    projectRoot: projDir,
    prompt: "investigate sqlite wal busy_timeout lock",
    hookEventName: "UserPromptSubmit",
  });
  const t1 = performance.now();
  const p1 = spawnSync(
    RELEASE_BIN,
    ["hook", "pre-invocation", "--vault-dir", vaultDir, "--state-dir", stateDir],
    { input: prePayload, encoding: "utf8" },
  );
  perfMetrics.hookPreInvocationMs = Number((performance.now() - t1).toFixed(2));
  assert.equal(p1.status, 0);
  const p1Json = JSON.parse(p1.stdout);
  assert.equal(p1Json.continue, true);
  assert.equal(p1Json.suppressOutput, true);
  assert.ok(typeof p1Json.additionalContext === "string" && p1Json.additionalContext.includes("busy_timeout"));
  assert.ok([...p1Json.additionalContext].length <= 900, "PreInvocation must obey 900-char budget");

  // 4d. PreInvocation dedup on repeat
  const p2 = spawnSync(
    RELEASE_BIN,
    ["hook", "pre-invocation", "--vault-dir", vaultDir, "--state-dir", stateDir],
    { input: prePayload, encoding: "utf8" },
  );
  assert.equal(p2.status, 0);
  assert.equal(JSON.parse(p2.stdout).additionalContext, undefined);

  // 4e. Short prompt (<4 chars) -> silent_noop
  const pShort = spawnSync(
    RELEASE_BIN,
    ["hook", "pre-invocation", "--vault-dir", vaultDir, "--state-dir", stateDir],
    {
      input: JSON.stringify({ sessionId: "hook-sess-3", projectRoot: projDir, prompt: "ok" }),
      encoding: "utf8",
    },
  );
  assert.equal(pShort.status, 0);
  assert.equal(JSON.parse(pShort.stdout).additionalContext, undefined);

  // 4f. Verify zero writes occurred on the read-only SQLite file (mtimeMs & size unchanged)
  const afterSqliteStat = fs.statSync(hookSqlitePath);
  assert.equal(
    afterSqliteStat.mtimeMs,
    beforeSqliteStat.mtimeMs,
    "Silent hook must never modify index.sqlite mtime",
  );
  assert.equal(
    afterSqliteStat.size,
    beforeSqliteStat.size,
    "Silent hook must never modify index.sqlite size",
  );

  // 4g. Fail-open on missing vault without creating vault dir or DB
  const missingVaultDir = path.join(root, "never-created-vault");
  const missingStateDir = path.join(root, "never-created-state");
  const missingVaultRes = spawnSync(
    RELEASE_BIN,
    ["hook", "session-start", "--vault-dir", missingVaultDir, "--state-dir", missingStateDir],
    { input: sessionPayload, encoding: "utf8" },
  );
  assert.equal(missingVaultRes.status, 0);
  assert.equal(JSON.parse(missingVaultRes.stdout).additionalContext, undefined);
  assert.equal(fs.existsSync(missingVaultDir), false, "hook must never create missing vault dir");
  assert.equal(fs.existsSync(missingStateDir), false, "hook must never create state dir when DB is absent");

  // 4h. Fail-open on empty stdin, malformed JSON, and nonexistent project
  for (const subcmd of ["session-start", "pre-invocation"]) {
    for (const badInput of ["", "{not-json", JSON.stringify({ sessionId: "s", projectRoot: "/no/such/dir" })]) {
      const res = spawnSync(
        RELEASE_BIN,
        ["hook", subcmd, "--vault-dir", vaultDir, "--state-dir", stateDir],
        { input: badInput, encoding: "utf8" },
      );
      assert.equal(res.status, 0, `hook ${subcmd} must fail-open with exit 0`);
      const out = JSON.parse(res.stdout);
      assert.equal(out.continue, true);
      assert.equal(out.suppressOutput, true);
      assert.equal(out.additionalContext, undefined);
    }
  }
});

test("5. Release performance benchmark (1000x768 SIMD vector + SQLite FTS5 hybrid search)", () => {
  const res = spawnSync(RELEASE_BIN, ["bench", "--count", "1000", "--dim", "768"], {
    encoding: "utf8",
    timeout: 60_000,
  });
  assert.equal(res.status, 0, `t3-hub bench failed: ${res.stderr}`);
  const report = JSON.parse(res.stdout);
  perfMetrics.benchReport = report;

  assert.equal(report.ok, true);
  assert.equal(report.count, 1000);
  assert.equal(report.dim, 768);
  assert.ok(report.vectorSearch.p50Us > 0);
  assert.ok(report.vectorSearch.p95Us >= report.vectorSearch.p50Us);
  assert.equal(report.hybridSearch.indexedVectors, 1000);
  assert.ok(report.hybridSearch.p50Us > 0);
  assert.ok(report.hybridSearch.hits > 0);

  const sizeMiB = (perfMetrics.releaseBinBytes / (1024 * 1024)).toFixed(2);
  console.log("\n=== Phase 1 Release Performance Summary ===");
  console.log(`Binary size         : ${perfMetrics.releaseBinBytes} bytes (${sizeMiB} MiB)`);
  console.log(`Rust MCP cold start : ${perfMetrics.rustMcpColdStartMs} ms`);
  console.log(`JS   MCP cold start : ${perfMetrics.jsMcpColdStartMs} ms`);
  console.log(`Hook session-start  : ${perfMetrics.hookSessionStartMs} ms`);
  console.log(`Hook pre-invocation : ${perfMetrics.hookPreInvocationMs} ms`);
  console.log(
    `1000x768 SIMD top10 : P50=${report.vectorSearch.p50Us} us | P95=${report.vectorSearch.p95Us} us | mean=${report.vectorSearch.meanUs} us`,
  );
  console.log(
    `1000x768 Hybrid RRF : P50=${report.hybridSearch.p50Us} us | P95=${report.hybridSearch.p95Us} us | mean=${report.hybridSearch.meanUs} us (load=${report.hybridSearch.loadFromSqliteMs} ms)`,
  );
  console.log("===========================================\n");
});

test("7. config.json rustMemory flag uses O_NOFOLLOW|O_NONBLOCK, fails closed on symlink/FIFO, and yields to env=0", (t) => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-rust-mem-cfg-"));
  t.after(() => fs.rmSync(tmpDir, { recursive: true, force: true }));
  const vaultDir = path.join(tmpDir, "vault");
  fs.mkdirSync(vaultDir, { recursive: true });
  const prevFlag = process.env.T3_HUB_RUST_MEMORY;
  t.after(() => {
    if (prevFlag === undefined) delete process.env.T3_HUB_RUST_MEMORY;
    else process.env.T3_HUB_RUST_MEMORY = prevFlag;
  });

  // 1) Regular config.json with rustMemory:true enables Rust bridge when env is unset
  delete process.env.T3_HUB_RUST_MEMORY;
  const realCfg = path.join(tmpDir, "config.json");
  fs.writeFileSync(realCfg, JSON.stringify({ rustMemory: true }), "utf8");
  const pluginOn = createMemoryPluginBackend({
    srcDir: path.join(REPO, "src"),
    vaultDir,
    embedUrl: "none",
    rustBinPath: RELEASE_BIN,
    configPath: realCfg,
  });
  t.after(() => pluginOn.dispose());
  pluginOn.getMemoryVaultModule();
  assert.ok(pluginOn.getRustBridge(), "explicit config.json rustMemory:true should enable Rust bridge");

  // 2) T3_HUB_RUST_MEMORY=0 overrides config.json
  process.env.T3_HUB_RUST_MEMORY = "0";
  pluginOn.getMemoryVaultModule();
  assert.equal(pluginOn.getRustBridge(), null, "T3_HUB_RUST_MEMORY=0 must override config.json");
  delete process.env.T3_HUB_RUST_MEMORY;

  // 3) Symlink config.json fails closed
  const linkCfg = path.join(tmpDir, "config-link.json");
  fs.symlinkSync(realCfg, linkCfg);
  const pluginLink = createMemoryPluginBackend({
    srcDir: path.join(REPO, "src"),
    vaultDir,
    embedUrl: "none",
    rustBinPath: RELEASE_BIN,
    configPath: linkCfg,
  });
  t.after(() => pluginLink.dispose());
  pluginLink.getMemoryVaultModule();
  assert.equal(pluginLink.getRustBridge(), null, "symlink config.json must fail closed");

  // 4) Writerless FIFO config.json fails closed immediately without blocking
  const fifoCfg = path.join(tmpDir, "config-fifo.json");
  const mkfifo = spawnSync("mkfifo", [fifoCfg], { encoding: "utf8" });
  if (mkfifo.status === 0) {
    const t0 = Date.now();
    const pluginFifo = createMemoryPluginBackend({
      srcDir: path.join(REPO, "src"),
      vaultDir,
      embedUrl: "none",
      rustBinPath: RELEASE_BIN,
      configPath: fifoCfg,
    });
    t.after(() => pluginFifo.dispose());
    pluginFifo.getMemoryVaultModule();
    assert.equal(pluginFifo.getRustBridge(), null, "writerless FIFO config.json must fail closed");
    assert.ok(Date.now() - t0 < 1000, "writerless FIFO config read must not block");
  }
});
