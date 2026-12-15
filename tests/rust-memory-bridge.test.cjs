"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { once } = require("node:events");
const { spawn } = require("node:child_process");
const { setTimeout: delay } = require("node:timers/promises");
const { test } = require("node:test");
const { createRustMemoryBridge } = require("../src/rust-memory-bridge.cjs");
const { createMemoryPluginBackend, disposeRustBridges } = require("../plugins/t3-hub-memory/backend.cjs");

function makeFixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "rust-memory-bridge-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  return root;
}

function createFixtureBinary(root, name = "memory-rpc") {
  const binary = path.join(root, name);
  fs.writeFileSync(binary, `#!${process.execPath}
const readline = require("node:readline");
const args = process.argv.slice(2);
const option = (flag) => args.includes(flag) ? args[args.indexOf(flag) + 1] : null;
let holding = false;
process.on("SIGTERM", () => { if (!holding) process.exit(0); });
const readlineInput = readline.createInterface({ input: process.stdin });
readlineInput.on("close", () => { if (holding) setInterval(() => {}, 1000); });
readlineInput.on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (method === "saveMemory" || method === "hold") { holding = true; return; }
  const result = {
    ok: true, pid: process.pid, text: "中文记忆", binary: __filename,
    vaultDir: option("--vault-dir"), embedUrl: option("--embed-url"),
  };
  const response = Buffer.from(JSON.stringify({ id, ok: true, result }) + "\\n");
  if (method === "split") {
    const boundary = response.indexOf(Buffer.from("中")) + 2;
    process.stdout.write(response.subarray(0, boundary));
    setTimeout(() => process.stdout.write(response.subarray(boundary)), 40);
  } else if (method === "eof") {
    process.stdout.end(response.subarray(0, -1), () => process.exit(0));
  } else if (!holding && params.waitForPid) {
    const wait = setInterval(() => {
      try { process.kill(params.waitForPid, 0); }
      catch (err) {
        if (err.code !== "ESRCH") throw err;
        clearInterval(wait);
        process.stdout.write(response);
      }
    }, 30);
  } else if (!holding) {
    process.stdout.write(response);
  }
});
`, { mode: 0o700 });
  return binary;
}

