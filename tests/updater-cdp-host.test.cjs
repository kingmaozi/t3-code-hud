"use strict";

const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const { canonicalJson } = require("../scripts/r2-publish-release.cjs");
const { createCdpHost } = require("../src/hud-cdp-host.cjs");
const { createRustDaemonBridge, createRustHostBackend, resolveHubRpcTimeoutMs } = require("../src/rust-daemon-bridge.cjs");

function sandbox(t) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "hud-upd-")));
  const cleanup = [];
  t.after(async () => {
    try { for (const close of cleanup.reverse()) await close(); }
    finally { fs.rmSync(root, { recursive: true, force: true }); }
  });
  const pluginDir = path.join(root, "hud-plugin");
  const run = path.join(pluginDir, "run");
  fs.mkdirSync(run, { recursive: true });
  fs.writeFileSync(path.join(run, "active.pid"), String(process.pid));
  fs.writeFileSync(path.join(pluginDir, "renderer-ui.js"), "// renderer v1");
  return { root, pluginDir, run, cleanup };
}

// Simulate only the browser endpoint. The host performs real discovery, attachment,
// main-world verification, forced injection and authenticated loopback HTTP.
async function startHost({ pluginDir, cleanup }, backend, hostOptions = {}) {
  const injections = [];
  class WindowSocket extends EventTarget {
    readyState = 1;
    constructor() {
      super();
      queueMicrotask(() => this.dispatchEvent(new Event("open")));
    }
    emit(message) {
      this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(message) }));
    }
    send(raw) {
      const { id, method, sessionId, params } = JSON.parse(raw);
      let result = {};
      if (method === "Target.getTargets") {
        result.targetInfos = [{ targetId: "main", type: "page", url: "t3code://app/" }];
      } else if (method === "Target.attachToTarget") result.sessionId = "session";
      else if (method === "Page.getFrameTree") result.frameTree = { frame: { id: "frame" } };
      else if (method === "Runtime.enable") {
        this.emit({ method: "Runtime.executionContextCreated", sessionId, params: { context: {
          id: 1, uniqueId: "context", origin: "t3code://app", auxData: { isDefault: true, frameId: "frame" },
        } } });
      } else if (method === "Runtime.evaluate") {
        if (!params.returnByValue) injections.push(params.expression);
        result.result = { value: true };
      }
      queueMicrotask(() => this.emit({ id, result, sessionId }));
    }
    close() { this.readyState = 3; }
  }
  const host = createCdpHost({
    pid: process.pid, cdpUrl: "ws://127.0.0.1/devtools/browser/test", pluginDir,
    skipSidecarBridge: true, pollIntervalMs: 60_000, WebSocketImpl: WindowSocket,
    backend, allowBackendReload: true, ...hostOptions,
  });
  cleanup.push(async () => {
    await backend.dispose?.();
    await host.stop({ checkUpgrade: false });
  });
  const info = await host.start();
  assert.equal(injections.length, 1);
  return { injections, ...client(info) };
}

async function startMainHook({ pluginDir, run, cleanup }, backend) {
  const injections = [];
  const windows = [];
  let ready;
  const electron = {
    app: { on() {}, whenReady: () => ({ then(fn) { ready = fn(); } }) },
    BrowserWindow: { getAllWindows: () => windows },
  };
  const source = fs.readFileSync(require.resolve("../src/main-hook.cjs"), "utf8");
  require("node:vm").runInNewContext(require("node:module").wrap(source), {
    process: { versions: { electron: "test" }, type: "browser", pid: process.pid, execPath: "T3 Code",
      env: { T3_HUD_DIR: pluginDir } },
    URL, setInterval: () => ({ unref() {} }),
  })({}, id => {
    if (id === "electron") return electron;
    if (id === "./rust-daemon-bridge.cjs") return { createRustHostBackend: () => backend };
    if (id === "./hud-runtime.cjs") return require("../src/hud-runtime.cjs");
    if (id === "node:http") return { createServer(handler) {
      const server = require("node:http").createServer(handler);
      cleanup.push(() => new Promise(resolve => server.close(resolve)));
      return server;
    } };
    return require(id);
  }, {}, "main-hook.cjs", pluginDir);
  await ready;
  windows.push({
    id: "main", isDestroyed: () => false, getTitle: () => "T3 Code",
    webContents: {
      isDestroyed: () => false, getURL: () => "t3code://app/",
      async executeJavaScript(code) { if (code.includes("// renderer v1")) injections.push(code); return true; },
    },
  });
  const info = JSON.parse(fs.readFileSync(path.join(run, `rpc-${process.pid}.json`)));
  return { injections, ...client(info) };
}

