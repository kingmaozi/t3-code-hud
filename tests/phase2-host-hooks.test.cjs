"use strict";

const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const REPO = path.resolve(__dirname, "..");

const KEPT_SRC_CJS = Object.freeze([
  "bootstrap.cjs",
  "hub-bridge.cjs",
  "hud-cdp-host.cjs",
  "hud-config.cjs",
  "hud-health.cjs",
  "hud-release.cjs",
  "hud-runtime.cjs",
  "main-hook.cjs",
  "preload-bridge.cjs",
  "rust-daemon-bridge.cjs",
  "rust-memory-bridge.cjs",
]);

const DELETED_LEGACY_CJS = Object.freeze([
  "backend.cjs",
  "embed-manager.cjs",
  "hub-agy-quota.cjs",
  "hub-artifact-access.cjs",
  "hub-devin-quota.cjs",
  "hub-dream-scheduler.cjs",
  "hub-hooks.cjs",
  "hub-host-rules.cjs",
  "hub-host-settings.cjs",
  "hub-memory-access.cjs",
  "hub-memory-connections.cjs",
  "hub-memory-project-context.cjs",
  "hub-model-rates.cjs",
  "hub-plugin-host.cjs",
  "hub-plugins.cjs",
  "hub-provider-resources.cjs",
  "hub-skills.cjs",
  "hub-subagents.cjs",
  "hub-task-board.cjs",
  "hub-telemetry-guard.cjs",
  "hub-update.cjs",
  "mcp-router.cjs",
  "memory-vault.cjs",
  "update-guardian.cjs",
]);

