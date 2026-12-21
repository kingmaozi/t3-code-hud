"use strict";

const crypto = require("node:crypto");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const http = require("node:http");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");
const { StringDecoder } = require("node:string_decoder");

const DEFAULT_READY_TIMEOUT_MS = 10_000;
const DEFAULT_REQUEST_TIMEOUT_MS = 15_000;
const MAX_RESPONSE_BYTES = 16 * 1024 * 1024;
const MAX_STDERR_CHUNKS = 32;
const SIGKILL_GRACE_MS = 2_500;
const HUB_RPC_LONG_ACTION_TIMEOUT_MS = Object.freeze(Object.assign(Object.create(null), { "hub:update:apply": 180_000, "companion:analyze": 195_000, "companion:advisor:run": 1_950_000, "companion:rewrite": 195_000, "companion:probe": 120_000, "companion:wiki:compile": 75_000, "companion:tab:predict": 55_000 })); // long-RPC floors, issue #44
function parsePositiveMs(v) { if (v == null || typeof v === "boolean" || v === "") return null; const n = Number(v); return Number.isFinite(n) && n > 0 ? n : null; }
function resolveHubRpcTimeoutMs(action, baseTimeoutMs, explicitTimeoutMs) {
  const explicit = parsePositiveMs(explicitTimeoutMs), base = parsePositiveMs(baseTimeoutMs) ?? DEFAULT_REQUEST_TIMEOUT_MS, lift = typeof action === "string" ? HUB_RPC_LONG_ACTION_TIMEOUT_MS[action] : undefined;
  return explicit ?? (lift === undefined ? base : Math.max(base, lift));
}

function isRustDaemonEnabled(env = process.env) {
  return env?.T3_HUB_RUST_DAEMON === "1";
}

function isExecutableFile(candidate) {
  if (typeof candidate !== "string" || !candidate.trim()) return false;
  try { if (!fs.statSync(candidate).isFile()) return false; fs.accessSync(candidate, fs.constants.X_OK); return true; }
  catch { return false; }
}

function resolveRustBinaryPath(options = {}) {
  const homeDir = options.homeDir || process.env.HOME || os.homedir();
  const explicitRaw = options.binaryPath ?? options.binPath ?? "";
  const configured = (typeof explicitRaw === "string" ? explicitRaw.trim() : "") || process.env.T3_HUB_RUST_BIN?.trim() || "";
  const candidates = configured
    ? [path.resolve(configured)]
    : [path.resolve(__dirname, "..", "rust", "target", "release", "t3-hub"), path.join(homeDir, ".t3", "bin", "t3-hub")];
  return candidates.find(isExecutableFile) || null;
}

function buildDaemonArgs(options) {
  const args = ["daemon", "--ready-json"];
  const pushStr = (flag, val) => { if (typeof val === "string" && val.trim()) args.push(flag, val.trim()); };
  pushStr("--hub-dir", options.hubDir);
  pushStr("--run-dir", options.runDir);
  pushStr("--vault", options.vaultDir);
  pushStr("--builtin-plugins", options.builtinPluginsDir);
  pushStr("--socket", options.socketPath);
  pushStr("--http-socket", options.httpSocketPath);
  if (Number.isInteger(options.httpPort) && options.httpPort >= 0 && options.httpPort <= 65535) args.push("--http-port", String(options.httpPort));
  if (Number.isInteger(options.watchPid) && options.watchPid > 0) args.push("--watch-pid", String(options.watchPid));
  pushStr("--desktop-origin", options.desktopOrigin);
  pushStr("--loopback-origin", options.loopbackOrigin);
  pushStr("--embed-url", options.embedUrl);
  return args;
}

function augmentGuiPath(currentPath = process.env?.PATH || "") {
  const home = os.homedir();
  const extra = [path.join(home, ".local", "bin"), path.join(home, ".t3", "bin"), "/opt/homebrew/bin", "/usr/local/bin"];
  for (const rel of [[".volta", "bin"], [".asdf", "shims"], [".local", "share", "mise", "shims"], ["Library", "pnpm"], [".npm-global", "bin"], [".bun", "bin"], [".cargo", "bin"]]) {
    const dir = path.join(home, ...rel);
    try { if (fs.existsSync(dir)) extra.push(dir); } catch {}
  }
  try {
    const nvmRoot = path.join(home, ".nvm", "versions", "node");
    if (fs.existsSync(nvmRoot)) {
      const ver = fs.readdirSync(nvmRoot).slice(0, 32)
        .sort((a, b) => b.localeCompare(a, undefined, { numeric: true, sensitivity: "base" }))
        .find((v) => { try { return fs.existsSync(path.join(nvmRoot, v, "bin")); } catch { return false; } });
      if (ver) extra.push(path.join(nvmRoot, ver, "bin"));
    }
  } catch {}
  return [...new Set([...extra, ...String(currentPath || "").split(path.delimiter), "/usr/bin", "/bin", "/usr/sbin", "/sbin"].filter(Boolean))].join(path.delimiter);
}

