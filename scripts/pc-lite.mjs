#!/usr/bin/env node
// T3 Hub local memory CLI backed directly by the native `t3-hub` binary.
//   ensure
//   recall --query "..."
//   search --query "..." [--module ...] [--limit N]
//   rule --kind constraint --text "..." [--description "..."]
//   experience --cue ... --symptom ... --situation ... --action ... --outcome ... --condition ... --lesson ...
//   write --module ... --kind ... --title ... --content ... (aliases: --text for content)
//   write / rule / experience ... --supersedes-id <id> (alias: --supersedes)
//   consolidate [--dry-run]
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const scriptDir = path.dirname(fileURLToPath(import.meta.url));

function resolveNativeHubBin(explicitBin) {
  const override =
    (typeof explicitBin === "string" && explicitBin.trim()) ||
    (typeof process.env.T3_HUB_BIN === "string" && process.env.T3_HUB_BIN.trim()) ||
    (typeof process.env.T3_HUB_RUST_BIN === "string" && process.env.T3_HUB_RUST_BIN.trim()) ||
    "";
  const homeDir = process.env.HOME || os.homedir();
  const candidates = override
    ? [override]
    : [
        path.resolve(scriptDir, "..", "rust", "target", "release", "t3-hub"),
        path.join(scriptDir, "t3-hub"),
        path.join(homeDir, ".t3", "bin", "t3-hub"),
      ];
  for (const cand of candidates) {
    try {
      if (fs.statSync(cand).isFile()) {
        fs.accessSync(cand, fs.constants.X_OK);
        return cand;
      }
    } catch {}
  }
  return null;
}

function runHubJson(bin, args) {
  const res = spawnSync(bin, args, {
    encoding: "utf8",
    env: process.env,
    timeout: 15_000,
  });
  if (res.error) throw res.error;
  const text = (res.stdout || "").trim();
  if (!text) {
    return {
      ok: res.status === 0,
      error: (res.stderr || "").trim() || `t3-hub exited ${res.status}`,
    };
  }
  try {
    return JSON.parse(text);
  } catch {
    return {
      ok: false,
      error: (res.stderr || "").trim() || `invalid JSON from t3-hub (exit ${res.status})`,
    };
  }
}

function createRustCliVault(opts = {}) {
  const bin = resolveNativeHubBin(opts.hubBin);
  if (!bin) throw new Error("Cannot locate t3-hub binary (set T3_HUB_BIN or run install.sh first)");
  const baseFlags = [];
  if (opts.vaultDir) baseFlags.push("--vault-dir", String(opts.vaultDir));
  else if (opts.hubDir) baseFlags.push("--vault-dir", path.join(String(opts.hubDir), "memory"));
  if (opts.embeddingUrl) baseFlags.push("--embed-url", String(opts.embeddingUrl));

  const runMem = (subArgs) => runHubJson(bin, ["memory", ...subArgs, ...baseFlags]);
  return {
    ensureProject: ({ projectRoot }) => {
      const ov = runMem(["overview", "--project-root", projectRoot]);
      return ov?.ok
        ? {
            ok: true,
            slug: ov.currentProjectSlug || ov.projectSlug || path.basename(projectRoot),
            created: false,
          }
        : ov;
    },
    listMemories: ({ projectRoot, query, module, limit, scope, scopeFilter }) => {
      const args = ["search", "--project-root", projectRoot];
      if (query) args.push("--query", query);
      if (module && module !== "all") args.push("--module", module);
      if (limit) args.push("--limit", String(limit));
      if (scope) args.push("--scope", scope);
      if (scopeFilter) args.push("--scope-filter", scopeFilter);
      return runMem(args);
    },
    saveMemory: ({
      projectRoot,
      module,
      kind,
      scope,
      title,
      content,
      agent,
      tags,
      supersedesId,
      rejectProtectedSupersedes,
    }) => {
      const args = ["save", "--project-root", projectRoot, "--title", title, "--content", content];
      if (module) args.push("--module", module);
      if (kind) args.push("--kind", kind);
      if (scope) args.push("--scope", scope);
      if (agent) args.push("--agent", agent);
      if (Array.isArray(tags) && tags.length) {
        for (const tag of tags) args.push("--tag", String(tag));
      }
      if (supersedesId) args.push("--supersedes-id", supersedesId);
      if (rejectProtectedSupersedes) args.push("--reject-protected-supersedes");
      return runMem(args);
    },
    consolidateMemories: ({ projectRoot, dryRun, scope, scopeFilter }) => {
      const args = ["consolidate", "--project-root", projectRoot];
      if (dryRun) args.push("--dry-run");
      if (scope) args.push("--scope", scope);
      if (scopeFilter) args.push("--scope-filter", scopeFilter);
      return runMem(args);
    },
  };
}

