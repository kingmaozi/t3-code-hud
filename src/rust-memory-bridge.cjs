"use strict";

const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { StringDecoder } = require("node:string_decoder");

const DEFAULT_TIMEOUT_MS = 15_000;
const MAX_LINE_BUFFER_BYTES = 16 * 1024 * 1024;
const SIGKILL_GRACE_MS = 500;
const WRITE_METHODS = new Set([
  "save", "saveMemory", "delete", "deleteMemory", "rollback", "rollbackMemory",
  "consolidate", "consolidateMemories", "reindex", "reindexVectors", "syncFromMarkdownIfChanged",
  "candidateReview",
]);

function isExecutableFile(candidate) {
  if (typeof candidate !== "string" || !candidate.trim()) return false;
  try {
    const st = fs.statSync(candidate);
    if (!st.isFile()) return false;
    fs.accessSync(candidate, fs.constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function resolveRustBinaryPath(options = {}) {
  const homeDir = options.homeDir || process.env.HOME || os.homedir();
  const explicit = typeof options.binPath === "string" ? options.binPath.trim() : "";
  const configured = explicit || process.env.T3_HUB_RUST_BIN?.trim();
  const candidates = configured ? [path.resolve(configured)] : [
    path.resolve(__dirname, "..", "rust", "target", "release", "t3-hub"),
    path.join(homeDir, ".t3", "bin", "t3-hub"),
  ];

  for (const candidate of candidates) {
    if (isExecutableFile(candidate)) return candidate;
  }
  return null;
}

function createRustMemoryBridge(options = {}) {
  const binPath = resolveRustBinaryPath(options);
  const vaultDir = typeof options.vaultDir === "string" && options.vaultDir.trim()
    ? path.resolve(options.vaultDir.trim())
    : null;
  const embedUrl = typeof options.embedUrl === "string" && options.embedUrl.trim()
    ? options.embedUrl.trim()
    : null;
  const defaultTimeoutMs = Number.isFinite(Number(options.timeoutMs)) && Number(options.timeoutMs) > 0
    ? Number(options.timeoutMs)
    : DEFAULT_TIMEOUT_MS;
  const extraEnv = options.env && typeof options.env === "object" ? options.env : null;

  let activeState = null;
  let procGen = 0;
  let disposed = false;
  let nextId = 1;

  function detachProcess(state, reason, timedOut = false) {
    state.retired = true;
    if (activeState === state) activeState = null;
    const detail = state.stderrTail.join("").trim().slice(-300);
    const message = detail ? `${reason}: ${detail}` : reason;
    for (const entry of state.pending.values()) {
      clearTimeout(entry.timer);
      const error = new Error(message);
      if (timedOut && WRITE_METHODS.has(entry.method)) {
        error.code = "RUST_RPC_TIMEOUT_OUTCOME_UNKNOWN";
        error.outcomeUnknown = true;
        error.retryable = false;
      }
      entry.reject(error);
    }
    state.pending.clear();
  }

  function retireProcess(state, reason, timedOut = false) {
    if (state.retired) return;
    detachProcess(state, reason, timedOut);
    const { child } = state;
    child.stdin.destroy();
    if (child.exitCode !== null || child.signalCode !== null) return;
    try { child.kill("SIGTERM"); } catch {}
    const killer = setTimeout(() => {
      if (child.exitCode !== null || child.signalCode !== null) return;
      try { child.kill("SIGKILL"); } catch {}
    }, SIGKILL_GRACE_MS);
    killer.unref();
    child.once("close", () => clearTimeout(killer));
  }

  function onProcessExit() {
    if (activeState) retireProcess(activeState, "rust memory bridge exiting");
  }

  process.once("exit", onProcessExit);

  function consumeStdout(state, text) {
    if (state.retired) return;
    state.stdoutBuf += text;
    if (Buffer.byteLength(state.stdoutBuf, "utf8") > MAX_LINE_BUFFER_BYTES) {
      retireProcess(state, "rust memory rpc response exceeded 16MB limit");
      return;
    }
    let newline;
    while ((newline = state.stdoutBuf.indexOf("\n")) >= 0) {
      const line = state.stdoutBuf.slice(0, newline).trim();
      state.stdoutBuf = state.stdoutBuf.slice(newline + 1);
      if (!line) continue;
      let msg;
      try { msg = JSON.parse(line); } catch { continue; }
      const waiter = state.pending.get(msg?.id);
      if (!waiter) continue;
      state.pending.delete(msg.id);
      clearTimeout(waiter.timer);
      if (msg.ok === true) waiter.resolve(msg.result);
      else waiter.reject(new Error(msg.error || "rust memory rpc error"));
    }
  }

  function isRunning(state) {
    const child = state?.child;
    return Boolean(child && !state.retired && child.exitCode === null &&
      child.signalCode === null && !child.killed && child.stdin.writable);
  }

  function ensureRunning() {
    if (isRunning(activeState)) return activeState;
    if (activeState?.child.exitCode === null && activeState.child.signalCode === null) {
      retireProcess(activeState, "rust memory rpc stdin closed");
    }
    if (!binPath) throw new Error("t3-hub Rust binary not found");

    const args = ["memory", "rpc"];
    if (vaultDir) args.push("--vault-dir", vaultDir);
    if (embedUrl) args.push("--embed-url", embedUrl);
    const child = spawn(binPath, args, {
      stdio: ["pipe", "pipe", "pipe"],
      env: { ...process.env, ...extraEnv },
    });
    const state = {
      gen: ++procGen,
      child,
      decoder: new StringDecoder("utf8"),
      stdoutBuf: "",
      stderrTail: [],
      pending: new Map(),
      retired: false,
      ready: null,
    };
    activeState = state;

    child.stderr.on("data", (chunk) => {
      const tail = (state.stderrTail.join("") + chunk.toString("utf8")).slice(-2048);
      state.stderrTail = [tail];
    });
    child.stdout.on("data", (chunk) => consumeStdout(state, state.decoder.write(chunk)));
    const finishStdout = () => {
      if (!state.decoder) return;
      consumeStdout(state, `${state.decoder.end()}\n`);
      state.decoder = null;
    };
    child.stdout.once("end", finishStdout);

    child.stdin.on("error", (err) => {
      retireProcess(state, `rust memory rpc stdin error (${err.message})`);
    });
    child.on("error", (err) => {
      retireProcess(state, `rust memory rpc process error (${err.message})`);
    });
    // The exit event can precede stdout draining. Settle remaining requests on close.
    child.once("close", (code, signal) => {
      finishStdout();
      detachProcess(state, `rust memory rpc exited (code=${code}, signal=${signal})`);
    });
    return state;
  }

  function send(state, method, params, timeoutMs) {
    if (state.retired) return Promise.reject(new Error(`rust memory rpc generation ${state.gen} retired`));
    const id = nextId++;
    const payload = `${JSON.stringify({ id, method, params: params || {} })}\n`;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (!state.pending.has(id)) return;
        retireProcess(state, `rust memory rpc timeout after ${timeoutMs}ms (${method})`, true);
      }, timeoutMs);
      timer.unref();
      state.pending.set(id, { resolve, reject, timer, method });

      try {
        state.child.stdin.write(payload, "utf8", (err) => {
          if (err) retireProcess(state, `rust memory rpc stdin error (${err.message})`);
        });
      } catch (err) {
        retireProcess(state, `rust memory rpc stdin error (${err.message})`);
      }
    });
  }

  function initError(cause) {
    return Object.assign(new Error("rust memory rpc initialization failed", { cause }), {
      code: "RUST_RPC_INIT_FAILED",
    });
  }

  async function call(method, params = {}, callOpts = {}) {
    if (disposed) throw new Error("rust memory bridge is disposed");
    if (typeof method !== "string" || !method.trim()) throw new Error("rpc method required");

    let state;
    try {
      state = ensureRunning();
    } catch (err) {
      throw options.verifyStartup ? initError(err) : err;
    }
    const timeoutMs = Number.isFinite(Number(callOpts.timeoutMs)) && Number(callOpts.timeoutMs) > 0
      ? Number(callOpts.timeoutMs)
      : defaultTimeoutMs;
    if (options.verifyStartup) {
      // Verify each generation before sending operations that may mutate the vault.
      state.ready ??= send(state, "ping", {}, defaultTimeoutMs).then((result) => {
        if (result?.ok !== true) throw new Error("rust memory rpc ping failed");
        return result;
      }).catch((err) => {
        retireProcess(state, "rust memory rpc initialization failed");
        throw initError(err);
      });
      const result = await state.ready;
      if (method === "ping") return result;
    }
    return send(state, method, params, timeoutMs);
  }

  function dispose() {
    if (disposed) return { ok: true, alreadyDisposed: true };
    disposed = true;
    process.removeListener("exit", onProcessExit);
    if (activeState) retireProcess(activeState, "rust memory bridge disposed");
    return { ok: true, disposed: true };
  }

  return {
    call,
    dispose,
    ping: () => call("ping", {}),
    listMemories: (params = {}) => call("listMemories", params || {}),
    saveMemory: (params = {}) => call("saveMemory", params || {}),
    rollbackMemory: (params = {}) => call("rollbackMemory", params || {}),
    deleteMemory: (params = {}) => call("deleteMemory", params || {}),
    consolidateMemories: (params = {}) => call("consolidateMemories", params || {}),
    exportSpec: (params = {}) => call("exportSpec", params || {}),
    candidateReview: (params = {}) => call("candidateReview", params || {}),
    getOverview: (params = {}) => call("getOverview", params || {}),
    getMemoryHealth: (params = {}) => call("getMemoryHealth", params || {}),
    getVectorStats: (params = {}) => call("getVectorStats", params || {}),
    reindexVectors: (params = {}) => call("reindexVectors", params || {}),
    syncFromMarkdownIfChanged: (params = {}) => call("syncFromMarkdownIfChanged", params || {}),
    buildProjectMicroIndex: (params = {}) => call("buildProjectMicroIndex", params || {}),
    isRunning: () => isRunning(activeState),
    isDisposed: () => disposed,
    getBinPath: () => binPath,
    getPid: () => isRunning(activeState) ? activeState.child.pid : null,
  };
}

module.exports = {
  resolveRustBinaryPath,
  createRustMemoryBridge,
};