function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try { process.kill(pid, 0); return true; } catch (err) { return err?.code === "EPERM"; }
}
function readJsonFileNoFollow(filePath) {
  try { return JSON.parse(require("./hud-runtime.cjs").readRegularFileNoFollow(filePath, { maxBytes: 256 * 1024 })); } catch { return null; }
}
function effectiveSocketByteLen(sockPath, platform = process.platform) {
  const raw = path.resolve(sockPath), rawLen = Buffer.byteLength(raw, "utf8");
  let cur = raw, canon = raw;
  const tail = [];
  for (;;) {
    try { canon = tail.length ? path.join(fs.realpathSync(cur), ...tail.reverse()) : fs.realpathSync(cur); break; } catch {}
    const parent = path.dirname(cur);
    if (parent === cur) break;
    tail.push(path.basename(cur)); cur = parent;
  }
  const adj = (p, n) => (platform === "darwin" && /^\/(tmp|var)\//.test(p) ? n + 8 : n);
  return Math.max(adj(raw, rawLen), adj(canon, Buffer.byteLength(canon, "utf8")));
}
function resolveDaemonRunDir({ runDir, watchPid = 0, daemonRunDir = "", env = process.env, pid = process.pid, platform = process.platform } = {}) {
  const explicit = (typeof daemonRunDir === "string" && daemonRunDir.trim()) || (env?.T3_HUB_RUST_RUN_DIR || "").trim();
  const base = explicit ? "" : path.resolve(runDir || path.join(os.homedir(), ".t3", "hud-plugin", "run"));
  const wPid = Number(watchPid || 0), tag = wPid > 0 ? `rust-daemon-${wPid}` : `rust-daemon-p${pid}`;
  const candidate = explicit ? path.resolve(explicit) : path.join(base, tag);
  if (effectiveSocketByteLen(path.join(candidate, "companiond.sock"), platform) <= 96) return candidate;
  const key = explicit ? `explicit\0${candidate}` : `${base}\0${tag}`;
  return path.join("/tmp", `t3rd-${crypto.createHash("sha256").update(key).digest("hex").slice(0, 16)}`);
}
const ATTACHED_DISCONNECT_CODES = new Set(["ECONNREFUSED", "ENOENT", "EPIPE", "ECONNRESET"]);
const isAttachedDisconnectError = (err) => Boolean(err && typeof err === "object" && ATTACHED_DISCONNECT_CODES.has(err.code));

function buildHttpEndpoint(url, socketPath, pathName) {
  const udsPath = typeof socketPath === "string" ? socketPath.trim() : "";
  if (udsPath) return { socketPath: udsPath, path: pathName };
  const parsed = new URL(pathName, url);
  return { hostname: parsed.hostname, port: Number(parsed.port), path: pathName };
}

function httpJsonRequest({ url, socketPath, method, pathName, headers, body, timeoutMs }) {
  return new Promise((resolve, reject) => {
    const payloadBuf = body === undefined ? Buffer.alloc(0) : Buffer.from(JSON.stringify(body), "utf8");
    const reqHeaders = { ...headers };
    if (method === "POST") { reqHeaders["Content-Type"] = "application/json"; reqHeaders["Content-Length"] = String(payloadBuf.length); }
    const reqOptions = { ...buildHttpEndpoint(url, socketPath, pathName), method, headers: reqHeaders, timeout: timeoutMs };
    let settled = false;
    const finish = (fn, arg) => { if (!settled) { settled = true; fn(arg); } };
    const req = http.request(reqOptions, (res) => {
      const chunks = [];
      let total = 0;
      res.on("data", (chunk) => {
        total += chunk.length;
        if (total > MAX_RESPONSE_BYTES) { req.destroy(); finish(reject, new Error("rust daemon HTTP response exceeded 16MB limit")); return; }
        chunks.push(chunk);
      });
      res.on("end", () => {
        const text = Buffer.concat(chunks).toString("utf8");
        let parsedBody = null;
        try { parsedBody = text ? JSON.parse(text) : null; } catch { parsedBody = text; }
        if (res.statusCode >= 200 && res.statusCode < 300) { finish(resolve, parsedBody); return; }
        const err = new Error(String((parsedBody && typeof parsedBody === "object" && parsedBody.error) || `HTTP ${res.statusCode}`));
        err.status = res.statusCode; err.body = parsedBody; err.headers = res.headers;
        finish(reject, err);
      });
      res.on("error", (err) => finish(reject, err));
    });
    req.on("timeout", () => req.destroy(new Error(`rust daemon HTTP request timed out after ${timeoutMs}ms`)));
    req.on("error", (err) => finish(reject, err));
    if (payloadBuf.length > 0) req.write(payloadBuf);
    req.end();
  });
}

function createRustDaemonBridge(options = {}) {
  const binPath = resolveRustBinaryPath(options);
  const posNum = (v, fb) => parsePositiveMs(v) ?? fb;
  const readyTimeoutMs = posNum(options.readyTimeoutMs, DEFAULT_READY_TIMEOUT_MS), explicitRequestTimeoutMs = parsePositiveMs(options.requestTimeoutMs), requestTimeoutMs = explicitRequestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
  const rpcTimeoutMs = (action, opts) => resolveHubRpcTimeoutMs(action, requestTimeoutMs, posNum(opts.timeoutMs, explicitRequestTimeoutMs));
  const extraEnv = options.env && typeof options.env === "object" ? options.env : null;
  let desiredDesktopOrigin = options.desktopOrigin, desiredLoopbackOrigin = options.loopbackOrigin;
  let hasOriginConfig = options.desktopOrigin !== undefined || options.loopbackOrigin !== undefined;
  const attachExisting = options.attachExisting === true;
  const runDir = typeof options.runDir === "string" && options.runDir.trim() ? options.runDir.trim() : "";
  const watchPid = Number.isInteger(options.watchPid) && options.watchPid > 0 ? options.watchPid : 0;

  let activeState = null, retirePromise = Promise.resolve(), startPromise = null, disposePromise = null;
  let procGen = 0, nextUdsId = 1, disposed = false;

  const formatStderr = (state) => (Array.isArray(state.stderrTail) ? state.stderrTail.join("").trim().slice(-500) : "");
  const trackRetirement = (promise) => {
    const settled = Promise.resolve(promise).catch(() => {});
    retirePromise = retirePromise.then(() => settled, () => settled);
    return settled;
  };

  function retireState(state, reason) {
    if (!state) return retirePromise;
    if (state.retired) return state.exitPromise || retirePromise;
    state.retired = true;
    if (activeState === state) activeState = null;
    if (state.readyTimer) { clearTimeout(state.readyTimer); state.readyTimer = null; }
    if (state.rejectReady) {
      const detail = formatStderr(state), reject = state.rejectReady;
      state.rejectReady = null; state.resolveReady = null;
      reject(new Error(detail ? `${reason}: ${detail}` : reason));
    }
    if (state.attached || !state.child) return state.exitPromise || retirePromise;
    const { child } = state;
    if (child.exitCode !== null || child.signalCode !== null) return trackRetirement(state.exitPromise);
    try { child.kill("SIGTERM"); } catch {}
    const killer = setTimeout(() => { if (child.exitCode === null && child.signalCode === null) { try { child.kill("SIGKILL"); } catch {} } }, SIGKILL_GRACE_MS);
    killer.unref();
    child.once("close", () => clearTimeout(killer));
    return trackRetirement(state.exitPromise);
  }

  const onProcessExit = () => { if (activeState) retireState(activeState, "parent process exiting"); };
  process.once("exit", onProcessExit);
  const isAlive = (state) => {
    if (!state || state.retired) return false;
    if (state.attached) return isPidAlive(state.readyInfo?.pid);
    return Boolean(state.child && state.child.exitCode === null && state.child.signalCode === null && !state.child.killed);
  };

  async function syncOriginOnReady(ready) {
    if (!hasOriginConfig) return;
    const res = await httpJsonRequest({ url: ready.url, socketPath: ready.httpSocketPath || "", method: "POST", pathName: "/reload", headers: { "X-T3-Hud-Token": ready.token }, body: { desktopOrigin: desiredDesktopOrigin ?? null, loopbackOrigin: desiredLoopbackOrigin ?? null }, timeoutMs: 1500 });
    if (!res || typeof res !== "object" || res.ok === false) throw new Error("rust daemon origin sync failed");
  }
  async function tryAttachExisting() {
    if (!attachExisting || !runDir || disposed) return null;
    const files = watchPid > 0 ? [path.join(runDir, `hub-bridge-${watchPid}.json`), path.join(runDir, "hub-bridge.json")] : [path.join(runDir, "hub-bridge.json")];
    for (const filePath of files) {
      const rec = readJsonFileNoFollow(filePath);
      if (!rec || typeof rec !== "object" || !isPidAlive(rec.pid)) continue;
      if (typeof rec.token !== "string" || !rec.token || typeof rec.socketPath !== "string" || !rec.socketPath) continue;
      const recHttpSock = typeof rec.httpSocketPath === "string" ? rec.httpSocketPath.trim() : "";
      const recUrl = typeof rec.url === "string" ? rec.url.trim() : "";
      const probeSocketPath = recHttpSock && fs.existsSync(recHttpSock) ? recHttpSock : "";
      if (!probeSocketPath && !recUrl) continue;
      const candidateReady = { ok: true, pid: rec.pid, url: recUrl, httpSocketPath: probeSocketPath, token: rec.token, socketPath: rec.socketPath };
      try {
        const res = await httpJsonRequest({ url: recUrl, socketPath: probeSocketPath, method: "POST", pathName: "/hub-rpc", headers: { "X-T3-Hud-Token": rec.token }, body: { action: "daemon:status", payload: {} }, timeoutMs: 1500 });
        if (!res || typeof res !== "object" || res.ok === false) continue;
        await syncOriginOnReady(candidateReady);
      } catch { continue; }
      if (disposed) throw new Error("rust daemon bridge has been disposed");
      const gen = ++procGen;
      const readyInfo = { ...candidateReady, gen };
      activeState = { gen, child: null, attached: true, retired: false, readyInfo, readyPromise: Promise.resolve(readyInfo), exitPromise: Promise.resolve() };
      return readyInfo;
    }
    return null;
  }

  function spawnDaemon() {
    if (disposed) throw new Error("rust daemon bridge has been disposed");
    if (!binPath) throw new Error("t3-hub Rust binary not found");
    const spawnOpts = { stdio: ["ignore", "pipe", "pipe"], env: extraEnv ? { ...process.env, ...extraEnv } : { ...process.env } };
    if (runDir) { fs.mkdirSync(runDir, { recursive: true, mode: 0o700 }); spawnOpts.cwd = runDir; }
    const child = spawn(binPath, buildDaemonArgs({ ...options, desktopOrigin: desiredDesktopOrigin, loopbackOrigin: desiredLoopbackOrigin }), spawnOpts);
    let resolveExit;
    const exitPromise = new Promise((resolve) => { resolveExit = resolve; });
    const state = { gen: ++procGen, child, attached: false, retired: false, readyInfo: null, readyPromise: null, resolveReady: null, rejectReady: null, readyTimer: null, decoder: new StringDecoder("utf8"), stdoutBuf: "", stderrTail: [], exitPromise };
    state.readyPromise = new Promise((resolve, reject) => { state.resolveReady = resolve; state.rejectReady = reject; });
    state.readyPromise.catch(() => {});
    state.readyTimer = setTimeout(() => { if (!state.retired && !state.readyInfo) retireState(state, `rust daemon failed to become ready within ${readyTimeoutMs}ms`); }, readyTimeoutMs);
    state.readyTimer.unref();
    child.stdout.on("data", (chunk) => {
      if (state.retired || state.readyInfo) return;
      state.stdoutBuf += state.decoder.write(chunk);
      const nl = state.stdoutBuf.indexOf("\n");
      if (nl < 0) { if (Buffer.byteLength(state.stdoutBuf, "utf8") > 64 * 1024) retireState(state, "rust daemon ready line exceeded 64KB"); return; }
      const line = state.stdoutBuf.slice(0, nl).trim();
      state.stdoutBuf = "";
      let parsed;
      try { parsed = JSON.parse(line); } catch (err) { retireState(state, `rust daemon emitted invalid ready JSON: ${err.message}`); return; }
      const hasUrl = typeof parsed?.url === "string" && parsed.url.length > 0;
      const hasHttpSock = typeof parsed?.httpSocketPath === "string" && parsed.httpSocketPath.length > 0;
      if (!parsed || parsed.ok !== true || typeof parsed.token !== "string" || typeof parsed.socketPath !== "string" || (!hasUrl && !hasHttpSock)) {
        retireState(state, `rust daemon emitted incomplete ready payload: ${line}`); return;
      }
      if (state.readyTimer) { clearTimeout(state.readyTimer); state.readyTimer = null; }
      state.readyInfo = { ok: true, pid: parsed.pid, url: hasUrl ? parsed.url : "", httpSocketPath: hasHttpSock ? parsed.httpSocketPath : "", token: parsed.token, socketPath: parsed.socketPath, gen: state.gen };
      const resolve = state.resolveReady; state.resolveReady = null; state.rejectReady = null; if (resolve) resolve(state.readyInfo);
    });
    child.stderr.on("data", (chunk) => { state.stderrTail.push(chunk.toString("utf8")); if (state.stderrTail.length > MAX_STDERR_CHUNKS) state.stderrTail.shift(); });
    child.once("error", (err) => { retireState(state, `rust daemon spawn error: ${err.message}`); resolveExit(); });
    child.once("close", (code, signal) => { if (!state.retired) retireState(state, `rust daemon exited unexpectedly (code=${code ?? "null"}, signal=${signal ?? "null"})`); resolveExit(); });
    activeState = state;
    return state;
  }

  async function ensureStarted() {
    if (disposed) throw new Error("rust daemon bridge has been disposed");
    if (isAlive(activeState)) return activeState.readyInfo || activeState.readyPromise;
    if (startPromise) return startPromise;
    startPromise = (async () => {
      if (activeState && !isAlive(activeState)) retireState(activeState, "rust daemon not running");
      await retirePromise;
      if (disposed) throw new Error("rust daemon bridge has been disposed");
      if (isAlive(activeState)) return activeState.readyInfo || activeState.readyPromise;
      const attached = attachExisting ? await tryAttachExisting() : null;
      if (attached) return attached;
      try { return await spawnDaemon().readyPromise; } catch (err) {
        if (attachExisting && !disposed) {
          await new Promise((resolve) => setTimeout(resolve, 180));
          const retryAttached = !disposed ? await tryAttachExisting() : null;
          if (retryAttached) return retryAttached;
        }
        throw err;
      }
    })();
    try { return await startPromise; } finally { startPromise = null; }
  }

  const retire = (reason = "rust daemon retiring") => (activeState ? retireState(activeState, reason) : retirePromise);

  async function withAttachedRetry(fn) {
    const ready = await ensureStarted(), stateRef = activeState, wasAttached = Boolean(stateRef?.attached);
    try { return await fn(ready); } catch (err) {
      if (!wasAttached || disposed || !isAttachedDisconnectError(err)) throw err;
      if (stateRef && !stateRef.retired) retireState(stateRef, "attached rust daemon disconnected");
      return await fn(await ensureStarted());
    }
  }
  async function hubRpc(action, payload = {}, opts = {}) {
    return withAttachedRetry((ready) => {
      const headers = {};
      if (opts.token !== null) headers["X-T3-Hud-Token"] = typeof opts.token === "string" ? opts.token : ready.token;
      if (typeof opts.origin === "string" && opts.origin) headers.Origin = opts.origin;
      return httpJsonRequest({ url: ready.url, socketPath: ready.httpSocketPath || "", method: "POST", pathName: "/hub-rpc", headers, body: { action, payload: payload ?? {} }, timeoutMs: rpcTimeoutMs(action, opts) });
    });
  }
  async function reload(opts = {}, reqOpts = {}) {
    return withAttachedRetry((ready) => {
      const headers = { "X-T3-Hud-Token": ready.token };
      if (typeof reqOpts.origin === "string" && reqOpts.origin) headers.Origin = reqOpts.origin;
      return httpJsonRequest({ url: ready.url, socketPath: ready.httpSocketPath || "", method: "POST", pathName: "/reload", headers, body: opts ?? {}, timeoutMs: posNum(reqOpts.timeoutMs, requestTimeoutMs) });
    });
  }
  async function syncOrigins({ desktopOrigin, loopbackOrigin } = {}) {
    desiredDesktopOrigin = desktopOrigin ?? null; desiredLoopbackOrigin = loopbackOrigin ?? null; hasOriginConfig = true;
    if (isAlive(activeState)) return reload({ desktopOrigin: desiredDesktopOrigin, loopbackOrigin: desiredLoopbackOrigin });
    return attachExisting && runDir && !disposed ? tryAttachExisting() : null;
  }
  // Internal SSE open: daemon token injected in-memory only; connect timer cleared on response.
  function openEventsOnce(ready, opts = {}) {
    const headers = { Accept: "text/event-stream", "X-T3-Hud-Token": ready.token };
    const rawLastId = typeof opts.lastEventId === "string" ? opts.lastEventId.replace(/[\r\n\x00-\x1f\x7f]/g, "").trim().slice(0, 64) : "";
    if (rawLastId) headers["Last-Event-ID"] = rawLastId;
    if (typeof opts.origin === "string" && opts.origin) headers.Origin = opts.origin;
    const connectTimeoutMs = posNum(opts.timeoutMs, requestTimeoutMs);
    const reqOptions = { ...buildHttpEndpoint(ready.url, ready.httpSocketPath, "/events"), method: "GET", headers };
    return new Promise((resolve, reject) => {
      let settled = false;
      const finish = (fn, arg) => { if (!settled) { settled = true; fn(arg); } };
      const req = http.request(reqOptions);
      const timer = setTimeout(() => req.destroy(new Error(`rust daemon SSE connect timed out after ${connectTimeoutMs}ms`)), connectTimeoutMs);
      timer.unref();
      req.on("response", (res) => { clearTimeout(timer); finish(resolve, { req, res }); });
      req.on("error", (err) => { clearTimeout(timer); finish(reject, err); });
      req.end();
    });
  }
  const openEvents = (opts = {}) => withAttachedRetry((ready) => openEventsOnce(ready, opts));

  async function udsCall(action, payload = {}, opts = {}) {
    const ready = await ensureStarted();
    const timeoutMs = rpcTimeoutMs(action, opts);
    const id = nextUdsId++;
    return new Promise((resolve, reject) => {
      let settled = false, buf = "";
      const socket = net.createConnection(ready.socketPath);
      const decoder = new StringDecoder("utf8");
      const finish = (fn, arg) => { if (!settled) { settled = true; clearTimeout(timer); try { socket.destroy(); } catch {} fn(arg); } };
      const timer = setTimeout(() => finish(reject, new Error(`rust daemon UDS call timed out after ${timeoutMs}ms`)), timeoutMs);
      timer.unref();
      socket.once("connect", () => socket.write(JSON.stringify({ id, action, payload: payload ?? {} }) + "\n", "utf8"));
      socket.on("data", (chunk) => {
        buf += decoder.write(chunk);
        if (Buffer.byteLength(buf, "utf8") > MAX_RESPONSE_BYTES) { finish(reject, new Error("rust daemon UDS response exceeded 16MB limit")); return; }
        const nl = buf.indexOf("\n");
        if (nl < 0) return;
        let parsed;
        try { parsed = JSON.parse(buf.slice(0, nl).trim()); } catch (err) { finish(reject, new Error(`invalid UDS JSON response: ${err.message}`)); return; }
        finish(resolve, Object.prototype.hasOwnProperty.call(parsed, "result") ? parsed.result : parsed);
      });
      socket.once("error", (err) => finish(reject, err));
      socket.once("end", () => { if (!settled) finish(reject, new Error("rust daemon closed UDS socket before responding")); });
    });
  }

  function dispose() {
    if (disposePromise) return disposePromise;
    disposed = true;
    process.off("exit", onProcessExit);
    const pending = activeState ? retireState(activeState, "rust daemon bridge disposed") : retirePromise;
    disposePromise = Promise.resolve(pending).then(() => undefined, () => undefined);
    return disposePromise;
  }

  return { binaryPath: binPath, start: ensureStarted, retire, getReadyInfo: () => (isAlive(activeState) ? activeState.readyInfo : null), isRunning: () => isAlive(activeState), hubRpc, udsCall, reload, syncOrigins, openEvents, dispose };
}

function sanitizeHostPayload(payload) {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) return {};
  const out = { ...payload }; delete out._trustedLocalAdmin; delete out.allowUntrustedLocalInstall; return out;
}