function client(info) {
  async function get(route, token = info.adminToken) {
    const response = await fetch(info.url + route, {
      method: "GET", headers: { "X-T3-Hud-Token": token },
      signal: AbortSignal.timeout(20000),
    });
    return { status: response.status, body: await response.json() };
  }
  async function post(route, body, token = info.adminToken) {
    const response = await fetch(info.url + route, {
      method: "POST", headers: { "Content-Type": "application/json", "X-T3-Hud-Token": token },
      body, signal: AbortSignal.timeout(20000),
    });
    return { status: response.status, body: await response.json() };
  }
  return { get, post, rpcToken: info.rpcToken };
}

for (const start of [startHost, startMainHook]) {
  test(start.name + " preserves full reload by default and forces injection for both UI-only flags", async t => {
    const calls = [];
    const { injections, post, rpcToken } = await start(sandbox(t), {
      reload() { calls.push("reload"); },
      clearCache() { calls.push("clear"); },
      dispose() { calls.push("dispose"); },
      async hubCall() { return { ok: true, plugins: [] }; },
    });
    const route = "/admin/reload-ui";
    assert.equal((await post(route, "{", rpcToken)).status, 403);
    for (const [body, expected] of [
      ["", "reload"], ["{}", "reload"], ['{"uiOnly":"true","skipBackendReload":1}', "reload"],
      ['{"uiOnly":true}', "clear"], ['{"skipBackendReload":true}', "clear"],
    ]) {
      const before = injections.length;
      const result = await post(route, body);
      assert.equal(result.status, 200);
      assert.equal(result.body.ok, true);
      assert.deepEqual(result.body.results, [{ id: "main", injected: true }]);
      assert.equal(injections.length, before + 1);
      assert.deepEqual(calls.splice(0), [expected]);
    }
  });

  test(start.name + " malformed reload-ui JSON fails before backend reload or window injection", async t => {
    let reloads = 0;
    const { injections, post } = await start(sandbox(t), {
      reload() { reloads++; },
      async hubCall() { return { ok: true, plugins: [] }; },
    });
    const before = injections.length;
    assert.deepEqual(await post("/admin/reload-ui", "{"), {
      status: 400, body: { ok: false, error: "Invalid JSON" },
    });
    assert.equal(reloads, 0);
    assert.equal(injections.length, before);
  });
}

const sha256 = bytes => crypto.createHash("sha256").update(bytes).digest("hex");

