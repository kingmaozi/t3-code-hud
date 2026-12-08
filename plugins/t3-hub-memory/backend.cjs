"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const PLUGIN_ID = "t3-hub-memory";
const MEMORY_ACCESS_RUNTIME_KEY = Symbol.for("t3.hud.memory.agent-access.v1");

function defaultIsTestEnv() {
  return Boolean(process.env.NODE_ENV === "test" || process.env.T3_HUB_TEST || process.env.UNDER_TEST);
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
  const cleanups = new Set();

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

  // Safely release timers and watchers only; NEVER delete or modify ~/.t3/hub/memory/ user data.
  function dispose() {
    stopMemoryAccessRuntime();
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
    return ensureActivated().memoryVault;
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
};
