"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const PLUGIN_ID = "t3-hub-memory";
const MEMORY_ACCESS_RUNTIME_KEY = Symbol.for("t3.hud.memory.agent-access.v1");
const DEFAULT_EMBED_URL = "http://127.0.0.1:8001/v1/embeddings";
const RUST_MEMORY_METHODS = new Set([
  "listMemories", "saveMemory", "rollbackMemory", "deleteMemory", "consolidateMemories",
  "getMemoryHealth", "reindexVectors", "getVectorStats",
]);
const rustBridgeCleanups = new Set();

function disposeRustBridges() {
  for (const cleanup of rustBridgeCleanups) cleanup();
}

function resolveEffectiveRustBridgeKey(opts, bridgeModule) {
  const hubDir = process.env.T3_HUB_DIR || path.join(os.homedir(), ".t3", "hub");
  const explicitVault = typeof opts?.vaultDir === "string" ? opts.vaultDir.trim() : "";
  const explicitEmbed = typeof opts?.embedUrl === "string" ? opts.embedUrl.trim() : "";
  const vaultDir = path.resolve(explicitVault || process.env.T3_HUB_MEMORY_DIR?.trim() || path.join(hubDir, "memory"));
  const embedUrl = explicitEmbed || process.env.T3_EMBED_URL?.trim() || DEFAULT_EMBED_URL;
  const binaryPath = bridgeModule?.resolveRustBinaryPath({ binPath: opts?.binaryPath || opts?.rustBinPath }) || null;
  return { vaultDir, embedUrl, binaryPath, key: JSON.stringify([vaultDir, embedUrl, binaryPath]) };
}

