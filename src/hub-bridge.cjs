"use strict";
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");

const {
  acquireExclusiveLock,
  isPidAlive,
  readRegularFileNoFollow,
  unlinkIfRegular,
  writeFileAtomicNoFollow,
} = require("./hud-runtime.cjs");
const { createRustDaemonBridge, resolveRustBinaryPath } = require("./rust-daemon-bridge.cjs");

// GUI launches do not inherit the user's shell PATH. Set this before spawning
// the Rust daemon so every subprocess sees the same executable search.
process.env.PATH = [...new Set([
  path.join(os.homedir(), ".local", "bin"), path.join(os.homedir(), ".t3", "bin"), "/opt/homebrew/bin", "/usr/local/bin",
  ...(process.env.PATH || "").split(path.delimiter), "/usr/bin", "/bin", "/usr/sbin", "/sbin",
].filter(Boolean))].join(path.delimiter);

const watchPid = Number(process.env.T3_WATCH_PID || 0);
const pluginDir = process.env.T3_HUD_DIR || path.join(os.homedir(), ".t3", "hud-plugin");
const runDir = path.join(pluginDir, "run");
const sharedBridgeFile = path.join(runDir, "hub-bridge.json");
const instanceBridgeFile = watchPid > 0 ? path.join(runDir, `hub-bridge-${watchPid}.json`) : sharedBridgeFile;
const token = crypto.randomBytes(32).toString("hex");
const bridgeLockFile = path.join(runDir, "hub-bridge.lock");
const waitWord = new Int32Array(new SharedArrayBuffer(4));
let rustDaemonBridge = null;
let shuttingDown = false;
let watchTimer = null;

function resolveRustDaemonRunDir() {
  if (process.env.T3_HUB_RUST_RUN_DIR && process.env.T3_HUB_RUST_RUN_DIR.trim()) {
    return path.resolve(process.env.T3_HUB_RUST_RUN_DIR.trim());
  }
  const instanceTag = watchPid > 0 ? `rust-daemon-${watchPid}` : `rust-daemon-p${process.pid}`;
  const preferred = path.join(runDir, instanceTag);
  const sockCandidate = path.join(preferred, "hubd.sock");
  if (Buffer.byteLength(sockCandidate, "utf8") <= 100) return preferred;
  const digest = crypto.createHash("sha256").update(`${runDir}\0${instanceTag}`).digest("hex").slice(0, 16);
  return path.join("/tmp", `t3rd-${digest}`);
}

function getRustDaemonBridge() {
  if (rustDaemonBridge) return rustDaemonBridge;
  const binPath = resolveRustBinaryPath({ binaryPath: process.env.T3_HUB_RUST_BIN });
  if (!binPath) return null;
  const daemonRunDir = resolveRustDaemonRunDir();
  const builtinPluginsDir = [path.join(pluginDir, "plugins"), path.resolve(__dirname, "..", "plugins")]
    .find((dir) => { try { return fs.statSync(dir).isDirectory(); } catch { return false; } });
  rustDaemonBridge = createRustDaemonBridge({
    binaryPath: binPath,
    hubDir: process.env.T3_HUB_DIR || path.join(os.homedir(), ".t3", "hub"),
    runDir: daemonRunDir,
    socketPath: path.join(daemonRunDir, "hubd.sock"),
    vaultDir: process.env.T3_MEMORY_VAULT_DIR || process.env.T3_HUB_MEMORY_DIR,
    builtinPluginsDir,
    desktopOrigin: strippedDesktopOrigin() || undefined,
    loopbackOrigin: allowedLoopbackOrigin || undefined,
    embedUrl: process.env.T3_EMBED_URL,
  });
  return rustDaemonBridge;
}

const activeSseProxies = new Set();
function destroyActiveSseProxies() { for (const proxy of [...activeSseProxies]) { try { proxy.destroy(); } catch { /* ignore */ } } activeSseProxies.clear(); }

function disposeRustDaemonBridge() {
  destroyActiveSseProxies();
  const current = rustDaemonBridge; rustDaemonBridge = null;
  if (!current || typeof current.dispose !== "function") return Promise.resolve();
  try { return Promise.resolve(current.dispose()).catch(() => {}); } catch { return Promise.resolve(); }
}