function defaultAccessManager(flags = {}, hubBin) {
  const bin = resolveNativeHubBin(hubBin);
  const homeDir = flags["home-dir"] || process.env.HOME || os.homedir();
  const hubDir = flags["hub-dir"] || process.env.T3_HUB_DIR || "";
  return {
    isAccessEnabled() {
      if (!bin) return false;
      const args = ["memory", "access", "get", "--home", String(homeDir), "--json"];
      if (hubDir) args.push("--hub-dir", String(hubDir));
      const res = runHubJson(bin, args);
      return Boolean(res?.ok === true && res?.enabled === true);
    },
  };
}

function parseCliArgs(argv) {
  const [subcommand, ...rest] = argv;
  const flags = {};
  const repeatedTags = [];
  for (let i = 0; i < rest.length; i += 1) {
    const token = rest[i];
    if (!token.startsWith("--")) throw new Error(`未识别的参数：${token}`);
    const eqIdx = token.indexOf("=");
    let key;
    let val;
    if (eqIdx > 2) {
      key = token.slice(2, eqIdx);
      val = token.slice(eqIdx + 1);
    } else {
      key = token.slice(2);
      if (!key) throw new Error(`未识别的参数：${token}`);
      const next = rest[i + 1];
      if (next === undefined || next.startsWith("--")) {
        if (key === "force" || key === "dry-run") {
          flags[key] = "true";
          continue;
        }
        throw new Error(`参数 --${key} 缺少对应值`);
      }
      val = next;
      i += 1;
    }
    if (key === "tag") {
      if (val.trim()) repeatedTags.push(val.trim());
    } else if (key === "tags") {
      for (const t of val.split(",").map((s) => s.trim()).filter(Boolean)) repeatedTags.push(t);
    } else {
      flags[key] = val;
    }
  }
  if (repeatedTags.length) flags.tags = repeatedTags;
  return { subcommand, flags };
}

function toTags(raw) {
  if (!raw) return [];
  if (Array.isArray(raw)) return raw.map((t) => String(t).trim()).filter(Boolean);
  return String(raw)
    .split(",")
    .map((t) => t.trim())
    .filter(Boolean);
}

function agentWriteTags(raw) {
  const tags = toTags(raw);
  if (tags.some((tag) => ["pinned", "core"].includes(String(tag).trim().toLowerCase()))) {
    throw new Error("reserved tags pinned/core are human-only and cannot be assigned by Agent writes");
  }
  return tags;
}

function isInside(base, item) {
  const rel = path.relative(base, item);
  return rel === "" || (rel !== ".." && !rel.startsWith(".." + path.sep) && !path.isAbsolute(rel));
}

function resolveRealDir(value) {
  if (typeof value !== "string" || !value.trim() || !path.isAbsolute(value)) return null;
  try {
    const real = fs.realpathSync(value);
    return fs.statSync(real).isDirectory() ? real : null;
  } catch {
    return null;
  }
}

function isSafeProjectRoot(root, homeDir, t3Home) {
  if (!root || root === path.parse(root).root) return false;
  const home = resolveRealDir(homeDir);
  if (home && root === home) return false;
  const denied = [
    home && path.join(home, ".t3"),
    home && path.join(home, ".codex"),
    home && path.join(home, ".agents"),
    home && path.join(home, ".config"),
    home && path.join(home, "Applications"),
    "/Applications",
    "/System/Applications",
    "/System/Library",
    t3Home,
  ].filter(Boolean);
  return !denied.some((entry) => {
    const base = resolveRealDir(entry) || (path.isAbsolute(entry) ? path.resolve(entry) : null);
    return base && isInside(base, root);
  });
}