async function signedFeed({ root, pluginDir, cleanup }) {
  const cert = path.join(root, "cert.pem");
  const key = path.join(root, "key.pem");
  fs.writeFileSync(path.join(root, "openssl.cnf"), [
    "[req]", "distinguished_name=dn", "x509_extensions=ext", "[dn]", "[ext]",
    "subjectAltName=IP:127.0.0.1", "basicConstraints=critical,CA:TRUE", "extendedKeyUsage=serverAuth",
  ].join("\n"));
  execFileSync("openssl", [
    "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-config", "openssl.cnf", "-subj", "/CN=127.0.0.1", "-keyout", key, "-out", cert,
  ], { cwd: root, stdio: "pipe" });

  const files = Object.fromEntries(["hud-release.cjs", "hub-bridge.cjs", "rust-daemon-bridge.cjs",
    "renderer-base.js", "hub-drawer-ui.js"].map(name => [name, "// " + name + " v2\n"]));
  for (const name of Object.keys(files)) fs.writeFileSync(path.join(pluginDir, name), "// v1\n");
  fs.writeFileSync(path.join(pluginDir, "hud-release.json"), '{"version":"1.0.0"}');
  const bundle = Buffer.from(JSON.stringify({ schema: 1, version: "1.1.0", files }));
  const server = https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(cert) }, (req, res) => {
    if (req.url === "/channels/stable/latest.json") res.end(JSON.stringify(manifest));
    else if (req.url === "/hot") res.end(bundle);
    else res.writeHead(404).end();
  });
  await new Promise((resolve, reject) => server.once("error", reject).listen(0, "127.0.0.1", resolve));
  cleanup.push(() => new Promise(resolve => server.close(resolve)));
  const base = "https://127.0.0.1:" + server.address().port;
  const { publicKey, privateKey } = crypto.generateKeyPairSync("ed25519");
  const manifest = {
    schema: 2, channel: "stable", version: "1.1.0", minNativeVersion: "0.0.1",
    publishedAt: "2026-01-01T00:00:00Z", hotBundle: { url: base + "/hot", bytes: bundle.length, sha256: sha256(bundle) },
  };
  manifest.signature = crypto.sign(null, Buffer.from(canonicalJson(manifest)), privateKey).toString("base64");
  fs.writeFileSync(path.join(pluginDir, "config.json"), JSON.stringify({
    updateFeedUrl: base, updatePublicKey: Buffer.from(publicKey.export({ format: "jwk" }).x, "base64url").toString("base64"),
  }));
}

let cargoBuilt = false;
function buildTestDaemonWrapper(root) {
  const repo = path.resolve(__dirname, "..");
  if (!cargoBuilt) {
    execFileSync("cargo", ["build", "--locked", "--manifest-path", "rust/Cargo.toml", "-p", "t3-cli"], { cwd: repo });
    cargoBuilt = true;
  }
  // exec keeps the real daemon PID. Give only this process the test CA and isolated HOME.
  const binaryPath = path.join(root, "start");
  fs.symlinkSync(path.join(repo, "rust/target/debug/t3-hub"), path.join(root, "t3-hub"));
  fs.writeFileSync(binaryPath, `#!/bin/sh
cd "$(dirname "$0")" || exit 1
exec env -i HOME="$PWD" PATH=/usr/bin:/bin T3_HUD_DIR="$PWD/hud-plugin" T3_HUB_DISABLE_AUTO_UPDATE=1 \\
  CURL_CA_BUNDLE="$PWD/cert.pem" "$PWD/t3-hub" "$@"
`, { mode: 0o700 });
  return binaryPath;
}

