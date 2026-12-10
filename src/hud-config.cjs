"use strict";

const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { acquireExclusiveLock, readJsonFileStrict, resolveRustHubBin, writeTextAtomic } = require("./hud-runtime.cjs");

function hudPluginDir() {
  return process.env.T3_HUD_DIR || path.join(os.homedir(), ".t3", "hud-plugin");
}

function assertRegularOrMissingNoFollow(file) {
  const st = fs.lstatSync(file, { throwIfNoEntry: false });
  if (!st) return false;
  if (st.isSymbolicLink() || !st.isFile()) {
    throw new Error(`Refusing symlink or non-regular HUD config: ${file}`);
  }
  return true;
}

function readHudConfig(file) {
  assertRegularOrMissingNoFollow(file);
  return readJsonFileStrict(file).data;
}

function runRustConfigSet(pluginDir, cliFlags, binaryPath) {
  const bin = resolveRustHubBin(binaryPath);
  if (!bin) return null;
  const res = spawnSync(bin, ["config", "set", "--plugin-dir", String(pluginDir), ...cliFlags, "--json"], {
    encoding: "utf8",
    env: process.env,
    timeout: 10000,
  });
  if (res.error) throw res.error;
  const text = (res.stdout || "").trim();
  let parsed = null;
  if (text) { try { parsed = JSON.parse(text); } catch {} }
  if (res.status !== 0 || !parsed || parsed.ok === false) {
    throw new Error(parsed?.error || (res.stderr || "").trim() || `t3-hub config set failed (exit ${res.status})`);
  }
  return parsed;
}

// Offline/custom-edit fallback using the same `.config-write.lock` path as Rust.
function updateHudConfig(file, edit, beforeSave = () => {}) {
  const dir = path.dirname(file);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const lockPath = path.join(dir, ".config-write.lock");
  let lock = null;
  for (let i = 0; i < 15; i++) {
    lock = acquireExclusiveLock(lockPath, { op: "config" });
    if (lock.acquired) break;
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 50);
  }
  if (!lock || !lock.acquired) throw new Error(`HUD config lock busy (${lock?.reason || "held"})`);
  try {
    const current = readHudConfig(file);
    const next = edit(current);
    const rollback = beforeSave(current, next);
    try {
      if (JSON.stringify(next) !== JSON.stringify(current)) {
        writeTextAtomic(file, JSON.stringify(next, null, 2) + "\n");
      }
    } catch (error) {
      try { rollback?.(); } catch {
        throw new Error("HUD config save failed and shell profile rollback could not be completed");
      }
      throw error;
    }
  } finally {
    lock.release();
  }
}

function updateHudLanguage(file, patch, options = {}) {
  assertRegularOrMissingNoFollow(file);
  const p = patch && typeof patch === "object" ? patch : {};
  const flags = [];
  if (p.defaultLang === "zh" || p.defaultLang === "en") flags.push("--default-lang", p.defaultLang);
  if (["zh", "en", "auto", null].includes(p.userLang)) flags.push("--user-lang", p.userLang === null ? "null" : p.userLang);
  const updatedAt = Number(p.langUpdatedAt);
  if (Number.isFinite(updatedAt) && updatedAt > 0) flags.push("--lang-updated-at", String(Math.round(updatedAt)));
  if (flags.length > 0 && path.basename(file) === "config.json") {
    const rustRes = runRustConfigSet(path.dirname(file), flags, options.binaryPath);
    if (rustRes) return rustRes;
  }
  updateHudConfig(file, (current) => {
    const next = { defaultLang: "zh", ...current };
    if (p.defaultLang === "zh" || p.defaultLang === "en") next.defaultLang = p.defaultLang;
    if (["zh", "en", "auto", null].includes(p.userLang)) next.userLang = p.userLang;
    if (Number.isFinite(updatedAt) && updatedAt > 0) next.langUpdatedAt = Math.round(updatedAt);
    return next;
  });
}

function updateHudAutoHotUpdate(enabled, { pluginDir, binaryPath } = {}) {
  if (typeof enabled !== "boolean") throw new TypeError("autoHotUpdate must be boolean");
  const dir = pluginDir || hudPluginDir();
  const file = path.join(dir, "config.json");
  assertRegularOrMissingNoFollow(file);
  const rustRes = runRustConfigSet(dir, ["--auto-hot-update", String(enabled)], binaryPath);
  if (rustRes?.config && typeof rustRes.config === "object") return rustRes.config;
  updateHudConfig(file, (current) => ({ ...current, autoHotUpdate: enabled }));
  return readHudConfig(file);
}

function getConfig({ pluginDir, fallbackModelRateRules } = {}) {
  const file = path.join(pluginDir || hudPluginDir(), "config.json");
  try {
    const parsed = readHudConfig(file);
    const out = { defaultLang: parsed.defaultLang === "en" ? "en" : "zh" };
    if (parsed.userLang === "en" || parsed.userLang === "zh" || parsed.userLang === "auto") out.userLang = parsed.userLang;
    else if (Object.prototype.hasOwnProperty.call(parsed, "userLang") && parsed.userLang === null) out.userLang = null;
    const langUpdatedAt = Number(parsed.langUpdatedAt);
    if (Number.isFinite(langUpdatedAt) && langUpdatedAt > 0) out.langUpdatedAt = Math.round(langUpdatedAt);
    return { ok: true, ...out, ...(Array.isArray(fallbackModelRateRules) ? { fallbackModelRateRules } : {}) };
  } catch {
    return { ok: true, defaultLang: "zh", ...(Array.isArray(fallbackModelRateRules) ? { fallbackModelRateRules } : {}) };
  }
}

function setConfig(patch, { pluginDir, fallbackModelRateRules, binaryPath } = {}) {
  const p = patch && typeof patch === "object" ? patch : {};
  const file = path.join(pluginDir || hudPluginDir(), "config.json");
  try {
    updateHudLanguage(file, p, { binaryPath });
  } catch (err) {
    return { ok: false, error: err?.message || String(err) };
  }
  return getConfig({ pluginDir, fallbackModelRateRules });
}

module.exports = {
  hudPluginDir,
  readHudConfig,
  updateHudConfig,
  updateHudLanguage,
  updateHudAutoHotUpdate,
  getConfig,
  setConfig,
};