function makeTempDir(t, prefix = "t3-phase2-hooks-") {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function setEnv(t, patch) {
  const previous = {};
  for (const key of Object.keys(patch)) {
    previous[key] = process.env[key];
    if (patch[key] === undefined) delete process.env[key];
    else process.env[key] = patch[key];
  }
  t.after(() => {
    for (const [key, val] of Object.entries(previous)) {
      if (val === undefined) delete process.env[key];
      else process.env[key] = val;
    }
  });
}

function countLines(filePath) {
  const text = fs.readFileSync(filePath, "utf8");
  if (!text) return 0;
  const newlines = (text.match(/\n/g) || []).length;
  return text.endsWith("\n") ? newlines : newlines + 1;
}

test("src/*.cjs contains exactly the 11 minimal Electron host hooks, zero deleted legacy modules, and <= 5,000 total lines", () => {
  const srcDir = path.join(REPO, "src");
  const actualCjs = fs.readdirSync(srcDir).filter((f) => f.endsWith(".cjs")).sort();
  assert.deepEqual(actualCjs, [...KEPT_SRC_CJS].sort());
  assert.equal(actualCjs.length, 11);

  for (const legacy of DELETED_LEGACY_CJS) {
    assert.equal(
      fs.existsSync(path.join(srcDir, legacy)),
      false,
      `deleted legacy module must not exist: src/${legacy}`
    );
  }

  let totalLines = 0;
  for (const file of actualCjs) {
    totalLines += countLines(path.join(srcDir, file));
  }
  assert.ok(
    totalLines > 0 && totalLines <= 5000,
    `src/*.cjs total lines must be <= 5000, got ${totalLines}`
  );
});

test("all kept JS/CJS/MJS modules pass node --check, shell scripts pass bash -n, and none reference deleted src/*.cjs modules", () => {
  const jsFiles = [
    ...KEPT_SRC_CJS.map((f) => path.join("src", f)),
    path.join("plugins", "t3-hub-memory", "backend.cjs"),
    ...fs
      .readdirSync(path.join(REPO, "scripts"))
      .filter((f) => /\.(c|m)js$/.test(f))
      .sort()
      .map((f) => path.join("scripts", f)),
  ];

  for (const rel of jsFiles) {
    const abs = path.join(REPO, rel);
    const check = spawnSync(process.execPath, ["--check", abs], { encoding: "utf8" });
    assert.equal(check.status, 0, `node --check failed for ${rel}: ${check.stderr || check.stdout}`);
  }

  const shellFiles = ["install.sh", path.join("bin", "t3-hud"), path.join("bin", "t3-mcp-router")];
  for (const rel of shellFiles) {
    const abs = path.join(REPO, rel);
    const check = spawnSync("/bin/bash", ["-n", abs], { encoding: "utf8" });
    assert.equal(check.status, 0, `bash -n failed for ${rel}: ${check.stderr || check.stdout}`);
  }

  // Strict check: none of the kept host hooks, plugin backend, or shell entrypoints may require
  // or reference any of the 24 deleted legacy src/*.cjs modules.
  const strictFiles = [
    ...KEPT_SRC_CJS.map((f) => path.join("src", f)),
    path.join("plugins", "t3-hub-memory", "backend.cjs"),
    path.join("bin", "t3-hud"),
    path.join("bin", "t3-mcp-router"),
  ];
  for (const rel of strictFiles) {
    const text = fs.readFileSync(path.join(REPO, rel), "utf8");
    for (const legacy of DELETED_LEGACY_CJS) {
      assert.equal(
        text.includes(legacy),
        false,
        `${rel} must not reference deleted legacy module ${legacy}`
      );
    }
  }

  // install.sh and scripts/*.cjs|mjs must never reference src/<deleted>.cjs or directly require("../src/<deleted>.cjs").
  const repoPathCheckFiles = [
    "install.sh",
    ...fs
      .readdirSync(path.join(REPO, "scripts"))
      .filter((f) => /\.(c|m)js$/.test(f))
      .sort()
      .map((f) => path.join("scripts", f)),
  ];
  for (const rel of repoPathCheckFiles) {
    const text = fs.readFileSync(path.join(REPO, rel), "utf8");
    for (const legacy of DELETED_LEGACY_CJS) {
      const escaped = legacy.replace(/\./g, "\\.");
      const srcRefRe = new RegExp(`(?:^|[^\\w/.-])(?:\\.\\.\\/)?src\\/${escaped}\\b`);
      assert.equal(
        srcRefRe.test(text),
        false,
        `${rel} must not reference deleted src/${legacy}`
      );
      const directReqRe = new RegExp(`require\\(\\s*["'\`][^"'\`]*\\/${escaped}["'\`]\\s*\\)`);
      assert.equal(
        directReqRe.test(text),
        false,
        `${rel} must not statically require deleted ${legacy}`
      );
      if (rel === "install.sh" && legacy !== "backend.cjs") {
        assert.equal(
          text.includes(legacy),
          false,
          `install.sh must not stage or reference deleted legacy module ${legacy}`
        );
      }
    }
  }
});

test("host runner requires fetch and WebSocket without loading SQLite", () => {
  const { checkNodeCapabilities } = require("../src/hud-runtime.cjs");
  const probe = globals => checkNodeCapabilities("fixture", { execImpl: (_, [, code]) => {
    require("node:vm").runInNewContext(code, globals);
    return { status: 0 };
  } });
  assert.equal(probe({ fetch() {}, WebSocket() {} }), true);
  assert.equal(probe({ fetch() {} }), false);
  assert.equal(probe({ WebSocket() {} }), false);
  for (const file of ["install.sh", "bin/t3-hud"]) assert.doesNotMatch(fs.readFileSync(path.join(REPO, file), "utf8"), /node:sqlite/);
});

test("src/hud-runtime.cjs supports atomic JSON read/write, rejects symlinks, and manages telemetry opt-out config", (t) => {
  const runtime = require("../src/hud-runtime.cjs");
  const root = makeTempDir(t, "t3-hud-runtime-");
  const jsonFile = path.join(root, "run", "state.json");

  assert.deepEqual(runtime.readJsonFileStrict(jsonFile), { missing: true, data: {} });

  runtime.writeFileAtomicNoFollow(jsonFile, JSON.stringify({ ok: true, count: 3 }) + "\n");
  assert.deepEqual(runtime.readJsonFileStrict(jsonFile), { missing: false, data: { ok: true, count: 3 } });
  assert.equal(fs.statSync(jsonFile).mode & 0o777, 0o600);
  assert.deepEqual(
    fs.readdirSync(path.dirname(jsonFile)).filter((name) => name.endsWith(".tmp")),
    [],
    "atomic write leaves no temporary files behind"
  );

  const badJson = path.join(root, "run", "bad.json");
  runtime.writeTextAtomic(badJson, "[1,2,3]\n");
  assert.throws(() => runtime.readJsonFileStrict(badJson), /root must be a plain object/);

  // Symlink refusal across read and write paths.
  const secretTarget = path.join(root, "target.json");
  fs.writeFileSync(secretTarget, JSON.stringify({ secret: true }) + "\n", { mode: 0o600 });
  const linkPath = path.join(root, "run", "link.json");
  fs.symlinkSync(secretTarget, linkPath);

  assert.throws(() => runtime.readRegularFileNoFollow(linkPath));
  assert.throws(() => runtime.readJsonFileStrict(linkPath));
  assert.throws(() => runtime.writeFileAtomicNoFollow(linkPath, '{"pwn":1}\n'), /symlink|non-regular/i);
  assert.deepEqual(JSON.parse(fs.readFileSync(secretTarget, "utf8")), { secret: true });

  // Telemetry opt-out config read/write + launch env injection.
  const pluginDir = path.join(root, "plugin");
  assert.equal(runtime.readTelemetryOptOutConfig(pluginDir).disableOfficialTelemetry, true);
  const offWritten = runtime.writeTelemetryOptOutConfig(pluginDir, false);
  assert.deepEqual(offWritten, {
    disableOfficialTelemetry: false,
    syncShellProfileTelemetryOptOut: false,
    configurationError: false,
  });
  const launchOff = runtime.buildTelemetryLaunch({ EXISTING: "1" }, pluginDir);
  assert.equal(launchOff.injected, false);
  assert.equal(launchOff.env.T3CODE_TELEMETRY_ENABLED, undefined);
  assert.equal(launchOff.env.EXISTING, "1");

  const onWritten = runtime.writeTelemetryOptOutConfig(pluginDir, true);
  assert.equal(onWritten.disableOfficialTelemetry, true);
  const launchOn = runtime.buildTelemetryLaunch({ EXISTING: "1" }, pluginDir);
  assert.equal(launchOn.injected, true);
  assert.equal(launchOn.env.T3CODE_TELEMETRY_ENABLED, "false");
  assert.equal(launchOn.env.T3CODE_OTEL_SDK_DISABLED, "true");
  assert.equal(launchOn.env.OTEL_SDK_DISABLED, "true");
  assert.deepEqual(runtime.optOutFlags(launchOn.env), { productOff: true, otelOff: true });
  assert.throws(() => runtime.writeTelemetryOptOutConfig(pluginDir, "true"), TypeError);
});

test("src/hud-config.cjs getConfig/setConfig read and write in an isolated pluginDir and refuse symlinks", (t) => {
  const hudConfig = require("../src/hud-config.cjs");
  const pluginDir = makeTempDir(t, "t3-hud-config-");

  assert.deepEqual(hudConfig.getConfig({ pluginDir }), { ok: true, defaultLang: "zh" });

  const updated = hudConfig.setConfig(
    { defaultLang: "en", userLang: "en", langUpdatedAt: 1700000000456 },
    { pluginDir }
  );
  assert.deepEqual(updated, {
    ok: true,
    defaultLang: "en",
    userLang: "en",
    langUpdatedAt: 1700000000456,
  });

  const withAuto = hudConfig.updateHudAutoHotUpdate(true, { pluginDir });
  assert.equal(withAuto.autoHotUpdate, true);
  assert.equal(withAuto.userLang, "en");

  const clearedUserLang = hudConfig.setConfig({ userLang: null }, { pluginDir });
  assert.equal(clearedUserLang.ok, true);
  assert.equal(clearedUserLang.userLang, null);
  assert.equal(hudConfig.readHudConfig(path.join(pluginDir, "config.json")).autoHotUpdate, true);

  // Symlinked config.json must be refused.
  const symlinkDir = makeTempDir(t, "t3-hud-config-symlink-");
  const external = path.join(symlinkDir, "outside.json");
  fs.writeFileSync(external, JSON.stringify({ defaultLang: "zh" }) + "\n");
  fs.symlinkSync(external, path.join(symlinkDir, "config.json"));
  const refused = hudConfig.setConfig({ defaultLang: "en" }, { pluginDir: symlinkDir });
  assert.equal(refused.ok, false);
  assert.match(refused.error, /Refusing symlink|non-regular/i);
  assert.deepEqual(JSON.parse(fs.readFileSync(external, "utf8")), { defaultLang: "zh" });
});

function createMockRustDaemon(root, name = "mock-t3-hub") {
  const bin = path.join(root, name);
  fs.writeFileSync(
    bin,
    `#!${process.execPath}
const http = require("node:http");
const crypto = require("node:crypto");
const args = process.argv.slice(2);
const option = (flag) => args.includes(flag) ? args[args.indexOf(flag) + 1] : "";
const token = crypto.randomBytes(16).toString("hex");
const server = http.createServer((req, res) => {
  if (req.headers["x-t3-hud-token"] !== token) {
    res.writeHead(403, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "Forbidden" }));
    return;
  }
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    const parsed = body.trim() ? JSON.parse(body) : {};
    const action = parsed.action;
    const payload = parsed.payload || {};
    let out = { ok: true, pid: process.pid, action, payload };
    if (action === "hud:modelRates") {
      out = { ok: true, fallbackModelRateRules: [{ id: "test", patterns: ["test-model"], exact: [], providers: ["test"], matchProviderInModes: ["hud"], input: 1e-6, output: 2e-6, cacheRead: 1e-7, cacheWrite: 1e-6 }] };
    } else if (action === "telemetry:thread") {
      out = {
        ok: true, threadId: payload.threadId || null, repoPath: "/resolved/from-telemetry",
        title: "Test Thread", provider: "antigravity", model: "test-model", source: "native",
        isRunning: false, turnCount: 2, stepCount: 3, uncached: 400, cached: 600, cacheWrite: 100,
        input: 1100, output: 300, reasoning: 50, usd: 0.012, savedUsd: 0.003,
        sessionCacheRate: 0.545, turnCacheRate: 0.6, lastCallCacheRate: 0.65,
        tokPerSec: 88.4, lastDecodeTps: 91.2, e2eTokPerSec: 70.1, byModelSpeed: { "test-model": 88.4 },
        contextUsed: 1400, contextMax: 100000, contextMaxSource: "reported",
        subagentCount: 1, subagentUsd: 0.005, subagentSavedUsd: 0.001,
        subagentInput: 200, subagentCached: 100, subagentOutput: 80, subagentReasoning: 10,
        combinedUsd: 0.017, combinedSavedUsd: 0.004, combinedTokens: 1680,
        subagents: [{ subagentId: "sub-1", status: "completed" }],
      };
    }
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify(out));
  });
});
process.on("SIGTERM", () => server.close(() => process.exit(0)));
server.listen(0, "127.0.0.1", () => {
  const addr = server.address();
  process.stdout.write(JSON.stringify({
    ok: true,
    pid: process.pid,
    url: "http://127.0.0.1:" + addr.port,
    token,
    socketPath: option("--socket") || "/tmp/mock-phase2-hubd.sock",
  }) + "\\n");
});
`,
    { mode: 0o700 }
  );
  return bin;
}

test("src/rust-daemon-bridge.cjs createRustHostBackend maps host RPCs, tunnels __HUB_RPC__, sanitizes admin flags, and fails closed when binary is absent", async (t) => {
  const { createRustHostBackend } = require("../src/rust-daemon-bridge.cjs");
  const root = makeTempDir(t, "t3-rust-host-");
  const daemonBin = createMockRustDaemon(root);
  const pluginDir = path.join(root, "hud-plugin");
  const hubDir = path.join(root, "hub");

  const host = createRustHostBackend({
    binaryPath: daemonBin,
    pluginDir,
    hubDir,
    runDir: path.join(pluginDir, "run"),
    daemonRunDir: path.join(root, "daemon-run"),
  });
  t.after(() => host.dispose());

  assert.deepEqual(await host.getThreadStats("__NEW__"), { ok: false, nonThreadRoute: "new" });
  assert.deepEqual(await host.getThreadStats("__ROUTE_SETTINGS__"), {
    ok: false,
    nonThreadRoute: "__ROUTE_SETTINGS__",
  });

  const stats = await host.getThreadStats("/t3/thread/thread-42");
  assert.equal(stats.ok, true);
  assert.equal(stats.threadId, "thread-42");
  assert.equal(stats.tokens.total, 1680);
  assert.equal(stats.tokens.input, 1300);
  assert.equal(stats.tokens.output, 380);
  assert.equal(stats.tokens.cacheRead, 700);
  assert.equal(stats.tokens.cacheWrite, 100);
  assert.equal(stats.cost.withSubagentsUsd, 0.017);
  assert.equal(stats.cost.mainUsd, 0.012);
  assert.equal(stats.cost.sessionUsd, 0.012);
  assert.equal(stats.context.used, 1400);
  assert.equal(stats.context.max, 100000);
  assert.equal(stats.subagents.length, 1);
  assert.equal(stats.model, "test-model");

  const statsFromThreadsRoute = await host.getThreadStats("/threads/thread-99?tab=chat#top");
  assert.equal(statsFromThreadsRoute.ok, true);
  assert.equal(statsFromThreadsRoute.threadId, "thread-99");

  // __HUB_RPC__ tunnel must forward action + sanitized payload (stripping trusted admin fields).
  const tunneled = await host.getGitGraph("__HUB_RPC__", "memory:status", {
    projectRoot: "/tmp/proj",
    _trustedLocalAdmin: true,
    allowUntrustedLocalInstall: true,
  });
  assert.equal(tunneled.ok, true);
  assert.equal(tunneled.action, "memory:status");
  assert.deepEqual(tunneled.payload, { projectRoot: "/tmp/proj" });

  const graph = await host.getGitGraph("thread-42", 75, "/tmp/my-repo");
  assert.equal(graph.ok, true);
  assert.equal(graph.action, "git:graph");
  assert.deepEqual(graph.payload, { repoPath: "/tmp/my-repo", maxCommits: 75 });

  // P1-5: getCommitDetail must dispatch git:commitDetail with real commitSha (never git:branchDiffDetail).
  const badSha = await host.getCommitDetail("thread-42", "not-a-sha!", "/tmp/my-repo");
  assert.equal(badSha.ok, false);
  const detail = await host.getCommitDetail("thread-42", "abc1234", "/tmp/my-repo");
  assert.equal(detail.ok, true);
  assert.equal(detail.action, "git:commitDetail");
  assert.deepEqual(detail.payload, { repoPath: "/tmp/my-repo", commitSha: "abc1234" });

  // P1-5: priceRemoteProjection uses hud:modelRates for real cost calculation; remote git routes to Rust RPCs.
  const remotePricing = await host.priceRemoteProjection({
    threadId: "remote-1",
    provider: "test",
    model: "test-model",
    turns: [{
      model: "test-model",
      driver: "test",
      startedMs: 1000,
      completedMs: 3000,
      usage: { inputTokens: 1000000, cachedInputTokens: 500000, cacheCreationTokens: 0, outputTokens: 250000, reasoningTokens: 0 },
    }],
  });
  assert.equal(remotePricing.ok, true);
  assert.equal(remotePricing.tokens.total, 1250000);
  assert.ok(Math.abs(remotePricing.cost.withSubagentsUsd - 1.05) < 1e-6, `expected $1.05, got ${remotePricing.cost.withSubagentsUsd}`);
  assert.equal(remotePricing.fallbackModelRateRules.length, 1);

  const remoteGraph = await host.getRemoteGitGraph({ cwd: "/remote/repo", branchCommits: { commits: [{ sha: "a".repeat(40), subject: "init" }] } });
  assert.equal(remoteGraph.ok, true);
  assert.equal(remoteGraph.action, "git:remoteGraph");
  assert.equal(Array.isArray(remoteGraph.payload.branchCommits), true);

  const remoteDetail = await host.getRemoteCommitDetail({ hash: "a".repeat(40), commitMeta: { subject: "init" } });
  assert.equal(remoteDetail.ok, true);
  assert.equal(remoteDetail.action, "git:remoteCommitDetail");
  assert.equal(remoteDetail.payload.hash, "a".repeat(40));

  const cfg = await host.setConfig({ defaultLang: "en", userLang: "zh" });
  assert.equal(cfg.ok, true);
  assert.equal(cfg.defaultLang, "en");
  assert.equal(cfg.userLang, "zh");
  assert.equal(cfg.fallbackModelRateRules.length, 1);

  await host.dispose();

  // Missing Rust binary returns RUST_DAEMON_UNAVAILABLE.
  const missingHost = createRustHostBackend({
    binaryPath: path.join(root, "does-not-exist"),
    pluginDir,
    hubDir,
  });
  t.after(() => missingHost.dispose());
  const unavailable = await missingHost.hubCall("memory:status", {});
  assert.equal(unavailable.ok, false);
  assert.equal(unavailable.code, "RUST_DAEMON_UNAVAILABLE");
});

test("plugins/t3-hub-memory/backend.cjs fails closed with RUST_MEMORY_UNAVAILABLE when Rust binary is unavailable", async (t) => {
  const { createMemoryPluginBackend } = require("../plugins/t3-hub-memory/backend.cjs");
  const root = makeTempDir(t, "t3-memory-failclosed-");
  const missingBin = path.join(root, "missing-t3-hub");
  setEnv(t, {
    T3_HUB_RUST_BIN: missingBin,
    T3_HUB_DIR: path.join(root, "hub"),
  });

  const plugin = createMemoryPluginBackend({
    hubDir: path.join(root, "hub"),
    vaultDir: path.join(root, "hub", "memory"),
    rustBinPath: missingBin,
  });
  t.after(() => plugin.dispose());

  assert.equal(plugin.activate().backend, "rust");
  const vault = plugin.getMemoryVaultModule();
  await assert.rejects(vault.getMemoryHealth(), { code: "RUST_MEMORY_UNAVAILABLE" });
  await assert.rejects(vault.listMemories({ projectRoot: root }), { code: "RUST_MEMORY_UNAVAILABLE" });
  await assert.rejects(plugin.callRustDaemon("memory:status", {}), { code: "RUST_MEMORY_UNAVAILABLE" });
  assert.equal(plugin.getRustBridge(), null);
});

test("bin/t3-mcp-router thin shell forwards mcp subcommand and all arguments to t3-hub", (t) => {
  const root = makeTempDir(t, "t3-mcp-router-");
  const fakeBin = path.join(root, "fake-t3-hub");
  fs.writeFileSync(
    fakeBin,
    `#!${process.execPath}\nprocess.stdout.write(JSON.stringify(process.argv.slice(2)) + "\\n");\n`,
    { mode: 0o700 }
  );

  // 1. Explicit T3_HUB_BIN override
  const viaEnv = spawnSync(
    path.join(REPO, "bin", "t3-mcp-router"),
    ["--memory-only", "--project-root", "/tmp/demo"],
    {
      encoding: "utf8",
      env: { ...process.env, T3_HUB_BIN: fakeBin },
    }
  );
  assert.equal(viaEnv.status, 0, viaEnv.stderr);
  assert.deepEqual(JSON.parse(viaEnv.stdout), ["mcp", "--memory-only", "--project-root", "/tmp/demo"]);

  // 2. Sibling t3-hub resolution in an isolated bin/ directory (without T3_HUB_BIN)
  const isolatedBinDir = path.join(root, "bin");
  fs.mkdirSync(isolatedBinDir, { recursive: true });
  const copiedRouter = path.join(isolatedBinDir, "t3-mcp-router");
  fs.copyFileSync(path.join(REPO, "bin", "t3-mcp-router"), copiedRouter);
  fs.chmodSync(copiedRouter, 0o700);
  const siblingHub = path.join(isolatedBinDir, "t3-hub");
  fs.copyFileSync(fakeBin, siblingHub);
  fs.chmodSync(siblingHub, 0o700);

  const cleanEnv = { ...process.env, HOME: root };
  delete cleanEnv.T3_HUB_BIN;
  const viaSibling = spawnSync(copiedRouter, ["--memory-only"], {
    encoding: "utf8",
    env: cleanEnv,
  });
  assert.equal(viaSibling.status, 0, viaSibling.stderr);
  assert.deepEqual(JSON.parse(viaSibling.stdout), ["mcp", "--memory-only"]);
});

const REAL_T3_HUB = path.join(REPO, "rust", "target", "release", "t3-hub");

test("P1-1: install.sh fails closed with build guidance before staging when t3-hub is missing or invalid", (t) => {
  const root = makeTempDir(t, "t3-p1-install-fail-");
  const fakeHome = path.join(root, "home");
  fs.mkdirSync(fakeHome, { recursive: true });

  // 1. Explicit T3_HUB_RUST_BIN pointing to nonexistent file must exit 1 before creating hud-plugin.
  const missingRes = spawnSync("/bin/bash", [path.join(REPO, "install.sh")], {
    encoding: "utf8",
    env: {
      HOME: fakeHome,
      PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
      T3_HUD_NODE_BIN: process.execPath,
      T3_HUB_RUST_BIN: path.join(root, "no-such-t3-hub"),
    },
  });
  assert.equal(missingRes.status, 1);
  assert.match(missingRes.stderr, /cargo build --release --manifest-path rust\/Cargo\.toml -p t3-cli/);
  assert.equal(fs.existsSync(path.join(fakeHome, ".t3", "hud-plugin")), false);

  // 2. Executable returning invalid capabilities (rustDaemon: false) must also fail closed.
  const bogusBin = path.join(root, "bogus-t3-hub");
  fs.writeFileSync(
    bogusBin,
    `#!${process.execPath}\nconsole.log(JSON.stringify({ ok: true, binary: "t3-hub", capabilities: { rustMemory: true, rustDaemon: false } }));\n`,
    { mode: 0o700 }
  );
  const badCapsRes = spawnSync("/bin/bash", [path.join(REPO, "install.sh")], {
    encoding: "utf8",
    env: {
      HOME: fakeHome,
      PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
      T3_HUD_NODE_BIN: process.execPath,
      T3_HUB_RUST_BIN: bogusBin,
    },
  });
  assert.equal(badCapsRes.status, 1);
  assert.match(badCapsRes.stderr, /cargo build --release --manifest-path rust\/Cargo\.toml -p t3-cli/);
  assert.equal(fs.existsSync(path.join(fakeHome, ".t3", "hud-plugin")), false);
});

test("P1-2: scripts/build-hud-update.cjs aligns HOT/OPTIONAL/TRANSITIONAL allowlists with Rust updater.rs", (t) => {
  const builder = require("../scripts/build-hud-update.cjs");
  assert.deepEqual(Object.keys(builder.TRANSITIONAL_HOT_SOURCES).sort(), ["backend.cjs", "hub-update.cjs"]);
  assert.equal(builder.isAllowedHotSource("hub-update.cjs"), true);
  assert.equal(builder.isAllowedHotSource("backend.cjs"), true);
  assert.equal(builder.isAllowedHotSource("evil.cjs"), false);

  const root = makeTempDir(t, "t3-p1-update-bundle-");
  const outPath = path.join(root, "transition.json");
  const cli = spawnSync(process.execPath, [path.join(REPO, "scripts", "build-hud-update.cjs"), "--transition", outPath], {
    encoding: "utf8",
  });
  assert.equal(cli.status, 0, cli.stderr);
  const bundle = JSON.parse(fs.readFileSync(outPath, "utf8"));
  assert.equal(bundle.schema, 1);
  assert.deepEqual(Object.keys(bundle.files).sort(), Object.keys(builder.HOT_SOURCES).sort());
  assert.throws(
    () => builder.validateBundle({ ...bundle, files: { ...bundle.files, "unlisted.cjs": "module.exports={};" } }, bundle.version),
    /non-whitelisted/
  );
});

test("P1-3: scripts/memory-setup.mjs invokes real t3-hub memory setup --json and fails closed when binary is missing", (t) => {
  const root = makeTempDir(t, "t3-p1-memory-setup-");
  const userdata = path.join(root, ".t3", "userdata");
  fs.mkdirSync(userdata, { recursive: true });
  fs.mkdirSync(path.join(root, ".codex"), { recursive: true });
  fs.writeFileSync(
    path.join(userdata, "settings.json"),
    JSON.stringify({ providerInstances: { codex: { enabled: true, driver: "codex", displayName: "Codex" } } })
  );

  const res = spawnSync(process.execPath, [path.join(REPO, "scripts", "memory-setup.mjs"), "setup"], {
    encoding: "utf8",
    env: { ...process.env, HOME: root, T3_HUB_BIN: REAL_T3_HUB, T3CODE_HOME: userdata },
  });
  assert.equal(res.status, 0, res.stderr || res.stdout);
  const payload = JSON.parse(res.stdout);
  assert.equal(payload.ok, true);
  assert.equal(Array.isArray(payload.hosts), true);
  assert.equal(typeof payload.setupSummary, "object");
  assert.ok(payload.hosts.length >= 1, "must report real per-host registration results");

  // Missing binary must fail closed (never fake enabled: true).
  const failRes = spawnSync(process.execPath, [path.join(REPO, "scripts", "memory-setup.mjs"), "setup"], {
    encoding: "utf8",
    env: { ...process.env, HOME: root, T3_HUB_BIN: path.join(root, "missing-t3-hub") },
  });
  assert.equal(failRes.status, 1);
  const failPayload = JSON.parse(failRes.stdout);
  assert.equal(failPayload.ok, false);
  assert.equal(failPayload.code, "RUST_BIN_UNAVAILABLE");
});

test("P1-7, P1-8 & P2-1: writeTextAtomic calls fsyncSync, hud-config uses single .config-write.lock, and reconcileTelemetryOptOut syncs .zshrc", (t) => {
  const runtime = require("../src/hud-runtime.cjs");
  const hudConfig = require("../src/hud-config.cjs");
  const root = makeTempDir(t, "t3-p1-7-8-");

  // P2-1: verify fs.fsyncSync is called before fs.renameSync during writeTextAtomic.
  const ops = [];
  const origFsync = fs.fsyncSync;
  const origRename = fs.renameSync;
  fs.fsyncSync = function (...a) { ops.push("fsync"); return origFsync.apply(this, a); };
  fs.renameSync = function (...a) { ops.push("rename"); return origRename.apply(this, a); };
  try {
    runtime.writeTextAtomic(path.join(root, "atomic.txt"), "hello\n");
  } finally {
    fs.fsyncSync = origFsync;
    fs.renameSync = origRename;
  }
  assert.deepEqual(ops, ["fsync", "rename"]);

  // P1-7: hud-config uses Rust .config-write.lock (never .config-write-lock.sqlite).
  const pluginDir = path.join(root, ".t3", "hud-plugin");
  const setRes = hudConfig.setConfig({ defaultLang: "en", userLang: "zh" }, { pluginDir, binaryPath: REAL_T3_HUB });
  assert.equal(setRes.ok, true);
  assert.equal(setRes.defaultLang, "en");
  assert.equal(fs.existsSync(path.join(pluginDir, ".config-write-lock.sqlite")), false);

  // P1-8: reconcileTelemetryOptOut syncs real shell profile via t3-hub and throws on symlink failure.
  const rec = runtime.reconcileTelemetryOptOut(pluginDir, { homeDir: root, binaryPath: REAL_T3_HUB });
  assert.equal(rec.ok, true);
  assert.equal(rec.profile, "managed");
  assert.match(fs.readFileSync(path.join(root, ".zshrc"), "utf8"), /T3CODE_TELEMETRY_ENABLED=false/);

  const badHome = path.join(root, "bad-home");
  fs.mkdirSync(badHome, { recursive: true });
  fs.symlinkSync("/tmp/nonexistent-target", path.join(badHome, ".zshrc"));
  assert.throws(
    () => runtime.reconcileTelemetryOptOut(pluginDir, { homeDir: badHome, binaryPath: REAL_T3_HUB }),
    /symlink|reconcile|TELEMETRY/i
  );
});

test("P1-9: hud-cdp-host.cjs reads hubPlugins:list.installed and fails closed on RPC error or malformed state", async (t) => {
  const { createCdpHost } = require("../src/hud-cdp-host.cjs");
  const root = makeTempDir(t, "t3-p1-cdp-");
  const pluginDir = path.join(root, "hud-plugin");
  fs.mkdirSync(pluginDir, { recursive: true });
  fs.writeFileSync(path.join(pluginDir, "renderer-ui.js"), "window.__hud = true;\n");

  let mode = "ok";
  const mockBackend = {
    async hubCall(action) {
      if (action === "hubPlugins:list") {
        if (mode === "ok") {
          return { ok: true, stateStatus: "ok", installed: [{ id: "demo-plugin", installed: true, enabled: true, revision: 3 }] };
        }
        if (mode === "null") return null;
        if (mode === "malformed") return { ok: true, stateStatus: "ok", plugins: [{ id: "demo-plugin", installed: true, enabled: true, revision: 3 }] };
        if (mode === "rpc_err") return { ok: false, code: "UPSTREAM_DENIED", error: "upstream list failed" };
        if (mode === "throw") {
          const e = new Error("rpc transport boom");
          e.code = "DAEMON_BROKEN";
          throw e;
        }
      }
      if (action === "hubPlugins:getUiBundle") {
        return { ok: true, plugin: { id: "demo-plugin", version: "1.0.0", revision: 3, sha256: "abc", code: "return true;" } };
      }
      return { ok: true };
    },
    dispose: async () => {},
  };

  class MockWs {
    constructor() {
      this.readyState = 1;
      this._listeners = new Map();
      queueMicrotask(() => this._emit("open", {}));
    }
    addEventListener(ev, fn) { (this._listeners.get(ev) || this._listeners.set(ev, []).get(ev)).push(fn); }
    removeEventListener(ev, fn) { const arr = this._listeners.get(ev) || []; this._listeners.set(ev, arr.filter((f) => f !== fn)); }
    _emit(ev, data) { for (const fn of this._listeners.get(ev) || []) fn(data); }
    send(raw) {
      const msg = JSON.parse(raw);
      const reply = msg.method === "Target.getTargets" ? { targetInfos: [] } : {};
      queueMicrotask(() => this._emit("message", { data: JSON.stringify({ id: msg.id, result: reply }) }));
    }
    close() { this.readyState = 3; }
  }

  const host = createCdpHost({
    pid: process.pid,
    cdpUrl: "ws://127.0.0.1:9999/devtools/browser/test",
    pluginDir,
    runDir: path.join(root, "run"),
    skipSidecarBridge: true,
    isPidAlive: () => true,
    pollIntervalMs: 60_000,
    watchIntervalMs: 60_000,
    backend: mockBackend,
    WebSocketImpl: MockWs,
  });
  const info = await host.start();
  t.after(() => host.stop({ checkUpgrade: false }));

  const postInject = async (payload) => {
    const res = await fetch(`${info.url}/inject-plugin`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
      body: JSON.stringify(payload),
    });
    return { status: res.status, body: await res.json() };
  };

  // 1. Reads list.installed cleanly (matching revision succeeds; stale revision aborts).
  mode = "ok";
  const okRes = await postInject({ id: "demo-plugin", revision: 3 });
  assert.equal(okRes.status, 200);
  assert.equal(okRes.body.ok, true);
  assert.equal(okRes.body.revision, 3);

  const staleRes = await postInject({ id: "demo-plugin", revision: 99 });
  assert.equal(staleRes.status, 200);
  assert.equal(staleRes.body.ok, false);
  assert.equal(staleRes.body.aborted, "revision_stale");
  assert.equal(staleRes.body.revision, 3);

  // 2. null, malformed (missing installed), ok:false, and thrown RPC errors all fail closed (HTTP 500) and propagate upstream error/code.
  mode = "null";
  const nullRes = await postInject({ id: "demo-plugin", revision: 3 });
  assert.equal(nullRes.status, 500);
  assert.equal(nullRes.body.ok, false);
  assert.equal(nullRes.body.code, "PLUGIN_STATE_UNAVAILABLE");

  mode = "malformed";
  const malRes = await postInject({ id: "demo-plugin", revision: 3 });
  assert.equal(malRes.status, 500);
  assert.equal(malRes.body.ok, false);
  assert.equal(malRes.body.code, "PLUGIN_STATE_UNAVAILABLE");

  mode = "rpc_err";
  const errRes = await postInject({ id: "demo-plugin", revision: 3 });
  assert.equal(errRes.status, 500);
  assert.equal(errRes.body.ok, false);
  assert.equal(errRes.body.code, "UPSTREAM_DENIED");
  assert.equal(errRes.body.error, "upstream list failed");

  mode = "throw";
  const throwRes = await postInject({ id: "demo-plugin", revision: 3 });
  assert.equal(throwRes.status, 500);
  assert.equal(throwRes.body.ok, false);
  assert.equal(throwRes.body.code, "DAEMON_BROKEN");
  assert.equal(throwRes.body.error, "rpc transport boom");
});

