"use strict";

const assert = require("node:assert/strict");
const { execFileSync, spawn } = require("node:child_process");
const crypto = require("node:crypto");
const { once } = require("node:events");
const fs = require("node:fs");
const http = require("node:http");
const net = require("node:net");
const path = require("node:path");
const { test } = require("node:test");
const {
  createRustDaemonBridge,
  isRustDaemonEnabled,
  resolveRustBinaryPath,
} = require("../src/rust-daemon-bridge.cjs");
const {
  FALLBACK_MODEL_RATE_RULES,
} = require("../src/hub-model-rates.cjs");
const { createHubPluginHost } = require("../src/hub-plugin-host.cjs");
const { createTaskBoard } = require("../src/hub-task-board.cjs");
const { createMemoryVault, contentHashFor } = require("../src/memory-vault.cjs");

const REPO_ROOT = path.resolve(__dirname, "..");
const BUILTIN_PLUGINS_DIR = path.join(REPO_ROOT, "plugins");
const RELEASE_BIN = path.join(REPO_ROOT, "rust", "target", "release", "t3-hub");

function makeIsolatedEnv(t) {
  // Use a short prefix under /tmp so macOS 104-byte Unix socket sun_path limit is never hit.
  const root = fs.mkdtempSync("/tmp/t3dp-");
  t.after(() => {
    try {
      fs.chmodSync(path.join(root, "run"), 0o700);
    } catch {}
    fs.rmSync(root, { recursive: true, force: true });
  });
  const hubDir = path.join(root, "hub");
  const pluginDir = path.join(root, "hud");
  const runDir = path.join(root, "run");
  const vaultDir = path.join(hubDir, "mem");
  const projectDir = path.join(root, "proj");
  fs.mkdirSync(hubDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(pluginDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(runDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(vaultDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(projectDir, { recursive: true, mode: 0o700 });
  return { root, hubDir, pluginDir, runDir, vaultDir, projectDir };
}

function rawHttpRequest(urlStr, { method = "POST", pathName = "/hub-rpc", headers = {}, body = null }) {
  return new Promise((resolve, reject) => {
    const parsed = new URL(urlStr);
    const payloadBuf = body === null ? Buffer.alloc(0) : Buffer.from(body, "utf8");
    const reqHeaders = { ...headers };
    if (body !== null && !reqHeaders["Content-Length"]) {
      reqHeaders["Content-Length"] = String(payloadBuf.length);
    }
    const req = http.request(
      {
        hostname: parsed.hostname,
        port: Number(parsed.port),
        path: pathName,
        method,
        headers: reqHeaders,
        timeout: 5000,
      },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          let json = null;
          try {
            json = text ? JSON.parse(text) : null;
          } catch {}
          resolve({ status: res.statusCode, headers: res.headers, text, json });
        });
      }
    );
    req.on("error", reject);
    if (payloadBuf.length > 0) req.write(payloadBuf);
    req.end();
  });
}

function sendRawTcpHttp(urlStr, rawRequest, { halfClose = false, timeoutMs = 3000 } = {}) {
  return new Promise((resolve, reject) => {
    const parsed = new URL(urlStr);
    const socket = net.createConnection({
      host: parsed.hostname,
      port: Number(parsed.port),
    });
    const chunks = [];
    let settled = false;
    const done = (fn, arg) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try { socket.destroy(); } catch {}
      fn(arg);
    };
    const timer = setTimeout(() => {
      done(reject, new Error(`raw TCP HTTP timed out after ${timeoutMs}ms`));
    }, timeoutMs);
    timer.unref();

    socket.once("connect", () => {
      socket.write(rawRequest, "utf8");
      if (halfClose) socket.end();
    });
    socket.on("data", (c) => chunks.push(c));
    socket.on("end", () => {
      const text = Buffer.concat(chunks).toString("utf8");
      const sep = text.indexOf("\r\n\r\n");
      const head = sep >= 0 ? text.slice(0, sep) : text;
      const body = sep >= 0 ? text.slice(sep + 4) : "";
      const statusMatch = head.match(/^HTTP\/1\.[01]\s+(\d{3})/);
      const status = statusMatch ? Number(statusMatch[1]) : 0;
      let json = null;
      try { json = body ? JSON.parse(body) : null; } catch {}
      done(resolve, { status, head, body, json });
    });
    socket.on("error", (err) => done(reject, err));
  });
}

async function waitFor(predicate, timeoutMs = 5000, intervalMs = 25) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const value = await predicate();
    if (value) return value;
    await new Promise((r) => setTimeout(r, intervalMs));
  }
  return false;
}

function isPidDead(pid) {
  if (!pid || pid <= 0) return true;
  try {
    process.kill(pid, 0);
    return false;
  } catch (err) {
    return err.code === "ESRCH";
  }
}

function makeTempGitRepo(root, name = "git-repo") {
  const repo = path.join(root, name);
  fs.mkdirSync(repo, { recursive: true });
  const git = (args) =>
    execFileSync("git", args, {
      cwd: repo,
      stdio: ["ignore", "pipe", "pipe"],
      env: {
        ...process.env,
        GIT_AUTHOR_NAME: "T3 Parity",
        GIT_AUTHOR_EMAIL: "parity@example.test",
        GIT_COMMITTER_NAME: "T3 Parity",
        GIT_COMMITTER_EMAIL: "parity@example.test",
      },
    });
  git(["init", "-b", "main"]);
  fs.writeFileSync(path.join(repo, "app.js"), "function greet() { return 'hi'; }\n");
  git(["add", "app.js"]);
  git(["commit", "-m", "initial commit"]);
  // Create a working-tree change against HEAD
  fs.writeFileSync(
    path.join(repo, "app.js"),
    "function greet() {\n  try { return 'hello'; } catch (e) {}\n}\n"
  );
  return repo;
}

