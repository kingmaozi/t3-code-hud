"use strict";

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
  const explicitRaw = options.binaryPath ?? options.binPath ?? "";
  const explicit = typeof explicitRaw === "string" ? explicitRaw.trim() : "";
  const configured = explicit || process.env.T3_HUB_RUST_BIN?.trim() || "";
  const candidates = configured
    ? [path.resolve(configured)]
    : [
        path.resolve(__dirname, "..", "rust", "target", "release", "t3-hub"),
        path.join(homeDir, ".t3", "bin", "t3-hub"),
      ];

  for (const candidate of candidates) {
    if (isExecutableFile(candidate)) return candidate;
  }
  return null;
}

function buildDaemonArgs(options) {
  const args = ["daemon", "--ready-json"];
  const pushStr = (flag, val) => {
    if (typeof val === "string" && val.trim()) {
      args.push(flag, val.trim());
    }
  };
  pushStr("--hub-dir", options.hubDir);
  pushStr("--run-dir", options.runDir);
  pushStr("--vault", options.vaultDir);
  pushStr("--builtin-plugins", options.builtinPluginsDir);
  pushStr("--socket", options.socketPath);
  if (Number.isInteger(options.httpPort) && options.httpPort >= 0 && options.httpPort <= 65535) {
    args.push("--http-port", String(options.httpPort));
  }
  if (Number.isInteger(options.watchPid) && options.watchPid > 0) {
    args.push("--watch-pid", String(options.watchPid));
  }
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
    if (method === "POST") {
      reqHeaders["Content-Type"] = "application/json";
      reqHeaders["Content-Length"] = String(payloadBuf.length);
    }

    let settled = false;
    const finish = (fn, arg) => {
      if (settled) return;
      settled = true;
      fn(arg);
    };

    const req = http.request(
      {
        hostname: parsed.hostname,
        port: Number(parsed.port),
        path: pathName,
        method,
        headers: reqHeaders,
        timeout: timeoutMs,
      },
      (res) => {
        const chunks = [];
        let total = 0;
        res.on("data", (chunk) => {
          total += chunk.length;
          if (total > MAX_RESPONSE_BYTES) {
            req.destroy();
            finish(reject, new Error("rust daemon HTTP response exceeded 16MB limit"));
            return;
          }
          chunks.push(chunk);
        });
        res.on("end", () => {
          const text = Buffer.concat(chunks).toString("utf8");
          let parsedBody = null;
          try {
            parsedBody = text ? JSON.parse(text) : null;
          } catch {
            parsedBody = text;
          }
          if (res.statusCode >= 200 && res.statusCode < 300) {
            finish(resolve, parsedBody);
          } else {
            const msg =
              (parsedBody && typeof parsedBody === "object" && parsedBody.error) ||
              `HTTP ${res.statusCode}`;
            const err = new Error(String(msg));
            err.status = res.statusCode;
            err.body = parsedBody;
            err.headers = res.headers;
            finish(reject, err);
          }
        });
        res.on("error", (err) => finish(reject, err));
      }
    );

    req.on("timeout", () => {
      req.destroy(new Error(`rust daemon HTTP request timed out after ${timeoutMs}ms`));
    });
    req.on("error", (err) => finish(reject, err));
    if (payloadBuf.length > 0) req.write(payloadBuf);
    req.end();
  });
}