function resolveCliProjectRoot(requestedRoot, cwd, homeDir) {
  const t3Home = process.env.T3CODE_HOME || "";
  const envBound =
    typeof process.env.T3_PROJECT_ROOT === "string" && process.env.T3_PROJECT_ROOT.trim()
      ? resolveRealDir(process.env.T3_PROJECT_ROOT.trim())
      : null;

  if (envBound) {
    if (!isSafeProjectRoot(envBound, homeDir, t3Home)) {
      throw new Error("project context required: invalid_context");
    }
    if (requestedRoot != null && requestedRoot !== "") {
      const requested = path.isAbsolute(requestedRoot) ? requestedRoot : path.resolve(cwd, requestedRoot);
      const canonicalRequested = resolveRealDir(requested);
      if (!canonicalRequested) throw new Error("--project-root must be an existing directory");
      if (canonicalRequested !== envBound) throw new Error("--project-root does not match the bound T3 project");
    }
    return envBound;
  }

  const rawTarget =
    requestedRoot != null && requestedRoot !== ""
      ? path.isAbsolute(requestedRoot)
        ? requestedRoot
        : path.resolve(cwd, requestedRoot)
      : cwd;
  const canonical = resolveRealDir(rawTarget);
  if (!canonical || !isSafeProjectRoot(canonical, homeDir, t3Home)) {
    throw new Error("project context required: invalid_context");
  }
  return canonical;
}

function scopedAgentWrite(kind, tags, requestedScope) {
  const scope = requestedScope == null || requestedScope === "" ? "" : String(requestedScope).toLowerCase();
  if (scope && !["shared", "worktree"].includes(scope)) {
    throw new Error("global or invalid memory scope is unavailable");
  }
  if (scope) return scope;
  const k = String(kind || "").trim().toLowerCase();
  const tagSet = Array.isArray(tags) ? tags.map((tag) => String(tag).trim().toLowerCase()) : [];
  return ["progress", "wip", "scratch"].includes(k) || tagSet.includes("wip") || tagSet.includes("worktree")
    ? "worktree"
    : "shared";
}

function boundedLimit(value, fallback = 6) {
  const parsed = Number(value);
  return Math.min(20, Math.max(1, Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : fallback));
}

function truncate(s, n) {
  const x = String(s || "").trim();
  return x.length > n ? x.slice(0, n) : x;
}

function buildVault(flags, hubBin) {
  const homeDir = flags["home-dir"] || process.env.HOME || os.homedir();
  const opts = { homeDir, hubBin };
  if (flags["vault-dir"]) opts.vaultDir = String(flags["vault-dir"]);
  if (flags["hub-dir"]) opts.hubDir = String(flags["hub-dir"]);
  if (flags["embed-url"]) opts.embeddingUrl = String(flags["embed-url"]);
  else if (process.env.T3_EMBED_URL) opts.embeddingUrl = process.env.T3_EMBED_URL;
  return createRustCliVault(opts);
}