function readJsonNoFollow(filePath) { try { return JSON.parse(readRegularFileNoFollow(filePath)); } catch { return null; } }

function withBridgeLock(action) {
  for (let attempt = 0; attempt < 50; attempt++) {
    const lock = acquireExclusiveLock(bridgeLockFile);
    if (lock.acquired) {
      try { return action(); }
      finally { lock.release(); }
    }
    if (lock.reason === "invalid_lock") break;
    Atomics.wait(waitWord, 0, 0, 10);
  }
  throw new Error("Bridge record lock unavailable");
}

function unlinkIfOwned(filePath) {
  const record = readJsonNoFollow(filePath);
  if (record?.pid === process.pid && record.token === token) unlinkIfRegular(filePath);
}

const EXACT_T3_ORIGINS = new Set(["t3code://app", "t3code-dev://app"]);
const LOOPBACK_ORIGIN_RE = /^https?:\/\/(127\.0\.0\.1|localhost)(:\d+)?$/;

function normalizeDesktopOrigin(value) { return typeof value === "string" && EXACT_T3_ORIGINS.has(value) ? value : null; }

function normalizeLoopbackOrigin(value) {
  if (typeof value !== "string" || !LOOPBACK_ORIGIN_RE.test(value)) return null;
  try {
    const u = new URL(value);
    if (u.username || u.password) return null;
    if ((u.protocol === "http:" || u.protocol === "https:") && (u.hostname === "127.0.0.1" || u.hostname === "localhost")) return u.origin;
  } catch {}
  return null;
}

let desktopOrigin = normalizeDesktopOrigin(process.env.T3_DESKTOP_ORIGIN);
let allowedLoopbackOrigin = normalizeLoopbackOrigin(process.env.T3_ALLOWED_LOOPBACK_ORIGIN);

function strippedDesktopOrigin() {
  if (desktopOrigin) return desktopOrigin;
  if (allowedLoopbackOrigin) return null;
  return "t3code://app";
}

function allowedOrigin(origin) {
  if (!origin || origin === "null") return null;
  if (EXACT_T3_ORIGINS.has(origin)) return origin;
  return allowedLoopbackOrigin && origin === allowedLoopbackOrigin ? origin : null;
}

function extractSafeErrorFields(err) {
  if (!err || typeof err !== "object") return {};
  const out = {};
  if (typeof err.code === "string" && err.code) out.code = err.code;
  if (typeof err.retryable === "boolean") out.retryable = err.retryable;
  if (typeof err.partial === "boolean") out.partial = err.partial;
  if (Array.isArray(err.syncedFiles)) out.syncedFiles = err.syncedFiles.filter((f) => typeof f === "string");
  if (Array.isArray(err.failedFiles)) out.failedFiles = err.failedFiles.filter((f) => typeof f === "string");
  if (Array.isArray(err.failures)) out.failures = err.failures.filter((item) => item && typeof item === "object")
    .map((item) => ({ ...(typeof item.file === "string" ? { file: item.file } : {}), ...(typeof item.code === "string" ? { code: item.code } : {}), ...(typeof item.message === "string" ? { message: item.message } : {}) }));
  return out;
}

function sanitizeRpcPayload(payload) {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) return {};
  const out = { ...payload }; delete out._trustedLocalAdmin; delete out.allowUntrustedLocalInstall; return out;
}