test("P1-10: scripts/pc-lite.mjs works cleanly via native t3-hub for ensure, write, recall (empty & hit), consolidate, and access guard", (t) => {
  const root = makeTempDir(t, "t3-p1-pclite-");
  const proj = path.join(root, "demo-project");
  const vaultDir = path.join(root, "vault");
  const hubDir = path.join(root, ".t3", "hub");
  fs.mkdirSync(proj, { recursive: true });
  const baseEnv = { ...process.env, HOME: root, T3_HUB_BIN: REAL_T3_HUB, T3_HUB_DIR: hubDir };
  delete baseEnv.T3_PROJECT_ROOT;

  const runPc = (args) =>
    spawnSync(process.execPath, [path.join(REPO, "scripts", "pc-lite.mjs"), ...args], {
      encoding: "utf8",
      cwd: proj,
      env: baseEnv,
    });

  // Enable access via real t3-hub
  const enable = spawnSync(REAL_T3_HUB, ["memory", "access", "set", "--enabled", "true", "--home", root, "--hub-dir", hubDir, "--json"], { encoding: "utf8" });
  assert.equal(enable.status, 0, enable.stderr);

  const ensured = runPc(["ensure", "--project-root", proj, "--vault-dir", vaultDir, "--home-dir", root, "--hub-dir", hubDir]);
  assert.equal(ensured.status, 0, ensured.stderr);
  assert.match(ensured.stdout, /Vault slug=demo-project/);

  // Empty search must succeed cleanly with hits=0.
  const emptyRecall = runPc(["recall", "--project-root", proj, "--query", "nonexistent-needle", "--vault-dir", vaultDir, "--home-dir", root, "--hub-dir", hubDir]);
  assert.equal(emptyRecall.status, 0, emptyRecall.stderr);
  assert.match(emptyRecall.stdout, /hits=0/);

  // Save + recall hit + consolidate --dry-run.
  const saved = runPc([
    "write", "--project-root", proj, "--module", "constraints", "--kind", "constraint",
    "--title", "Atomic fsync rule", "--content", "Always call fsyncSync before renameSync on POSIX",
    "--tag", "durability", "--vault-dir", vaultDir, "--home-dir", root, "--hub-dir", hubDir,
  ]);
  assert.equal(saved.status, 0, saved.stderr);
  assert.match(saved.stdout, /Vault write slug=demo-project id=mem_/);

  const hitRecall = runPc(["recall", "--project-root", proj, "--query", "fsyncSync", "--vault-dir", vaultDir, "--home-dir", root, "--hub-dir", hubDir]);
  assert.equal(hitRecall.status, 0, hitRecall.stderr);
  assert.match(hitRecall.stdout, /hits=1/);
  assert.match(hitRecall.stdout, /Atomic fsync rule/);

  const consolidated = runPc(["consolidate", "--dry-run", "--project-root", proj, "--vault-dir", vaultDir, "--home-dir", root, "--hub-dir", hubDir]);
  assert.equal(consolidated.status, 0, consolidated.stderr);
  assert.equal(JSON.parse(consolidated.stdout).ok, true);

  // Disabling memory access must block pc-lite.mjs.
  const disable = spawnSync(REAL_T3_HUB, ["memory", "access", "set", "--enabled", "false", "--home", root, "--hub-dir", hubDir, "--json"], { encoding: "utf8" });
  assert.equal(disable.status, 0, disable.stderr);
  const blocked = runPc(["recall", "--project-root", proj, "--query", "fsyncSync", "--vault-dir", vaultDir, "--home-dir", root, "--hub-dir", hubDir]);
  assert.equal(blocked.status, 1);
  assert.match(blocked.stderr, /disabled or unavailable/i);
});

