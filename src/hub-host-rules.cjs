"use strict";
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const ORCHESTRATOR_START = "<!-- T3_HUB_ORCHESTRATOR_START -->";
const SUBAGENTS_START = "<!-- t3-hub-subagents:start -->";
const MAX_RULE_INSPECT_BYTES = 2 * 1024 * 1024;

const DEFAULT_GLOBAL_RULE_RELATIVE_PATHS = Object.freeze([
  ".codex/AGENTS.md",
  ".pi/agent/AGENTS.md",
  ".config/muse/AGENTS.md",
  ".claude/CLAUDE.md",
]);

function isMacSystemAlias(linkPath, realPath) {
  const link = path.resolve(String(linkPath));
  const real = path.resolve(String(realPath));
  if (link === "/tmp" && real === "/private/tmp") return true;
  if (link === "/var" && real === "/private/var") return true;
  return false;
}

function hasUnsafeSymlinkPath(targetPath, checkLeaf = true) {
  let current = path.resolve(String(targetPath));
  if (!checkLeaf) {
    const parent = path.dirname(current);
    if (parent === current) return false;
    current = parent;
  }
  while (true) {
    let st = null;
    try {
      st = fs.lstatSync(current);
    } catch (e) {
      if (!e || e.code !== "ENOENT") return true;
    }
    if (st && st.isSymbolicLink()) {
      let real = null;
      try {
        real = fs.realpathSync(current);
      } catch {
        real = null;
      }
      if (real === null || !isMacSystemAlias(current, real)) return true;
    }
    const parent = path.dirname(current);
    if (parent === current) return false;
    current = parent;
  }
}

function resolveGlobalRuleTargets({ homeDir, hubDir, agyRuleTargets } = {}) {
  const hd = homeDir || process.env.HOME || os.homedir();
  const targets = DEFAULT_GLOBAL_RULE_RELATIVE_PATHS.map((rel) =>
    path.join(hd, ...rel.split("/"))
  );
  if (hubDir !== null) {
    const hub = hubDir || process.env.T3_HUB_DIR || path.join(hd, ".t3", "hub");
    targets.push(path.join(hub, "global-AGENTS.md"));
  }
  if (Array.isArray(agyRuleTargets)) {
    for (const item of agyRuleTargets) {
      if (typeof item === "string" && item.trim() && path.isAbsolute(item)) {
        targets.push(path.resolve(item));
      }
    }
  }
  return [...new Set(targets)];
}

function readVerifiedRegularText(filePath) {
  if (hasUnsafeSymlinkPath(filePath, true)) return null;
  let lst = null;
  try {
    lst = fs.lstatSync(filePath);
  } catch {
    return null;
  }
  if (!lst || lst.isSymbolicLink() || !lst.isFile() || lst.size > MAX_RULE_INSPECT_BYTES) {
    return null;
  }
  let fd = null;
  try {
    const nofollow = fs.constants.O_NOFOLLOW || 0;
    fd = fs.openSync(filePath, fs.constants.O_RDONLY | nofollow);
    const fst = fs.fstatSync(fd);
    if (
      !fst.isFile() ||
      fst.dev !== lst.dev ||
      fst.ino !== lst.ino ||
      fst.size > MAX_RULE_INSPECT_BYTES
    ) {
      return null;
    }
    if (fst.size === 0) return "";
    const chunks = [];
    let total = 0;
    const buf = Buffer.allocUnsafe(Math.min(Math.max(fst.size, 4096), 65536));
    while (true) {
      const n = fs.readSync(fd, buf, 0, buf.length, total);
      if (n <= 0) break;
      total += n;
      if (total > MAX_RULE_INSPECT_BYTES) return null;
      chunks.push(Buffer.from(buf.subarray(0, n)));
    }
    const post = fs.fstatSync(fd);
    if (!post.isFile() || post.dev !== lst.dev || post.ino !== lst.ino) return null;
    return Buffer.concat(chunks).toString("utf8");
  } catch {
    return null;
  } finally {
    try {
      if (fd !== null) fs.closeSync(fd);
    } catch {}
  }
}