// Authenticated GET /events reverse proxy to the Rust daemon. The bridge token
// authenticates the renderer; openEvents injects the daemon token in-memory.
async function handleEventsProxy(req, res, reqOrigin) {
  const rustBridge = getRustDaemonBridge();
  const unavailable = (error) => { if (!res.headersSent && !res.writableEnded && !res.destroyed) { res.writeHead(503, { "Content-Type": "application/json" }); res.end(JSON.stringify({ ok: false, code: "RUST_DAEMON_UNAVAILABLE", error })); } };
  if (!rustBridge || typeof rustBridge.openEvents !== "function") { unavailable("t3-hub Rust binary not found"); return; }
  let upReq = null, upRes = null, terminated = false;
  const proxy = { destroy() { cleanup(); } };
  function cleanup() {
    terminated = true; activeSseProxies.delete(proxy);
    try { upRes?.destroy(); upReq?.destroy(); upRes?.unpipe?.(res); } catch { /* ignore */ }
    if (!res.writableEnded && !res.destroyed) { try { res.destroy(); } catch { /* ignore */ } }
  }
  activeSseProxies.add(proxy);
  res.on("close", () => { if (!res.writableEnded) cleanup(); else activeSseProxies.delete(proxy); });
  req.on("aborted", cleanup);
  let opened;
  try { opened = await rustBridge.openEvents({ lastEventId: req.headers["last-event-id"], origin: reqOrigin || undefined }); }
  catch { activeSseProxies.delete(proxy); if (!terminated) unavailable("Rust daemon unavailable"); else cleanup(); return; }
  upReq = opened.req; upRes = opened.res;
  if (terminated) { cleanup(); return; }
  const status = upRes.statusCode || 502;
  if (status === 200) {
    res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache", Connection: "keep-alive", "X-Accel-Buffering": "no" });
    if (typeof res.flushHeaders === "function") res.flushHeaders();
  } else res.writeHead(status, { "Content-Type": upRes.headers?.["content-type"] || "application/json" });
  const onUpstreamError = () => { if (!terminated && status !== 200 && !res.headersSent && !res.writableEnded && !res.destroyed) unavailable("Rust daemon unavailable"); cleanup(); };
  upRes.on("end", () => activeSseProxies.delete(proxy));
  upRes.on("aborted", onUpstreamError);
  upRes.on("error", onUpstreamError);
  upRes.on("close", () => { if (!upRes.complete) onUpstreamError(); else activeSseProxies.delete(proxy); });
  upReq.on("error", onUpstreamError);
  upRes.pipe(res);
}

const server = http.createServer((req, res) => {
  const reqOrigin = req.headers.origin || "";
  const cors = reqOrigin ? allowedOrigin(reqOrigin) : strippedDesktopOrigin();
  if (cors) {
    res.setHeader("Access-Control-Allow-Origin", cors);
    res.setHeader("Access-Control-Allow-Methods", "GET, POST, OPTIONS");
    res.setHeader("Access-Control-Allow-Headers", "Content-Type, X-T3-Hud-Token, Last-Event-ID");
    res.setHeader("Access-Control-Allow-Private-Network", "true");
    res.setHeader("Vary", "Origin");
  }
  if (req.method === "OPTIONS") { res.writeHead(204); res.end(); return; }
  if (req.headers["x-t3-hud-token"] !== token) {
    res.writeHead(403, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "Forbidden" }));
    return;
  }
  if (req.method === "GET" && (req.url || "").split("?", 1)[0] === "/events") { void handleEventsProxy(req, res, reqOrigin); return; }
  let body = "";
  req.on("data", (c) => { body += c; if (body.length > 2e6) req.destroy(); });
  req.on("end", async () => {
    try {
      if (req.method === "POST" && req.url === "/reload") {
        const parsed = body.trim() ? JSON.parse(body) : {};
        let originChanged = false;
        if (parsed && typeof parsed === "object") {
          if (Object.prototype.hasOwnProperty.call(parsed, "desktopOrigin")) {
            const nextDesktop = normalizeDesktopOrigin(parsed.desktopOrigin);
            if (nextDesktop !== desktopOrigin) {
              desktopOrigin = nextDesktop;
              originChanged = true;
            }
          }
          if (Object.prototype.hasOwnProperty.call(parsed, "loopbackOrigin")) {
            const nextLoopback = normalizeLoopbackOrigin(parsed.loopbackOrigin);
            if (nextLoopback !== allowedLoopbackOrigin) {
              allowedLoopbackOrigin = nextLoopback;
              originChanged = true;
            }
          }
        }
        if (parsed?.originOnly !== true) {
          await disposeRustDaemonBridge();
        } else if (originChanged && rustDaemonBridge?.isRunning?.()) {
          await rustDaemonBridge.reload({
            desktopOrigin: strippedDesktopOrigin(),
            loopbackOrigin: allowedLoopbackOrigin,
          }).catch(() => {});
        }
        if (originChanged) {
          publishBridgeRecords();
        }
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify({
          ok: true,
          desktopOrigin: strippedDesktopOrigin(),
          loopbackOrigin: allowedLoopbackOrigin,
        }));
        return;
      }
      if (req.method === "POST" && req.url === "/hub-rpc") {
        const { action, payload } = JSON.parse(body || "{}");
        const rustBridge = getRustDaemonBridge();
        if (!rustBridge) {
          res.writeHead(503, { "Content-Type": "application/json" });
          res.end(JSON.stringify({
            ok: false,
            code: "RUST_DAEMON_UNAVAILABLE",
            error: "t3-hub Rust binary not found",
          }));
          return;
        }
        const out = await rustBridge.hubRpc(action, sanitizeRpcPayload(payload));
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify(out?.code === "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN" ? { ...out, outcomeUnknown: true } : out));
        return;
      }
      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ ok: false, error: "Not found" }));
    } catch (err) {
      const extra = extractSafeErrorFields(err);
      res.writeHead(500, { "Content-Type": "application/json" });
      res.end(JSON.stringify({
        ok: false, error: err?.message || String(err), ...extra,
        ...(extra.code === "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN" ? { outcomeUnknown: true } : {}),
      }));
    }
  });
});