function setEnv(t, values) {
  const keys = Object.keys(values);
  const prior = Object.fromEntries(keys.map((key) => [key, process.env[key]]));
  const apply = (entries) => {
    for (const [key, value] of Object.entries(entries)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  };
  apply(values);
  t.after(() => apply(prior));
}

async function waitFor(predicate, timeoutMs = 3000) {
  const deadline = Date.now() + timeoutMs;
  while (!predicate()) {
    if (Date.now() >= deadline) assert.fail("fixture did not reach expected state");
    await delay(15);
  }
}

function hasExited(pid) {
  try { process.kill(pid, 0); }
  catch (err) { if (err.code === "ESRCH") return true; throw err; }
  return false;
}

test("timeout retires a stuck RPC generation without rejecting requests on its replacement", async (t) => {
  const bridge = createRustMemoryBridge({ binPath: createFixtureBinary(makeFixture(t)) });
  t.after(() => bridge.dispose());
  const { pid: oldPid } = await bridge.ping();
  const timedOut = bridge.call("saveMemory", {}, { timeoutMs: 100 });
  const queuedWrite = bridge.deleteMemory({});
  const queuedReview = bridge.candidateReview({ action: "approve", id: "pending" });
  const queuedRead = bridge.listMemories({});
  await Promise.all([
    assert.rejects(timedOut, { code: "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN", outcomeUnknown: true, retryable: false }),
    assert.rejects(queuedWrite, { code: "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN", outcomeUnknown: true }),
    assert.rejects(queuedReview, { code: "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN", outcomeUnknown: true, retryable: false }),
    assert.rejects(queuedRead, /timeout/),
  ]);
  assert.equal(bridge.isRunning(), false);
  assert.equal(bridge.getPid(), null);
  const reply = bridge.call("ping", { waitForPid: oldPid }, { timeoutMs: 3000 });
  const newPid = bridge.getPid();
  assert.notEqual(newPid, oldPid);
  assert.equal((await reply).pid, newPid);
  assert.equal(hasExited(oldPid), true);
});

test("memory plugin reviews candidates and exports approved specs through the Rust RPC bridge", async (t) => {
  const root = fs.realpathSync(makeFixture(t));
  const projectRoot = path.join(root, "project");
  fs.mkdirSync(projectRoot);
  const plugin = createMemoryPluginBackend({
    binaryPath: path.resolve(__dirname, "../rust/target/release/t3-hub"),
    vaultDir: path.join(root, "vault"),
    embedUrl: "offline",
  });
  t.after(() => plugin.dispose());
  const memory = plugin.getMemoryVaultModule();
  const saved = await memory.saveMemory({
    projectRoot, module: "constraints", subsystem: "orders",
    title: "Order balance", content: "Orders cannot overspend",
    vaultTier: "candidate", evidenceState: "unverified",
  });
  assert.equal(saved.ok, true, saved.error);
  const { id } = saved.item;
  assert.ok(id);
  assert.deepEqual((await memory.exportSpec({ projectRoot })).records, []);
  const candidates = await memory.candidateReview({ projectRoot, action: "list" });
  assert.deepEqual(candidates.items.map((item) => item.id), [id]);
  const approved = await memory.candidateReview({ projectRoot, action: "approve", id });
  assert.equal(approved.ok, true, approved.error);
  assert.equal(approved.markdownPending, false);
  const spec = await memory.exportSpec({ projectRoot, subsystem: "orders", includeTransitive: true });
  assert.equal(spec.ok, true, spec.error);
  assert.deepEqual(spec.records.map((item) => [item.id, item.vaultTier]), [[id, "verified"]]);
  assert.deepEqual((await memory.candidateReview({ projectRoot, action: "list" })).items, []);
});

test("RPC stdout decodes split UTF-8 bytes and drains a final response at EOF", async (t) => {
  const bridge = createRustMemoryBridge({ binPath: createFixtureBinary(makeFixture(t)) });
  t.after(() => bridge.dispose());
  assert.equal((await bridge.call("split")).text, "中文记忆");
  assert.equal((await bridge.call("eof")).text, "中文记忆");
});

test("dispose removes each bridge exit listener", async (t) => {
  const binPath = createFixtureBinary(makeFixture(t));
  const before = process.listenerCount("exit");
  for (let i = 0; i < 3; i++) {
    const bridge = createRustMemoryBridge({ binPath });
    t.after(() => bridge.dispose());
    assert.equal(process.listenerCount("exit"), before + 1);
    const { pid } = await bridge.ping();
    assert.equal(bridge.dispose().disposed, true);
    assert.equal(bridge.dispose().alreadyDisposed, true);
    assert.equal(process.listenerCount("exit"), before);
    await waitFor(() => hasExited(pid));
  }
});

test("Rust cache keys follow effective vault, embedding endpoint, and binary, and dispose retires the bridge", async (t) => {
  const root = makeFixture(t);
  const bin = createFixtureBinary(root);
  setEnv(t, {
    T3_HUB_RUST_BIN: bin,
    T3_HUB_DIR: path.join(root, "one"),
    T3_HUB_MEMORY_DIR: undefined,
    T3_MEMORY_VAULT_DIR: undefined,
    T3_EMBED_URL: undefined,
  });
  const plugin = createMemoryPluginBackend();
  t.after(() => plugin.dispose());
  const module = plugin.getMemoryVaultModule();
  assert.equal(plugin.getRustBridge(), null, "bridge spawns lazily on first RPC");
  let health = await module.getMemoryHealth();
  const initialBridge = plugin.getRustBridge();
  assert.ok(initialBridge);
  assert.equal(initialBridge.isRunning(), true);
  assert.equal(health.vaultDir, path.join(root, "one", "memory"));
  assert.equal(health.embedUrl, "http://127.0.0.1:8001/v1/embeddings");
  assert.equal(health.rustBackend, "rust");
  assert.equal(health.rustFallbackReason, null);
  assert.equal(plugin.getRustBridge(), initialBridge);
  let previous = initialBridge;

  const changes = [
    ["T3_HUB_DIR", path.join(root, "two"), "vaultDir", path.join(root, "two", "memory")],
    ["T3_HUB_MEMORY_DIR", path.join(root, "custom"), "vaultDir", path.join(root, "custom")],
    ["T3_EMBED_URL", "http://127.0.0.1:8088/v1/embeddings", "embedUrl", "http://127.0.0.1:8088/v1/embeddings"],
    ["T3_HUB_RUST_BIN", createFixtureBinary(root, "other-binary"), "binary", fs.realpathSync(path.join(root, "other-binary"))],
  ];
  for (const [key, value, field, expected] of changes) {
    process.env[key] = value;
    health = await module.getMemoryHealth();
    assert.equal(health[field], expected);
    assert.equal(previous.isDisposed(), true);
    assert.notEqual(plugin.getRustBridge(), previous);
    previous = plugin.getRustBridge();
  }

  process.env.T3_HUB_MEMORY_DIR = path.join(root, "nested") + "/../custom";
  await module.getMemoryHealth();
  assert.equal(plugin.getRustBridge(), previous);

  const pid = previous.getPid();
  disposeRustBridges();
  assert.equal(previous.isDisposed(), true);
  assert.equal(plugin.getRustBridge(), null);
  await waitFor(() => hasExited(pid));

  await module.getMemoryHealth();
  const finalBridge = plugin.getRustBridge();
  assert.ok(finalBridge);
  plugin.dispose();
  assert.equal(finalBridge.isDisposed(), true);
  assert.equal(plugin.getRustBridge(), null);
  await assert.rejects(module.getMemoryHealth(), /memory plugin backend is disposed/);
});

test("missing and failed Rust startup fail closed without JS fallback and a dispatched write never falls back", async (t) => {
  const root = makeFixture(t);
  const failedBin = path.join(root, "startup-failure");
  fs.writeFileSync(failedBin, "#!/bin/sh\nexit 7\n", { mode: 0o700 });
  setEnv(t, { T3_HUB_RUST_BIN: path.join(root, "missing") });
  const vaultDir = path.join(root, "explicit-vault");
  const plugin = createMemoryPluginBackend({ vaultDir, rustTimeoutMs: 1000 });
  t.after(() => plugin.dispose());
  const memory = plugin.getMemoryVaultModule();
  await assert.rejects(memory.getMemoryHealth(), { code: "RUST_MEMORY_UNAVAILABLE" });
  process.env.T3_HUB_RUST_BIN = failedBin;
  await assert.rejects(memory.getMemoryHealth());
  process.env.T3_HUB_RUST_BIN = createFixtureBinary(root);
  assert.equal((await memory.getMemoryHealth()).rustFallbackReason, null);
  await assert.rejects(memory.saveMemory({}), { code: "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN", outcomeUnknown: true });
  assert.equal((await memory.getMemoryHealth()).rustBackend, "rust");
});

function createFixtureDaemonBinary(root, name = "mock-rust-daemon") {
  const binary = path.join(root, name);
  fs.writeFileSync(binary, `#!${process.execPath}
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
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: true, pid: process.pid, rustBackend: "rust", action: parsed.action || null }));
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
    socketPath: option("--socket") || "/tmp/mock-hubd.sock",
  }) + "\\n");
});
`, { mode: 0o700 });
  return binary;
}

test("sidecar reload disposes its old Rust daemon bridge before serving the new backend", async (t) => {
  const root = makeFixture(t);
  const daemonBin = createFixtureDaemonBinary(root);
  const child = spawn(process.execPath, [require.resolve("../src/hub-bridge.cjs")], {
    env: {
      ...process.env,
      HOME: root,
      T3_HUD_DIR: root,
      T3_HUB_DIR: root,
      T3_WATCH_PID: "0",
      T3_HUB_RUST_BIN: daemonBin,
    },
    stdio: "ignore",
  });
  const closed = once(child, "close");
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGTERM");
    await closed;
  });
  const record = path.join(root, "run", "hub-bridge.json");
  await waitFor(() => fs.existsSync(record));
  const { url, token } = JSON.parse(fs.readFileSync(record, "utf8"));
  const post = (endpoint, payload = {}) => fetch(url + endpoint, {
    method: "POST",
    headers: { "X-T3-Hud-Token": token, "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  }).then((res) => res.json());
  const first = await post("/hub-rpc", { action: "memory:health", payload: {} });
  assert.equal(first.rustBackend, "rust");
  assert.equal((await post("/reload")).ok, true);
  await waitFor(() => hasExited(first.pid));
  const second = await post("/hub-rpc", { action: "memory:health", payload: {} });
  assert.equal(second.rustBackend, "rust");
  assert.notEqual(second.pid, first.pid);
  child.kill("SIGTERM");
  assert.deepEqual(await closed, [0, null]);
  await waitFor(() => hasExited(second.pid));
});