test("signed hot update and interrupted recovery re-enter the same rust-host and remove journal and lock", async t => {
  const fixture = sandbox(t);
  const { root, pluginDir, run } = fixture;
  await signedFeed(fixture);
  const binaryPath = buildTestDaemonWrapper(root);
  const backend = createRustHostBackend({
    binaryPath, pluginDir, hubDir: path.join(root, "hub"), vaultDir: path.join(root, "vault"),
    daemonRunDir: path.join(root, "d"), watchPid: process.pid,
  });
  const journal = path.join(run, "hud-update-pending.json");
  const lock = path.join(run, "hud-update.lock");
  const callbacks = [];
  let pending;
  const hubCall = backend.hubCall;
  backend.hubCall = async (action, ...args) => {
    if (action === "hub:update:runtime") {
      pending ??= fs.readFileSync(journal);
      callbacks.push({ pid: (await hubCall("daemon:status")).pid, journal: fs.existsSync(journal), lock: fs.existsSync(lock) });
    }
    return hubCall(action, ...args);
  };
  const { post, injections } = await startHost(fixture, backend);
  const rpc = async (action, payload = {}) => (await post("/rpc", JSON.stringify({ method: "hubCall", args: [action, payload] }))).body;
  const { pid } = await rpc("daemon:status");
  assert.ok(Number.isInteger(pid) && pid !== process.pid);
  const check = await rpc("hub:update:check");
  assert.equal(check.status, "available", JSON.stringify(check));
  const apply = () => rpc("hub:update:apply", { expectedVersion: "1.1.0" });
  for (const recovering of [false, true]) {
    if (recovering) {
      // Replay the real journal captured just before activation finished.
      fs.writeFileSync(journal, pending, { mode: 0o600 });
      assert.equal((await rpc("hub:update:check")).status, "recoverable");
    }
    const before = injections.length;
    const result = await apply();
    assert.equal(result.status, "updated", JSON.stringify(result));
    assert.equal(result.ok, true);
    assert.equal(injections.length - before, recovering ? 2 : 1);
    if (recovering) assert.match(injections.at(-2), /renderer v1/);
    assert.match(injections.at(-1), /renderer-base\.js v2/);
    const active = { pid, journal: true, lock: true };
    assert.deepEqual(callbacks.splice(0), recovering ? [active, active] : [active]);
    assert.equal((await rpc("daemon:status")).pid, pid);
    assert.equal(fs.existsSync(journal), false);
    assert.equal(fs.existsSync(lock), false);
    assert.equal((await rpc("hub:update:check")).status, "current");
  }

  // The bodyless request used by t3-hud reload must still replace the backend.
  const before = injections.length;
  const manual = await post("/admin/reload-ui");
  assert.equal(manual.body.ok, true);
  assert.deepEqual(manual.body.results, [{ id: "main", injected: true }]);
  assert.equal(injections.length, before + 1);
  const replacement = await rpc("daemon:status");
  assert.ok(Number.isInteger(replacement.pid) && replacement.pid !== pid);
});

test("GET /admin/status reports startup scriptHash and uiOnlyReload capability", async t => {
  const stubBackend = { async hubCall() { return { ok: true, plugins: [] }; } };
  const expectedOwnHash = sha256(fs.readFileSync(require.resolve("../src/hud-cdp-host.cjs")));
  const defaultHost = await startHost(sandbox(t), stubBackend);
  assert.equal((await defaultHost.get("/admin/status", defaultHost.rpcToken)).status, 403);
  const status = await defaultHost.get("/admin/status");
  assert.equal(status.status, 200);
  assert.equal(status.body.ok, true);
  assert.equal(status.body.pid, process.pid);
  assert.equal(status.body.hostPid, process.pid);
  assert.equal(status.body.transport, "cdp");
  assert.equal(status.body.mounted, true);
  assert.equal(status.body.scriptHash, expectedOwnHash);
  assert.match(status.body.scriptHash, /^[0-9a-f]{64}$/);
  assert.deepEqual(status.body.capabilities, { uiOnlyReload: true });

  const customFixture = sandbox(t);
  const customScript = path.join(customFixture.root, "custom-host.cjs");
  fs.writeFileSync(customScript, "// custom host v1\n");
  const expectedCustomHash = sha256(fs.readFileSync(customScript));
  const customHost = await startHost(customFixture, stubBackend, { scriptPath: customScript });
  fs.writeFileSync(customScript, "// custom host v2 after startup\n");
  const customStatus = await customHost.get("/admin/status");
  assert.equal(customStatus.status, 200);
  assert.equal(customStatus.body.scriptHash, expectedCustomHash);
  assert.deepEqual(customStatus.body.capabilities, { uiOnlyReload: true });

  const missingFixture = sandbox(t);
  const missingHost = await startHost(missingFixture, stubBackend, {
    scriptPath: path.join(missingFixture.root, "does-not-exist.cjs"),
  });
  const missingStatus = await missingHost.get("/admin/status");
  assert.equal(missingStatus.status, 200);
  assert.equal(missingStatus.body.scriptHash, null);
  assert.deepEqual(missingStatus.body.capabilities, { uiOnlyReload: true });
});

