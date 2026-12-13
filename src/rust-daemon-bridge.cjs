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

function isRustDaemonEnabled(env = process.env) {
  return env?.T3_HUB_RUST_DAEMON === "1";
}

function isExecutableFile(candidate) {
  if (typeof candidate !== "string" || !candidate.trim()) return false;
  try {
    if (!fs.statSync(candidate).isFile()) return false;
    fs.accessSync(candidate, fs.constants.X_OK);
    return true;
  } catch { return false; }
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
  if (Number.isInteger(options.httpPort) && options.httpPort >= 0 && options.httpPort <= 65535) args.push("--http-port", String(options.httpPort));
  if (Number.isInteger(options.watchPid) && options.watchPid > 0) args.push("--watch-pid", String(options.watchPid));
  pushStr("--desktop-origin", options.desktopOrigin);
  pushStr("--loopback-origin", options.loopbackOrigin);
  pushStr("--embed-url", options.embedUrl);
  return args;
}

function httpJsonRequest({ url, method, pathName, headers, body, timeoutMs }) {
  return new Promise((resolve, reject) => {
    const parsed = new URL(url);
    const payloadBuf = body === undefined ? Buffer.alloc(0) : Buffer.from(JSON.stringify(body), "utf8");
    const reqHeaders = { ...headers };
    if (method === "POST") { reqHeaders["Content-Type"] = "application/json"; reqHeaders["Content-Length"] = String(payloadBuf.length); }
    let settled = false;
    const finish = (fn, arg) => { if (!settled) { settled = true; fn(arg); } };
    const req = http.request({ hostname: parsed.hostname, port: Number(parsed.port), path: pathName, method, headers: reqHeaders, timeout: timeoutMs }, (res) => {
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
  const posNum = (v, fb) => (Number.isFinite(Number(v)) && Number(v) > 0 ? Number(v) : fb);
  const readyTimeoutMs = posNum(options.readyTimeoutMs, DEFAULT_READY_TIMEOUT_MS);
  const requestTimeoutMs = posNum(options.requestTimeoutMs, DEFAULT_REQUEST_TIMEOUT_MS);
  const extraEnv = options.env && typeof options.env === "object" ? options.env : null;
  const daemonArgs = buildDaemonArgs(options);

  let activeState = null, retirePromise = Promise.resolve(), startPromise = null, disposePromise = null;
  let procGen = 0, nextUdsId = 1, disposed = false;

  const formatStderr = (state) => state.stderrTail.join("").trim().slice(-500);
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
    const { child } = state;
    if (child.exitCode !== null || child.signalCode !== null) return trackRetirement(state.exitPromise);
    try { child.kill("SIGTERM"); } catch {}
    const killer = setTimeout(() => {
      if (child.exitCode === null && child.signalCode === null) { try { child.kill("SIGKILL"); } catch {} }
    }, SIGKILL_GRACE_MS);
    killer.unref();
    child.once("close", () => clearTimeout(killer));
    return trackRetirement(state.exitPromise);
  }

  const onProcessExit = () => { if (activeState) retireState(activeState, "parent process exiting"); };
  process.once("exit", onProcessExit);
  const isAlive = (state) => Boolean(state?.child && !state.retired && state.child.exitCode === null && state.child.signalCode === null && !state.child.killed);

  function spawnDaemon() {
    if (disposed) throw new Error("rust daemon bridge has been disposed");
    if (!binPath) throw new Error("t3-hub Rust binary not found");
    const child = spawn(binPath, daemonArgs, { stdio: ["ignore", "pipe", "pipe"], env: extraEnv ? { ...process.env, ...extraEnv } : { ...process.env } });
    let resolveExit;
    const exitPromise = new Promise((resolve) => { resolveExit = resolve; });
    const state = { gen: ++procGen, child, retired: false, readyInfo: null, readyPromise: null, resolveReady: null, rejectReady: null, readyTimer: null, decoder: new StringDecoder("utf8"), stdoutBuf: "", stderrTail: [], exitPromise };
    state.readyPromise = new Promise((resolve, reject) => { state.resolveReady = resolve; state.rejectReady = reject; });
    state.readyPromise.catch(() => {});
    state.readyTimer = setTimeout(() => {
      if (!state.retired && !state.readyInfo) retireState(state, `rust daemon failed to become ready within ${readyTimeoutMs}ms`);
    }, readyTimeoutMs);
    state.readyTimer.unref();

    child.stdout.on("data", (chunk) => {
      if (state.retired || state.readyInfo) return;
      state.stdoutBuf += state.decoder.write(chunk);
      const nl = state.stdoutBuf.indexOf("\n");
      if (nl < 0) {
        if (Buffer.byteLength(state.stdoutBuf, "utf8") > 64 * 1024) retireState(state, "rust daemon ready line exceeded 64KB");
        return;
      }
      const line = state.stdoutBuf.slice(0, nl).trim();
      state.stdoutBuf = "";
      let parsed;
      try { parsed = JSON.parse(line); } catch (err) { retireState(state, `rust daemon emitted invalid ready JSON: ${err.message}`); return; }
      if (!parsed || parsed.ok !== true || typeof parsed.url !== "string" || typeof parsed.token !== "string" || typeof parsed.socketPath !== "string") {
        retireState(state, `rust daemon emitted incomplete ready payload: ${line}`); return;
      }
      if (state.readyTimer) { clearTimeout(state.readyTimer); state.readyTimer = null; }
      state.readyInfo = { ok: true, pid: parsed.pid, url: parsed.url, token: parsed.token, socketPath: parsed.socketPath, gen: state.gen };
      const resolve = state.resolveReady; state.resolveReady = null; state.rejectReady = null;
      if (resolve) resolve(state.readyInfo);
    });
    child.stderr.on("data", (chunk) => {
      state.stderrTail.push(chunk.toString("utf8"));
      if (state.stderrTail.length > MAX_STDERR_CHUNKS) state.stderrTail.shift();
    });
    child.once("error", (err) => { retireState(state, `rust daemon spawn error: ${err.message}`); resolveExit(); });
    child.once("close", (code, signal) => {
      if (!state.retired) retireState(state, `rust daemon exited unexpectedly (code=${code ?? "null"}, signal=${signal ?? "null"})`);
      resolveExit();
    });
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
      return spawnDaemon().readyPromise;
    })();
    try { return await startPromise; } finally { startPromise = null; }
  }

  const retire = (reason = "rust daemon retiring") => (activeState ? retireState(activeState, reason) : retirePromise);

  async function hubRpc(action, payload = {}, opts = {}) {
    const ready = await ensureStarted();
    const headers = {};
    if (opts.token !== null) headers["X-T3-Hud-Token"] = typeof opts.token === "string" ? opts.token : ready.token;
    if (typeof opts.origin === "string" && opts.origin) headers.Origin = opts.origin;
    return httpJsonRequest({ url: ready.url, method: "POST", pathName: "/hub-rpc", headers, body: { action, payload: payload ?? {} }, timeoutMs: posNum(opts.timeoutMs, requestTimeoutMs) });
  }

  async function reload(opts = {}, reqOpts = {}) {
    const ready = await ensureStarted();
    const headers = { "X-T3-Hud-Token": ready.token };
    if (typeof reqOpts.origin === "string" && reqOpts.origin) headers.Origin = reqOpts.origin;
    return httpJsonRequest({ url: ready.url, method: "POST", pathName: "/reload", headers, body: opts ?? {}, timeoutMs: posNum(reqOpts.timeoutMs, requestTimeoutMs) });
  }

  async function udsCall(action, payload = {}, opts = {}) {
    const ready = await ensureStarted();
    const timeoutMs = posNum(opts.timeoutMs, requestTimeoutMs);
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

  return { binaryPath: binPath, start: ensureStarted, retire, getReadyInfo: () => (isAlive(activeState) ? activeState.readyInfo : null), isRunning: () => isAlive(activeState), hubRpc, udsCall, reload, dispose };
}

function sanitizeHostPayload(payload) {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) return {};
  const out = { ...payload };
  delete out._trustedLocalAdmin;
  delete out.allowUntrustedLocalInstall;
  return out;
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
  const subagents = Array.isArray(raw.subagents) ? raw.subagents : [];
  const descendants = Array.isArray(raw.descendantChildThreadIds) ? raw.descendantChildThreadIds : subagents.map(s => s?.childThreadId);
  const descendantChildThreadIds = [...new Set(descendants.filter(id => validId(id) && id !== raw.threadId))];
  const contextCleared = (raw.tokens?.contextCleared ?? raw.contextCleared) === true;
  const contextUpdatedMs = finiteNum(raw.tokens?.contextUpdatedMs ?? raw.contextUpdatedMs, null);
  const isRemote = raw.isRemote ?? (raw.source === "remote-projection");
  if (raw.tokens && typeof raw.tokens === "object" && raw.cost && typeof raw.cost === "object") {
    const ctx = { ...raw.context, used: raw.tokens.contextUsed ?? (contextCleared ? null : raw.context?.used ?? null),
      max: raw.tokens.contextMax ?? raw.context?.max ?? null, maxSource: raw.tokens.contextMaxSource ?? raw.context?.maxSource ?? null };
    return {
      ...raw,
      context: ctx,
      subagents, descendantChildThreadIds, isRemote,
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
    ...raw,
    title: raw.title || "Untitled",
    projectTitle: raw.projectTitle || (raw.repoPath ? path.basename(raw.repoPath) : ""),
    telemetrySource: raw.telemetrySource || raw.source || "empty",
    isRunning: Boolean(raw.isRunning),
    turnCount: finiteNum(raw.turnCount),
    stepCount: finiteNum(raw.stepCount),
    taskRuntime: raw.taskRuntime || { isRunning: Boolean(raw.isRunning), activeSubagentCount: subagents.filter((s) => s?.status === "running").length },
    context: { used: ctxUsed, max: ctxMax, maxSource: ctxSrc },
    subagents, descendantChildThreadIds, isRemote,
    tokens: {
      input: combinedInput, uncached: mUnc + Math.max(0, sIn - sCached), output: mOut + sOut,
      reasoning: mReas + sReas, cacheRead: combinedCached, cacheWrite: mCw,
      mainTotal, subagentTokens, total, contextUsed: ctxUsed, contextCleared, contextUpdatedMs, contextMax: ctxMax, contextMaxSource: ctxSrc,
    },
    cache: {
      cachedTokens: combinedCached, mainCachedTokens: mCached, withSubagentsCachedTokens: combinedCached,
      cacheWriteTokens: mCw, displayRate: raw.turnCacheRate ?? sessionRate ?? null,
      turnRate: raw.turnCacheRate ?? null, lastTurnRate: raw.turnCacheRate ?? null, prevTurnRate: null,
      lastCallRate: raw.lastCallCacheRate ?? null, sessionRate, mainSessionRate,
      withSubagentsSessionRate: sessionRate, savedUsd,
    },
    speed: {
      tokPerSec: round1(raw.tokPerSec), byModel: raw.byModelSpeed && typeof raw.byModelSpeed === "object" ? raw.byModelSpeed : {},
      lastDecodeTps: round1(raw.lastDecodeTps), prevDecodeTps: null, currentTurnEstimateTps: null,
      e2eTokPerSec: round1(raw.e2eTokPerSec), durationSec: null,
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

function extractFallbackRepoPath(fallbackCwd) {
  if (typeof fallbackCwd === "string" && fallbackCwd.trim()) return fallbackCwd.trim();
  if (fallbackCwd && typeof fallbackCwd === "object") {
    for (const key of ["repoPath", "cwd", "projectRoot", "workspaceRoot"]) {
      if (typeof fallbackCwd[key] === "string" && fallbackCwd[key].trim()) {
        return fallbackCwd[key].trim();
      }
    }
  }
  return null;
}

// Keep task boundaries consistent with buildLocalProjectionFallback in the renderer.
function remoteTaskRuntime(payload, turns) {
  const parseTs = value => {
    if (value == null || value === "") return null;
    return finiteNum(typeof value === "number" ? value : Date.parse(String(value)), null);
  };
  const mainRunning = Boolean(payload.isRunning);
  const runId = String(payload.taskRunId ?? "").trim();
  let startedAtMs = parseTs(payload.taskStartedAtMs);
  if (startedAtMs == null) {
    for (const turn of turns) {
      const start = parseTs(turn?.startedMs ?? turn?.startedAt);
      if (start != null && (startedAtMs == null || start > startedAtMs)) startedAtMs = start;
    }
  }
  let completedAtMs = null;
  const recordCompletion = (start, end) => {
    if (startedAtMs == null || start == null || start < startedAtMs - 2000) return;
    const ms = parseTs(end);
    if (ms != null && ms >= startedAtMs && (completedAtMs == null || ms > completedAtMs)) completedAtMs = ms;
  };
  const subs = Array.isArray(payload.subagents) ? payload.subagents : [];
  let activeSubagentCount = 0;
  for (const sub of subs) {
    const subRunId = String(sub?.runId ?? sub?.run_id ?? "").trim();
    if (!sub || (runId && subRunId && subRunId !== runId)) continue;
    const start = parseTs(sub.started_at ?? sub.startedAt);
    if (startedAtMs != null && start != null && start < startedAtMs - 2000) continue;
    const end = sub.completed_at ?? sub.completedAt;
    if (String(sub.status || "").trim().toLowerCase() === "running" && !String(end ?? "").trim()) activeSubagentCount++;
    recordCompletion(start, end);
  }
  if (!subs.length) activeSubagentCount = Math.max(0, Math.floor(finiteNum(Number(payload.activeSubagentCount))));
  const isRunning = mainRunning || activeSubagentCount > 0;
  if (isRunning) {
    completedAtMs = null;
  } else {
    for (const turn of turns) {
      recordCompletion(parseTs(turn?.startedMs ?? turn?.startedAt), turn?.completedMs ?? turn?.completedAt);
    }
  }
  const end = isRunning ? finiteNum(payload.sampledAtMs, Date.now()) : completedAtMs;
  const elapsedMs = startedAtMs == null || end == null ? null : Math.max(0, end - startedAtMs);
  return { isRunning, mainRunning, activeSubagentCount, startedAtMs, completedAtMs, elapsedMs };
}

function createRustHostBackend(options = {}) {
  const hudConfig = require("./hud-config.cjs");
  const pluginDir = path.resolve(options.pluginDir || process.env.T3_HUD_DIR || path.join(os.homedir(), ".t3", "hud-plugin"));
  const runDir = path.resolve(options.runDir || path.join(pluginDir, "run"));
  const watchPid = Number(options.watchPid || process.env.T3_WATCH_PID || 0);
  let bridge = null;
  let cachedFallbackRateRules = null;

  function resolveDaemonRunDir() {
    if (options.daemonRunDir) return path.resolve(options.daemonRunDir);
    if (process.env.T3_HUB_RUST_RUN_DIR && process.env.T3_HUB_RUST_RUN_DIR.trim()) {
      return path.resolve(process.env.T3_HUB_RUST_RUN_DIR.trim());
    }
    const tag = watchPid > 0 ? `rust-host-${watchPid}` : `rust-host-p${process.pid}`;
    const preferred = path.join(runDir, tag);
    if (Buffer.byteLength(path.join(preferred, "hubd.sock"), "utf8") <= 100) return preferred;
    const digest = crypto.createHash("sha256").update(`${runDir}\0${tag}`).digest("hex").slice(0, 16);
    return path.join("/tmp", `t3rh-${digest}`);
  }

  function ensureBridge() {
    if (bridge) return bridge;
    const binPath = resolveRustBinaryPath({ binaryPath: options.binaryPath || process.env.T3_HUB_RUST_BIN });
    if (!binPath) return null;
    const daemonRunDir = resolveDaemonRunDir();
    const builtinPluginsDir = [
      path.join(pluginDir, "plugins"),
      path.resolve(__dirname, "..", "plugins"),
    ].find((dir) => {
      try { return fs.statSync(dir).isDirectory(); } catch { return false; }
    });
    bridge = createRustDaemonBridge({
      binaryPath: binPath,
      hubDir: options.hubDir || process.env.T3_HUB_DIR || path.join(os.homedir(), ".t3", "hub"),
      runDir: daemonRunDir,
      socketPath: path.join(daemonRunDir, "hubd.sock"),
      vaultDir: options.vaultDir || process.env.T3_MEMORY_VAULT_DIR || process.env.T3_HUB_MEMORY_DIR,
      builtinPluginsDir,
      embedUrl: options.embedUrl || process.env.T3_EMBED_URL,
    });
    return bridge;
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
    if (!active) {
      return { ok: false, code: "RUST_DAEMON_UNAVAILABLE", error: "t3-hub Rust binary not found" };
    }
    const out = await active.hubRpc(action, sanitizeHostPayload(payload));
    if (out?.code === "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN") {
      return { ...out, outcomeUnknown: true };
    }
    return out;
  }

  async function getFallbackRateRules() {
    if (Array.isArray(cachedFallbackRateRules)) return cachedFallbackRateRules;
    try {
      const res = await hubCall("hud:modelRates", {});
      if (res?.ok && Array.isArray(res.fallbackModelRateRules)) {
        cachedFallbackRateRules = res.fallbackModelRateRules;
        return cachedFallbackRateRules;
      }
    } catch {}
    return null;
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
    const turns = Array.isArray(payload.turns) ? payload.turns : [];
    let lastPromptTotal = null;
    let unc = 0, cr = 0, cw = 0, out = 0, reas = 0, usd = 0, saved = 0, pricedTurns = 0;
    let wallOut = 0, wallSec = 0, lastTps = null, turnCacheRate = null, lastModel = payload.model || null, lastProv = payload.provider || null;
    for (const t of turns) {
      const u = t?.usage;
      turnCacheRate = null; lastTps = null;
      const drv = t?.driver || t?.providerInstanceId || t?.provider || payload.provider || "unknown";
      const mdl = (Array.isArray(u?.models) && u.models[0]) || t?.model || payload.model || null;
      lastProv = drv; lastModel = mdl;
      if (!u || typeof u.inputTokens !== "number" || u.usageStatus === "unavailable") continue;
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
      if (Number.isFinite(t.startedMs) && Number.isFinite(t.completedMs) && t.completedMs > t.startedMs + 50 && tOut > 0) {
        const sec = (t.completedMs - t.startedMs) / 1000;
        wallOut += tOut; wallSec += sec; lastTps = tOut / sec;
      }
    }
    let promptTotal = unc + cr + cw, estimated = false;
    const selected = String(payload.provider || "").trim().toLowerCase();
    const previous = String(lastProv || "").trim().toLowerCase();
    const compatible = selected === previous ||
      (selected === "acpregistry" && previous.startsWith("acpregistry_")) ||
      (previous === "acpregistry" && selected.startsWith("acpregistry_"));
    if (selected && !compatible) {
      lastProv = payload.provider; lastModel = payload.model || null;
      lastPromptTotal = turnCacheRate = lastTps = null;
    }
    const reported = payload.contextUsage?.usedTokens;
    const ctxUsed = Number.isSafeInteger(reported) && reported >= 0 ? reported : payload.contextCleared ? null : lastPromptTotal;
    const ctxMax = Number.isFinite(payload.contextUsage?.maxTokens) && payload.contextUsage.maxTokens > 0 ? payload.contextUsage.maxTokens : null;
    if (pricedTurns === 0 && Number.isFinite(ctxUsed) && ctxUsed > 0) {
      const r = matchFallbackRate(rules, lastModel, lastProv);
      promptTotal = unc = ctxUsed; usd = ctxUsed * r.input; estimated = true;
    }
    const tps = wallSec > 0.2 ? wallOut / wallSec : lastTps;
    return normalizeThreadStats({
      ok: true, threadId: payload.threadId || null, title: payload.title || "Untitled",
      projectTitle: payload.projectTitle || "", repoPath: payload.cwd || payload.repoPath || null,
      branch: payload.branch || null, provider: lastProv, model: lastModel, source: "remote-projection",
      environmentId: payload.environmentId || null, isRemote: true, isRunning: Boolean(payload.isRunning),
      taskRuntime: remoteTaskRuntime(payload, turns),
      contextCleared: payload.contextCleared === true, contextUpdatedMs: finiteNum(payload.contextUpdatedMs, null),
      turnCount: turns.length, stepCount: pricedTurns, uncached: unc, cached: cr, cacheWrite: cw,
      input: promptTotal, output: out, reasoning: reas, usd, savedUsd: saved,
      sessionCacheRate: promptTotal > 0 ? cr / promptTotal : null, turnCacheRate, lastCallCacheRate: turnCacheRate,
      tokPerSec: tps, lastDecodeTps: lastTps, e2eTokPerSec: tps, byModelSpeed: {},
      contextUsed: ctxUsed, contextMax: ctxMax, contextMaxSource: ctxMax != null ? "reported" : null,
      subagentCount: payload.subagentCount ?? 0, subagentUsd: 0, subagentSavedUsd: 0, combinedUsd: usd, combinedSavedUsd: saved,
      combinedTokens: promptTotal + out, subagents: payload.subagents, descendantChildThreadIds: payload.descendantChildThreadIds, estimated,
      ...(Array.isArray(rules) ? { fallbackModelRateRules: rules } : {}),
    });
  }

  async function getRemoteGitGraph(bundle) {
    const b = bundle && typeof bundle === "object" ? { ...bundle } : {};
    if (b.branchCommits && !Array.isArray(b.branchCommits) && Array.isArray(b.branchCommits.commits)) {
      b.branchCommits = b.branchCommits.commits;
    }
    return hubCall("git:remoteGraph", b);
  }

  async function getRemoteCommitDetail(req) {
    return hubCall("git:remoteCommitDetail", req && typeof req === "object" ? req : {});
  }

  async function getConfig() {
    const fallbackModelRateRules = await getFallbackRateRules();
    return { ...hudConfig.getConfig({ pluginDir, fallbackModelRateRules }), t3EnvironmentId: readLocalEnvironmentId() };
  }

  async function setConfig(patch) {
    const fallbackModelRateRules = await getFallbackRateRules();
    return { ...hudConfig.setConfig(patch, { pluginDir, fallbackModelRateRules }), t3EnvironmentId: readLocalEnvironmentId() };
  }

  async function dispose() {
    cachedFallbackRateRules = null;
    const current = bridge;
    bridge = null;
    if (current && typeof current.dispose === "function") {
      await Promise.resolve(current.dispose()).catch(() => {});
    }
  }

  async function reload() {
    await dispose();
    return true;
  }

  return {
    getThreadStats,
    priceRemoteProjection,
    getGitGraph,
    getCommitDetail,
    getRemoteGitGraph,
    getRemoteCommitDetail,
    getConfig,
    setConfig,
    hubCall,
    reload,
    dispose,
  };
}

module.exports = {
  isRustDaemonEnabled,
  resolveRustBinaryPath,
  extractHintThreadId,
  normalizeThreadStats,
  createRustDaemonBridge,
  createRustHostBackend,
};
