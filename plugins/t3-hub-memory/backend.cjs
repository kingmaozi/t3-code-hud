"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const PLUGIN_ID = "t3-hub-memory";
const DEFAULT_EMBED_URL = "http://127.0.0.1:8001/v1/embeddings";
const RUST_MEMORY_METHODS = new Set([
  "listMemories",
  "saveMemory",
  "rollbackMemory",
  "deleteMemory",
  "consolidateMemories",
  "exportSpec",
  "candidateReview",
  "getOverview",
  "getMemoryHealth",
  "reindexVectors",
  "getVectorStats",
  "syncFromMarkdownIfChanged",
  "buildProjectMicroIndex",
]);
const rustBridgeCleanups = new Set();

function disposeRustBridges() {
  for (const cleanup of [...rustBridgeCleanups]) {
    try { cleanup(); } catch {}
  }
}

function makeUnavailableError(detail = "t3-hub Rust binary not found; legacy JS memory fallback has been retired") {
  const err = new Error(detail);
  err.code = "RUST_MEMORY_UNAVAILABLE";
  return err;
}

function resolveCoreModulePath(filename, customSrcDir) {
  const candidates = [];
  if (customSrcDir) candidates.push(path.resolve(customSrcDir, filename));
  candidates.push(path.resolve(__dirname, "..", "..", "src", filename));
  candidates.push(path.resolve(__dirname, "..", "..", filename));
  for (const candidate of candidates) {
    try {
      if (fs.existsSync(candidate)) return candidate;
    } catch {}
  }
  return candidates[0];
}

function resolveEffectiveRustBridgeKey(opts, bridgeModule) {
  const hubDir = opts?.hubDir || process.env.T3_HUB_DIR || path.join(os.homedir(), ".t3", "hub");
  const explicitVault = typeof opts?.vaultDir === "string" ? opts.vaultDir.trim() : "";
  const explicitEmbed = typeof opts?.embedUrl === "string" ? opts.embedUrl.trim() : "";
  const vaultDir = path.resolve(explicitVault || process.env.T3_MEMORY_VAULT_DIR?.trim() || process.env.T3_HUB_MEMORY_DIR?.trim() || path.join(hubDir, "memory"));
  const embedUrl = explicitEmbed || process.env.T3_EMBED_URL?.trim() || DEFAULT_EMBED_URL;
  const binaryPath = bridgeModule?.resolveRustBinaryPath({ binPath: opts?.binaryPath || opts?.rustBinPath }) || null;
  return { hubDir, vaultDir, embedUrl, binaryPath, key: JSON.stringify([vaultDir, embedUrl, binaryPath]) };
}