export async function main(options = {}) {
  const argv = options.argv ?? process.argv.slice(2);
  const cwd = path.resolve(options.cwd || process.cwd());
  const stdout = options.stdout ?? ((s) => process.stdout.write(s));
  const stderr = options.stderr ?? ((s) => process.stderr.write(s));
  try {
    if (!argv.length || argv[0] === "--help" || argv[0] === "-h" || argv[0] === "help") {
      stdout(
        '用法：node pc-lite.mjs <ensure | recall --query "..." | search --query "..." | experience ... | rule ... | write ... | consolidate [--dry-run]>\n'
      );
      stdout(
        "flags: --project-root <dir> (--root/--project) --scope shared|worktree --scope-filter auto|shared|worktree|all --vault-dir <dir> --home-dir <dir> --query ... --kind ... --text ... --module ... --title ... --content ... --tag <t> --tags a,b --supersedes-id <id> (--supersedes)\n"
      );
      return 0;
    }
    const { subcommand, flags } = parseCliArgs(argv);
    const homeDir = flags["home-dir"] || process.env.HOME || os.homedir();
    const access = options.accessManager || defaultAccessManager(flags, options.hubBin);
    if (!access || !access.isAccessEnabled()) {
      throw new Error("T3 Hub Memory agent access is disabled or unavailable");
    }
    const rawRoot = flags["project-root"] || flags.root || flags.project;
    const projectRoot = resolveCliProjectRoot(rawRoot ? String(rawRoot) : undefined, cwd, homeDir);
    const vault = options.vault || buildVault(flags, options.hubBin);
    const scopeFilter = flags["scope-filter"] == null ? undefined : String(flags["scope-filter"]).toLowerCase();
    if (scopeFilter && !["auto", "shared", "worktree", "all"].includes(scopeFilter)) {
      throw new Error("global or invalid memory scopeFilter is unavailable");
    }
    const queryScope = flags.scope == null ? undefined : String(flags.scope).toLowerCase();
    if (queryScope && !["shared", "worktree"].includes(queryScope)) {
      throw new Error("global or invalid memory scope is unavailable");
    }
    const supersedesId = flags["supersedes-id"] || flags.supersedes;

    if (subcommand === "consolidate") {
      const res = vault.consolidateMemories({
        projectRoot,
        dryRun: flags["dry-run"] === "true",
        scope: queryScope,
        scopeFilter,
      });
      if (!res?.ok) throw new Error(res?.error || "consolidate failed");
      stdout(JSON.stringify(res, null, 2) + "\n");
      return 0;
    }
    if (subcommand === "ensure") {
      const res = vault.ensureProject({ projectRoot });
      if (!res?.ok) throw new Error(res?.error || "ensure failed");
      stdout(`Vault slug=${res.slug} root=${projectRoot} created=${Boolean(res.created)}\n`);
      return 0;
    }
    if (subcommand === "recall" || subcommand === "search") {
      const limit = boundedLimit(flags.limit);
      const module = flags.module ? String(flags.module) : "all";
      const query = flags.query != null ? String(flags.query) : "";
      const res = vault.listMemories({
        projectRoot,
        query,
        module,
        includeGlobal: false,
        limit,
        scope: queryScope,
        scopeFilter,
      });
      if (!res?.ok) throw new Error(res?.error || "recall failed");
      const items = Array.isArray(res.items) ? res.items : [];
      const slug = res.projectSlug || path.basename(projectRoot);
      stdout(`Vault slug=${slug} root=${projectRoot} hits=${items.length}\n`);
      for (const it of items) {
        const fullContent = String(it.content || "");
        const wasTruncated = fullContent.length > 1000;
        const content = fullContent.slice(0, 1000);
        stdout(
          `## ${it.title} [${it.module}/${it.kind}] [id=${it.id || "unknown"}${wasTruncated ? ", truncated" : ""}]\n${content}${wasTruncated ? "…" : ""}\n\n`
        );
      }
      return 0;
    }
    if (subcommand === "rule") {
      const kind = String(flags.kind || "constraint");
      const text = flags.text != null ? String(flags.text) : "";
      if (!text.trim()) throw new Error("缺少必填字段 text");
      const description = flags.description ? String(flags.description) : "";
      const title = description.trim() ? description.trim() : truncate(text, 80);
      const tags = agentWriteTags(flags.tags);
      const res = vault.saveMemory({
        projectRoot,
        kind,
        scope: scopedAgentWrite(kind, tags, flags.scope),
        title,
        content: text,
        agent: flags.agent ? String(flags.agent) : "user",
        tags,
        supersedesId: supersedesId ? String(supersedesId) : undefined,
        rejectProtectedSupersedes: true,
      });
      if (!res?.ok) throw new Error(res?.error || "rule failed");
      stdout(`Vault rule slug=${res.item?.projectSlug || ""} id=${res.item?.id || ""} created=${!res.deduplicated}\n`);
      return 0;
    }
    if (subcommand === "experience") {
      const situation0 = String(flags.situation || "").trim();
      const action = String(flags.action || "").trim();
      const outcome0 = String(flags.outcome || "").trim();
      const lesson = String(flags.lesson || "").trim();
      if (!situation0) throw new Error("缺少必填字段 situation");
      if (!action) throw new Error("缺少必填字段 action");
      if (!outcome0) throw new Error("缺少必填字段 outcome");
      if (!lesson) throw new Error("缺少必填字段 lesson");
      let situation = situation0;
      if (flags.cue) {
        const cue = String(flags.cue).trim();
        const symptom = flags.symptom ? String(flags.symptom).trim() : "";
        const prefix = symptom ? `【触发线索：${cue}｜症状：${symptom}】` : `【触发线索：${cue}】`;
        situation = prefix + situation0;
      }
      let outcome = outcome0;
      if (flags.condition) {
        outcome = outcome0 + `（验收核对：${String(flags.condition).trim()}）`;
      }
      const title = truncate(lesson, 80) || truncate(situation, 80);
      const tags = agentWriteTags(flags.tags);
      const parts = [];
      if (situation) parts.push("情境：" + situation);
      if (action) parts.push("动作：" + action);
      if (outcome) parts.push("结果：" + outcome);
      if (lesson) parts.push("经验：" + lesson);
      const res = vault.saveMemory({
        projectRoot,
        module: "pitfalls",
        kind: "experience",
        scope: scopedAgentWrite("experience", tags, flags.scope),
        title,
        content: parts.join("\n\n"),
        agent: flags.agent ? String(flags.agent) : "user",
        tags,
        supersedesId: supersedesId ? String(supersedesId) : undefined,
        rejectProtectedSupersedes: true,
      });
      if (!res?.ok) throw new Error(res?.error || "experience failed");
      stdout(`Vault experience slug=${res.item?.projectSlug || ""} id=${res.item?.id || ""} created=${!res.deduplicated}\n`);
      return 0;
    }
    if (subcommand === "write") {
      const content = flags.content != null ? String(flags.content) : flags.text != null ? String(flags.text) : "";
      let title = flags.title ? String(flags.title) : "";
      if (!content.trim()) throw new Error("缺少必填字段 content");
      if (!title.trim()) title = truncate(content.split("\n")[0], 80);
      const module = flags.module ? String(flags.module) : undefined;
      const kind = flags.kind ? String(flags.kind) : undefined;
      const tags = agentWriteTags(flags.tags);
      const res = vault.saveMemory({
        projectRoot,
        module,
        kind,
        scope: scopedAgentWrite(kind, tags, flags.scope),
        title: title.trim(),
        content,
        agent: flags.agent ? String(flags.agent) : "user",
        tags,
        supersedesId: supersedesId ? String(supersedesId) : undefined,
        rejectProtectedSupersedes: true,
      });
      if (!res?.ok) throw new Error(res?.error || "write failed");
      stdout(`Vault write slug=${res.item?.projectSlug || ""} id=${res.item?.id || ""} created=${!res.deduplicated}\n`);
      return 0;
    }
    throw new Error(
      '用法：node pc-lite.mjs <ensure | recall --query "..." | search --query "..." | experience ... | rule ... | write ... | consolidate [--dry-run]>'
    );
  } catch (err) {
    stderr(`${(err && err.message) || String(err)}\n`);
    return 1;
  }
}

if (typeof process !== "undefined" && process.argv && process.argv[1]) {
  try {
    const entry = fs.realpathSync(process.argv[1]);
    const self = fs.realpathSync(fileURLToPath(import.meta.url));
    if (entry === self || path.basename(entry) === "pc-lite.mjs" || path.basename(entry) === "pc.mjs") {
      main().then((code) => process.exit(code));
    }
  } catch {
    main().then((code) => process.exit(code)).catch(() => process.exit(1));
  }
}