function cleanupFiles() {
  try { withBridgeLock(() => { if (instanceBridgeFile !== sharedBridgeFile) unlinkIfOwned(instanceBridgeFile); unlinkIfOwned(sharedBridgeFile); }); } catch {}
}

function shutdown(exitCode = 0) {
  if (shuttingDown) return;
  shuttingDown = true;
  if (watchTimer) { clearInterval(watchTimer); watchTimer = null; }
  disposeRustDaemonBridge();
  cleanupFiles();
  try {
    if (typeof server.closeAllConnections === "function") server.closeAllConnections();
    server.close(() => { process.exitCode = exitCode; });
  } catch { process.exitCode = exitCode; }
}

server.once("close", () => { disposeRustDaemonBridge(); });
process.once("beforeExit", () => { disposeRustDaemonBridge(); cleanupFiles(); });
for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, () => shutdown(0));

function canUpdateSharedBridge() {
  const existing = readJsonNoFollow(sharedBridgeFile);
  if (!existing || !isPidAlive(existing.pid)) return true;
  if (watchPid > 0 && existing.watchPid === watchPid) return true;
  return existing.watchPid > 0 && !isPidAlive(existing.watchPid);
}

function publishBridgeRecords() {
  const addr = server.address();
  if (!addr || typeof addr !== "object") return false;
  const payload = JSON.stringify({
    url: "http://127.0.0.1:" + addr.port,
    token,
    pid: process.pid,
    watchPid,
    desktopOrigin: strippedDesktopOrigin(),
    loopbackOrigin: allowedLoopbackOrigin,
  });
  return withBridgeLock(() => {
    if (instanceBridgeFile !== sharedBridgeFile) writeFileAtomicNoFollow(instanceBridgeFile, payload);
    const canPublishShared = canUpdateSharedBridge();
    if (canPublishShared) writeFileAtomicNoFollow(sharedBridgeFile, payload);
    return canPublishShared || instanceBridgeFile !== sharedBridgeFile;
  });
}

server.listen(0, "127.0.0.1", () => {
  try {
    const published = publishBridgeRecords();
    if (!published) shutdown(1);
  } catch (err) {
    console.error("[t3-hub-bridge] failed to write bridge record:", err?.message || err);
    shutdown(1);
  }
});

if (watchPid > 0) {
  const rawWatchMs = Number(process.env.T3_BRIDGE_WATCH_MS || 0);
  const watchMs = Number.isFinite(rawWatchMs) && rawWatchMs >= 50 && rawWatchMs <= 60000 ? rawWatchMs : 10000;
  watchTimer = setInterval(() => {
    if (!isPidAlive(watchPid)) {
      shutdown(0);
    }
  }, watchMs);
  watchTimer.unref();
}
