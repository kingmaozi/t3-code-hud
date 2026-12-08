"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const { ensurePrivateDir } = require("./hud-runtime.cjs");

const VALID_ID_RE = /^[a-z0-9][a-z0-9-_]{0,63}$/;
const REMOTE_SPEC_RE = /^(?:https?:\/\/|ssh:\/\/|git@|github\.com\/|[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+(?:\.git)?$)/i;
const O_NOFOLLOW = fs.constants.O_NOFOLLOW || 0;
const O_NONBLOCK = fs.constants.O_NONBLOCK || 0;
const O_DIRECTORY = fs.constants.O_DIRECTORY || 0;
const MAX_MANIFEST_BYTES = 512 * 1024;
const MAX_UI_BYTES = 4 * 1024 * 1024;
const MAX_PLUGIN_FILE_BYTES = 8 * 1024 * 1024;
const MAX_PLUGIN_TREE_FILES = 256;

function validatePluginId(id) {
  return typeof id === "string" && VALID_ID_RE.test(id) && !id.includes("..") && !id.includes("/") && !id.includes("\\");
}

function isInsideDir(rootReal, targetReal) {
  const rel = path.relative(rootReal, targetReal);
  return Boolean(rel && !rel.startsWith("..") && !path.isAbsolute(rel));
}

function expandHome(p) {
  if (typeof p !== "string") return "";
  const s = p.trim();
  const home = process.env.HOME || os.homedir();
  return s === "~" ? home : s.startsWith("~/") ? path.join(home, s.slice(2)) : s;
}

function sha256Text(text) {
  return crypto.createHash("sha256").update(text, "utf8").digest("hex");
}

function readRegularFileNoFollow(filePath, maxBytes) {
  let fd = null;
  try {
    fd = fs.openSync(filePath, fs.constants.O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
    const st = fs.fstatSync(fd);
    if (!st.isFile()) throw Object.assign(new Error("non_regular_file"), { code: "ENOTFILE" });
    if (st.size > maxBytes) throw Object.assign(new Error("file_too_large"), { code: "EFBIG" });
    return { content: fs.readFileSync(fd, "utf8"), stat: st };
  } finally {
    if (fd !== null) try { fs.closeSync(fd); } catch {}
  }
}

function writeJsonAtomic(filePath, data) {
  const dir = ensurePrivateDir(path.dirname(filePath));
  const cur = fs.lstatSync(filePath, { throwIfNoEntry: false });
  if (cur && (cur.isSymbolicLink() || !cur.isFile())) throw new Error("unsafe_state_file");
  const tmp = path.join(dir, `.${path.basename(filePath)}.${process.pid}.${crypto.randomBytes(6).toString("hex")}.tmp`);
  let fd = null;
  let renamed = false;
  try {
    fd = fs.openSync(tmp, fs.constants.O_CREAT | fs.constants.O_EXCL | fs.constants.O_WRONLY | O_NOFOLLOW, 0o600);
    fs.writeFileSync(fd, JSON.stringify(data, null, 2) + "\n", "utf8");
    try { fs.fchmodSync(fd, 0o600); } catch {}
    fs.fsyncSync(fd);
    fs.closeSync(fd);
    fd = null;
    fs.renameSync(tmp, filePath);
    renamed = true;
  } finally {
    if (fd !== null) try { fs.closeSync(fd); } catch {}
    if (!renamed) try { fs.unlinkSync(tmp); } catch {}
  }
}

function resolveSafePluginFile(pluginDirReal, relPath) {
  if (relPath == null || relPath === "") return { ok: true, filePath: null, exists: false };
  if (typeof relPath !== "string" || relPath.includes("\0") || relPath.includes("\\") || path.isAbsolute(relPath)) {
    return { ok: false, error: "path_traversal" };
  }
  const candidate = path.resolve(pluginDirReal, relPath);
  if (!isInsideDir(pluginDirReal, candidate)) return { ok: false, error: "path_traversal" };
  if (fs.lstatSync(candidate, { throwIfNoEntry: false })) {
    let realTarget;
    try { realTarget = fs.realpathSync(candidate); } catch { return { ok: false, error: "symlink_escape" }; }
    if (!isInsideDir(pluginDirReal, realTarget)) return { ok: false, error: "symlink_escape" };
    const st = fs.statSync(realTarget, { throwIfNoEntry: false });
    if (!st || !st.isFile()) return { ok: false, error: "invalid_plugin_file" };
    return { ok: true, filePath: realTarget, exists: true };
  }
  for (let cur = path.dirname(candidate); cur && cur !== pluginDirReal && isInsideDir(pluginDirReal, cur); cur = path.dirname(cur)) {
    if (!fs.lstatSync(cur, { throwIfNoEntry: false })) continue;
    let realAnc;
    try { realAnc = fs.realpathSync(cur); } catch { return { ok: false, error: "symlink_escape" }; }
    if (realAnc !== pluginDirReal && !isInsideDir(pluginDirReal, realAnc)) return { ok: false, error: "symlink_escape" };
    break;
  }
  return { ok: true, filePath: candidate, exists: false };
}

function readPluginManifest(pluginDir) {
  let dirReal;
  try {
    dirReal = fs.realpathSync(pluginDir);
    if (!fs.statSync(dirReal).isDirectory()) return { ok: false, error: "not_a_directory" };
  } catch {
    return { ok: false, error: "dir_not_found" };
  }
  const mCheck = resolveSafePluginFile(dirReal, "plugin.json");
  if (!mCheck.ok || !mCheck.exists) return { ok: false, error: mCheck.ok ? "manifest_not_found" : mCheck.error };
  let raw;
  try { raw = JSON.parse(readRegularFileNoFollow(mCheck.filePath, MAX_MANIFEST_BYTES).content); } catch {
    return { ok: false, error: "invalid_manifest_json" };
  }
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return { ok: false, error: "invalid_manifest_object" };
  if (!validatePluginId(raw.id)) return { ok: false, error: "invalid_plugin_id" };
  const uiRes = resolveSafePluginFile(dirReal, raw.ui);
  if (!uiRes.ok) return { ok: false, error: uiRes.error, field: "ui" };
  const backendRes = resolveSafePluginFile(dirReal, raw.backend);
  if (!backendRes.ok) return { ok: false, error: backendRes.error, field: "backend" };

  const str = (v, fb = "") => (typeof v === "string" && v.trim() ? v.trim() : fb);
  const name = str(raw.name, raw.id);
  const manifest = {
    id: raw.id,
    name,
    displayName: str(raw.displayName, name),
    version: str(raw.version, "0.0.0"),
    author: typeof raw.author === "string" ? raw.author : "",
    category: str(raw.category, "general"),
    official: Boolean(raw.official),
    description: typeof raw.description === "string" ? raw.description : "",
    descriptionEn: typeof raw.descriptionEn === "string" ? raw.descriptionEn : "",
    icon: str(raw.icon, "puzzle"),
    repoUrl: typeof raw.repoUrl === "string" ? raw.repoUrl : "",
    slots: Array.isArray(raw.slots) ? raw.slots.filter((s) => typeof s === "string") : [],
    backend: typeof raw.backend === "string" ? raw.backend : null,
    ui: typeof raw.ui === "string" ? raw.ui : null,
    capabilities: Array.isArray(raw.capabilities) ? raw.capabilities.filter((c) => typeof c === "string") : [],
  };
  return { ok: true, manifest, pluginDir: dirReal, uiPath: uiRes.filePath, hasUi: uiRes.exists, backendPath: backendRes.filePath, hasBackend: backendRes.exists };
}

function validateAndCopyTree(srcReal, destDir, expectedId, commit) {
  let fileCount = 0;
  const copySingleOpen = (src, dst) => {
    fs.mkdirSync(dst, { recursive: true, mode: 0o700 });
    for (const ent of fs.readdirSync(src, { withFileTypes: true })) {
      const from = path.join(src, ent.name);
      const to = path.join(dst, ent.name);
      const lst = fs.lstatSync(from);
      if (lst.isSymbolicLink()) {
        throw new Error("symlink_escape");
      }
      if (lst.isDirectory()) {
        let dirFd = null;
        try {
          dirFd = fs.openSync(from, fs.constants.O_RDONLY | O_NOFOLLOW | O_DIRECTORY);
          if (!fs.fstatSync(dirFd).isDirectory()) throw new Error("symlink_escape");
        } catch (err) {
          if (err?.code === "ELOOP" || err?.code === "ENOTDIR") throw new Error("symlink_escape");
          throw err;
        } finally {
          if (dirFd !== null) try { fs.closeSync(dirFd); } catch {}
        }
        copySingleOpen(from, to);
        continue;
      }
      if (!lst.isFile()) {
        throw new Error("invalid_plugin_file");
      }
      fileCount += 1;
      if (fileCount > MAX_PLUGIN_TREE_FILES) throw new Error("too_many_plugin_files");
      let srcFd = null;
      let dstFd = null;
      try {
        srcFd = fs.openSync(from, fs.constants.O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
        const st = fs.fstatSync(srcFd);
        if (!st.isFile()) throw new Error("invalid_plugin_file");
        if (st.size > MAX_PLUGIN_FILE_BYTES) throw new Error("file_too_large");
        dstFd = fs.openSync(to, fs.constants.O_CREAT | fs.constants.O_EXCL | fs.constants.O_WRONLY | O_NOFOLLOW, 0o600);
        const chunk = Buffer.allocUnsafe(64 * 1024);
        let totalRead = 0;
        for (;;) {
          const n = fs.readSync(srcFd, chunk, 0, chunk.length, null);
          if (n <= 0) break;
          totalRead += n;
          if (totalRead > MAX_PLUGIN_FILE_BYTES) throw new Error("file_too_large");
          let written = 0;
          while (written < n) {
            written += fs.writeSync(dstFd, chunk, written, n - written);
          }
        }
        fs.fsyncSync(dstFd);
      } catch (err) {
        if (err?.code === "ELOOP") throw new Error("symlink_escape");
        throw err;
      } finally {
        if (srcFd !== null) try { fs.closeSync(srcFd); } catch {}
        if (dstFd !== null) try { fs.closeSync(dstFd); } catch {}
      }
    }
  };

  const parent = ensurePrivateDir(path.dirname(destDir));
  const suffix = `${process.pid}-${crypto.randomBytes(6).toString("hex")}`;
  const baseName = path.basename(destDir);
  const staging = path.join(parent, `.staging-${baseName}-${suffix}`);
  const backup = path.join(parent, `.prev-${baseName}-${suffix}`);
  const failed = path.join(parent, `.failed-${baseName}-${suffix}`);
  const existing = fs.lstatSync(destDir, { throwIfNoEntry: false });
  if (existing && (existing.isSymbolicLink() || !existing.isDirectory())) throw new Error("unsafe_plugin_destination");

  let movedOldToBackup = false;
  let publishedNew = false;
  try {
    copySingleOpen(srcReal, staging);
    const stagedManifest = readPluginManifest(staging);
    if (!stagedManifest.ok) throw new Error(stagedManifest.error || "invalid_staged_manifest");
    if (expectedId && stagedManifest.manifest.id !== expectedId) throw new Error("staged_manifest_id_mismatch");

    const curDest = fs.lstatSync(destDir, { throwIfNoEntry: false });
    if (curDest) {
      if (curDest.isSymbolicLink() || !curDest.isDirectory()) throw new Error("unsafe_plugin_destination");
      fs.renameSync(destDir, backup);
      movedOldToBackup = true;
    }
    fs.renameSync(staging, destDir);
    publishedNew = true;
    if (typeof commit === "function") {
      commit();
    }
  } catch (err) {
    if (publishedNew) {
      try {
        if (movedOldToBackup) {
          if (fs.existsSync(destDir)) fs.renameSync(destDir, failed);
          if (fs.existsSync(backup)) fs.renameSync(backup, destDir);
          if (fs.existsSync(failed)) fs.rmSync(failed, { recursive: true, force: true });
        } else if (fs.existsSync(destDir)) {
          fs.rmSync(destDir, { recursive: true, force: true });
        }
      } catch {}
    } else if (movedOldToBackup) {
      try {
        if (!fs.existsSync(destDir) && fs.existsSync(backup)) {
          fs.renameSync(backup, destDir);
        }
      } catch {}
    }
    throw err;
  } finally {
    try { if (fs.existsSync(staging)) fs.rmSync(staging, { recursive: true, force: true }); } catch {}
    try { if (fs.existsSync(failed)) fs.rmSync(failed, { recursive: true, force: true }); } catch {}
  }
  if (movedOldToBackup) {
    try { if (fs.existsSync(backup)) fs.rmSync(backup, { recursive: true, force: true }); } catch {}
  }
}

function createHubPluginHost(opts = {}) {
  const homeDir = opts.homeDir || process.env.HOME || os.homedir();
  const hubDir = path.resolve(opts.hubDir || process.env.T3_HUB_DIR || path.join(homeDir, ".t3", "hub"));
  const stateFile = path.resolve(opts.stateFile || path.join(hubDir, "installed-plugins.json"));
  const userPluginsDir = path.resolve(opts.userPluginsDir || path.join(hubDir, "plugins"));
  const rawBundled = opts.bundledPluginsDir
    ? (Array.isArray(opts.bundledPluginsDir) ? opts.bundledPluginsDir : [opts.bundledPluginsDir])
    : (Array.isArray(opts.bundledPluginsDirs) ? opts.bundledPluginsDirs : [
      path.resolve(__dirname, "plugins"),
      path.join(process.env.T3_HUD_DIR || path.join(homeDir, ".t3", "hud-plugin"), "plugins"),
      path.resolve(__dirname, "..", "plugins"),
    ]);
  const bundledPluginsDirs = [...new Set(rawBundled.filter(Boolean).map((d) => path.resolve(d)))];
  const uiScriptCache = new Map();

  function readState() {
    try {
      const { content } = readRegularFileNoFollow(stateFile, MAX_MANIFEST_BYTES);
      let parsed;
      try {
        parsed = JSON.parse(content);
      } catch {
        return {
          status: "corrupt",
          stateStatus: "corrupt",
          exists: true,
          corrupt: true,
          error: "invalid_state_json",
          code: "PLUGIN_STATE_CORRUPT",
          plugins: {},
          revisions: {},
        };
      }
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        return {
          status: "corrupt",
          stateStatus: "corrupt",
          exists: true,
          corrupt: true,
          error: "invalid_state_object",
          code: "PLUGIN_STATE_CORRUPT",
          plugins: {},
          revisions: {},
        };
      }
      if (parsed.plugins !== undefined && (!parsed.plugins || typeof parsed.plugins !== "object" || Array.isArray(parsed.plugins))) {
        return {
          status: "corrupt",
          stateStatus: "corrupt",
          exists: true,
          corrupt: true,
          error: "invalid_state_plugins",
          code: "PLUGIN_STATE_CORRUPT",
          plugins: {},
          revisions: {},
        };
      }
      if (parsed.revisions !== undefined && (!parsed.revisions || typeof parsed.revisions !== "object" || Array.isArray(parsed.revisions))) {
        return {
          status: "corrupt",
          stateStatus: "corrupt",
          exists: true,
          corrupt: true,
          error: "invalid_state_revisions",
          code: "PLUGIN_STATE_CORRUPT",
          plugins: {},
          revisions: {},
        };
      }
      return {
        status: "ok",
        stateStatus: "ok",
        exists: true,
        corrupt: false,
        plugins: parsed.plugins || {},
        revisions: parsed.revisions || {},
      };
    } catch (err) {
      if (err?.code === "ENOENT") {
        const legacyPlugins = {};
        const legacyRevisions = {};
        const hasLegacyMemory = (() => {
          try {
            const accessPath = path.join(hubDir, "memory-access.json");
            if (fs.existsSync(accessPath)) {
              const raw = JSON.parse(fs.readFileSync(accessPath, "utf8"));
              if (raw && typeof raw === "object" && raw.enabled !== false) return true;
            }
          } catch {}
          return false;
        })();
        if (hasLegacyMemory && bundledPluginsDirs.some((dir) => readPluginManifest(path.join(dir, "t3-hub-memory")).ok)) {
          legacyPlugins["t3-hub-memory"] = {
            id: "t3-hub-memory",
            installed: true,
            enabled: true,
            source: "official",
            trustLevel: "official",
            adminApproved: true,
            revision: 1,
            legacyDetected: true,
          };
          legacyRevisions["t3-hub-memory"] = 1;
        }
        return {
          status: "missing",
          stateStatus: "missing",
          exists: false,
          corrupt: false,
          plugins: legacyPlugins,
          revisions: legacyRevisions,
        };
      }
      return {
        status: "corrupt",
        stateStatus: "corrupt",
        exists: true,
        corrupt: true,
        error: err?.code || err?.message || "state_unreadable",
        code: "PLUGIN_STATE_CORRUPT",
        plugins: {},
        revisions: {},
      };
    }
  }

  const writeJsonAtomicImpl = typeof opts.writeJsonAtomic === "function" ? opts.writeJsonAtomic : writeJsonAtomic;

  function writeState(plugins, revisions) {
    if (typeof opts.writeState === "function") {
      opts.writeState(plugins, revisions, stateFile);
      return;
    }
    writeJsonAtomicImpl(stateFile, { version: 1, updatedAt: new Date().toISOString(), plugins, revisions });
  }

  function getRevisionFor(state, id) {
    const fromMap = Number(state?.revisions?.[id] || 0);
    const fromEntry = Number(state?.plugins?.[id]?.revision || 0);
    const maxRev = Math.max(Number.isSafeInteger(fromMap) && fromMap > 0 ? fromMap : 0, Number.isSafeInteger(fromEntry) && fromEntry > 0 ? fromEntry : 0);
    return maxRev;
  }

  function scanPlugins() {
    const found = new Map();
    const scanDir = (rootDir, source) => {
      let entries;
      try { entries = fs.readdirSync(rootDir, { withFileTypes: true }); } catch { return; }
      for (const ent of entries) {
        if (ent.name.startsWith(".") || !ent.isDirectory()) continue;
        const parsed = readPluginManifest(path.join(rootDir, ent.name));
        if (!parsed.ok || found.has(parsed.manifest.id)) continue;
        const officialBundled = source === "official" && parsed.manifest.official === true;
        const manifest = { ...parsed.manifest, official: officialBundled };
        found.set(manifest.id, { ...parsed, manifest, source: officialBundled ? "official" : "local", officialBundled });
      }
    };
    for (const dir of bundledPluginsDirs) scanDir(dir, "official");
    scanDir(userPluginsDir, "local");
    return found;
  }

  function isOfficialBundledPlugin(id) {
    if (!validatePluginId(id)) return false;
    const item = scanPlugins().get(id);
    return Boolean(item && item.officialBundled === true && item.source === "official");
  }

  function formatEntry(item, st, revisions) {
    const installed = Boolean(st?.installed === true);
    const revision = Math.max(
      Number.isSafeInteger(Number(revisions?.[item.manifest.id])) ? Number(revisions[item.manifest.id]) : 0,
      Number.isSafeInteger(Number(st?.revision)) ? Number(st.revision) : 0
    );
    return {
      ...item.manifest,
      installed,
      enabled: Boolean(installed && st.enabled === true),
      revision,
      installedAt: (installed && st.installedAt) || null,
      source: item.source,
      official: item.officialBundled === true,
      trustLevel: item.officialBundled ? "official" : (st?.trustLevel || "local"),
      pluginDir: item.pluginDir,
      hasUi: item.hasUi,
      hasBackend: item.hasBackend,
    };
  }

  function getStateStatus() {
    return readState().stateStatus;
  }

  function getPluginState(id) {
    const state = readState();
    if (state.stateStatus === "corrupt") {
      return { installed: false, enabled: false, revision: 0, stateStatus: "corrupt", code: "PLUGIN_STATE_CORRUPT" };
    }
    if (!validatePluginId(id) || state.stateStatus === "missing") {
      return { installed: false, enabled: false, revision: 0, stateStatus: state.stateStatus };
    }
    const entry = state.plugins[id];
    const installed = Boolean(entry?.installed === true);
    return {
      installed,
      enabled: Boolean(installed && entry.enabled === true),
      revision: getRevisionFor(state, id),
      stateStatus: "ok",
    };
  }

  function checkPluginGuard(id) {
    const state = readState();
    if (state.stateStatus === "corrupt") {
      return {
        allowed: false,
        ok: false,
        error: "plugin_state_corrupt",
        code: "PLUGIN_STATE_CORRUPT",
        stateStatus: "corrupt",
        pluginId: id,
      };
    }
    if (!validatePluginId(id)) {
      return { allowed: false, ok: false, error: "invalid_plugin_id", stateStatus: state.stateStatus, pluginId: id };
    }
    if (state.stateStatus === "missing") {
      return { allowed: true, ok: true, stateStatus: "missing", pluginId: id };
    }
    const enabled = Boolean(state.plugins[id]?.installed === true && state.plugins[id]?.enabled === true);
    if (!enabled) {
      return { allowed: false, ok: false, error: "plugin_disabled", stateStatus: "ok", pluginId: id };
    }
    return { allowed: true, ok: true, stateStatus: "ok", pluginId: id };
  }

  function listPlugins() {
    const state = readState();
    const catalog = [...scanPlugins().entries()].map(([id, item]) => formatEntry(item, state.plugins[id], state.revisions));
    if (state.stateStatus === "corrupt") {
      return {
        ok: false,
        error: "plugin_state_corrupt",
        code: "PLUGIN_STATE_CORRUPT",
        stateStatus: "corrupt",
        pluginsDir: userPluginsDir,
        stateFile,
        installed: [],
        catalog,
      };
    }
    return {
      ok: true,
      stateStatus: state.stateStatus,
      pluginsDir: userPluginsDir,
      stateFile,
      installed: catalog.filter((p) => p.installed),
      catalog,
    };
  }

  function readUiScriptForItem(item) {
    if (!item || !item.hasUi || !item.uiPath) return null;
    const check = resolveSafePluginFile(item.pluginDir, item.manifest.ui);
    if (!check.ok || !check.exists) return null;
    let fd = null;
    try {
      fd = fs.openSync(check.filePath, fs.constants.O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
      const st = fs.fstatSync(fd, { bigint: true });
      if (!st.isFile() || st.size > BigInt(MAX_UI_BYTES)) return null;
      const cached = uiScriptCache.get(check.filePath);
      if (
        cached &&
        cached.dev === st.dev &&
        cached.ino === st.ino &&
        cached.ctimeNs === st.ctimeNs &&
        cached.mtimeNs === st.mtimeNs &&
        cached.size === st.size
      ) {
        return { id: item.manifest.id, version: item.manifest.version, code: cached.code, sha256: cached.sha256 };
      }
      const content = fs.readFileSync(fd, "utf8");
      const sha256 = sha256Text(content);
      uiScriptCache.set(check.filePath, {
        dev: st.dev,
        ino: st.ino,
        ctimeNs: st.ctimeNs,
        mtimeNs: st.mtimeNs,
        size: st.size,
        code: content,
        sha256,
      });
      return { id: item.manifest.id, version: item.manifest.version, code: content, sha256 };
    } catch {
      return null;
    } finally {
      if (fd !== null) try { fs.closeSync(fd); } catch {}
    }
  }

  function installPlugin(payload = {}, installOpts = {}) {
    const rawId = typeof payload?.id === "string" ? payload.id.trim() : "";
    const rawSource = typeof payload?.sourcePath === "string" ? payload.sourcePath.trim()
      : (typeof payload?.input === "string" ? payload.input.trim() : (typeof payload?.url === "string" ? payload.url.trim() : ""));
    const state = readState();
    if (state.stateStatus === "corrupt") {
      return { ok: false, error: "plugin_state_corrupt", code: "PLUGIN_STATE_CORRUPT", stateStatus: "corrupt" };
    }

    const requireTrustedAdmin = installOpts?.requireTrustedAdmin === true;
    const isTrustedAdmin = installOpts?.trustedLocalAdmin === true;

    if (rawSource && requireTrustedAdmin && !isTrustedAdmin) {
      return { ok: false, error: "local_plugin_requires_trusted_cli", code: "LOCAL_INSTALL_REQUIRES_ADMIN" };
    }

    const remoteCandidate = rawSource || rawId;
    if (remoteCandidate && REMOTE_SPEC_RE.test(remoteCandidate) && !fs.existsSync(expandHome(remoteCandidate))) {
      return { ok: false, error: "local_dir_or_catalog_only", message: "暂不支持在线自动克隆远程仓库，请填写本地插件文件夹路径或直接从官方市场安装。" };
    }

    const now = new Date().toISOString();
    if (rawSource) {
      const resolvedSrc = path.resolve(expandHome(rawSource));
      if (!fs.existsSync(resolvedSrc)) return { ok: false, error: "source_dir_not_found" };
      const parsed = readPluginManifest(resolvedSrc);
      if (!parsed.ok) return { ok: false, error: parsed.error, ...(parsed.field ? { field: parsed.field } : {}) };
      const id = parsed.manifest.id;
      if (isOfficialBundledPlugin(id)) {
        return { ok: false, error: "cannot_shadow_official_plugin", code: "OFFICIAL_PLUGIN_SHADOW_DENIED", id };
      }
      const destDir = path.join(userPluginsDir, id);
      const destReal = (() => { try { return fs.realpathSync(destDir); } catch { return path.resolve(destDir); } })();
      const copiedToUserDir = parsed.pluginDir !== destReal;
      const nextRev = getRevisionFor(state, id) + 1;
      const nextRevisions = { ...state.revisions, [id]: nextRev };
      const adminApproved = installOpts?.adminApproved !== false;
      let updated = null;
      let nextEntry = null;
      const commitInstallState = () => {
        uiScriptCache.clear();
        updated = scanPlugins().get(id);
        const uiScript = updated ? readUiScriptForItem(updated) : null;
        nextEntry = {
          id,
          installed: true,
          enabled: true,
          source: "local",
          trustLevel: adminApproved ? "local-admin" : "local-untrusted",
          adminApproved,
          version: parsed.manifest.version,
          revision: nextRev,
          uiSha256: uiScript?.sha256 || null,
          installedAt: state.plugins[id]?.installedAt || now,
          updatedAt: now,
          copiedToUserDir: copiedToUserDir || Boolean(state.plugins[id]?.copiedToUserDir),
        };
        const next = { ...state.plugins, [id]: nextEntry };
        writeState(next, nextRevisions);
      };
      if (copiedToUserDir) {
        try {
          validateAndCopyTree(parsed.pluginDir, destDir, id, commitInstallState);
        } catch (err) {
          uiScriptCache.clear();
          return { ok: false, error: err?.message || "copy_failed" };
        }
      } else {
        commitInstallState();
      }
      return {
        ok: true,
        id,
        installed: true,
        enabled: true,
        revision: nextRev,
        uiSha256: nextEntry.uiSha256,
        plugin: updated ? formatEntry(updated, nextEntry, nextRevisions) : null,
      };
    }

    if (!rawId) return { ok: false, error: "missing_plugin_target" };
    if (!validatePluginId(rawId)) return { ok: false, error: "invalid_plugin_id" };
    const item = scanPlugins().get(rawId);
    if (!item) return { ok: false, error: "plugin_not_found", id: rawId };
    if (!item.officialBundled && requireTrustedAdmin && !isTrustedAdmin) {
      return { ok: false, error: "local_plugin_requires_trusted_cli", code: "LOCAL_INSTALL_REQUIRES_ADMIN", id: rawId };
    }
    const uiScript = readUiScriptForItem(item);
    const nextRev = getRevisionFor(state, rawId) + 1;
    const nextRevisions = { ...state.revisions, [rawId]: nextRev };
    const adminApproved = item.officialBundled ? true : (installOpts?.adminApproved !== false);
    const nextEntry = {
      id: rawId,
      installed: true,
      enabled: true,
      source: item.source,
      trustLevel: item.officialBundled ? "official" : (adminApproved ? "local-admin" : "local-untrusted"),
      adminApproved,
      version: item.manifest.version,
      revision: nextRev,
      uiSha256: uiScript?.sha256 || null,
      installedAt: state.plugins[rawId]?.installedAt || now,
      updatedAt: now,
      copiedToUserDir: Boolean(state.plugins[rawId]?.copiedToUserDir),
    };
    const next = { ...state.plugins, [rawId]: nextEntry };
    writeState(next, nextRevisions);
    return {
      ok: true,
      id: rawId,
      installed: true,
      enabled: true,
      revision: nextRev,
      uiSha256: nextEntry.uiSha256,
      plugin: formatEntry(item, nextEntry, nextRevisions),
    };
  }

  function setPluginEnabled(payload = {}) {
    const id = typeof payload?.id === "string" ? payload.id.trim() : "";
    if (!validatePluginId(id)) return { ok: false, error: "invalid_plugin_id" };
    if (typeof payload?.enabled !== "boolean") return { ok: false, error: "invalid_enabled_flag" };
    const state = readState();
    if (state.stateStatus === "corrupt") {
      return { ok: false, error: "plugin_state_corrupt", code: "PLUGIN_STATE_CORRUPT", stateStatus: "corrupt" };
    }
    const cur = state.plugins[id];
    if (!cur || cur.installed !== true) return { ok: false, error: "plugin_not_installed", id };
    const nextRev = getRevisionFor(state, id) + 1;
    const nextRevisions = { ...state.revisions, [id]: nextRev };
    const nextEntry = { ...cur, enabled: payload.enabled, revision: nextRev, updatedAt: new Date().toISOString() };
    writeState({ ...state.plugins, [id]: nextEntry }, nextRevisions);
    const item = scanPlugins().get(id);
    return {
      ok: true,
      id,
      installed: true,
      enabled: payload.enabled,
      revision: nextRev,
      uiSha256: nextEntry.uiSha256 || null,
      plugin: item ? formatEntry(item, nextEntry, nextRevisions) : null,
    };
  }

  function uninstallPlugin(payload = {}) {
    const id = typeof payload?.id === "string" ? payload.id.trim() : "";
    if (!validatePluginId(id)) return { ok: false, error: "invalid_plugin_id" };
    const state = readState();
    if (state.stateStatus === "corrupt") {
      return { ok: false, error: "plugin_state_corrupt", code: "PLUGIN_STATE_CORRUPT", stateStatus: "corrupt" };
    }
    const entry = state.plugins[id];
    const isBundled = bundledPluginsDirs.some((dir) => readPluginManifest(path.join(dir, id)).ok);
    // Only remove user-copied local directory under userPluginsDir; NEVER touch bundled dirs or ~/.t3/hub/memory/
    if (!isBundled && (entry?.source === "local" || entry?.copiedToUserDir)) {
      const localCopy = path.join(userPluginsDir, id);
      try {
        const userRootReal = fs.realpathSync(userPluginsDir);
        const lst = fs.lstatSync(localCopy, { throwIfNoEntry: false });
        if (lst && !lst.isSymbolicLink() && lst.isDirectory()) {
          const copyReal = fs.realpathSync(localCopy);
          if (isInsideDir(userRootReal, copyReal)) fs.rmSync(copyReal, { recursive: true, force: true });
        }
      } catch {}
    }
    const nextRev = getRevisionFor(state, id) + 1;
    const nextRevisions = { ...state.revisions, [id]: nextRev };
    const next = { ...state.plugins };
    delete next[id];
    writeState(next, nextRevisions);
    uiScriptCache.clear();
    return { ok: true, id, uninstalled: true, revision: nextRev, dataPreserved: true };
  }

  function isPluginEnabled(id) {
    if (!validatePluginId(id)) return false;
    const state = readState();
    return Boolean(state.stateStatus !== "corrupt" && state.plugins[id]?.installed === true && state.plugins[id]?.enabled === true);
  }

  function isExplicitlyDisabled(id) {
    if (!validatePluginId(id)) return false;
    const state = readState();
    if (state.stateStatus === "corrupt") return true;
    if (state.stateStatus === "missing") return false;
    return !(state.plugins[id]?.installed === true && state.plugins[id]?.enabled === true);
  }

  function verifyCdpInjectPlugin(id, verifyOpts = {}) {
    if (!validatePluginId(id)) {
      return { ok: false, error: "invalid_plugin_id", code: "INVALID_PLUGIN_ID" };
    }
    const state = readState();
    if (state.stateStatus === "corrupt") {
      return { ok: false, error: "plugin_state_corrupt", code: "PLUGIN_STATE_CORRUPT" };
    }
    const entry = state.plugins[id];
    if (!entry || entry.installed !== true || entry.enabled !== true) {
      return { ok: false, error: state.stateStatus === "missing" ? "plugin_not_installed" : "plugin_not_enabled", code: "PLUGIN_NOT_TRUSTED" };
    }
    const revision = getRevisionFor(state, id);
    if (verifyOpts?.expectedRevision != null && revision !== verifyOpts.expectedRevision) {
      return { ok: false, error: "revision_stale", code: "REVISION_STALE", revision };
    }
    const item = scanPlugins().get(id);
    if (!item || !item.hasUi || !item.uiPath) {
      return { ok: false, error: "plugin_ui_not_found", code: "PLUGIN_UI_NOT_FOUND" };
    }

    const isTrustedOfficial = item.officialBundled === true && item.source === "official" && entry.source === "official";
    let isTrustedLocal = false;
    if (!isTrustedOfficial && item.source === "local" && entry.source === "local" && entry.adminApproved === true) {
      try {
        const userRootReal = fs.realpathSync(userPluginsDir);
        isTrustedLocal = isInsideDir(userRootReal, item.pluginDir);
      } catch {
        isTrustedLocal = false;
      }
    }
    if (!isTrustedOfficial && !isTrustedLocal) {
      return { ok: false, error: "plugin_not_trusted", code: "PLUGIN_NOT_TRUSTED" };
    }

    const script = readUiScriptForItem(item);
    if (!script || typeof script.code !== "string") {
      return { ok: false, error: "plugin_ui_not_found", code: "PLUGIN_UI_NOT_FOUND" };
    }
    if (verifyOpts?.expectedVersion && script.version !== verifyOpts.expectedVersion) {
      return { ok: false, error: "version_mismatch", code: "PLUGIN_VERSION_MISMATCH" };
    }
    if (isTrustedLocal && entry.version && script.version !== entry.version) {
      return { ok: false, error: "version_mismatch", code: "PLUGIN_VERSION_MISMATCH" };
    }
    if (verifyOpts?.expectedHash && script.sha256 !== verifyOpts.expectedHash) {
      return { ok: false, error: "ui_hash_mismatch", code: "PLUGIN_HASH_MISMATCH" };
    }
    if (isTrustedLocal && entry.uiSha256 && script.sha256 !== entry.uiSha256) {
      return { ok: false, error: "ui_hash_mismatch", code: "PLUGIN_HASH_MISMATCH" };
    }

    return {
      ok: true,
      id,
      source: item.source,
      version: script.version,
      revision,
      sha256: script.sha256,
      script: { ...script, revision, source: item.source },
    };
  }

  function isTrustedForCdpInject(id, verifyOpts = {}) {
    return verifyCdpInjectPlugin(id, verifyOpts).ok === true;
  }

  function getPluginUiScript(id) {
    if (!isPluginEnabled(id)) return null;
    const state = readState();
    const item = scanPlugins().get(id);
    const script = readUiScriptForItem(item);
    if (!script) return null;
    return { ...script, revision: getRevisionFor(state, id), source: item.source };
  }

  function getEnabledPluginUiScripts() {
    const state = readState();
    if (state.stateStatus === "corrupt") return [];
    const out = [];
    for (const [id, item] of scanPlugins().entries()) {
      if (state.plugins[id]?.installed === true && state.plugins[id]?.enabled === true) {
        const script = readUiScriptForItem(item);
        if (script) out.push({ ...script, revision: getRevisionFor(state, id), source: item.source });
      }
    }
    return out;
  }

  return {
    hubDir,
    stateFile,
    pluginsDir: userPluginsDir,
    bundledPluginsDirs,
    getStateStatus,
    getPluginState,
    checkPluginGuard,
    isOfficialBundledPlugin,
    isTrustedForCdpInject,
    verifyCdpInjectPlugin,
    listPlugins,
    installPlugin,
    setPluginEnabled,
    uninstallPlugin,
    isPluginEnabled,
    isExplicitlyDisabled,
    getEnabledPluginUiScripts,
    getPluginUiScript,
  };
}

module.exports = { VALID_ID_RE, validatePluginId, readPluginManifest, validateAndCopyTree, writeJsonAtomic, createHubPluginHost };