test("resolveHubRpcTimeoutMs and createRustDaemonBridge enforce explicit, lifted, and base timeouts", async t => {
  assert.equal(resolveHubRpcTimeoutMs("daemon:status"), 15_000);
  assert.equal(resolveHubRpcTimeoutMs("toString"), 15_000);
  assert.equal(resolveHubRpcTimeoutMs("daemon:status", 30_000), 30_000);
  assert.equal(resolveHubRpcTimeoutMs("hub:update:apply"), 180_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:analyze"), 195_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:advisor:run"), 1_950_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:rewrite"), 195_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:probe"), 120_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:wiki:compile"), 75_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:tab:predict"), 55_000);
  assert.equal(resolveHubRpcTimeoutMs("hub:update:apply", 240_000), 240_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:probe", 150_000), 150_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:wiki:compile", 90_000), 90_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:tab:predict", 90_000), 90_000);
  assert.equal(resolveHubRpcTimeoutMs("hub:update:apply", 15_000, 2_500), 2_500);
  assert.equal(resolveHubRpcTimeoutMs("companion:wiki:compile", 15_000, 2_500), 2_500);
  assert.equal(resolveHubRpcTimeoutMs("companion:tab:predict", 15_000, 2_500), 2_500);
  assert.equal(resolveHubRpcTimeoutMs("daemon:status", 15_000, 500), 500);
  assert.equal(resolveHubRpcTimeoutMs("hub:update:apply", 15_000, 0), 180_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:wiki:compile", 15_000, 0), 75_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:tab:predict", 15_000, 0), 55_000);
  assert.equal(resolveHubRpcTimeoutMs("hub:update:apply", 0, -1), 180_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:wiki:compile", 0, -1), 75_000);
  assert.equal(resolveHubRpcTimeoutMs("hub:update:apply", 15_000, true), 180_000);
  assert.equal(resolveHubRpcTimeoutMs("companion:wiki:compile", 15_000, true), 75_000);

  const { root, cleanup } = sandbox(t);
  const stubScript = path.join(root, "slow-daemon.cjs");
  const stubBin = path.join(root, "slow-daemon");
  fs.writeFileSync(stubScript, `
const http = require("node:http");
const server = http.createServer((req, res) => {
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    setTimeout(() => {
      if (res.writableEnded || res.destroyed) return;
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true, action: JSON.parse(body || "{}").action }));
    }, 250);
  });
});
server.listen(0, "127.0.0.1", () => {
  console.log(JSON.stringify({
    ok: true, pid: process.pid, url: "http://127.0.0.1:" + server.address().port,
    token: "a".repeat(64), socketPath: "unused",
  }));
});
`);
  fs.writeFileSync(stubBin, `#!/bin/sh\nexec "${process.execPath}" "${stubScript}" "$@"\n`, { mode: 0o700 });

  const explicitBridge = createRustDaemonBridge({ binaryPath: stubBin, requestTimeoutMs: 100 });
  const defaultBridge = createRustDaemonBridge({ binaryPath: stubBin });
  cleanup.push(async () => {
    await explicitBridge.dispose();
    await defaultBridge.dispose();
  });

  await assert.rejects(() => explicitBridge.hubRpc("hub:update:apply", {}), /timed out after 100ms/);
  const overrideRes = await explicitBridge.hubRpc("hub:update:apply", {}, { timeoutMs: 2_000 });
  assert.equal(overrideRes.ok, true);
  assert.equal(overrideRes.action, "hub:update:apply");

  await assert.rejects(() => defaultBridge.hubRpc("hub:update:apply", {}, { timeoutMs: 100 }), /timed out after 100ms/);
  const liftedRes = await defaultBridge.hubRpc("hub:update:apply", {});
  assert.equal(liftedRes.ok, true);
  assert.equal(liftedRes.action, "hub:update:apply");

  const request = t.mock.method(http, "request");
  await defaultBridge.hubRpc("companion:advisor:run");
  await defaultBridge.hubRpc("companion:wiki:compile");
  await defaultBridge.hubRpc("companion:tab:predict");
  assert.deepEqual(
    request.mock.calls.map(call => call.arguments[0].timeout),
    [1_950_000, 75_000, 55_000],
  );
});

