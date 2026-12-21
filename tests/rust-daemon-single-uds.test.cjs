"use strict";

const assert = require("node:assert/strict");
const { spawn, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const { createRustDaemonBridge, resolveDaemonRunDir } = require("../src/rust-daemon-bridge.cjs");
const { createBundle, validateBundle } = require("../scripts/build-hud-update.cjs");

const REPO_ROOT = path.resolve(__dirname, "..");

function isExecutable(filePath) {
  if (!filePath || typeof filePath !== "string") return false;
  try {
    if (!fs.statSync(filePath).isFile()) return false;
    fs.accessSync(filePath, fs.constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function findRealBinary() {
  const candidates = [
    process.env.T3_HUB_RUST_BIN,
    path.join(REPO_ROOT, "rust", "target", "debug", "t3-hub"),
    path.join(REPO_ROOT, "rust", "target", "release", "t3-hub"),
  ];
  return candidates.find(isExecutable) || null;
}

function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return err?.code === "EPERM";
  }
}

function makeShortTempDir(t, prefix) {
  const dir = fs.mkdtempSync(path.join("/tmp", prefix));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test("real t3-hub daemon over pure UDS HTTP/1.1 + SSE opens zero TCP listening ports", async (t) => {
  const binaryPath = findRealBinary();
  assert.ok(binaryPath, "t3-hub Rust binary must be built in this worktree");
  const base = makeShortTempDir(t, "t3uds1-");
  const hubDir = path.join(base, "hub");
  const runDir = path.join(base, "run");
  fs.mkdirSync(hubDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(runDir, { recursive: true, mode: 0o700 });

  const socketPath = path.join(runDir, "hubd.sock");
  const httpSocketPath = path.join(runDir, "http.sock");
  const bridge = createRustDaemonBridge({
    binaryPath,
    hubDir,
    runDir,
    socketPath,
    httpSocketPath,
    builtinPluginsDir: path.join(REPO_ROOT, "plugins"),
  });
  t.after(async () => {
    await bridge.dispose();
  });

  const ready = await bridge.start();
  assert.equal(ready.ok, true);
  assert.equal(ready.url, "");
  assert.equal(fs.existsSync(ready.httpSocketPath), true);
  assert.equal(fs.realpathSync(ready.httpSocketPath), fs.realpathSync(httpSocketPath));

  const status = await bridge.hubRpc("daemon:status", {});
  assert.equal(status.ok, true);

  const reloaded = await bridge.reload({});
  assert.equal(reloaded.ok, true);

  const sse = await bridge.openEvents({});
  assert.equal(sse.res.statusCode, 200);
  try { sse.res.destroy(); } catch {}
  try { sse.req.destroy(); } catch {}

  const lsofBin = isExecutable("/usr/sbin/lsof") ? "/usr/sbin/lsof" : "lsof";
  const lsof = spawnSync(lsofBin, ["-nP", "-a", "-p", String(ready.pid), "-iTCP", "-sTCP:LISTEN"], {
    encoding: "utf8",
    timeout: 5000,
  });
  assert.equal(lsof.error, undefined, `lsof failed: ${lsof.error?.message}`);
  const listenLines = String(lsof.stdout || "")
    .split(/\r?\n/)
    .filter((line) => line.includes("LISTEN"));
  assert.deepEqual(listenLines, [], `Expected 0 TCP LISTEN sockets, got:\n${lsof.stdout}`);
});

test("two bridges with attachExisting share one real t3-hub daemon and only owner disposes it", async (t) => {
  const binaryPath = findRealBinary();
  assert.ok(binaryPath, "t3-hub Rust binary must be built in this worktree");
  const base = makeShortTempDir(t, "t3uds2-");
  const hubDir = path.join(base, "hub");
  const runDir = path.join(base, "run");
  fs.mkdirSync(hubDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(runDir, { recursive: true, mode: 0o700 });

  const socketPath = path.join(runDir, "hubd.sock");
  const httpSocketPath = path.join(runDir, "http.sock");
  const common = {
    binaryPath,
    hubDir,
    runDir,
    socketPath,
    httpSocketPath,
    attachExisting: true,
    builtinPluginsDir: path.join(REPO_ROOT, "plugins"),
  };

  const bridge1 = createRustDaemonBridge(common);
  const bridge2 = createRustDaemonBridge(common);
  t.after(async () => {
    await bridge2.dispose();
    await bridge1.dispose();
  });

  const ready1 = await bridge1.start();
  const ready2 = await bridge2.start();
  assert.equal(ready2.pid, ready1.pid);
  assert.equal((await bridge2.hubRpc("daemon:status", {})).ok, true);

  await bridge2.dispose();
  assert.equal(isPidAlive(ready1.pid), true);
  assert.equal((await bridge1.hubRpc("daemon:status", {})).ok, true);

  await bridge1.dispose();
  const deadline = Date.now() + 3000;
  while (Date.now() < deadline && (isPidAlive(ready1.pid) || fs.existsSync(httpSocketPath))) {
    await new Promise((r) => setTimeout(r, 50));
  }
  assert.equal(isPidAlive(ready1.pid), false);
  assert.equal(fs.existsSync(httpSocketPath), false);
});

test("stub UDS daemon verifies pure UDS HTTP/1.1 + SSE, attachExisting reuse, and non-destructive attach dispose", async (t) => {
  const base = makeShortTempDir(t, "t3udss-");
  const runDir = path.join(base, "run");
  fs.mkdirSync(runDir, { recursive: true, mode: 0o700 });

  const stubBin = path.join(base, "stub-daemon.cjs");
  fs.writeFileSync(
    stubBin,
    `#!${process.execPath}
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const args = process.argv.slice(2);
const argVal = (flag) => { const idx = args.indexOf(flag); return idx >= 0 ? args[idx + 1] : ""; };
const runDir = argVal("--run-dir");
const socketPath = argVal("--socket") || path.join(runDir, "hubd.sock");
const httpSocketPath = argVal("--http-socket");
const token = "stub-uds-token-" + process.pid;
if (fs.existsSync(httpSocketPath)) fs.unlinkSync(httpSocketPath);
const server = http.createServer((req, res) => {
  if (req.headers["x-t3-hud-token"] !== token) {
    res.writeHead(403, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "Forbidden" }));
    return;
  }
  if (req.method === "GET" && req.url === "/events") {
    res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" });
    res.write("event: ping\\ndata: {}\\n\\n");
    return;
  }
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    const parsed = body ? JSON.parse(body) : {};
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: true, pid: process.pid, url: req.url, action: parsed.action || null, cwd: process.cwd() }));
  });
});
function cleanup() {
  try { server.close(); } catch {}
  try { if (fs.existsSync(httpSocketPath)) fs.unlinkSync(httpSocketPath); } catch {}
  process.exit(0);
}
process.on("SIGTERM", cleanup);
process.on("SIGINT", cleanup);
server.listen(httpSocketPath, () => {
  const rec = { url: "", token, pid: process.pid, watchPid: 0, socketPath, httpSocketPath };
  fs.writeFileSync(path.join(runDir, "hub-bridge.json"), JSON.stringify(rec), { mode: 0o600 });
  console.log(JSON.stringify({ ok: true, pid: process.pid, url: "", token, socketPath, httpSocketPath }));
});
`,
    { mode: 0o700 }
  );

  const socketPath = path.join(runDir, "hubd.sock");
  const httpSocketPath = path.join(runDir, "http.sock");
  const opts = { binaryPath: stubBin, runDir, socketPath, httpSocketPath, attachExisting: true };
  const bridge1 = createRustDaemonBridge(opts);
  const bridge2 = createRustDaemonBridge(opts);
  t.after(async () => {
    await bridge2.dispose();
    await bridge1.dispose();
  });

  const ready1 = await bridge1.start();
  assert.equal(ready1.url, "");
  assert.equal(ready1.httpSocketPath, httpSocketPath);
  const status1 = await bridge1.hubRpc("daemon:status", {});
  assert.equal(status1.ok, true);
  assert.equal(fs.realpathSync(status1.cwd), fs.realpathSync(runDir));
  assert.equal((await bridge1.reload({})).ok, true);

  const sse = await bridge1.openEvents({});
  assert.equal(sse.res.statusCode, 200);
  try { sse.res.destroy(); } catch {}
  try { sse.req.destroy(); } catch {}

  const ready2 = await bridge2.start();
  assert.equal(ready2.pid, ready1.pid);
  assert.equal((await bridge2.hubRpc("daemon:status", {})).pid, ready1.pid);

  await bridge2.dispose();
  assert.equal(isPidAlive(ready1.pid), true);
  assert.equal((await bridge1.hubRpc("daemon:status", {})).ok, true);

  await bridge1.dispose();
  assert.equal(isPidAlive(ready1.pid), false);
});

test("resolveDaemonRunDir enforces 96-byte companiond.sock limit and falls back to /tmp/t3rd-*", () => {
  const watchPid = 12345;
  const tag = `rust-daemon-${watchPid}`;
  // Construct a path where hubd.sock is 98 bytes (<= 100) but companiond.sock is 104 bytes (> 96).
  // path.join(longRunDir, tag, "hubd.sock") = longRunDir.length + 1 + tag.length + 1 + 9 = 98
  const targetRunDirLen = 98 - 1 - tag.length - 1 - "hubd.sock".length;
  const longRunDir = "/" + "a".repeat(targetRunDirLen - 1);
  const preferred = path.join(longRunDir, tag);
  assert.equal(Buffer.byteLength(path.join(preferred, "hubd.sock"), "utf8"), 98);
  assert.equal(Buffer.byteLength(path.join(preferred, "companiond.sock"), "utf8"), 104);

  const resolvedLong = resolveDaemonRunDir({ runDir: longRunDir, watchPid, env: {} });
  assert.match(resolvedLong, /^\/tmp\/t3rd-[0-9a-f]{16}$/);
  assert.ok(Buffer.byteLength(path.join(resolvedLong, "companiond.sock"), "utf8") <= 96);

  const shortRunDir = "/tmp/t3short";
  const resolvedShort = resolveDaemonRunDir({ runDir: shortRunDir, watchPid, env: {} });
  assert.equal(resolvedShort, path.join(shortRunDir, tag));
  assert.ok(Buffer.byteLength(path.join(resolvedShort, "companiond.sock"), "utf8") <= 96);
});

test("build-hud-update createBundle includes and validates t3-hub-companion plugin files", () => {
  const bundle = createBundle(REPO_ROOT);
  validateBundle(bundle, bundle.version);
  for (const rel of ["plugins/t3-hub-companion/plugin.json", "plugins/t3-hub-companion/ui.js"]) {
    assert.equal(Object.prototype.hasOwnProperty.call(bundle.files, rel), true, `Missing ${rel} in bundle`);
    const diskContent = fs.readFileSync(path.join(REPO_ROOT, rel), "utf8");
    assert.equal(bundle.files[rel], diskContent, `Bundle content mismatch for ${rel}`);
  }
});

test("install.sh passes bash -n and stages t3-hub-companion with symlink cleanup and macOS quarantine removal", () => {
  const installSh = path.join(REPO_ROOT, "install.sh");
  const syntax = spawnSync("bash", ["-n", installSh], { encoding: "utf8", timeout: 5000 });
  assert.equal(syntax.status, 0, syntax.stderr || syntax.stdout);

  const src = fs.readFileSync(installSh, "utf8");
  assert.ok(src.includes("plugins/t3-hub-companion"), "install.sh must stage plugins/t3-hub-companion");
  assert.ok(
    src.includes('stage_add_file "$SCRIPT_DIR/plugins/t3-hub-companion/$pf" "plugins/t3-hub-companion/$pf"'),
    "install.sh must stage companion plugin files"
  );
  assert.ok(
    src.includes('if [[ -L "$DEST_DIR/plugins/t3-hub-companion" ]]; then rm -f "$DEST_DIR/plugins/t3-hub-companion"; fi'),
    "install.sh must clean symlinked plugins/t3-hub-companion"
  );
  assert.ok(
    src.includes("xattr -d com.apple.quarantine"),
    "install.sh must clear com.apple.quarantine on macOS"
  );
});

function httpRequestRaw(url, { method = "GET", headers = {}, body } = {}) {
  return new Promise((resolve, reject) => {
    const parsed = new URL(url);
    const payload = body === undefined ? null : Buffer.from(JSON.stringify(body), "utf8");
    const reqHeaders = { ...headers };
    if (payload) {
      reqHeaders["Content-Type"] = "application/json";
      reqHeaders["Content-Length"] = String(payload.length);
    }
    const req = http.request(
      { hostname: parsed.hostname, port: Number(parsed.port), path: parsed.pathname + parsed.search, method, headers: reqHeaders },
      (res) => resolve({ req, res })
    );
    req.on("error", reject);
    if (payload) req.write(payload);
    req.end();
  });
}

async function httpJsonRaw(url, opts) {
  const { res } = await httpRequestRaw(url, opts);
  const chunks = [];
  for await (const chunk of res) chunks.push(chunk);
  const text = Buffer.concat(chunks).toString("utf8");
  return { status: res.statusCode, headers: res.headers, body: text ? JSON.parse(text) : null };
}

test("attachExisting bridge with loopbackOrigin syncs OriginPolicy on shared daemon and no-origin bridge preserves it", async (t) => {
  const binaryPath = findRealBinary();
  assert.ok(binaryPath, "t3-hub Rust binary must be built in this worktree");
  const base = makeShortTempDir(t, "t3org1-");
  const hubDir = path.join(base, "hub");
  const runDir = path.join(base, "run");
  fs.mkdirSync(hubDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(runDir, { recursive: true, mode: 0o700 });

  const common = {
    binaryPath,
    hubDir,
    runDir,
    socketPath: path.join(runDir, "hubd.sock"),
    httpSocketPath: path.join(runDir, "http.sock"),
    attachExisting: true,
    builtinPluginsDir: path.join(REPO_ROOT, "plugins"),
  };
  const loopbackOrigin = "http://127.0.0.1:5173";
  const bridge1 = createRustDaemonBridge(common);
  const bridge2 = createRustDaemonBridge({ ...common, loopbackOrigin, desktopOrigin: undefined });
  const bridge3 = createRustDaemonBridge(common);
  t.after(async () => {
    await bridge3.dispose();
    await bridge2.dispose();
    await bridge1.dispose();
  });

  const ready1 = await bridge1.start();
  const ready2 = await bridge2.start();
  assert.equal(ready2.pid, ready1.pid);

  const sse1 = await bridge2.openEvents({ origin: loopbackOrigin });
  try {
    assert.equal(sse1.res.statusCode, 200);
    assert.match(String(sse1.res.headers["content-type"] || ""), /text\/event-stream/i);
  } finally {
    try { sse1.res.destroy(); } catch {}
    try { sse1.req.destroy(); } catch {}
  }

  const ready3 = await bridge3.start();
  assert.equal(ready3.pid, ready1.pid);

  const sse2 = await bridge2.openEvents({ origin: loopbackOrigin });
  try {
    assert.equal(sse2.res.statusCode, 200);
    assert.match(String(sse2.res.headers["content-type"] || ""), /text\/event-stream/i);
  } finally {
    try { sse2.res.destroy(); } catch {}
    try { sse2.req.destroy(); } catch {}
  }
});

test("hub-bridge.cjs POST /reload originOnly before lazy init syncs loopbackOrigin to existing shared daemon", async (t) => {
  const binaryPath = findRealBinary();
  assert.ok(binaryPath, "t3-hub Rust binary must be built in this worktree");
  const base = makeShortTempDir(t, "t3hbs-");
  const pluginDir = path.join(base, "plugin");
  const hubDir = path.join(base, "hub");
  const runDir = path.join(pluginDir, "run");
  fs.mkdirSync(hubDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(runDir, { recursive: true, mode: 0o700 });

  const watchPid = process.pid;
  const daemonRunDir = resolveDaemonRunDir({ runDir, watchPid });
  const bridge1 = createRustDaemonBridge({
    binaryPath,
    hubDir,
    runDir: daemonRunDir,
    socketPath: path.join(daemonRunDir, "hubd.sock"),
    httpSocketPath: path.join(daemonRunDir, "http.sock"),
    attachExisting: true,
    watchPid,
    builtinPluginsDir: path.join(REPO_ROOT, "plugins"),
  });
  t.after(async () => {
    await bridge1.dispose();
  });

  const ready1 = await bridge1.start();
  assert.equal(ready1.ok, true);

  const childEnv = { ...process.env, T3_HUD_DIR: pluginDir, T3_HUB_DIR: hubDir, T3_HUB_RUST_BIN: binaryPath, T3_WATCH_PID: String(watchPid) };
  delete childEnv.T3_ALLOWED_LOOPBACK_ORIGIN;
  delete childEnv.T3_DESKTOP_ORIGIN;
  delete childEnv.T3_HUB_RUST_RUN_DIR;
  const child = spawn(process.execPath, [path.join(REPO_ROOT, "src", "hub-bridge.cjs")], {
    env: childEnv,
    stdio: ["ignore", "pipe", "pipe"],
  });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      try { child.kill("SIGTERM"); } catch {}
      await new Promise((resolve) => {
        const timer = setTimeout(resolve, 2500);
        timer.unref();
        child.once("close", () => { clearTimeout(timer); resolve(); });
      });
    }
  });

  const recordFile = path.join(runDir, `hub-bridge-${watchPid}.json`);
  let rec = null;
  const deadline = Date.now() + 8000;
  while (Date.now() < deadline) {
    try {
      const parsed = JSON.parse(fs.readFileSync(recordFile, "utf8"));
      if (parsed?.url && parsed?.token && parsed?.pid === child.pid) { rec = parsed; break; }
    } catch {}
    await new Promise((r) => setTimeout(r, 40));
  }
  assert.ok(rec, "hub-bridge.cjs must publish its bridge record");

  const loopbackOrigin = "http://127.0.0.1:5179";
  const reloadRes = await httpJsonRaw(`${rec.url}/reload`, {
    method: "POST",
    headers: { "X-T3-Hud-Token": rec.token },
    body: { loopbackOrigin, originOnly: true },
  });
  assert.equal(reloadRes.status, 200);
  assert.equal(reloadRes.body?.ok, true);
  assert.equal(reloadRes.body?.loopbackOrigin, loopbackOrigin);

  const sse = await httpRequestRaw(`${rec.url}/events`, {
    method: "GET",
    headers: { Origin: loopbackOrigin, "X-T3-Hud-Token": rec.token, Accept: "text/event-stream" },
  });
  try {
    assert.equal(sse.res.statusCode, 200);
    assert.match(String(sse.res.headers["content-type"] || ""), /text\/event-stream/i);
  } finally {
    try { sse.res.destroy(); } catch {}
    try { sse.req.destroy(); } catch {}
  }

  const daemonRec = JSON.parse(fs.readFileSync(path.join(daemonRunDir, `hub-bridge-${watchPid}.json`), "utf8"));
  assert.equal(daemonRec.pid, ready1.pid);
  assert.equal(isPidAlive(ready1.pid), true);
});

test("resolveDaemonRunDir accounts for macOS /var and /tmp +8B /private prefix and explicit T3_HUB_RUST_RUN_DIR", () => {
  const watchPid = 12345;
  const tag = `rust-daemon-${watchPid}`;
  const runDirLen = 96 - 1 - tag.length - 1 - "companiond.sock".length;
  const varRunDir = "/var/" + "v".repeat(runDirLen - 5);
  const tmpRunDir = "/tmp/" + "t".repeat(runDirLen - 5);
  assert.equal(Buffer.byteLength(path.join(varRunDir, tag, "companiond.sock"), "utf8"), 96);
  assert.equal(Buffer.byteLength(path.join(tmpRunDir, tag, "companiond.sock"), "utf8"), 96);

  const resolvedVar = resolveDaemonRunDir({ runDir: varRunDir, watchPid, env: {}, platform: "darwin" });
  assert.match(resolvedVar, /^\/tmp\/t3rd-[0-9a-f]{16}$/);
  assert.ok(Buffer.byteLength(path.join("/private" + resolvedVar, "companiond.sock"), "utf8") <= 96);

  const resolvedTmp = resolveDaemonRunDir({ runDir: tmpRunDir, watchPid, env: {}, platform: "darwin" });
  assert.match(resolvedTmp, /^\/tmp\/t3rd-[0-9a-f]{16}$/);
  assert.ok(Buffer.byteLength(path.join("/private" + resolvedTmp, "companiond.sock"), "utf8") <= 96);

  const explicitLen = 98 - 1 - "companiond.sock".length;
  const longExplicit = "/tmp/" + "e".repeat(explicitLen - 5);
  assert.equal(Buffer.byteLength(path.join(longExplicit, "companiond.sock"), "utf8"), 98);
  const resolvedLongExplicit = resolveDaemonRunDir({
    runDir: "/tmp/short",
    watchPid,
    env: { T3_HUB_RUST_RUN_DIR: longExplicit },
    platform: "darwin",
  });
  assert.match(resolvedLongExplicit, /^\/tmp\/t3rd-[0-9a-f]{16}$/);
  assert.ok(Buffer.byteLength(path.join("/private" + resolvedLongExplicit, "companiond.sock"), "utf8") <= 96);

  assert.equal(
    resolveDaemonRunDir({ runDir: "/tmp/short", watchPid, env: { T3_HUB_RUST_RUN_DIR: "/tmp/t3-ok" }, platform: "darwin" }),
    "/tmp/t3-ok"
  );
  assert.equal(
    resolveDaemonRunDir({ runDir: "/tmp/short", watchPid, daemonRunDir: "/tmp/t3-ok", env: {}, platform: "darwin" }),
    "/tmp/t3-ok"
  );
});

test("stub UDS daemon with OriginPolicy verifies attachExisting sync, no-origin preservation, and hub-bridge /reload originOnly", async (t) => {
  const base = makeShortTempDir(t, "t3ostb-");
  const pluginDir = path.join(base, "plugin");
  const hubDir = path.join(base, "hub");
  const runDir = path.join(pluginDir, "run");
  fs.mkdirSync(hubDir, { recursive: true, mode: 0o700 });
  fs.mkdirSync(runDir, { recursive: true, mode: 0o700 });

  const stubBin = path.join(base, "stub-origin-daemon.cjs");
  fs.writeFileSync(
    stubBin,
    `#!${process.execPath}
const fs = require("node:fs");
const http = require("node:http");
const path = require("node:path");
const args = process.argv.slice(2);
const argVal = (flag) => { const idx = args.indexOf(flag); return idx >= 0 ? args[idx + 1] : ""; };
const runDir = argVal("--run-dir");
const watchPid = Number(argVal("--watch-pid") || 0);
const socketPath = argVal("--socket") || path.join(runDir, "hubd.sock");
const httpSocketPath = argVal("--http-socket");
let allowedDesktop = argVal("--desktop-origin") || "t3code://app";
let allowedLoopback = argVal("--loopback-origin") || null;
const token = "stub-origin-token-" + process.pid;
if (fs.existsSync(httpSocketPath)) fs.unlinkSync(httpSocketPath);
const server = http.createServer((req, res) => {
  if (req.headers["x-t3-hud-token"] !== token) {
    res.writeHead(403, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "Forbidden" }));
    return;
  }
  if (req.method === "GET" && req.url === "/events") {
    const origin = req.headers.origin || "";
    const okOrigin = !origin || origin === allowedDesktop || (allowedLoopback && origin === allowedLoopback);
    if (!okOrigin) {
      res.writeHead(403, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: false, error: "Origin forbidden" }));
      return;
    }
    res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" });
    res.write("event: ping\\ndata: {}\\n\\n");
    return;
  }
  let body = "";
  req.on("data", (c) => { body += c; });
  req.on("end", () => {
    const parsed = body ? JSON.parse(body) : {};
    if (req.method === "POST" && req.url === "/reload") {
      if (Object.prototype.hasOwnProperty.call(parsed, "desktopOrigin")) allowedDesktop = parsed.desktopOrigin || null;
      if (Object.prototype.hasOwnProperty.call(parsed, "loopbackOrigin")) allowedLoopback = parsed.loopbackOrigin || null;
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: true, desktopOrigin: allowedDesktop, loopbackOrigin: allowedLoopback }));
      return;
    }
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: true, pid: process.pid, action: parsed.action || null }));
  });
});
function cleanup() {
  try { server.close(); } catch {}
  try { if (fs.existsSync(httpSocketPath)) fs.unlinkSync(httpSocketPath); } catch {}
  process.exit(0);
}
process.on("SIGTERM", cleanup);
process.on("SIGINT", cleanup);
server.listen(httpSocketPath, () => {
  const rec = { url: "", token, pid: process.pid, watchPid, socketPath, httpSocketPath };
  const file = watchPid > 0 ? path.join(runDir, \`hub-bridge-\${watchPid}.json\`) : path.join(runDir, "hub-bridge.json");
  fs.writeFileSync(file, JSON.stringify(rec), { mode: 0o600 });
  console.log(JSON.stringify({ ok: true, pid: process.pid, url: "", token, socketPath, httpSocketPath }));
});
`,
    { mode: 0o700 }
  );

  const watchPid = process.pid;
  const daemonRunDir = resolveDaemonRunDir({ runDir, watchPid });
  const common = {
    binaryPath: stubBin,
    hubDir,
    runDir: daemonRunDir,
    socketPath: path.join(daemonRunDir, "hubd.sock"),
    httpSocketPath: path.join(daemonRunDir, "http.sock"),
    attachExisting: true,
    watchPid,
  };
  const bridge1 = createRustDaemonBridge(common);
  const bridge2 = createRustDaemonBridge({ ...common, loopbackOrigin: "http://127.0.0.1:5173", desktopOrigin: undefined });
  const bridge3 = createRustDaemonBridge(common);
  t.after(async () => {
    await bridge3.dispose();
    await bridge2.dispose();
    await bridge1.dispose();
  });

  const ready1 = await bridge1.start();
  const ready2 = await bridge2.start();
  assert.equal(ready2.pid, ready1.pid);
  const sse1 = await bridge2.openEvents({ origin: "http://127.0.0.1:5173" });
  try { assert.equal(sse1.res.statusCode, 200); } finally { try { sse1.res.destroy(); } catch {} try { sse1.req.destroy(); } catch {} }

  const ready3 = await bridge3.start();
  assert.equal(ready3.pid, ready1.pid);
  const sse2 = await bridge2.openEvents({ origin: "http://127.0.0.1:5173" });
  try { assert.equal(sse2.res.statusCode, 200); } finally { try { sse2.res.destroy(); } catch {} try { sse2.req.destroy(); } catch {} }

  const childEnv = { ...process.env, T3_HUD_DIR: pluginDir, T3_HUB_DIR: hubDir, T3_HUB_RUST_BIN: stubBin, T3_WATCH_PID: String(watchPid) };
  delete childEnv.T3_ALLOWED_LOOPBACK_ORIGIN;
  delete childEnv.T3_DESKTOP_ORIGIN;
  delete childEnv.T3_HUB_RUST_RUN_DIR;
  const child = spawn(process.execPath, [path.join(REPO_ROOT, "src", "hub-bridge.cjs")], { env: childEnv, stdio: ["ignore", "pipe", "pipe"] });
  t.after(async () => {
    if (child.exitCode === null && child.signalCode === null) {
      try { child.kill("SIGTERM"); } catch {}
      await new Promise((resolve) => { const timer = setTimeout(resolve, 2500); timer.unref(); child.once("close", () => { clearTimeout(timer); resolve(); }); });
    }
  });
  const recordFile = path.join(runDir, `hub-bridge-${watchPid}.json`);
  let rec = null;
  const deadline = Date.now() + 8000;
  while (Date.now() < deadline) {
    try {
      const parsed = JSON.parse(fs.readFileSync(recordFile, "utf8"));
      if (parsed?.url && parsed?.token && parsed?.pid === child.pid) { rec = parsed; break; }
    } catch {}
    await new Promise((r) => setTimeout(r, 40));
  }
  assert.ok(rec, "hub-bridge.cjs must publish its bridge record");

  const loopback2 = "http://127.0.0.1:5179";
  const reloadRes = await httpJsonRaw(`${rec.url}/reload`, {
    method: "POST",
    headers: { "X-T3-Hud-Token": rec.token },
    body: { loopbackOrigin: loopback2, originOnly: true },
  });
  assert.equal(reloadRes.status, 200);
  assert.equal(reloadRes.body?.loopbackOrigin, loopback2);

  const sse3 = await httpRequestRaw(`${rec.url}/events`, {
    method: "GET",
    headers: { Origin: loopback2, "X-T3-Hud-Token": rec.token, Accept: "text/event-stream" },
  });
  try {
    assert.equal(sse3.res.statusCode, 200);
    assert.match(String(sse3.res.headers["content-type"] || ""), /text\/event-stream/i);
  } finally {
    try { sse3.res.destroy(); } catch {}
    try { sse3.req.destroy(); } catch {}
  }

  const daemonRec = JSON.parse(fs.readFileSync(path.join(daemonRunDir, `hub-bridge-${watchPid}.json`), "utf8"));
  assert.equal(daemonRec.pid, ready1.pid);
});