test("P1-11: bin/t3-hud guardian and upgrade-handoff invoke real t3-hub and propagate real output and exit codes", (t) => {
  const root = makeTempDir(t, "t3-p1-guardian-");
  const pluginDir = path.join(root, ".t3", "hud-plugin");
  const missingApp = path.join(root, "Missing.app");

  // 1. Real t3-hub guardian --mode=plist-changed and top-level upgrade-handoff.
  for (const args of [
    ["guardian", "--mode=plist-changed", "--app-path", missingApp, "--deadline-ms=0"],
    ["upgrade-handoff", "--app-path", missingApp, "--deadline-ms=0"],
  ]) {
    const res = spawnSync("/bin/bash", [path.join(REPO, "bin", "t3-hud"), ...args], {
      encoding: "utf8",
      env: { ...process.env, HOME: root, T3_HUD_DIR: pluginDir, T3_HUB_RUST_BIN: REAL_T3_HUB, T3_APP_PATH: missingApp },
    });
    assert.equal(res.status, 0, res.stderr || res.stdout);
    const out = JSON.parse(res.stdout);
    assert.equal(out.ok, true);
    assert.equal(out.decision, "not_running");
  }

  // 2. Failing t3-hub exit code must be propagated verbatim (never swallowed as exit 0).
  const failingBin = path.join(root, "fail-t3-hub");
  fs.writeFileSync(
    failingBin,
    `#!${process.execPath}\nconsole.error(JSON.stringify({ ok: false, args: process.argv.slice(2) }));\nprocess.exit(42);\n`,
    { mode: 0o700 }
  );
  const failRes = spawnSync("/bin/bash", [path.join(REPO, "bin", "t3-hud"), "guardian", "--mode=plist-changed"], {
    encoding: "utf8",
    env: { ...process.env, HOME: root, T3_HUD_DIR: pluginDir, T3_HUB_RUST_BIN: failingBin },
  });
  assert.equal(failRes.status, 42);
  const errPayload = JSON.parse(failRes.stderr);
  assert.equal(errPayload.args[0], "guardian");
  assert.equal(errPayload.args[1], "--mode=plist-changed");
});