function createMemoryPluginBackend(ctx = {}) {
  const srcDir = ctx?.srcDir ? path.resolve(ctx.srcDir) : null;

  let activated = false;
  let rustBridge = null;
  let rustBridgeKey = "";
  let daemonBridge = null;
  let daemonBridgeKey = "";
  let rustVaultProxy = null;
  const cleanups = new Set();

  function releaseRustBridge() {
    const bridge = rustBridge;
    rustBridge = null;
    rustBridgeKey = "";
    rustBridgeCleanups.delete(releaseRustBridge);
    try { bridge?.dispose?.(); } catch {}
  }

  function releaseDaemonBridge() {
    const bridge = daemonBridge;
    daemonBridge = null;
    daemonBridgeKey = "";
    rustBridgeCleanups.delete(releaseDaemonBridge);
    try { void Promise.resolve(bridge?.dispose?.()).catch(() => {}); } catch {}
  }

  function selectRustBridge() {
    const bridgeModule = require(resolveCoreModulePath("rust-memory-bridge.cjs", srcDir));
    const config = resolveEffectiveRustBridgeKey(ctx, bridgeModule);
    if (rustBridge && !rustBridge.isDisposed() && rustBridgeKey === config.key) {
      return { bridge: rustBridge, config };
    }
    releaseRustBridge();
    if (!config.binaryPath) {
      throw makeUnavailableError();
    }
    rustBridge = bridgeModule.createRustMemoryBridge({
      binPath: config.binaryPath,
      vaultDir: config.vaultDir,
      embedUrl: config.embedUrl,
      timeoutMs: ctx?.rustTimeoutMs,
      verifyStartup: true,
    });
    rustBridgeKey = config.key;
    rustBridgeCleanups.add(releaseRustBridge);
    return { bridge: rustBridge, config };
  }

  function selectDaemonBridge() {
    const daemonMod = require(resolveCoreModulePath("rust-daemon-bridge.cjs", srcDir));
    const hubDir = ctx?.hubDir || process.env.T3_HUB_DIR || path.join(os.homedir(), ".t3", "hub");
    const vaultDir = path.resolve(
      (typeof ctx?.vaultDir === "string" && ctx.vaultDir.trim()) ||
      process.env.T3_MEMORY_VAULT_DIR?.trim() ||
      process.env.T3_HUB_MEMORY_DIR?.trim() ||
      path.join(hubDir, "memory")
    );
    const embedUrl = (typeof ctx?.embedUrl === "string" && ctx.embedUrl.trim()) || process.env.T3_EMBED_URL?.trim() || DEFAULT_EMBED_URL;
    const binaryPath = daemonMod.resolveRustBinaryPath({ binaryPath: ctx?.binaryPath || ctx?.rustBinPath });
    const key = JSON.stringify([hubDir, vaultDir, embedUrl, binaryPath]);
    if (daemonBridge && daemonBridgeKey === key) {
      return daemonBridge;
    }
    releaseDaemonBridge();
    if (!binaryPath) {
      throw makeUnavailableError();
    }
    daemonBridge = daemonMod.createRustDaemonBridge({
      binaryPath,
      hubDir,
      vaultDir,
      embedUrl,
    });
    daemonBridgeKey = key;
    rustBridgeCleanups.add(releaseDaemonBridge);
    return daemonBridge;
  }

  async function callRust(method, args = {}) {
    const { bridge } = selectRustBridge();
    const out = await bridge[method](args || {});
    return method === "getMemoryHealth"
      ? { ...out, rustBackend: "rust", rustFallbackReason: null }
      : out;
  }

  async function callRustDaemon(action, payload = {}) {
    const bridge = selectDaemonBridge();
    return bridge.hubRpc(action, payload || {});
  }

  function activate() {
    activated = true;
    return { ok: true, id: PLUGIN_ID, activated: true, backend: "rust" };
  }

  // Safely release Rust bridge subprocesses only; NEVER delete or modify ~/.t3/hub/memory/ user data.
  function dispose() {
    releaseRustBridge();
    releaseDaemonBridge();
    rustVaultProxy = null;
    for (const fn of [...cleanups]) {
      cleanups.delete(fn);
      try { fn(); } catch {}
    }
    activated = false;
    return { ok: true, id: PLUGIN_ID, activated: false, dataPreserved: true };
  }

  function registerCleanup(fn) {
    if (typeof fn === "function") cleanups.add(fn);
    return () => cleanups.delete(fn);
  }

  function getMemoryVaultModule() {
    if (!activated) activated = true;
    if (rustVaultProxy) return rustVaultProxy;

    const api = {};
    for (const method of RUST_MEMORY_METHODS) {
      api[method] = (args = {}) => {
        if (rustVaultProxy !== api) {
          return Promise.reject(new Error("memory plugin backend is disposed"));
        }
        return callRust(method, args || {});
      };
    }
    api.getDefaultMemoryVault = () => api;
    rustVaultProxy = api;
    return api;
  }

  function getMemoryVault() {
    return getMemoryVaultModule();
  }

  return {
    id: PLUGIN_ID,
    activate,
    dispose,
    isActive: () => activated,
    isLoaded: () => activated,
    registerCleanup,
    getMemoryVaultModule,
    getMemoryVault,
    getRustBridge: () => (rustBridge && !rustBridge.isDisposed() ? rustBridge : null),
    getDaemonBridge: () => daemonBridge,
    callRustDaemon,
    disposeRustBridges: () => {
      releaseRustBridge();
      releaseDaemonBridge();
    },
  };
}

module.exports = {
  PLUGIN_ID,
  createMemoryPluginBackend,
  disposeRustBridges,
};