function createRustDaemonBridge(options = {}) {
  const binPath = resolveRustBinaryPath(options);
  const readyTimeoutMs =
    Number.isFinite(Number(options.readyTimeoutMs)) && Number(options.readyTimeoutMs) > 0
      ? Number(options.readyTimeoutMs)
      : DEFAULT_READY_TIMEOUT_MS;
  const requestTimeoutMs =
    Number.isFinite(Number(options.requestTimeoutMs)) && Number(options.requestTimeoutMs) > 0
      ? Number(options.requestTimeoutMs)
      : DEFAULT_REQUEST_TIMEOUT_MS;
  const extraEnv = options.env && typeof options.env === "object" ? options.env : null;
  const daemonArgs = buildDaemonArgs(options);

  let activeState = null;
  let retirePromise = Promise.resolve();
  let startPromise = null;
  let disposePromise = null;
  let procGen = 0;
  let nextUdsId = 1;
  let disposed = false;

  function formatStderr(state) {
    return state.stderrTail.join("").trim().slice(-500);
  }

  function trackRetirement(promise) {
    const settled = Promise.resolve(promise).catch(() => {});
    retirePromise = retirePromise.then(() => settled, () => settled);
    return settled;
  }

  function retireState(state, reason) {
    if (!state) {
      return retirePromise;
    }
    if (state.retired) {
      return state.exitPromise || retirePromise;
    }
    state.retired = true;
    if (activeState === state) activeState = null;
    if (state.readyTimer) {
      clearTimeout(state.readyTimer);
      state.readyTimer = null;
    }
    if (state.rejectReady) {
      const detail = formatStderr(state);
      const reject = state.rejectReady;
      state.rejectReady = null;
      state.resolveReady = null;
      reject(new Error(detail ? `${reason}: ${detail}` : reason));
    }

    const { child } = state;
    if (child.exitCode !== null || child.signalCode !== null) {
      return trackRetirement(state.exitPromise);
    }

    try {
      child.kill("SIGTERM");
    } catch {}

    const killer = setTimeout(() => {
      if (child.exitCode !== null || child.signalCode !== null) return;
      try {
        child.kill("SIGKILL");
      } catch {}
    }, SIGKILL_GRACE_MS);
    killer.unref();
    child.once("close", () => clearTimeout(killer));
    return trackRetirement(state.exitPromise);
  }

  function onProcessExit() {
    if (activeState) {
      retireState(activeState, "parent process exiting");
    }
  }

  process.once("exit", onProcessExit);

  function isAlive(state) {
    const child = state?.child;
    return Boolean(
      child &&
        !state.retired &&
        child.exitCode === null &&
        child.signalCode === null &&
        !child.killed
    );
  }

  function spawnDaemon() {
    if (disposed) {
      throw new Error("rust daemon bridge has been disposed");
    }
    if (!binPath) {
      throw new Error("t3-hub Rust binary not found");
    }

    const child = spawn(binPath, daemonArgs, {
      stdio: ["ignore", "pipe", "pipe"],
      env: extraEnv ? { ...process.env, ...extraEnv } : { ...process.env },
    });

    let resolveExit;
    const exitPromise = new Promise((resolve) => {
      resolveExit = resolve;
    });

    const state = {
      gen: ++procGen,
      child,
      retired: false,
      readyInfo: null,
      readyPromise: null,
      resolveReady: null,
      rejectReady: null,
      readyTimer: null,
      decoder: new StringDecoder("utf8"),
      stdoutBuf: "",
      stderrTail: [],
      exitPromise,
    };

    state.readyPromise = new Promise((resolve, reject) => {
      state.resolveReady = resolve;
      state.rejectReady = reject;
    });
    // Prevent unhandled rejection noise if caller has not awaited yet during synchronous crash.
    state.readyPromise.catch(() => {});

    state.readyTimer = setTimeout(() => {
      if (state.retired || state.readyInfo) return;
      retireState(state, `rust daemon failed to become ready within ${readyTimeoutMs}ms`);
    }, readyTimeoutMs);
    state.readyTimer.unref();

    child.stdout.on("data", (chunk) => {
      if (state.retired || state.readyInfo) return;
      state.stdoutBuf += state.decoder.write(chunk);
      const nl = state.stdoutBuf.indexOf("\n");
      if (nl < 0) {
        if (Buffer.byteLength(state.stdoutBuf, "utf8") > 64 * 1024) {
          retireState(state, "rust daemon ready line exceeded 64KB");
        }
        return;
      }
      const line = state.stdoutBuf.slice(0, nl).trim();
      state.stdoutBuf = "";
      let parsed;
      try {
        parsed = JSON.parse(line);
      } catch (err) {
        retireState(state, `rust daemon emitted invalid ready JSON: ${err.message}`);
        return;
      }
      if (
        !parsed ||
        parsed.ok !== true ||
        typeof parsed.url !== "string" ||
        typeof parsed.token !== "string" ||
        typeof parsed.socketPath !== "string"
      ) {
        retireState(state, `rust daemon emitted incomplete ready payload: ${line}`);
        return;
      }
      if (state.readyTimer) {
        clearTimeout(state.readyTimer);
        state.readyTimer = null;
      }
      state.readyInfo = {
        ok: true,
        pid: parsed.pid,
        url: parsed.url,
        token: parsed.token,
        socketPath: parsed.socketPath,
        gen: state.gen,
      };
      const resolve = state.resolveReady;
      state.resolveReady = null;
      state.rejectReady = null;
      if (resolve) resolve(state.readyInfo);
    });

    child.stderr.on("data", (chunk) => {
      state.stderrTail.push(chunk.toString("utf8"));
      if (state.stderrTail.length > MAX_STDERR_CHUNKS) {
        state.stderrTail.shift();
      }
    });

    child.once("error", (err) => {
      retireState(state, `rust daemon spawn error: ${err.message}`);
      resolveExit();
    });

    child.once("close", (code, signal) => {
      if (!state.retired) {
        retireState(
          state,
          `rust daemon exited unexpectedly (code=${code ?? "null"}, signal=${signal ?? "null"})`
        );
      }
      resolveExit();
    });

    activeState = state;
    return state;
  }

  async function ensureStarted() {
    if (disposed) {
      throw new Error("rust daemon bridge has been disposed");
    }
    if (isAlive(activeState)) {
      return activeState.readyInfo || activeState.readyPromise;
    }
    if (startPromise) {
      return startPromise;
    }
    startPromise = (async () => {
      if (activeState && !isAlive(activeState)) {
        retireState(activeState, "rust daemon not running");
      }
      // Wait for any retiring previous generation to fully exit and release socket locks.
      await retirePromise;
      if (disposed) {
        throw new Error("rust daemon bridge has been disposed");
      }
      if (isAlive(activeState)) {
        return activeState.readyInfo || activeState.readyPromise;
      }
      const state = spawnDaemon();
      return state.readyPromise;
    })();
    try {
      return await startPromise;
    } finally {
      startPromise = null;
    }
  }

  function retire(reason = "rust daemon retiring") {
    if (!activeState) {
      return retirePromise;
    }
    return retireState(activeState, reason);
  }

  async function hubRpc(action, payload = {}, opts = {}) {
    const ready = await ensureStarted();
    const timeoutMs =
      Number.isFinite(Number(opts.timeoutMs)) && Number(opts.timeoutMs) > 0
        ? Number(opts.timeoutMs)
        : requestTimeoutMs;
    const headers = {};
    if (opts.token !== null) {
      headers["X-T3-Hud-Token"] = typeof opts.token === "string" ? opts.token : ready.token;
    }
    if (typeof opts.origin === "string" && opts.origin) {
      headers.Origin = opts.origin;
    }
    return httpJsonRequest({
      url: ready.url,
      method: "POST",
      pathName: "/hub-rpc",
      headers,
      body: { action, payload: payload ?? {} },
      timeoutMs,
    });
  }

  async function reload(opts = {}, reqOpts = {}) {
    const ready = await ensureStarted();
    const timeoutMs =
      Number.isFinite(Number(reqOpts.timeoutMs)) && Number(reqOpts.timeoutMs) > 0
        ? Number(reqOpts.timeoutMs)
        : requestTimeoutMs;
    const headers = { "X-T3-Hud-Token": ready.token };
    if (typeof reqOpts.origin === "string" && reqOpts.origin) {
      headers.Origin = reqOpts.origin;
    }
    return httpJsonRequest({
      url: ready.url,
      method: "POST",
      pathName: "/reload",
      headers,
      body: opts ?? {},
      timeoutMs,
    });
  }

  async function udsCall(action, payload = {}, opts = {}) {
    const ready = await ensureStarted();
    const timeoutMs =
      Number.isFinite(Number(opts.timeoutMs)) && Number(opts.timeoutMs) > 0
        ? Number(opts.timeoutMs)
        : requestTimeoutMs;
    const id = nextUdsId++;

    return new Promise((resolve, reject) => {
      let settled = false;
      const socket = net.createConnection(ready.socketPath);
      const decoder = new StringDecoder("utf8");
      let buf = "";

      const finish = (fn, arg) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        try {
          socket.destroy();
        } catch {}
        fn(arg);
      };

      const timer = setTimeout(() => {
        finish(reject, new Error(`rust daemon UDS call timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      timer.unref();

      socket.once("connect", () => {
        const line = JSON.stringify({ id, action, payload: payload ?? {} }) + "\n";
        socket.write(line, "utf8");
      });

      socket.on("data", (chunk) => {
        buf += decoder.write(chunk);
        if (Buffer.byteLength(buf, "utf8") > MAX_RESPONSE_BYTES) {
          finish(reject, new Error("rust daemon UDS response exceeded 16MB limit"));
          return;
        }
        const nl = buf.indexOf("\n");
        if (nl < 0) return;
        const line = buf.slice(0, nl).trim();
        let parsed;
        try {
          parsed = JSON.parse(line);
        } catch (err) {
          finish(reject, new Error(`invalid UDS JSON response: ${err.message}`));
          return;
        }
        finish(resolve, Object.prototype.hasOwnProperty.call(parsed, "result") ? parsed.result : parsed);
      });

      socket.once("error", (err) => finish(reject, err));
      socket.once("end", () => {
        if (!settled) {
          finish(reject, new Error("rust daemon closed UDS socket before responding"));
        }
      });
    });
  }

  function dispose() {
    if (disposePromise) {
      return disposePromise;
    }
    disposed = true;
    process.off("exit", onProcessExit);
    const pending = activeState
      ? retireState(activeState, "rust daemon bridge disposed")
      : retirePromise;
    disposePromise = Promise.resolve(pending).then(() => undefined, () => undefined);
    return disposePromise;
  }

  return {
    binaryPath: binPath,
    start: ensureStarted,
    retire,
    getReadyInfo: () => (isAlive(activeState) ? activeState.readyInfo : null),
    isRunning: () => isAlive(activeState),
    hubRpc,
    udsCall,
    reload,
    dispose,
  };
}

module.exports = {
  isRustDaemonEnabled,
  resolveRustBinaryPath,
  createRustDaemonBridge,
};