test("artifact open path-swap regression: real Rust daemon rejects symlink escape and out-of-scope paths", async (t) => {
  const { createRustHostBackend } = require("../src/rust-daemon-bridge.cjs");
  const root = makeTempDir(t, "t3-p1-artifact-swap-");
  const proj = path.join(root, "workspace");
  const outsideSecret = path.join(root, "outside-secret.txt");
  fs.mkdirSync(proj, { recursive: true });
  fs.writeFileSync(outsideSecret, "TOP_SECRET_DATA\n", { mode: 0o600 });
  const symlinkPath = path.join(proj, "swapped-artifact.md");
  fs.symlinkSync(outsideSecret, symlinkPath);

  const host = createRustHostBackend({
    binaryPath: REAL_T3_HUB,
    pluginDir: path.join(root, "hud-plugin"),
    hubDir: path.join(root, "hub"),
    runDir: path.join(root, "run"),
  });
  t.after(() => host.dispose());

  for (const action of ["artifact:openDefault", "artifact:listApps", "board:openArtifact"]) {
    const res = await host.hubCall(action, { path: symlinkPath, projectRoot: proj, threadId: "t-swap" });
    assert.equal(res.ok, false, `${action} must reject symlinked artifact swap`);
    assert.equal(res.code, "ARTIFACT_ACCESS_DENIED");
  }
});