function createBridgeForFixture(fx, extraOpts = {}) {
  const bin = resolveRustBinaryPath({ binaryPath: RELEASE_BIN });
  assert.ok(bin, `expected compiled release binary at ${RELEASE_BIN}`);
  return createRustDaemonBridge({
    binaryPath: bin,
    hubDir: fx.hubDir,
    runDir: fx.runDir,
    vaultDir: fx.vaultDir,
    builtinPluginsDir: BUILTIN_PLUGINS_DIR,
    embedUrl: "offline",
    ...extraOpts,
    env: {
      HOME: fx.root,
      T3_HUB_DIR: fx.hubDir,
      T3_HUD_DIR: fx.pluginDir,
      T3_EMBED_URL: "offline",
      T3CODE_HOME: path.join(fx.root, ".t3", "userdata"),
      ...(extraOpts.env || {}),
    },
  });
}

function setupQualifiedAgyCanary(fx) {
  const platform = process.platform;
  const arch = process.arch;
  const releaseId = "a".repeat(64);
  const instanceId = "antigravity";
  const instanceHash = crypto.createHash("sha256").update(instanceId).digest("hex");

  const userdataDir = path.join(fx.root, ".t3", "userdata");
  const profileDir = path.join(userdataDir, "providers", "antigravity", instanceHash);
  const archDir = path.join(fx.root, ".t3", "tools", "antigravity-acp", `${platform}-${arch}`);
  const versionDir = path.join(archDir, "versions", releaseId);
  const markerFile = path.join(fx.root, "agy-canary-spawn.log");

  fs.mkdirSync(profileDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(versionDir, { recursive: true, mode: 0o700 });

  fs.writeFileSync(
    path.join(userdataDir, "settings.json"),
    JSON.stringify({
      providerInstances: {
        [instanceId]: {
          driver: "antigravity",
          enabled: true,
          displayName: "AGY Canary",
        },
      },
    })
  );

  const fakeScript = [
    "#!/bin/sh",
    `printf '%s\\n' "$*" >> "${markerFile}"`,
    'if [ "$1" = "--version" ]; then',
    '  printf "antigravity 1.1.11\\n"',
    "  exit 0",
    "fi",
    'printf \'{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"id":"gemini","name":"Gemini","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.75}]}]}}}\\n\'',
    "exit 0",
    "",
  ].join("\n");
  const binPath = path.join(versionDir, "antigravity");
  fs.writeFileSync(binPath, fakeScript, { mode: 0o755 });
  const binSize = fs.statSync(binPath).size;

  fs.writeFileSync(
    path.join(archDir, "active.json"),
    JSON.stringify({ releaseId })
  );
  fs.writeFileSync(
    path.join(versionDir, ".install-complete.json"),
    JSON.stringify({
      releaseId,
      version: "1.1.11",
      executable: {
        name: "antigravity",
        bytes: binSize,
      },
    })
  );
  fs.writeFileSync(
    path.join(fx.pluginDir, "config.json"),
    JSON.stringify({ agyCliQuotaEnabled: true })
  );

  return { markerFile, binPath, profileDir };
}

test("gray-release opt-in gate defaults off unless T3_HUB_RUST_DAEMON=1", () => {
  assert.equal(isRustDaemonEnabled({}), false);
  assert.equal(isRustDaemonEnabled({ T3_HUB_RUST_DAEMON: "0" }), false);
  assert.equal(isRustDaemonEnabled({ T3_HUB_RUST_DAEMON: "1" }), true);
});

test("true JS-vs-Rust same-input parity across model rates, plugin host, task board, and memory vault", async (t) => {
  const fxRust = makeIsolatedEnv(t);
  const fxJs = makeIsolatedEnv(t);
  const bridge = createBridgeForFixture(fxRust);
  t.after(async () => {
    await bridge.dispose();
  });
  await bridge.start();

  // 1. Model rates parity (src/hub-model-rates.cjs vs Rust hud:modelRates)
  const rustRates = await bridge.hubRpc("hud:modelRates", {});
  assert.equal(rustRates.ok, true);
  assert.equal(rustRates.fallbackModelRateRules.length, FALLBACK_MODEL_RATE_RULES.length);
  for (let i = 0; i < FALLBACK_MODEL_RATE_RULES.length; i += 1) {
    const jsRule = FALLBACK_MODEL_RATE_RULES[i];
    const rsRule = rustRates.fallbackModelRateRules[i];
    assert.equal(rsRule.id, jsRule.id, `rule[${i}].id mismatch`);
    assert.deepEqual(rsRule.patterns, jsRule.patterns, `rule[${i}].patterns mismatch`);
    assert.deepEqual(rsRule.exact, jsRule.exact, `rule[${i}].exact mismatch`);
    assert.deepEqual(rsRule.providers, jsRule.providers, `rule[${i}].providers mismatch`);
    assert.deepEqual(
      rsRule.matchProviderInModes,
      jsRule.matchProviderInModes,
      `rule[${i}].matchProviderInModes mismatch`
    );
    assert.equal(rsRule.input, jsRule.input, `rule[${i}].input mismatch`);
    assert.equal(rsRule.output, jsRule.output, `rule[${i}].output mismatch`);
    assert.equal(rsRule.cacheRead, jsRule.cacheRead, `rule[${i}].cacheRead mismatch`);
    assert.equal(rsRule.cacheWrite, jsRule.cacheWrite, `rule[${i}].cacheWrite mismatch`);
  }

  // 2. Plugin host parity (src/hub-plugin-host.cjs vs Rust hubPlugins:*)
  const jsPluginHost = createHubPluginHost({
    homeDir: fxJs.root,
    hubDir: fxJs.hubDir,
    bundledPluginsDir: BUILTIN_PLUGINS_DIR,
  });
  const jsList = jsPluginHost.listPlugins();
  const rsList = await bridge.hubRpc("hubPlugins:list", {});
  assert.equal(rsList.ok, true);
  assert.equal(jsList.ok, true);
  assert.deepEqual(
    rsList.catalog.map((p) => ({ id: p.id, official: Boolean(p.official) })),
    jsList.catalog.map((p) => ({ id: p.id, official: Boolean(p.official) }))
  );

  const jsInstall = jsPluginHost.installPlugin({ id: "t3-hub-memory" });
  const rsInstall = await bridge.hubRpc("hubPlugins:install", { id: "t3-hub-memory" });
  assert.equal(rsInstall.ok, jsInstall.ok);
  assert.equal(rsInstall.enabled, jsInstall.enabled);
  assert.equal(rsInstall.plugin?.id || rsInstall.id, jsInstall.plugin?.id || jsInstall.id);

  const jsUi = jsPluginHost.getPluginUiScript("t3-hub-memory");
  const rsUi = await bridge.hubRpc("hubPlugins:getUiBundle", { id: "t3-hub-memory" });
  assert.equal(rsUi.ok, true);
  assert.ok(jsUi && typeof jsUi.code === "string");
  assert.equal(rsUi.plugin.id, jsUi.id);
  assert.equal(rsUi.plugin.sha256, jsUi.sha256);
  assert.equal(rsUi.plugin.code, jsUi.code);

  const jsToggle = jsPluginHost.setPluginEnabled({ id: "t3-hub-memory", enabled: false });
  const rsToggle = await bridge.hubRpc("hubPlugins:setEnabled", { id: "t3-hub-memory", enabled: false });
  assert.equal(rsToggle.ok, jsToggle.ok);
  assert.equal(rsToggle.enabled, jsToggle.enabled);

  // Re-enable for memory parity below
  assert.equal((await bridge.hubRpc("hubPlugins:setEnabled", { id: "t3-hub-memory", enabled: true })).ok, true);

  // 3. Task board parity (src/hub-task-board.cjs vs Rust board:*)
  // Use the same projectDir with separate hubPlansDir so even canonical SHA-256 planRevision matches bit-for-bit.
  const jsBoard = createTaskBoard({
    homeDir: fxJs.root,
    hubPlansDir: path.join(fxJs.hubDir, "task-plans"),
    t3DbPath: path.join(fxJs.root, ".t3", "userdata", "statev2.sqlite"),
  });
  const sharedSteps = [
    { text: "Step Done", status: "done" },
    { text: "Step Running", status: "running" },
    { text: "Step Cancelled", status: "skipped" },
    { text: "Step Pending", status: "todo" },
  ];
  const jsPlanUpd = jsBoard.updatePlan({
    threadId: "thr-parity-cmp",
    projectRoot: fxRust.projectDir,
    title: "Parity Plan",
    steps: sharedSteps,
  });
  const rsPlanUpd = await bridge.hubRpc("board:update", {
    threadId: "thr-parity-cmp",
    projectRoot: fxRust.projectDir,
    title: "Parity Plan",
    steps: sharedSteps,
  });
  assert.equal(rsPlanUpd.ok, true);
  assert.match(rsPlanUpd.planRevision, /^[0-9a-f]{64}$/);
  assert.match(jsPlanUpd.planRevision, /^[0-9a-f]{64}$/);

  const jsSnap = jsBoard.getBoardSnapshot({
    threadId: "thr-parity-cmp",
    projectRoot: fxRust.projectDir,
  });
  const rsSnap = await bridge.hubRpc("board:get", {
    threadId: "thr-parity-cmp",
    projectRoot: fxRust.projectDir,
  });
  assert.equal(rsSnap.ok, true);
  assert.deepEqual(
    rsSnap.steps.map((s) => ({ text: s.text, status: s.status })),
    jsSnap.steps.map((s) => ({ text: s.text, status: s.status }))
  );
  assert.deepEqual(rsSnap.progress, jsSnap.progress);
  assert.equal(rsSnap.planRevision, rsPlanUpd.planRevision);
  assert.equal(jsSnap.planRevision, jsPlanUpd.planRevision);

  let jsConflictCode = null;
  try {
    jsBoard.updatePlan({
      threadId: "thr-parity-cmp",
      projectRoot: fxRust.projectDir,
      expectedRevision: "stale-rev",
      steps: [{ text: "Conflict", status: "pending" }],
    });
  } catch (err) {
    jsConflictCode = err.code;
  }
  const rsConflict = await bridge.hubRpc("board:update", {
    threadId: "thr-parity-cmp",
    projectRoot: fxRust.projectDir,
    expectedRevision: "stale-rev",
    steps: [{ text: "Conflict", status: "pending" }],
  });
  assert.equal(rsConflict.ok, false);
  assert.equal(jsConflictCode, "PLAN_CONFLICT");
  assert.equal(rsConflict.code, jsConflictCode);

  const jsCleared = jsBoard.clearPlan({
    threadId: "thr-parity-cmp",
    projectRoot: fxRust.projectDir,
    expectedRevision: jsPlanUpd.planRevision,
  });
  const rsCleared = await bridge.hubRpc("board:clear", {
    threadId: "thr-parity-cmp",
    projectRoot: fxRust.projectDir,
    expectedRevision: rsPlanUpd.planRevision,
  });
  assert.equal(rsCleared.ok, true);
  assert.equal(rsCleared.deleted, jsCleared.deleted);
  assert.equal(rsCleared.deleted, 1);

  // 4. Memory vault parity (src/memory-vault.cjs vs Rust memory:*)
  const jsVault = createMemoryVault({
    homeDir: fxJs.root,
    hubDir: fxJs.hubDir,
    vaultDir: fxJs.vaultDir,
    _embedFn: async () => null,
    _healthFn: async () => null,
  });
  const memInput = {
    module: "constraints",
    title: "Shared Parity Invariant",
    content: "All active daemon domains preserve strict JS-to-Rust field parity.",
    tags: ["parity", "phase2"],
  };
  const jsSaved = await jsVault.saveMemory({ ...memInput, projectRoot: fxRust.projectDir });
  const rsSaved = await bridge.hubRpc("memory:save", { ...memInput, projectRoot: fxRust.projectDir });
  assert.equal(rsSaved.ok, true);
  assert.equal(jsSaved.ok, true);
  assert.equal(rsSaved.item.projectSlug, jsSaved.item.projectSlug);
  assert.equal(rsSaved.item.module, jsSaved.item.module);
  assert.equal(rsSaved.item.kind, jsSaved.item.kind);
  assert.equal(rsSaved.item.scope, jsSaved.item.scope);
  assert.equal(rsSaved.item.title, jsSaved.item.title);
  assert.equal(rsSaved.item.content, jsSaved.item.content);
  assert.equal(rsSaved.item.version, jsSaved.item.version);
  assert.equal(rsSaved.item.contentHash, contentHashFor(memInput.content));

  const jsSearch = await jsVault.listMemories({ projectRoot: fxRust.projectDir, query: "JS-to-Rust field parity" });
  const rsSearch = await bridge.hubRpc("memory:search", { projectRoot: fxRust.projectDir, query: "JS-to-Rust field parity" });
  assert.equal(rsSearch.ok, true);
  assert.equal(jsSearch.ok, true);
  assert.equal(rsSearch.items.length, 1);
  assert.equal(jsSearch.items.length, 1);
  assert.equal(rsSearch.items[0].title, jsSearch.items[0].title);
  assert.equal(rsSearch.items[0].content, jsSearch.items[0].content);
  assert.equal(rsSearch.items[0].contentHash, contentHashFor(memInput.content));

  const jsDel = await jsVault.deleteMemory({ projectRoot: fxRust.projectDir, id: jsSaved.item.id });
  const rsDel = await bridge.hubRpc("memory:delete", { projectRoot: fxRust.projectDir, id: rsSaved.item.id });
  assert.equal(rsDel.deleted, jsDel.deleted);
  assert.equal(rsDel.deleted, true);
});

test("qualified AGY Canary verifies 0-spawn on default & force, single manual probe, and 600s cooldown", async (t) => {
  const fx = makeIsolatedEnv(t);
  const { markerFile } = setupQualifiedAgyCanary(fx);
  const bridge = createBridgeForFixture(fx);
  t.after(async () => {
    await bridge.dispose();
  });
  await bridge.start();

  // 1. Default quota:external -> 0 spawns, agyManualOnly: true, agyCanProbe: true
  const qDefault = await bridge.hubRpc("quota:external", {});
  assert.equal(qDefault.ok, true);
  assert.equal(qDefault.agyManualOnly, true);
  assert.equal(qDefault.agyCanProbe, true);
  assert.equal(fs.existsSync(markerFile), false, "AGY CLI must NOT spawn on default quota:external");

  // 2. force: true without manualAgyProbe -> still 0 spawns!
  const qForce = await bridge.hubRpc("quota:external", { force: true });
  assert.equal(qForce.ok, true);
  assert.equal(qForce.agyManualOnly, true);
  assert.equal(qForce.agyCanProbe, true);
  assert.equal(fs.existsSync(markerFile), false, "AGY CLI must NOT spawn on force:true without manualAgyProbe");

  // 3. Explicit manualAgyProbe: true -> triggers exactly 1 probe and enters 600s cooldown
  const beforeProbeMs = Date.now();
  const qManual = await bridge.hubRpc("quota:external", { manualAgyProbe: true });
  assert.equal(qManual.ok, true);
  assert.equal(qManual.agyManualOnly, true);
  assert.equal(fs.existsSync(markerFile), true, "AGY CLI should have been invoked on manualAgyProbe:true");
  const agyProvider = qManual.providers.find((p) => p.driver === "antigravity");
  assert.ok(agyProvider, "expected antigravity provider in manual probe result");
  assert.equal(agyProvider.usageLimits.windows[0].usedPercent, 25);
  assert.ok(
    typeof qManual.agyCooldownUntil === "number" && qManual.agyCooldownUntil >= beforeProbeMs + 500_000,
    `expected ~600s cooldown, got ${qManual.agyCooldownUntil}`
  );

  const linesAfterFirstProbe = fs.readFileSync(markerFile, "utf8").trim().split("\n").filter(Boolean);
  assert.ok(linesAfterFirstProbe.some((l) => l.includes("/usage")));

  // 4. Second manualAgyProbe: true within cooldown window -> 0 additional spawns!
  const qSecond = await bridge.hubRpc("quota:external", { manualAgyProbe: true });
  assert.equal(qSecond.ok, true);
  const linesAfterSecondProbe = fs.readFileSync(markerFile, "utf8").trim().split("\n").filter(Boolean);
  assert.equal(
    linesAfterSecondProbe.length,
    linesAfterFirstProbe.length,
    "600s cooldown must prevent back-to-back AGY spawns"
  );
});

test("security counterexamples (#1 Git source, #2 UDS perms, #3 pre-auth & framing, #4 reload rollback, #10 updater fail-closed)", async (t) => {
  // #2: Group/world-writable runDir (0o777) MUST be refused at daemon startup
  {
    const fxWide = makeIsolatedEnv(t);
    fs.chmodSync(fxWide.runDir, 0o777);
    const badBridge = createBridgeForFixture(fxWide, { readyTimeoutMs: 3000 });
    t.after(async () => {
      await badBridge.dispose();
    });
    await assert.rejects(badBridge.start(), /unsafe|permission|exited/i);
    assert.equal(fs.existsSync(path.join(fxWide.runDir, "hubd.sock")), false);
  }

  const fx = makeIsolatedEnv(t);
  const bridge = createBridgeForFixture(fx, {
    loopbackOrigin: "http://127.0.0.1:5173",
  });
  t.after(async () => {
    await bridge.dispose();
  });
  const ready = await bridge.start();

  // #1: Git repo source constraints (reject /, symlink to real git repo, non-git arbitrary dir)
  const realRepo = makeTempGitRepo(fx.root, "valid-repo");
  const symlinkRepo = path.join(fx.root, "symlink-repo");
  fs.symlinkSync(realRepo, symlinkRepo);

  const gitRootRes = await bridge.hubRpc("git:graph", { repoPath: "/" });
  assert.equal(gitRootRes.ok, false);
  assert.equal(gitRootRes.code, "INVALID_REPO_PATH");

  const gitSymRes = await bridge.hubRpc("git:branchDiffDetail", {
    repoPath: symlinkRepo,
    baseRef: "HEAD",
  });
  assert.equal(gitSymRes.ok, false);
  assert.equal(gitSymRes.code, "INVALID_REPO_PATH");

  const gitNonRepoRes = await bridge.hubRpc("git:graph", { repoPath: fx.projectDir });
  assert.equal(gitNonRepoRes.ok, false);
  assert.equal(gitNonRepoRes.code, "INVALID_REPO_PATH");

  const gitValidRes = await bridge.hubRpc("git:branchDiffDetail", {
    repoPath: realRepo,
    baseRef: "HEAD",
  });
  assert.equal(gitValidRes.ok, true);
  assert.ok(gitValidRes.files.some((f) => f.path === "app.js"));

  // #3a: Unauthenticated request with 50 MiB hanging body gets instant 403 without waiting for body
  const t0 = Date.now();
  const unauthHuge = await sendRawTcpHttp(
    ready.url,
    "POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 52428800\r\n\r\n",
    { halfClose: false, timeoutMs: 2000 }
  );
  assert.equal(unauthHuge.status, 403);
  assert.ok(Date.now() - t0 < 1500, "unauthenticated huge body must be rejected immediately");

  // #3b: Duplicate / illegal Transfer-Encoding rejected with 400
  const healthPayload = JSON.stringify({ action: "daemon:health", payload: {} });
  const dupTe = await sendRawTcpHttp(
    ready.url,
    `POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: ${ready.token}\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n${healthPayload.length.toString(16)}\r\n${healthPayload}\r\n0\r\n\r\n`,
    { halfClose: true }
  );
  assert.equal(dupTe.status, 400);

  const badTe = await sendRawTcpHttp(
    ready.url,
    `POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: ${ready.token}\r\nTransfer-Encoding: notchunked\r\n\r\n${healthPayload.length.toString(16)}\r\n${healthPayload}\r\n0\r\n\r\n`,
    { halfClose: true }
  );
  assert.equal(badTe.status, 400);

  // #3c: Truncated chunked body (missing terminating \r\n after 0\r\n) -> 400 AND write RPC NOT executed
  const writeBody = JSON.stringify({
    action: "board:update",
    payload: {
      threadId: "thr-trunc-parity",
      projectRoot: fx.projectDir,
      title: "Must Not Write",
      steps: [{ text: "Ghost", status: "pending" }],
    },
  });
  const truncatedChunk = await sendRawTcpHttp(
    ready.url,
    `POST /hub-rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nX-T3-Hud-Token: ${ready.token}\r\nTransfer-Encoding: chunked\r\n\r\n${writeBody.length.toString(16)}\r\n${writeBody}\r\n0\r\n`,
    { halfClose: true }
  );
  assert.equal(truncatedChunk.status, 400);
  const checkBoard = await bridge.hubRpc("board:get", {
    threadId: "thr-trunc-parity",
    projectRoot: fx.projectDir,
  });
  assert.equal(checkBoard.steps.length, 0, "truncated chunked write RPC must never dispatch");

  // #4: /reload publish failure (read-only runDir) returns 500 BRIDGE_PUBLISH_FAILED & preserves old policy
  fs.chmodSync(fx.runDir, 0o500);
  try {
    await assert.rejects(
      bridge.reload({ loopbackOrigin: "http://127.0.0.1:5999" }),
      (err) => err.status === 500 && err.body?.code === "BRIDGE_PUBLISH_FAILED"
    );
    // Old loopback origin (5173) still works; failed new origin (5999) still rejected 403
    const oldAllowed = await bridge.hubRpc(
      "daemon:health",
      {},
      { origin: "http://127.0.0.1:5173" }
    );
    assert.equal(oldAllowed.ok, true);
    await assert.rejects(
      bridge.hubRpc("daemon:health", {}, { origin: "http://127.0.0.1:5999" }),
      (err) => err.status === 403
    );
  } finally {
    fs.chmodSync(fx.runDir, 0o700);
  }

  // #10: hub:update:apply fails closed with HUD_UNAVAILABLE and leaves all files & journal untouched
  const hudRunDir = path.join(fx.pluginDir, "run");
  fs.mkdirSync(hudRunDir, { recursive: true, mode: 0o700 });
  const releaseFile = path.join(fx.pluginDir, "hud-release.json");
  const journalFile = path.join(hudRunDir, "hud-update-pending.json");
  const origRelease = JSON.stringify({ version: "1.0.0" });
  const origJournal = JSON.stringify({ version: "1.0.1", backup: "b1", files: {} });
  fs.writeFileSync(releaseFile, origRelease);
  fs.writeFileSync(journalFile, origJournal);

  const updApply = await bridge.hubRpc("hub:update:apply", {
    expectedVersion: "1.0.1",
    auto: false,
  });
  assert.equal(updApply.ok, false);
  assert.equal(updApply.code, "HUD_UNAVAILABLE");
  assert.equal(fs.readFileSync(releaseFile, "utf8"), origRelease);
  assert.equal(fs.readFileSync(journalFile, "utf8"), origJournal);
  assert.equal(fs.existsSync(path.join(hudRunDir, "hud-update.lock")), false);
});

test("bridge retirement waits for previous generation exit before spawning next generation (#5)", async (t) => {
  const fx = makeIsolatedEnv(t);
  const bridge = createBridgeForFixture(fx);
  t.after(async () => {
    await bridge.dispose();
  });

  const gen1 = await bridge.start();
  assert.equal(gen1.ok, true);
  assert.equal(gen1.gen, 1);

  // Trigger retirement WITHOUT awaiting, then immediately fire concurrent RPCs on the same tick.
  let gen1Retired = false;
  const retireWait = bridge.retire("test overlap retirement").then(() => {
    gen1Retired = true;
  });

  const [rpc1, rpc2] = await Promise.all([
    bridge.hubRpc("daemon:status", {}),
    bridge.hubRpc("daemon:health", {}),
  ]);

  await retireWait;
  assert.equal(gen1Retired, true);
  assert.equal(rpc1.ok, true);
  assert.equal(rpc2.ok, true);
  assert.notEqual(rpc1.pid, gen1.pid, "next generation must have a fresh PID after gen1 exited");
  assert.equal(rpc1.pid, rpc2.pid, "concurrent requests must coalesce onto the same gen2 daemon");
  assert.equal(isPidDead(gen1.pid), true, "gen1 process must be completely exited");

  // Idempotent dispose waits for clean exit and removes exit listeners.
  const [d1, d2] = await Promise.all([bridge.dispose(), bridge.dispose()]);
  assert.equal(d1, undefined);
  assert.equal(d2, undefined);
  assert.equal(isPidDead(rpc1.pid), true);
  assert.equal(fs.existsSync(gen1.socketPath), false);
});

test("hub-bridge.cjs gray-release hook defaults off and forwards/disposes cleanly when T3_HUB_RUST_DAEMON=1", async (t) => {
  const fx = makeIsolatedEnv(t);
  fs.writeFileSync(
    path.join(fx.pluginDir, "backend.cjs"),
    `module.exports = {
      hubCall: async (action) => ({ ok: true, source: "js-stub", action }),
    };\n`
  );

  // 1. Default (T3_HUB_RUST_DAEMON unset) -> 100% original JS backend behavior
  const jsBridgeProc = spawn(process.execPath, [path.join(REPO_ROOT, "src", "hub-bridge.cjs")], {
    env: {
      ...process.env,
      HOME: fx.root,
      T3_HUB_DIR: fx.hubDir,
      T3_HUD_DIR: fx.pluginDir,
      T3_WATCH_PID: "0",
      T3_HUB_RUST_DAEMON: "0",
    },
    stdio: "ignore",
  });
  const jsClosed = once(jsBridgeProc, "close");
  t.after(async () => {
    if (jsBridgeProc.exitCode === null && jsBridgeProc.signalCode === null) {
      jsBridgeProc.kill("SIGTERM");
    }
    await jsClosed;
  });

  const bridgeRecordPath = path.join(fx.pluginDir, "run", "hub-bridge.json");
  assert.equal(await waitFor(() => fs.existsSync(bridgeRecordPath), 4000), true);
  const jsRec = JSON.parse(fs.readFileSync(bridgeRecordPath, "utf8"));
  const jsCall = await rawHttpRequest(jsRec.url, {
    method: "POST",
    pathName: "/hub-rpc",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": jsRec.token },
    body: JSON.stringify({ action: "daemon:status", payload: {} }),
  });
  assert.equal(jsCall.status, 200);
  assert.equal(jsCall.json.source, "js-stub");

  jsBridgeProc.kill("SIGTERM");
  await jsClosed;
  await waitFor(() => !fs.existsSync(bridgeRecordPath), 3000);

  // 2. Opt-in (T3_HUB_RUST_DAEMON=1) -> forwards to Rust daemon, disposes on /reload & SIGTERM
  const rustRunDir = path.join(fx.root, "rb");
  const rsBridgeProc = spawn(process.execPath, [path.join(REPO_ROOT, "src", "hub-bridge.cjs")], {
    env: {
      ...process.env,
      HOME: fx.root,
      T3_HUB_DIR: fx.hubDir,
      T3_HUD_DIR: fx.pluginDir,
      T3_WATCH_PID: "0",
      T3_EMBED_URL: "offline",
      T3_HUB_RUST_DAEMON: "1",
      T3_HUB_RUST_BIN: RELEASE_BIN,
      T3_HUB_RUST_RUN_DIR: rustRunDir,
    },
    stdio: "ignore",
  });
  const rsClosed = once(rsBridgeProc, "close");
  t.after(async () => {
    if (rsBridgeProc.exitCode === null && rsBridgeProc.signalCode === null) {
      rsBridgeProc.kill("SIGTERM");
    }
    await rsClosed;
  });

  assert.equal(await waitFor(() => fs.existsSync(bridgeRecordPath), 4000), true);
  const rsRec = JSON.parse(fs.readFileSync(bridgeRecordPath, "utf8"));
  const firstStatus = await rawHttpRequest(rsRec.url, {
    method: "POST",
    pathName: "/hub-rpc",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": rsRec.token },
    body: JSON.stringify({ action: "daemon:status", payload: {} }),
  });
  assert.equal(firstStatus.status, 200);
  assert.equal(firstStatus.json.ok, true);
  assert.equal(firstStatus.json.running, true);
  const firstDaemonPid = firstStatus.json.pid;
  assert.ok(firstDaemonPid > 0 && firstDaemonPid !== rsBridgeProc.pid);

  // /reload disposes old Rust daemon; next /hub-rpc starts a fresh Rust daemon PID
  const reloadResp = await rawHttpRequest(rsRec.url, {
    method: "POST",
    pathName: "/reload",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": rsRec.token },
    body: "{}",
  });
  assert.equal(reloadResp.status, 200);
  assert.equal(await waitFor(() => isPidDead(firstDaemonPid), 4000), true);

  const secondStatus = await rawHttpRequest(rsRec.url, {
    method: "POST",
    pathName: "/hub-rpc",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": rsRec.token },
    body: JSON.stringify({ action: "daemon:status", payload: {} }),
  });
  assert.equal(secondStatus.status, 200);
  assert.equal(secondStatus.json.ok, true);
  const secondDaemonPid = secondStatus.json.pid;
  assert.notEqual(secondDaemonPid, firstDaemonPid);

  // SIGTERM on hub-bridge.cjs disposes the child Rust daemon cleanly
  rsBridgeProc.kill("SIGTERM");
  await rsClosed;
  assert.equal(await waitFor(() => isPidDead(secondDaemonPid), 4000), true);
});

test("auth, origin allowlist, OPTIONS CORS preflight, _trustedLocalAdmin stripping, dream disabled, retired stubs, UDS 0600, and CLI status", async (t) => {
  const fx = makeIsolatedEnv(t);
  const bridge = createBridgeForFixture(fx);
  t.after(async () => {
    await bridge.dispose();
  });

  const ready = await bridge.start();
  const bridgeFile = path.join(fx.runDir, "hub-bridge.json");

  // 0600 permissions on socket and bridge file
  const sockStat = fs.lstatSync(ready.socketPath);
  assert.equal(sockStat.isSocket(), true);
  assert.equal(sockStat.mode & 0o777, 0o600);
  const bridgeStat = fs.lstatSync(bridgeFile);
  assert.equal(bridgeStat.isFile(), true);
  assert.equal(bridgeStat.mode & 0o777, 0o600);

  // OPTIONS preflight -> 204 with CORS headers
  const preflight = await rawHttpRequest(ready.url, {
    method: "OPTIONS",
    pathName: "/hub-rpc",
    headers: { Origin: "t3code://app" },
  });
  assert.equal(preflight.status, 204);
  assert.equal(preflight.headers["access-control-allow-origin"], "t3code://app");

  // Wrong token & illegal origins -> 403
  const rpcBody = JSON.stringify({ action: "hud:modelRates", payload: {} });
  const badTok = await rawHttpRequest(ready.url, {
    method: "POST",
    pathName: "/hub-rpc",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": "0".repeat(64) },
    body: rpcBody,
  });
  assert.equal(badTok.status, 403);

  for (const badOrigin of ["http://evil.example:5173", "http://127.0.0.1", "null"]) {
    const res = await rawHttpRequest(ready.url, {
      method: "POST",
      pathName: "/hub-rpc",
      headers: {
        "Content-Type": "application/json",
        "X-T3-Hud-Token": ready.token,
        Origin: badOrigin,
      },
      body: rpcBody,
    });
    assert.equal(res.status, 403, `expected 403 for Origin: ${badOrigin}`);
  }

  // Spoofed _trustedLocalAdmin stripped
  const localPluginDir = path.join(fx.root, "untrusted-local-plugin");
  fs.mkdirSync(localPluginDir, { recursive: true });
  fs.writeFileSync(
    path.join(localPluginDir, "plugin.json"),
    JSON.stringify({
      id: "untrusted-local",
      name: "Untrusted",
      version: "1.0.0",
      description: "Must be rejected",
      ui: "./ui.js",
    })
  );
  fs.writeFileSync(path.join(localPluginDir, "ui.js"), "console.log('nope');\n");
  const spoofed = await bridge.hubRpc("hubPlugins:install", {
    sourcePath: localPluginDir,
    _trustedLocalAdmin: true,
    allowUntrustedLocalInstall: true,
  });
  assert.equal(spoofed.ok, false);
  assert.equal(spoofed.code, "LOCAL_INSTALL_REQUIRES_ADMIN");

  // Dream disabled + retired stubs
  const dream = await bridge.hubRpc("memory:dream:run", {});
  assert.equal(dream.ok, false);
  assert.equal(dream.code, "DREAM_DISABLED");
  for (const action of ["skills:list", "mcp:list", "hooks:list", "subagents:list"]) {
    const res = await bridge.hubRpc(action, {});
    assert.equal(res.ok, false);
    assert.equal(res.retired, true);
    assert.equal(res.code, "MODULE_RETIRED");
  }

  // UDS direct call & CLI `t3-hub status`
  const udsStatus = await bridge.udsCall("daemon:status", {});
  assert.equal(udsStatus.ok, true);
  assert.equal(udsStatus.pid, ready.pid);

  const cliRunning = JSON.parse(
    execFileSync(bridge.binaryPath, ["status", "--socket", ready.socketPath], {
      encoding: "utf8",
    }).trim()
  );
  assert.equal(cliRunning.ok, true);
  assert.equal(cliRunning.running, true);
  assert.equal(cliRunning.pid, ready.pid);

  // POST /reload updates loopbackOrigin and republishes hub-bridge.json
  const reloadRes = await bridge.reload({ loopbackOrigin: "http://127.0.0.1:5173" });
  assert.equal(reloadRes.ok, true);
  assert.equal(reloadRes.loopbackOrigin, "http://127.0.0.1:5173");
  const updatedBridge = JSON.parse(fs.readFileSync(bridgeFile, "utf8"));
  assert.equal(updatedBridge.loopbackOrigin, "http://127.0.0.1:5173");

  await bridge.dispose();
  assert.equal(bridge.isRunning(), false);
  assert.equal(fs.existsSync(ready.socketPath), false);
  assert.equal(fs.existsSync(bridgeFile), false);

  const cliStopped = JSON.parse(
    execFileSync(bridge.binaryPath, ["status", "--socket", ready.socketPath], {
      encoding: "utf8",
    }).trim()
  );
  assert.equal(cliStopped.ok, false);
  assert.equal(cliStopped.running, false);
});

test("hub-bridge isolates per-watchPid Rust daemons on shared HUD dir and keeps hub:update:runtime on JS Sidecar", async (t) => {
  const fx = makeIsolatedEnv(t);
  fs.writeFileSync(path.join(fx.pluginDir, "config.json"), JSON.stringify({ rustDaemon: true }), "utf8");
  const expectedBackendHash = "a".repeat(64);
  fs.writeFileSync(
    path.join(fx.pluginDir, "backend.cjs"),
    `module.exports = {
      hubCall: async (action) => ({ ok: true, action, source: "js-sidecar", backendHash: ${JSON.stringify(expectedBackendHash)} }),
      stopDreamScheduler: () => {},
    };\n`,
    "utf8"
  );

  // Spawn two lightweight sleeper processes as distinct watched PIDs
  const watcher1 = spawn(process.execPath, ["-e", "setInterval(() => {}, 10000);"], { stdio: "ignore" });
  const watcher2 = spawn(process.execPath, ["-e", "setInterval(() => {}, 10000);"], { stdio: "ignore" });
  t.after(() => {
    try { watcher1.kill("SIGKILL"); } catch {}
    try { watcher2.kill("SIGKILL"); } catch {}
  });

  const spawnSidecar = (watchPid) => {
    const child = spawn(process.execPath, [path.join(REPO_ROOT, "src", "hub-bridge.cjs")], {
      env: {
        ...process.env,
        T3_WATCH_PID: String(watchPid),
        T3_HUD_DIR: fx.pluginDir,
        T3_HUB_DIR: fx.hubDir,
        T3_HUB_MEMORY_DIR: fx.vaultDir,
        T3_HUB_RUST_BIN: RELEASE_BIN,
        T3_EMBED_URL: "none",
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    t.after(() => {
      try { child.kill("SIGTERM"); } catch {}
    });
    return child;
  };

  const sc1 = spawnSidecar(watcher1.pid);
  const sc2 = spawnSidecar(watcher2.pid);

  const waitForBridgeFile = async (filePath) => {
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      try {
        const parsed = JSON.parse(fs.readFileSync(filePath, "utf8"));
        if (parsed?.url && parsed?.token) return parsed;
      } catch {}
      await new Promise((r) => setTimeout(r, 50));
    }
    throw new Error(`Timed out waiting for ${filePath}`);
  };

  const runDir = path.join(fx.pluginDir, "run");
  const [info1, info2] = await Promise.all([
    waitForBridgeFile(path.join(runDir, `hub-bridge-${watcher1.pid}.json`)),
    waitForBridgeFile(path.join(runDir, `hub-bridge-${watcher2.pid}.json`)),
  ]);

  const callSidecar = async (info, action, payload = {}) => {
    const body = JSON.stringify({ action, payload });
    const parsedUrl = new URL("/hub-rpc", info.url);
    return new Promise((resolve, reject) => {
      const req = http.request(
        {
          hostname: parsedUrl.hostname,
          port: parsedUrl.port,
          path: parsedUrl.pathname,
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "Content-Length": Buffer.byteLength(body),
            "X-T3-Hud-Token": info.token,
          },
        },
        (res) => {
          let raw = "";
          res.setEncoding("utf8");
          res.on("data", (c) => { raw += c; });
          res.on("end", () => resolve({ status: res.statusCode, body: JSON.parse(raw) }));
        }
      );
      req.on("error", reject);
      req.end(body);
    });
  };

  // Both sidecars run isolated Rust daemons concurrently without lock/socket collision
  const [st1, st2] = await Promise.all([
    callSidecar(info1, "daemon:status"),
    callSidecar(info2, "daemon:status"),
  ]);
  assert.equal(st1.status, 200, `st1 failed: ${JSON.stringify(st1.body)}`);
  assert.equal(st2.status, 200, `st2 failed: ${JSON.stringify(st2.body)}`);
  assert.equal(st1.body.ok, true);
  assert.equal(st2.body.ok, true);
  assert.notEqual(st1.body.pid, st2.body.pid, "two watched instances must run distinct Rust daemon processes");

  // hub:update:runtime stays on JS Sidecar and reports the real backend.cjs SHA-256
  const [rt1, rt2] = await Promise.all([
    callSidecar(info1, "hub:update:runtime"),
    callSidecar(info2, "hub:update:runtime"),
  ]);
  assert.equal(rt1.status, 200);
  assert.equal(rt2.status, 200);
  assert.equal(rt1.body.ok, true);
  assert.equal(rt2.body.ok, true);
  assert.equal(rt1.body.backendHash, expectedBackendHash);
  assert.equal(rt2.body.backendHash, expectedBackendHash);

  sc1.kill("SIGTERM");
  sc2.kill("SIGTERM");
  await Promise.all([once(sc1, "exit"), once(sc2, "exit")]);
});