test("UDS lifts the advisor deadline, keeps ordinary calls short and honors overrides", async t => {
  const { root, cleanup } = sandbox(t);
  const stubBin = path.join(root, "uds-daemon");
  fs.writeFileSync(stubBin, `#!${process.execPath}
const socketPath = require("node:path").join(__dirname, "rpc.sock");
require("node:net").createServer(socket => {
  socket.once("data", () => socket.end('{"result":true}\\n'));
}).listen(socketPath, () => {
  console.log(JSON.stringify({ ok: true, url: "unused", token: "stub", socketPath }));
});
`, { mode: 0o700 });
  const bridge = createRustDaemonBridge({ binaryPath: stubBin });
  cleanup.push(() => bridge.dispose());
  await bridge.start();
  const timer = t.mock.method(globalThis, "setTimeout");
  assert.equal(await bridge.udsCall("companion:advisor:run"), true);
  assert.equal(await bridge.udsCall("companion:wiki:compile"), true);
  assert.equal(await bridge.udsCall("companion:tab:predict"), true);
  assert.equal(await bridge.udsCall("daemon:status"), true);
  assert.equal(await bridge.udsCall("companion:advisor:run", {}, { timeoutMs: 2_500 }), true);
  assert.deepEqual(timer.mock.calls.map(call => call.arguments[1]), [1_950_000, 75_000, 55_000, 15_000, 2_500]);
});