function defaultIsTestEnv() {
  return Boolean(
    process.env.NODE_ENV === "test" ||
    process.env.NODE_TEST_CONTEXT ||
    process.env.T3_HUB_TEST ||
    process.env.UNDER_TEST
  );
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

function createMemoryPluginBackend(ctx = {}) {
  const srcDir = ctx?.srcDir ? path.resolve(ctx.srcDir) : null;
  const isTestEnv = typeof ctx?.isTestEnv === "function" ? ctx.isTestEnv : defaultIsTestEnv;

  let activated = false;
  let modules = null;
  let accessRuntime = null;
  let accessRuntimeKey = "";
  let rustBridge = null;
  let rustBridgeKey = "";
  let lastRustFallbackReason = null;
  let rustVaultProxy = null;
  let jsFallback = null;
  const cleanups = new Set();

  function releaseRustBridge() {
    const bridge = rustBridge;
    rustBridge = null;
    rustBridgeKey = "";
    lastRustFallbackReason = null;
    rustBridgeCleanups.delete(releaseRustBridge);
    bridge?.dispose();
  }

  function readRustConfigFlag(key) {
    if (isTestEnv() && !ctx?.configPath) return false;
    const cfgPath = ctx?.configPath || path.join(process.env.T3_HUD_DIR || path.join(os.homedir(), ".t3", "hud-plugin"), "config.json");
    try {
      const { readRegularFileNoFollow } = require(resolveCoreModulePath("hud-runtime.cjs", srcDir));
      const raw = readRegularFileNoFollow(cfgPath, { maxBytes: 64 * 1024 });
      const parsed = JSON.parse(raw);
      return parsed?.[key] === true;
    } catch {
      return false;
    }
  }

  function rustEnabled() {
    const raw = process.env.T3_HUB_RUST_MEMORY;
    if (raw === "0" || raw === "false") {
      releaseRustBridge();
      jsFallback = null;
      return false;
    }
    if (raw === "1" || raw === "true" || readRustConfigFlag("rustMemory")) return true;
    releaseRustBridge();
    jsFallback = null;
    return false;
  }

  function selectRustBridge() {
    let bridgeModule;
    let config;
    try {
      bridgeModule = require(resolveCoreModulePath("rust-memory-bridge.cjs", srcDir));
      config = resolveEffectiveRustBridgeKey(ctx, bridgeModule);
      if (rustBridge && !rustBridge.isDisposed() && rustBridgeKey === config.key) {
        return { bridge: rustBridge, config };
      }
      releaseRustBridge();
      if (!config.binaryPath) {
        lastRustFallbackReason = "BINARY_MISSING";
        return { bridge: null, config };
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
    } catch {
      releaseRustBridge();
      lastRustFallbackReason = "BRIDGE_INIT_FAILED";
      return { bridge: null, config: config || resolveEffectiveRustBridgeKey(ctx) };
    }
  }

  function callJs(base, method, args, config) {
    let vault = base;
    if (config && typeof base.createMemoryVault === "function") {
      if (jsFallback?.key !== config.key) {
        const { vaultDir, embedUrl, key } = config;
        jsFallback = { key, vault: base.createMemoryVault({ vaultDir, embeddingUrl: embedUrl }) };
      }
      vault = jsFallback.vault;
    }
    const out = vault[method](args);
    return method === "getMemoryHealth"
      ? { ...out, rustBackend: "js", rustFallbackReason: lastRustFallbackReason }
      : out;
  }

  async function callRust(base, method, args) {
    const { bridge, config } = selectRustBridge();
    if (!bridge) return callJs(base, method, args, config);
    try {
      const out = await bridge[method](args);
      if (bridge === rustBridge) lastRustFallbackReason = null;
      return method === "getMemoryHealth" ? { ...out, rustBackend: "rust", rustFallbackReason: null } : out;
    } catch (err) {
      // The startup probe runs before dispatch. Only its failure permits fallback.
      if (err?.code !== "RUST_RPC_INIT_FAILED" || bridge !== rustBridge) throw err;
      if (!rustEnabled()) throw err;
      lastRustFallbackReason = "BRIDGE_INIT_FAILED";
      return callJs(base, method, args, config);
    }
  }

  function loadModules() {
    if (modules) return modules;
    const memoryVault = require(resolveCoreModulePath("memory-vault.cjs", srcDir));
    const embedManager = require(resolveCoreModulePath("embed-manager.cjs", srcDir));
    const hubMemoryAccess = require(resolveCoreModulePath("hub-memory-access.cjs", srcDir));
    const hubMemoryConnections = require(resolveCoreModulePath("hub-memory-connections.cjs", srcDir));
    const hubMemoryProjectContext = require(resolveCoreModulePath("hub-memory-project-context.cjs", srcDir));
    modules = {
      memoryVault,
      embedManager,
      hubMemoryAccess,
      hubMemoryConnections,
      hubMemoryProjectContext,
    };
    return modules;
  }

  function ensureActivated() {
    if (!modules) loadModules();
    if (!activated) activated = true;
    return modules;
  }

  function getMemoryAccessRuntime(envOverrides = {}) {
    const { hubMemoryAccess } = ensureActivated();
    const homeDir = envOverrides.homeDir || process.env.HOME || os.homedir();
    const hubDir = envOverrides.hubDir || process.env.T3_HUB_DIR || path.join(homeDir, ".t3", "hub");
    const userDataDir = envOverrides.userDataDir || process.env.T3CODE_HOME || path.join(homeDir, ".t3", "userdata");
    const key = `${homeDir}\0${hubDir}\0${userDataDir}`;
    if (accessRuntime && accessRuntimeKey === key) return accessRuntime;
    try { accessRuntime?.stopWatching?.(); } catch {}
    const prior = globalThis[MEMORY_ACCESS_RUNTIME_KEY];
    if (prior && prior !== accessRuntime) {
      try { prior.stopWatching?.(); } catch {}
    }
    accessRuntime = hubMemoryAccess.createMemoryAccessManager({ homeDir, hubDir, userDataDir });
    accessRuntimeKey = key;
    globalThis[MEMORY_ACCESS_RUNTIME_KEY] = accessRuntime;
    return accessRuntime;
  }

  function startMemoryAccessRuntime(opts = {}) {
    const runtime = getMemoryAccessRuntime(opts);
    if (!isTestEnv()) {
      runtime.startWatching({ reconcileOnStart: opts.reconcileOnStart !== false });
    }
    return runtime;
  }

  function stopMemoryAccessRuntime() {
    try { accessRuntime?.stopWatching?.(); } catch {}
    const globalInst = globalThis[MEMORY_ACCESS_RUNTIME_KEY];
    if (globalInst && globalInst === accessRuntime) {
      delete globalThis[MEMORY_ACCESS_RUNTIME_KEY];
    }
    accessRuntime = null;
    accessRuntimeKey = "";
  }

  function activate(opts = {}) {
    loadModules();
    activated = true;
    if (opts.startWatcher === true && !isTestEnv()) {
      try { startMemoryAccessRuntime(opts); } catch {}
    }
    return { ok: true, id: PLUGIN_ID, activated: true };
  }

  // Safely release timers, watchers, and Rust bridge subprocess only; NEVER delete or modify ~/.t3/hub/memory/ user data.
  function dispose() {
    stopMemoryAccessRuntime();
    releaseRustBridge();
    jsFallback = null;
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
    const base = ensureActivated().memoryVault;
    if (rustEnabled()) selectRustBridge();
    if (rustVaultProxy) return rustVaultProxy;

    const proxy = new Proxy(base, {
      get(target, prop, receiver) {
        if (!RUST_MEMORY_METHODS.has(prop)) return Reflect.get(target, prop, receiver);
        return (args = {}) => {
          if (rustVaultProxy !== proxy) throw new Error("memory plugin backend is disposed");
          if (rustEnabled()) return callRust(base, prop, args || {});
          return callJs(base, prop, args || {});
        };
      },
    });
    rustVaultProxy = proxy;
    return proxy;
  }

  function getMemoryVault() {
    const mv = getMemoryVaultModule();
    try {
      if (mv && typeof mv.getDefaultMemoryVault === "function") return mv.getDefaultMemoryVault();
    } catch {}
    return mv;
  }

  function getEmbedManager() {
    return ensureActivated().embedManager;
  }

  function getMemoryConnections(payload = {}, options = {}) {
    return ensureActivated().hubMemoryConnections.getMemoryConnections(payload || {}, options);
  }

  function resolveMemoryProjectContext(options = {}) {
    return ensureActivated().hubMemoryProjectContext.resolveMemoryProjectContext(options);
  }

  return {
    id: PLUGIN_ID,
    activate,
    dispose,
    isActive: () => activated,
    isLoaded: () => Boolean(modules),
    registerCleanup,
    getModules: ensureActivated,
    getMemoryVaultModule,
    getMemoryVault,
    getRustBridge: () => rustEnabled() && rustBridge && !rustBridge.isDisposed() ? rustBridge : null,
    disposeRustBridges: releaseRustBridge,
    getEmbedManager,
    getMemoryConnections,
    resolveMemoryProjectContext,
    getMemoryAccessRuntime,
    startMemoryAccessRuntime,
    stopMemoryAccessRuntime,
  };
}

module.exports = {
  PLUGIN_ID,
  createMemoryPluginBackend,
  disposeRustBridges,
};