function validateRegularRuleTarget(rulePath) {
  if (hasUnsafeSymlinkPath(rulePath, true)) return null;
  let st = null;
  try {
    st = fs.lstatSync(rulePath);
  } catch {
    return null;
  }
  if (!st || st.isSymbolicLink() || !st.isFile() || st.size > MAX_RULE_INSPECT_BYTES) {
    return null;
  }
  let real = null;
  try {
    real = path.resolve(fs.realpathSync(rulePath));
  } catch {
    return null;
  }
  return { rulePath, real };
}

function normalizeRuleText(text) {
  return String(text || "").replace(/\r\n/g, "\n").trim();
}

function managedBlockFlags(text) {
  const s = String(text || "");
  return {
    hasOrch: s.includes(ORCHESTRATOR_START),
    hasSubagents: s.includes(SUBAGENTS_START),
  };
}

function detectAgyDuplicateRuleLoading({ homeDir, agyRuleTargets } = {}) {
  const hd = homeDir || process.env.HOME || os.homedir();
  const geminiPath = path.join(hd, ".gemini", "GEMINI.md");
  const clean = {
    duplicated: false,
    reason: null,
    geminiPath,
    matchedRulePath: null,
    suggestion: null,
  };

  // Never traverse symlinked ancestors (e.g. ~/.gemini -> outside) except macOS /tmp & /var aliases.
  if (hasUnsafeSymlinkPath(geminiPath, false)) return clean;

  let gemLstat = null;
  try {
    gemLstat = fs.lstatSync(geminiPath);
  } catch {
    return clean;
  }
  if (!gemLstat) return clean;

  const candidatePaths = (Array.isArray(agyRuleTargets) ? agyRuleTargets : [])
    .filter((p) => typeof p === "string" && p.trim() && path.isAbsolute(p))
    .map((p) => path.resolve(p))
    .filter((p) => p !== path.resolve(geminiPath));

  if (candidatePaths.length === 0) return clean;

  const validatedTargets = [];
  for (const rulePath of candidatePaths) {
    const validated = validateRegularRuleTarget(rulePath);
    if (validated) validatedTargets.push(validated);
  }
  if (validatedTargets.length === 0) return clean;

  // When ~/.gemini/GEMINI.md is a symlink, only compare realpathSync against
  // verified regular AGY rule targets; never follow the symlink to read content.
  if (gemLstat.isSymbolicLink()) {
    let gemReal = null;
    try {
      gemReal = path.resolve(fs.realpathSync(geminiPath));
    } catch {
      return clean;
    }
    for (const target of validatedTargets) {
      if (gemReal === target.real) {
        return {
          duplicated: true,
          reason: "symlink-same-target",
          geminiPath,
          matchedRulePath: target.rulePath,
          suggestion:
            "检测到 ~/.gemini/GEMINI.md 通过软链接指向 AGY 规则文件，会导致同一份规则被双倍加载。建议取消该软链接，仅保留 AGY rules/AGENTS.md 中的托管规则。",
        };
      }
    }
    return clean;
  }

  if (!gemLstat.isFile()) return clean;

  const geminiText = readVerifiedRegularText(geminiPath);
  if (geminiText === null) return clean;
  const gemFlags = managedBlockFlags(geminiText);
  if (!gemFlags.hasOrch && !gemFlags.hasSubagents) return clean;
  const gemNorm = normalizeRuleText(geminiText);

  for (const target of validatedTargets) {
    const ruleText = readVerifiedRegularText(target.rulePath);
    if (ruleText === null) continue;
    const ruleFlags = managedBlockFlags(ruleText);
    const sharedManagedBlock =
      (gemFlags.hasOrch && ruleFlags.hasOrch) ||
      (gemFlags.hasSubagents && ruleFlags.hasSubagents);
    const sameNormalized = gemNorm.length > 0 && gemNorm === normalizeRuleText(ruleText);
    if (sharedManagedBlock || sameNormalized) {
      return {
        duplicated: true,
        reason: "duplicate-managed-block",
        geminiPath,
        matchedRulePath: target.rulePath,
        suggestion:
          "检测到 ~/.gemini/GEMINI.md 与 AGY 规则文件重复包含 T3 Hub 托管块，会导致 Antigravity 会话双倍注入上下文。建议移除 ~/.gemini/GEMINI.md 中的重复托管块，仅保留 AGY rules/AGENTS.md。",
      };
    }
  }

  return clean;
}

module.exports = {
  DEFAULT_GLOBAL_RULE_RELATIVE_PATHS,
  resolveGlobalRuleTargets,
  detectAgyDuplicateRuleLoading,
};