test("hub-bridge rust-daemon survives hub:update:apply when an old hud-cdp-host restarts its rust-host", async t => {
  const fixture = sandbox(t);
  const { root, pluginDir, run, cleanup } = fixture;
  await signedFeed(fixture);
  const binaryPath = buildTestDaemonWrapper(root);
  const bridgeRunDir = path.join(root, "d-bridge");
  fs.mkdirSync(bridgeRunDir, { recursive: true });

  const hostBackend = createRustHostBackend({
    binaryPath, pluginDir, hubDir: path.join(root, "hub"), vaultDir: path.join(root, "vault"),
    daemonRunDir: path.join(root, "d-host"), watchPid: process.pid,
  });
  const bridgeDaemon = createRustDaemonBridge({
    binaryPath, hubDir: path.join(root, "hub"), vaultDir: path.join(root, "vault"),
    runDir: bridgeRunDir, socketPath: path.join(bridgeRunDir, "hubd.sock"), watchPid: process.pid,
  });

  const oldAdminToken = crypto.randomBytes(32).toString("hex");
  const bridgeToken = crypto.randomBytes(32).toString("hex");
  const injections = [];
  const reloadUiBodies = [];
  const bridgeReloadBodies = [];
  const readJsonBody = req => new Promise((resolve, reject) => {
    let raw = "";
    req.on("data", c => { raw += c; });
    req.on("end", () => { try { resolve(raw.trim() ? JSON.parse(raw) : {}); } catch (err) { reject(err); } });
    req.on("error", reject);
  });

  // Simulated OLD hud-cdp-host without uiOnlyReload capability: ignores uiOnly and forces reload().
  const oldHostServer = http.createServer(async (req, res) => {
    if (req.headers["x-t3-hud-token"] !== oldAdminToken) {
      res.writeHead(403, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: false, error: "Forbidden" }));
      return;
    }
    if (req.method === "GET" && req.url === "/admin/status") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({
        ok: true, pid: process.pid, hostPid: process.pid, transport: "cdp",
        mounted: true, lastInjectError: null, windows: [{ id: "main", loading: false, mounted: true }],
      }));
      return;
    }
    if (req.method === "POST" && req.url === "/admin/reload-ui") {
      reloadUiBodies.push(await readJsonBody(req));
      await hostBackend.reload();
      injections.push(fs.readFileSync(path.join(pluginDir, "renderer-ui.js"), "utf8"));
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({
        ok: true, results: [{ id: "main", injected: true }],
        mounted: true, lastInjectError: null, windows: [{ id: "main", loading: false, mounted: true }],
      }));
      return;
    }
    if (req.method === "POST" && req.url === "/rpc") {
      const { method, args } = await readJsonBody(req);
      const out = method === "hubCall" ? await hostBackend.hubCall(...(args || [])) : { ok: false, error: "Unsupported" };
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify(out));
      return;
    }
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "Not found" }));
  });

  const bridgeServer = http.createServer(async (req, res) => {
    if (req.headers["x-t3-hud-token"] !== bridgeToken) {
      res.writeHead(403, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: false, error: "Forbidden" }));
      return;
    }
    if (req.method === "POST" && req.url === "/reload") {
      const parsed = await readJsonBody(req);
      bridgeReloadBodies.push(parsed);
      if (parsed?.originOnly !== true) await bridgeDaemon.dispose();
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true }));
      return;
    }
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "Not found" }));
  });

  await Promise.all([
    new Promise((resolve, reject) => oldHostServer.once("error", reject).listen(0, "127.0.0.1", resolve)),
    new Promise((resolve, reject) => bridgeServer.once("error", reject).listen(0, "127.0.0.1", resolve)),
  ]);
  cleanup.push(async () => {
    oldHostServer.closeAllConnections?.();
    bridgeServer.closeAllConnections?.();
    await Promise.all([
      new Promise(resolve => oldHostServer.close(resolve)),
      new Promise(resolve => bridgeServer.close(resolve)),
      hostBackend.dispose(),
      bridgeDaemon.dispose(),
    ]);
  });

  const bridgeReady = await bridgeDaemon.start();
  fs.writeFileSync(path.join(run, `rpc-${process.pid}.json`), JSON.stringify({
    url: "http://127.0.0.1:" + oldHostServer.address().port,
    adminToken: oldAdminToken, rpcToken: oldAdminToken, pid: process.pid, hostPid: process.pid, transport: "cdp",
  }));
  fs.writeFileSync(path.join(run, `hub-bridge-${process.pid}.json`), JSON.stringify({
    url: "http://127.0.0.1:" + bridgeServer.address().port,
    token: bridgeToken, pid: bridgeReady.pid, watchPid: process.pid,
  }));

  const hostPidBefore = (await hostBackend.hubCall("daemon:status")).pid;
  assert.ok(Number.isInteger(hostPidBefore) && hostPidBefore !== process.pid && hostPidBefore !== bridgeReady.pid);
  assert.equal((await bridgeDaemon.hubRpc("hub:update:check", {})).status, "available");

  const journal = path.join(run, "hud-update-pending.json");
  const lock = path.join(run, "hud-update.lock");
  const result = await bridgeDaemon.hubRpc("hub:update:apply", { expectedVersion: "1.1.0" });
  assert.equal(result.status, "updated", JSON.stringify(result));
  assert.equal(result.ok, true);
  assert.equal(fs.existsSync(journal), false);
  assert.equal(fs.existsSync(lock), false);
  assert.deepEqual(bridgeReloadBodies, [{ originOnly: true }]);
  assert.deepEqual(reloadUiBodies, [{ uiOnly: true }]);
  assert.equal(injections.length, 1);
  assert.match(injections[0], /renderer-base\.js v2/);
  assert.equal((await bridgeDaemon.hubRpc("daemon:status", {})).pid, bridgeReady.pid);
  const hostPidAfter = (await hostBackend.hubCall("daemon:status")).pid;
  assert.ok(Number.isInteger(hostPidAfter) && hostPidAfter !== hostPidBefore && hostPidAfter !== bridgeReady.pid);
  assert.equal((await bridgeDaemon.hubRpc("hub:update:check", {})).status, "current");
});