const invalidRoute = { threadId: "__ROUTE_invalid__" };
const validId = s => typeof s === "string" && !!s && s === s.trim() && s !== "." && s !== ".." && !/[\x00-\x1f\x7f\ufffd]/.test(s);
const sameEnv = (a, b) => a === b || (/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(a) && a.toLowerCase() === b?.toLowerCase());

function readLocalEnvironmentId() {
  try {
    let dir = path.resolve(process.env.T3CODE_HOME || path.join(os.homedir(), ".t3", "userdata"));
    if (process.platform === "darwin") dir = dir.replace(/^\/(tmp|var)(?=\/|$)/, "/private/$1");
    if (fs.realpathSync(dir) !== dir) return "";
    const id = require("./hud-runtime.cjs").readRegularFileNoFollow(path.join(dir, "environment-id"), { maxBytes: 128 }).trim();
    return validId(id) ? id : "";
  } catch { return ""; }
}

function parseThreadRoute(raw) {
  if (!validId(raw)) return invalidRoute;
  // Raw delegated IDs contain literal %3A. Decode only URL segments, exactly once.
  if (raw.startsWith("thread:") || raw.startsWith("__ROUTE_") || raw === "__NEW__") return { threadId: raw };
  const url = /^[a-z][\w+.-]*:\/\/[^/]+/i;
  const hash = url.test(raw) ? raw.indexOf("#/") : -1;
  const route = (hash >= 0 ? raw.slice(hash + 1) : raw.replace(url, "").replace(/^#/, "")).split(/[?#]/, 1)[0];
  const segs = route.replace(/^\/|\/$/g, "").split("/");
  let parts;
  try { parts = segs.map(decodeURIComponent); } catch { return invalidRoute; }
  if (!parts.every(validId)) return invalidRoute;
  const scoped = /^_t3_env_$/i.test(segs[0]);
  if (scoped) parts.shift();
  const [first, second, third] = parts;
  const draft = s => /^(new|draft)$/i.test(s);
  const project = /^(projects?|workspaces?)$/i.test(first);
  const reserved = /^(settings|usage|pair|preferences|login|auth|onboarding)$/i;
  if (project && draft(third) && parts.length <= 4) return { threadId: "__NEW__" };
  if (!scoped && draft(first) && parts.length <= 2) return { threadId: "__NEW__" };
  let environmentId, threadId;
  if (!scoped && /^t3$/i.test(segs[0]) && /^threads?$/i.test(second) && parts.length === 3) threadId = third;
  else if (!scoped && /^(threads?|_chat)$/i.test(segs[0]) && parts.length === 2) threadId = second;
  else if (!scoped && (project || /^(threads?|_chat|t3|_t3_env_|new|draft)$/i.test(first))) return invalidRoute;
  else if (!scoped && reserved.test(first)) return { threadId: "__ROUTE_" + first.toLowerCase() + "__" };
  else if (!scoped && parts.length === 1) threadId = first;
  else if (parts.length === 2 || (parts.length === 3 && draft(second))) [environmentId, threadId] = parts;
  else return invalidRoute;
  if (draft(threadId)) threadId = "__NEW__";
  if (reserved.test(threadId)) threadId = "__ROUTE_" + threadId.toLowerCase() + "__";
  return { environmentId, threadId };
}

function threadScope(hint, allowId = false) {
  if (!hint || typeof hint !== "object") return parseThreadRoute(hint);
  let { threadId, environmentId } = hint;
  if (environmentId === "") environmentId = undefined;
  if (allowId && threadId === undefined) threadId = hint.id;
  if (environmentId !== undefined && !validId(environmentId)) return invalidRoute;
  if (threadId !== undefined && (!validId(threadId) || threadId.startsWith("/"))) return invalidRoute;
  for (const key of ["routeHint", "route", "pathname", "threadHint"]) {
    if (hint[key] === undefined) continue;
    const ref = parseThreadRoute(hint[key]);
    if (threadId && ref.threadId !== threadId) return invalidRoute;
    if (environmentId && ref.environmentId && !sameEnv(environmentId, ref.environmentId)) return invalidRoute;
    threadId = ref.threadId;
    environmentId ||= ref.environmentId;
  }
  return { threadId, environmentId };
}

function extractHintThreadId(hint) {
  return threadScope(hint, true).threadId ?? null;
}

function localScopeError({ threadId, environmentId }, local, requireThread = false) {
  if (requireThread && !threadId) return { ok: false, nonThreadRoute: invalidRoute.threadId };
  if (threadId?.startsWith("__ROUTE_") || threadId?.startsWith("/")) return { ok: false, nonThreadRoute: threadId };
  if (requireThread && threadId === "__NEW__") return { ok: false, nonThreadRoute: "new" };
  if (environmentId && !sameEnv(environmentId, local)) {
    return { ok: false, remoteOnly: true, isRemote: true, environmentId, error: "Remote workspace" };
  }
  return null;
}

const finiteNum = (v, fb = 0) => (typeof v === "number" && Number.isFinite(v) ? v : fb);
const round1 = (v) => (typeof v === "number" && Number.isFinite(v) ? Math.round(v * 10) / 10 : null);

function normalizeThreadStats(raw) {
  if (!raw || typeof raw !== "object" || raw.ok !== true) return raw;
  const missingTurn = raw.runningWithoutActiveTurn === true;
  const live = value => missingTurn ? null : value ?? null;
  // Legacy snapshots omit identities. The sampler distinguishes omission from an explicit empty list.
  const activeIds = missingTurn ? [] : Array.isArray(raw.activeTurnIds) ? raw.activeTurnIds : raw.activeTurnId ? [raw.activeTurnId] : null;
  const identity = activeIds ? { activeTurnIds: activeIds, activeTurnId: activeIds[0] ?? null, runningWithoutActiveTurn: missingTurn } : {};
  if (missingTurn) Object.assign(identity, { turnCacheRate: null, lastCallCacheRate: null, lastDecodeTps: null, currentTurnEstimateTps: null });
  const subagents = Array.isArray(raw.subagents) ? raw.subagents : [];
  const taskRuntime = raw.taskRuntime ?? projectionTaskRuntime(raw, []);
  const descendants = Array.isArray(raw.descendantChildThreadIds) ? raw.descendantChildThreadIds : subagents.map(s => s?.childThreadId);
  const descendantChildThreadIds = [...new Set(descendants.filter(id => validId(id) && id !== raw.threadId))];
  const contextCleared = (raw.tokens?.contextCleared ?? raw.contextCleared) === true;
  const contextUpdatedMs = finiteNum(raw.tokens?.contextUpdatedMs ?? raw.contextUpdatedMs, null);
  const isRemote = raw.isRemote ?? (raw.source === "remote-projection");
  if (raw.tokens && typeof raw.tokens === "object" && raw.cost && typeof raw.cost === "object") {
    const ctx = { ...raw.context, used: raw.tokens.contextUsed ?? (contextCleared ? null : raw.context?.used ?? null),
      max: raw.tokens.contextMax ?? raw.context?.max ?? null, maxSource: raw.tokens.contextMaxSource ?? raw.context?.maxSource ?? null };
    return {
      ...raw, ...identity,
      ...(missingTurn ? {
        cache: { ...raw.cache, turnRate: null, lastTurnRate: null, lastCallRate: null },
        speed: { ...raw.speed, lastDecodeTps: null, currentTurnEstimateTps: null, durationSec: null },
      } : {}),
      context: ctx, taskRuntime, subagents, descendantChildThreadIds, isRemote,
      tokens: { cacheRead: raw.cache?.cachedTokens ?? 0, cacheWrite: raw.cache?.cacheWriteTokens ?? 0, ...raw.tokens, contextCleared, contextUpdatedMs },
      cost: { mainUsd: raw.cost.mainUsd ?? raw.cost.sessionUsd ?? 0, ...raw.cost },
    };
  }
  const mIn = finiteNum(raw.input), mOut = finiteNum(raw.output), mCached = finiteNum(raw.cached);
  const mCw = finiteNum(raw.cacheWrite), mUnc = finiteNum(raw.uncached), mReas = finiteNum(raw.reasoning);
  const sIn = finiteNum(raw.subagentInput), sCached = finiteNum(raw.subagentCached);
  const sOut = finiteNum(raw.subagentOutput), sReas = finiteNum(raw.subagentReasoning);
  const mainTotal = mIn + mOut, subagentTokens = sIn + sOut;
  const total = finiteNum(raw.combinedTokens) || (mainTotal + subagentTokens);
  const combinedInput = mIn + sIn, combinedCached = mCached + sCached;
  const mainSessionRate = mIn > 0 ? mCached / mIn : null;
  const sessionRate = raw.sessionCacheRate ?? (combinedInput > 0 ? combinedCached / combinedInput : null);
  const mainUsd = finiteNum(raw.usd), subUsd = finiteNum(raw.subagentUsd);
  const withSubagentsUsd = typeof raw.combinedUsd === "number" && Number.isFinite(raw.combinedUsd) ? raw.combinedUsd : mainUsd + subUsd;
  const savedUsd = typeof raw.combinedSavedUsd === "number" && Number.isFinite(raw.combinedSavedUsd) ? raw.combinedSavedUsd : finiteNum(raw.savedUsd) + finiteNum(raw.subagentSavedUsd);
  const ctxUsed = raw.contextUsed ?? null, ctxMax = raw.contextMax ?? null, ctxSrc = raw.contextMaxSource ?? null;
  return {
    ...raw, ...identity,
    title: raw.title || "Untitled",
    projectTitle: raw.projectTitle || (raw.repoPath ? path.basename(raw.repoPath) : ""),
    telemetrySource: raw.telemetrySource || raw.source || "empty",
    isRunning: Boolean(raw.isRunning), turnCount: finiteNum(raw.turnCount), stepCount: finiteNum(raw.stepCount), taskRuntime,
    context: { used: ctxUsed, max: ctxMax, maxSource: ctxSrc },
    subagents, descendantChildThreadIds, isRemote,
    tokens: {
      input: combinedInput, uncached: mUnc + Math.max(0, sIn - sCached), output: mOut + sOut,
      reasoning: mReas + sReas, cacheRead: combinedCached, cacheWrite: mCw,
      mainTotal, subagentTokens, total, contextUsed: ctxUsed, contextCleared, contextUpdatedMs, contextMax: ctxMax, contextMaxSource: ctxSrc,
    },
    cache: {
      cachedTokens: combinedCached, mainCachedTokens: mCached, withSubagentsCachedTokens: combinedCached,
      cacheWriteTokens: mCw, displayRate: live(raw.turnCacheRate) ?? sessionRate ?? null,
      turnRate: live(raw.turnCacheRate), lastTurnRate: live(raw.turnCacheRate), prevTurnRate: raw.prevTurnRate ?? null,
      lastCallRate: live(raw.lastCallCacheRate), sessionRate, mainSessionRate,
      withSubagentsSessionRate: sessionRate, savedUsd,
    },
    speed: {
      tokPerSec: round1(raw.tokPerSec), byModel: raw.byModelSpeed && typeof raw.byModelSpeed === "object" ? raw.byModelSpeed : {},
      lastDecodeTps: round1(live(raw.lastDecodeTps)), prevDecodeTps: round1(raw.prevDecodeTps), currentTurnEstimateTps: round1(live(raw.currentTurnEstimateTps)),
      e2eTokPerSec: round1(raw.e2eTokPerSec), durationSec: round1(live(raw.durationSec)),
    },
    cost: { sessionUsd: mainUsd, mainUsd, subagentUsd: subUsd, subagentCount: finiteNum(raw.subagentCount), withSubagentsUsd, estimated: Boolean(raw.estimated) },
  };
}

function matchFallbackRate(rules, model, provider) {
  const def = { input: 5.4e-6, output: 27e-6, cacheRead: 0.54e-6, cacheWrite: 5.4e-6 };
  if (!Array.isArray(rules) || !rules.length) return def;
  const norm = String(model || "").trim().toLowerCase().split("[")[0].trim();
  const bare = norm.includes("/") ? norm.slice(norm.lastIndexOf("/") + 1) : norm;
  const prov = String(provider || "").trim().toLowerCase();
  const toRate = (r) => {
    const inp = typeof r.input === "number" ? r.input : typeof r.inputPerM === "number" ? r.inputPerM / 1e6 : def.input;
    const out = typeof r.output === "number" ? r.output : typeof r.outputPerM === "number" ? r.outputPerM / 1e6 : def.output;
    return { input: inp, output: out, cacheRead: typeof r.cacheRead === "number" ? r.cacheRead : inp * 0.1, cacheWrite: typeof r.cacheWrite === "number" ? r.cacheWrite : inp };
  };
  for (const r of rules) {
    if (!r || typeof r !== "object") continue;
    const exact = Array.isArray(r.exact) ? r.exact : [];
    const pats = Array.isArray(r.patterns) ? r.patterns : (typeof r.pattern === "string" ? [r.pattern] : []);
    if (norm && (exact.some((e) => e === norm || e === bare) || pats.some((p) => p && norm.includes(String(p).toLowerCase())))) return toRate(r);
  }
  for (const r of rules) {
    if (prov && Array.isArray(r?.providers) && r.providers.includes(prov)) return toRate(r);
  }
  return def;
}

function extractFallbackRepoPath(cwd) {
  const paths = typeof cwd === "string" ? [cwd] : [cwd?.repoPath, cwd?.cwd, cwd?.projectRoot, cwd?.workspaceRoot];
  return paths.find(p => typeof p === "string" && p.trim())?.trim() || null;
}

// Keep task boundaries consistent with buildLocalProjectionFallback in the renderer.
function projectionTaskRuntime(payload, turns) {
  const parseTs = value => {
    if (typeof value === "number") return finiteNum(value, null);
    const raw = String(value ?? "").trim();
    if (!raw) return null;
    return finiteNum(/^-?\d+(?:\.\d+)?$/.test(raw) ? Number(raw) : Date.parse(raw), null);
  };
  const mainRunning = Boolean(payload.isRunning);
  const runId = String(payload.taskRunId ?? "").trim();
  let startedAtMs = parseTs(payload.taskStartedAtMs);
  if (startedAtMs == null) for (const turn of turns) {
    const start = parseTs(turn?.startedMs ?? turn?.startedAt);
    if (start != null && (startedAtMs == null || start > startedAtMs)) startedAtMs = start;
  }
  let completedAtMs = null;
  const recordCompletion = end => {
    const ms = parseTs(end);
    if (ms != null && ms >= startedAtMs && (completedAtMs == null || ms > completedAtMs)) completedAtMs = ms;
  };
  const subs = Array.isArray(payload.subagents) ? payload.subagents : [];
  const inTask = sub => {
    if (startedAtMs == null) return true;
    const start = parseTs(sub.started_at ?? sub.startedAt);
    if (start != null) return start >= startedAtMs - 2000;
    const subRunId = String(sub.runId ?? sub.run_id ?? "").trim();
    return Boolean(runId && subRunId && subRunId === runId);
  };
  const activeSubStates = new Set(["running", "starting", "pending", "waiting", "queued", "in_progress"]);
  let activeSubagentCount = 0;
  for (const sub of subs) {
    if (!sub) continue;
    const end = sub.completed_at ?? sub.completedAt;
    if (!String(end ?? "").trim() && activeSubStates.has(String(sub.status ?? "").trim().toLowerCase())) activeSubagentCount++;
  }
  if (!subs.length) activeSubagentCount = Math.max(0, Math.floor(finiteNum(Number(payload.activeSubagentCount))));
  const isRunning = mainRunning || activeSubagentCount > 0;
  if (!isRunning && startedAtMs != null) {
    for (const turn of turns) {
      const start = parseTs(turn?.startedMs ?? turn?.startedAt);
      if (start != null && start >= startedAtMs - 2000) recordCompletion(turn?.completedMs ?? turn?.completedAt);
    }
    for (const sub of subs) if (sub && inTask(sub)) recordCompletion(sub.completed_at ?? sub.completedAt);
  }
  const end = isRunning ? finiteNum(payload.sampledAtMs, Date.now()) : completedAtMs;
  const elapsedMs = startedAtMs == null || end == null ? null : Math.max(0, end - startedAtMs);
  return { isRunning, mainRunning, activeSubagentCount, startedAtMs, completedAtMs, elapsedMs };
}

function projectionDriver(turn, fallback) {
  const instance = turn?.providerInstanceId || turn?.provider;
  if (turn?.driver === "acpRegistry" && instance?.startsWith?.("acpRegistry_")) return instance;
  return turn?.driver || instance || fallback || "unknown";
}

function sameDriver(a, b) {
  const left = String(a || "").trim().toLowerCase(), right = String(b || "").trim().toLowerCase();
  return left === right || (left === "acpregistry" && right.startsWith("acpregistry_")) ||
    (right === "acpregistry" && left.startsWith("acpregistry_"));
}

function projectionIds(t) {
  return [...new Set([t?.id, t?.providerTurnId, t?.nativeTurnId].filter(id => id != null && String(id) !== "").map(String))];
}

function projectionNetSeconds(payload, turn, driver, end) {
  const start = turn.startedMs;
  if (!Number.isFinite(start) || !Number.isFinite(end) || end <= start) return 0;
  const ids = projectionIds(turn);
  const legacy = payload.sampledAtMs == null && payload.turns.length === 1 && driver !== "unknown" &&
    (!payload.provider || sameDriver(driver, payload.provider)) && !["id", "providerTurnId", "nativeTurnId"].some(k => k in turn);
  const waits = (Array.isArray(payload.toolIntervals) ? payload.toolIntervals : []).filter(iv =>
    Array.isArray(iv) && Number.isFinite(iv[0]) && Number.isFinite(iv[1]) && iv[1] > iv[0] &&
    (legacy ? iv.length === 2 : iv[2] != null && ids.includes(String(iv[2])) && (!iv[3] || sameDriver(driver, iv[3]))));
  let cursor = start, waitMs = 0;
  for (const [s, e] of waits.sort((a, b) => a[0] - b[0])) {
    waitMs += Math.max(0, Math.min(end, e) - Math.max(cursor, s));
    cursor = Math.max(cursor, e);
  }
  return Math.max(0, end - start - waitMs) / 1000;
}

function speedBucket() {
  const models = new Map();
  return {
    tokens: 0, seconds: 0,
    record(tokens, seconds, model) {
      this.tokens += tokens; this.seconds += seconds;
      if (!model) return;
      const row = models.get(model) || { tokens: 0, seconds: 0 };
      row.tokens += tokens; row.seconds += seconds;
      models.set(model, row);
    },
    byModel() {
      return Object.fromEntries([...models].filter(([, row]) => row.seconds > 0.1)
        .map(([name, row]) => [name, round1(row.tokens / row.seconds)]));
    },
  };
}

let contextCatalog;
async function remoteContextMax(reported, model, driver) {
  if (Number.isFinite(reported) && reported > 0) return [reported, "reported"];
  const norm = String(model || "").toLowerCase().split("[")[0].trim()
    .replace(/-(extra-low|low|medium|high|tiered|control|thinking|agent)$/, "").replace(/^muse-wonder-full-1\.0$/, "muse-wonder-1.0");
  if (norm) {
    const file = path.join(process.env.T3CODE_HOME || path.join(os.homedir(), ".t3", "userdata"), "usage-model-rates.json");
    try {
      const stat = await fs.promises.stat(file);
      const key = [file, stat.ino, stat.mtimeMs, stat.size].join(":");
      if (contextCatalog?.key !== key) {
        const raw = JSON.parse(await fs.promises.readFile(file, "utf8"));
        const entries = new Map(Object.entries(raw.document || raw).map(([name, entry]) => [name.toLowerCase(), entry]));
        contextCatalog = { key, entries };
      }
      for (const prefix of ["", String(driver).toLowerCase(), "meta", "gemini", "openai", "anthropic"]) {
        const entry = contextCatalog.entries.get(prefix ? prefix + "/" + norm : norm);
        const max = entry?.max_input_tokens ?? entry?.maxInputTokens ?? entry?.context_window ?? entry?.contextWindow;
        if (Number.isFinite(max) && max > 0) return [max, "local-catalog"];
      }
    } catch { /* Optional local model catalog is missing or being refreshed. */ }
  }
  if (driver === "antigravity") return [/opus|sonnet|haiku|claude/.test(norm) ? 1000000 : 1048576, "estimated"];
  if (driver === "muse") return [1007997, "estimated"];
  if (driver === "acpRegistry_devin" && norm.includes("swe-2")) return [262000, "estimated"];
  return [null, null];
}

function createRustHostBackend(options = {}) {
  const hudConfig = require("./hud-config.cjs");
  const pluginDir = path.resolve(options.pluginDir || process.env.T3_HUD_DIR || path.join(os.homedir(), ".t3", "hud-plugin"));
  const runDir = path.resolve(options.runDir || path.join(pluginDir, "run"));
  const watchPid = Number(options.watchPid || process.env.T3_WATCH_PID || 0);
  let bridge = null;
  let cachedFallbackRateRules = null;
  function ensureBridge() {
    if (bridge) return bridge;
    const binPath = resolveRustBinaryPath({ binaryPath: options.binaryPath || process.env.T3_HUB_RUST_BIN });
    if (!binPath) return null;
    const daemonRunDir = resolveDaemonRunDir({ runDir, watchPid, daemonRunDir: options.daemonRunDir });
    const builtinPluginsDir = [path.join(pluginDir, "plugins"), path.resolve(__dirname, "..", "plugins")].find((dir) => { try { return fs.statSync(dir).isDirectory(); } catch { return false; } });
    return (bridge = createRustDaemonBridge({
      binaryPath: binPath, hubDir: options.hubDir || process.env.T3_HUB_DIR || path.join(os.homedir(), ".t3", "hub"),
      runDir: daemonRunDir, socketPath: path.join(daemonRunDir, "hubd.sock"), httpSocketPath: path.join(daemonRunDir, "http.sock"),
      attachExisting: true, watchPid: Number.isInteger(watchPid) && watchPid > 0 ? watchPid : undefined,
      vaultDir: options.vaultDir || process.env.T3_MEMORY_VAULT_DIR || process.env.T3_HUB_MEMORY_DIR,
      builtinPluginsDir, embedUrl: options.embedUrl || process.env.T3_EMBED_URL,
    }));
  }
  async function hubCall(action, payload = {}) {
    if (/^(hub:getContext$|board:|artifact:|memory:|embed:|git:(?!remote)|telemetry:)/.test(action)) {
      const scope = threadScope(payload);
      const fallback = action.startsWith("git:") && payload?.fallbackCwd;
      const local = (scope.environmentId || fallback) && readLocalEnvironmentId();
      const error = localScopeError(scope, local) ||
        (fallback && typeof fallback === "object" && localScopeError(threadScope(fallback), local));
      if (error) return error;
      if (scope.environmentId && !scope.threadId) return { ok: false, error: "Missing thread identity" };
      if (scope.threadId && !payload.threadId && scope.threadId !== "__NEW__") payload = { ...payload, threadId: scope.threadId };
    }
    const active = ensureBridge();
    if (!active) return { ok: false, code: "RUST_DAEMON_UNAVAILABLE", error: "t3-hub Rust binary not found" };
    const out = await active.hubRpc(action, sanitizeHostPayload(payload));
    return out?.code === "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN" ? { ...out, outcomeUnknown: true } : out;
  }
  async function getFallbackRateRules() {
    if (Array.isArray(cachedFallbackRateRules)) return cachedFallbackRateRules;
    try {
      const res = await hubCall("hud:modelRates", {});
      if (res?.ok && Array.isArray(res.fallbackModelRateRules)) cachedFallbackRateRules = res.fallbackModelRateRules;
    } catch {}
    return cachedFallbackRateRules;
  }
  async function getThreadStats(threadHint) {
    const scope = threadScope(threadHint, true);
    const local = readLocalEnvironmentId();
    const error = localScopeError(scope, local, true);
    if (error) return error;
    const stats = await hubCall("telemetry:thread", scope);
    if (!stats?.ok) return stats;
    if (stats.threadId !== scope.threadId || stats.isRemote || (stats.environmentId && !sameEnv(stats.environmentId, local))) {
      return { ok: false, error: "Thread identity mismatch" };
    }
    return normalizeThreadStats({ ...stats, environmentId: local || null, isRemote: false });
  }
  async function resolveRepoPath(threadHint, fallbackCwd) {
    const direct = extractFallbackRepoPath(fallbackCwd);
    const scope = threadScope(threadHint, true);
    const local = readLocalEnvironmentId();
    const error = localScopeError(scope, local, true) ||
      (typeof fallbackCwd === "object" && fallbackCwd && localScopeError(threadScope(fallbackCwd), local));
    if (error) return error.remoteOnly ? { ...error, remoteCwd: direct || "(remote)" } : error;
    if (fallbackCwd?.threadId && fallbackCwd.threadId !== scope.threadId) return { ok: false, error: "Thread identity mismatch" };
    const binding = scope.environmentId || fallbackCwd?.environmentId;
    const identity = binding ? { threadId: scope.threadId, environmentId: binding } : {};
    const unboundPath = direct && !binding;
    if (unboundPath && fs.existsSync(direct)) return { repoPath: direct };
    try {
      const stats = await getThreadStats(binding ? identity : threadHint);
      if (stats?.remoteOnly) return stats;
      if (stats?.ok && typeof stats.repoPath === "string" && stats.repoPath.trim() &&
          (!unboundPath || fs.existsSync(stats.repoPath.trim()))) {
        return { repoPath: stats.repoPath.trim(), ...identity };
      }
    } catch {}
    if (unboundPath) return { ok: false, remoteOnly: true, isRemote: true, remoteCwd: direct, error: "Remote workspace" };
    return { ok: false, error: "repoPath unavailable" };
  }
  async function getGitGraph(threadHint, maxCommits = 120, fallbackCwd = null) {
    if (threadHint === "__HUB_RPC__") return hubCall(maxCommits, fallbackCwd || {});
    const repo = await resolveRepoPath(threadHint, fallbackCwd);
    if (!repo.repoPath) return repo;
    const limit = Number.isFinite(Number(maxCommits)) ? Number(maxCommits) : 120;
    return hubCall("git:graph", { ...repo, maxCommits: limit });
  }
  async function getCommitDetail(threadHint, commitHash, fallbackCwd = null) {
    const sha = String(commitHash || "").trim();
    if (!/^[0-9a-f]{6,40}$/i.test(sha)) return { ok: false, error: "非法 Commit SHA" };
    const repo = await resolveRepoPath(threadHint, fallbackCwd);
    if (!repo.repoPath) return repo;
    return hubCall("git:commitDetail", { ...repo, commitSha: sha });
  }
  async function priceRemoteProjection(payload) {
    if (!payload || typeof payload !== "object") return { ok: false, error: "Invalid remote payload" };
    const rules = await getFallbackRateRules();
    const turns = Array.isArray(payload.turns) ? payload.turns : [], latest = turns.at(-1);
    const effectiveDriver = payload.provider || projectionDriver(latest);
    const stream = speedBucket(), net = speedBucket();
    let lastPromptTotal = null, prevTurnRate = null, prevDecodeTps = null, durationSec = null;
    let unc = 0, cr = 0, cw = 0, out = 0, reas = 0, usd = 0, saved = 0, pricedTurns = 0;
    let wallOut = 0, wallSec = 0, lastTps = null, turnCacheRate = null, lastModel = payload.model || null, lastProv = payload.provider || null;
    for (const t of turns) {
      const u = t?.usage;
      turnCacheRate = lastTps = durationSec = null;
      const drv = projectionDriver(t, payload.provider);
      const mdl = (Array.isArray(u?.models) && u.models[0]) || t?.model || payload.model || null;
      lastProv = drv; lastModel = mdl;
      if (!Number.isFinite(u?.inputTokens) || u.usageStatus === "unavailable") continue;
      let inp = Math.max(0, u.inputTokens || 0);
      const tCr = Math.max(0, u.cachedInputTokens || 0), tCw = Math.max(0, u.cacheCreationTokens || 0);
      if (drv === "antigravity" && inp >= tCr * 2) inp -= tCr;
      if (inp > 0 && Number.isFinite(u.cachedInputTokens)) turnCacheRate = Math.min(inp, tCr) / inp;
      const tUnc = Math.max(0, inp - tCr - tCw), tOut = Math.max(0, u.outputTokens || 0);
      lastPromptTotal = inp + tOut;
      const rate = matchFallbackRate(rules, mdl, drv);
      unc += tUnc; cr += tCr; cw += tCw; out += tOut; reas += Math.min(tOut, Math.max(0, u.reasoningTokens || 0));
      usd += tUnc * rate.input + tCr * rate.cacheRead + tCw * rate.cacheWrite + tOut * rate.output;
      saved += tCr * Math.max(0, rate.input - rate.cacheRead);
      pricedTurns++;
      const sd = t.streamDecode;
      const visible = Math.max(0, tOut - Math.max(0, finiteNum(u.reasoningTokens)));
      if (Number.isFinite(sd?.streamSec) && sd.streamSec >= 0.18 && Number.isFinite(sd.visFraction) && sd.visFraction > 0) {
        const tokens = Math.round(visible * Math.min(1, sd.visFraction));
        if (tokens >= 12 && tokens / sd.streamSec < 900) {
          stream.record(tokens, sd.streamSec, mdl);
          lastTps = tokens / sd.streamSec; durationSec = sd.streamSec;
        }
      }
      if (Number.isFinite(t.startedMs) && Number.isFinite(t.completedMs) && t.completedMs > t.startedMs && tOut > 0) {
        wallOut += tOut; wallSec += (t.completedMs - t.startedMs) / 1000;
        const sec = projectionNetSeconds(payload, t, drv, t.completedMs);
        if (tOut >= 15 && sec > 0.05) {
          net.record(tOut, sec, mdl);
          lastTps ??= tOut / sec; durationSec ??= sec;
        }
      }
      const status = String(t.status || "").trim().toLowerCase();
      if (sameDriver(drv, effectiveDriver) && (status === "completed" || (!status && Number.isFinite(t.completedMs)))) {
        prevTurnRate = turnCacheRate ?? prevTurnRate;
        prevDecodeTps = lastTps ?? prevDecodeTps;
      }
    }
    let promptTotal = unc + cr + cw, estimated = false;
    const switched = payload.provider && !sameDriver(payload.provider, lastProv);
    if (switched) {
      lastProv = payload.provider; lastModel = payload.model || null;
      lastPromptTotal = turnCacheRate = lastTps = durationSec = prevTurnRate = prevDecodeTps = null;
    }
    const active = !!payload.isRunning && !switched && latest?.completedMs == null && latest?.completedAt == null &&
      ["running", "pending", "starting", "in_progress", "waiting"].includes(String(latest?.status || "").trim().toLowerCase());
    const runningWithoutActiveTurn = !!payload.isRunning && !active;
    const activeTurnIds = active ? projectionIds(latest) : [];
    let currentTurnEstimateTps = null;
    if (active) {
      currentTurnEstimateTps = [lastTps, latest.itemEstimateTps].find(n => Number.isFinite(n) && n > 0 && n <= 1500) ?? null;
      if (currentTurnEstimateTps == null) {
        const sec = projectionNetSeconds(payload, latest, lastProv, latest.lastItemMs ?? payload.sampledAtMs ?? Date.now());
        const speed = (latest.usage?.outputTokens ?? latest.itemOutputTokens) / sec;
        if (sec > 0.05 && speed > 0 && speed <= 1500) currentTurnEstimateTps = speed;
      }
    }
    const reported = payload.contextUsage?.usedTokens;
    let ctxUsed = Number.isSafeInteger(reported) && reported >= 0 ? reported : payload.contextCleared ? null : lastPromptTotal;
    if (lastProv === "antigravity" && Number.isSafeInteger(reported) && reported > 0) {
      const ratio = turnCacheRate ?? (promptTotal > 0 ? cr / promptTotal : 0);
      if (ratio > 0.01) ctxUsed = Math.round(reported / (1 + Math.min(1, ratio)));
      if (!payload.isRunning && lastPromptTotal != null && ctxUsed > lastPromptTotal * 2.5) ctxUsed = lastPromptTotal;
    }
    const [ctxMax, contextMaxSource] = await remoteContextMax(payload.contextUsage?.maxTokens, lastModel, lastProv);
    if (pricedTurns === 0 && Number.isFinite(ctxUsed) && ctxUsed > 0) {
      const r = matchFallbackRate(rules, lastModel, lastProv);
      promptTotal = unc = ctxUsed; usd = ctxUsed * r.input; estimated = true;
    }
    const speed = stream.seconds > 0 ? stream : net;
    const tps = stream.seconds > 0 || net.seconds > 0.2 ? speed.tokens / speed.seconds : null;
    if (runningWithoutActiveTurn) turnCacheRate = lastTps = durationSec = null;
    return normalizeThreadStats({
      ok: true, threadId: payload.threadId || null, title: payload.title || "Untitled",
      projectTitle: payload.projectTitle || "", repoPath: payload.cwd || payload.repoPath || null,
      branch: payload.branch || null, provider: lastProv, model: lastModel, source: "remote-projection",
      environmentId: payload.environmentId || null, isRemote: true, isRunning: Boolean(payload.isRunning),
      taskRuntime: projectionTaskRuntime(payload, turns),
      contextCleared: payload.contextCleared === true, contextUpdatedMs: finiteNum(payload.contextUpdatedMs, null),
      turnCount: turns.length, stepCount: pricedTurns, uncached: unc, cached: cr, cacheWrite: cw,
      input: promptTotal, output: out, reasoning: reas, usd, savedUsd: saved,
      sessionCacheRate: promptTotal > 0 ? cr / promptTotal : null, turnCacheRate, lastCallCacheRate: null, prevTurnRate,
      activeTurnIds, activeTurnId: activeTurnIds[0] ?? null, runningWithoutActiveTurn,
      tokPerSec: tps, lastDecodeTps: lastTps, prevDecodeTps, currentTurnEstimateTps, durationSec,
      e2eTokPerSec: wallSec > 0.2 ? wallOut / wallSec : tps, byModelSpeed: speed.byModel(),
      contextUsed: ctxUsed, contextMax: ctxMax, contextMaxSource,
      subagentCount: payload.subagentCount ?? 0, subagentUsd: 0, subagentSavedUsd: 0, combinedUsd: usd, combinedSavedUsd: saved,
      combinedTokens: promptTotal + out, subagents: payload.subagents, descendantChildThreadIds: payload.descendantChildThreadIds, estimated,
      ...(Array.isArray(rules) ? { fallbackModelRateRules: rules } : {}),
    });
  }
  async function getRemoteGitGraph(bundle) {
    const b = bundle && typeof bundle === "object" ? { ...bundle } : {};
    if (!Array.isArray(b.branchCommits) && Array.isArray(b.branchCommits?.commits)) b.branchCommits = b.branchCommits.commits;
    return hubCall("git:remoteGraph", b);
  }
  async function getRemoteCommitDetail(req) {
    return hubCall("git:remoteCommitDetail", req && typeof req === "object" ? req : {});
  }

  const configOptions = async () => ({ pluginDir, fallbackModelRateRules: await getFallbackRateRules() });
  const getConfig = async () => ({ ...hudConfig.getConfig(await configOptions()), t3EnvironmentId: readLocalEnvironmentId() });
  const setConfig = async patch => ({ ...hudConfig.setConfig(patch, await configOptions()), t3EnvironmentId: readLocalEnvironmentId() });
  async function dispose() { cachedFallbackRateRules = null; const current = bridge;
    bridge = null;
    if (typeof current?.dispose === "function") await Promise.resolve(current.dispose()).catch(() => {});
  }
  async function reload() { await dispose(); return true; }
  return {
    getThreadStats, priceRemoteProjection, getGitGraph, getCommitDetail, getRemoteGitGraph, getRemoteCommitDetail,
    getConfig, setConfig, hubCall, reload, dispose,
    clearCache() { cachedFallbackRateRules = null; },
  };
}
module.exports = {
  augmentGuiPath, isRustDaemonEnabled, resolveRustBinaryPath, resolveDaemonRunDir, resolveHubRpcTimeoutMs,
  extractHintThreadId, normalizeThreadStats, createRustDaemonBridge, createRustHostBackend,
};
