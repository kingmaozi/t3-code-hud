"use strict";

const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const PROVIDERS = {
  codex: "Codex", antigravity: "Antigravity", claude: "Claude Code",
  muse: "Muse", opencode: "OpenCode", devin: "Devin",
};
const KINDS = ["mcp", "skills", "plugins"];
const DISABLED_SKILLS_DIRNAME = ".disabled-skills";
const MAX_CONFIG_BYTES = 2 * 1024 * 1024;
const own = (obj, key) => obj != null && Object.hasOwn(obj, key);
const object = (value) => value && typeof value === "object";
const record = (value) => object(value) && !Array.isArray(value);
const entries = (value) => object(value) ? Object.entries(value) : [];
const array = (value) => Array.isArray(value) ? value : [];
const jsonText = (value) => JSON.stringify(value, null, 2) + "\n";
const eolOf = (text) => text.includes("\r\n") ? "\r\n" : "\n";
const tryRead = (read) => { try { return read(); } catch { return null; } };
const validPath = (value) => typeof value === "string" && value.length > 0 && !value.includes("\0");
const realpath = (file) => tryRead(() => fs.realpathSync(file));
const statOptions = { bigint: true, throwIfNoEntry: false };
const stat = (file) => { try { return fs.statSync(file, statOptions) ?? null; } catch { return null; } };
const lstat = (file) => { try { return fs.lstatSync(file, statOptions) ?? null; } catch { return null; } };
const filesystem = { stat, lstat, realpath };

function sameStat(a, b) {
  return a === b || Boolean(a && b && a.dev === b.dev && a.ino === b.ino &&
    a.size === b.size && a.mtimeNs === b.mtimeNs && a.ctimeNs === b.ctimeNs);
}
const taggedError = (message, props) => Object.assign(new Error(message), props);
const fingerprintOf = (st) => st ? { dev: st.dev, ino: st.ino, size: st.size, mtimeNs: st.mtimeNs, ctimeNs: st.ctimeNs } : null;
const conflictError = (file, reason) => taggedError(`检测到外部并发修改，已中止写入: ${file} (${reason})`, { code: "CONFLICT_EXTERNAL_EDIT", retryable: true, file });
const configParseError = (file, reason) => taggedError(`配置文件损坏或不可读，已保留暂存备份: ${file} (${reason})`, { code: "CONFIG_PARSE_ERROR", file });
function inside(file, roots, allowEqual = false) {
  return roots.some((root) => {
    const rel = path.relative(root, file);
    return rel ? !rel.startsWith("..") && !path.isAbsolute(rel) : allowEqual;
  });
}
function allowedRoots(...dirs) {
  return [...new Set(dirs.filter(validPath).map((dir) => realpath(dir) || path.resolve(dir)))];
}

function resolveConfig(file, roots, io = filesystem) {
  if (!validPath(file) || !roots.length) return null;
  const link = io.lstat(file);
  if (!link?.isFile() && !link?.isSymbolicLink()) return null;
  const real = io.realpath(file);
  // Watch the logical target too, since an intermediate link can be retargeted.
  if (real !== file) io.stat(file);
  return real && io.stat(real)?.isFile() && inside(real, roots) ? real : null;
}
function resolveSafeConfigFile(filePath, homeDir) {
  return validPath(homeDir) ? resolveConfig(filePath, allowedRoots(homeDir)) : null;
}

function normalizedRealpath(file) {
  for (let dir = file; ; dir = path.dirname(dir)) {
    const real = realpath(dir);
    if (real) return path.join(real, path.relative(dir, file));
    if (dir === path.dirname(dir)) return file;
  }
}
function rootsFrom(opts) {
  if (Array.isArray(opts.allowedRoots) && opts.allowedRoots.length) return opts.allowedRoots;
  return opts.homeDir ? allowedRoots(opts.homeDir) : null;
}
function writeTarget(file, roots) {
  if (!validPath(file)) throw new Error("无效的配置文件路径");
  const absolute = path.resolve(file);
  const existing = lstat(absolute);
  if (existing?.isSymbolicLink()) {
    if (!roots) throw new Error("拒绝写入符号链接配置: " + file);
    const target = resolveConfig(absolute, roots);
    if (!target) throw new Error("拒绝写入越界或循环符号链接配置: " + file);
    return [target, stat(target)];
  }
  if (existing) {
    if (!existing.isFile()) throw new Error("目标路径不是常规文件: " + file);
    const target = realpath(absolute);
    if (!target) throw new Error("无法解析目标配置路径: " + file);
    if (roots && !inside(target, roots)) throw new Error("拒绝写入越界配置路径: " + file);
    return [target, existing];
  }
  for (let dir = path.dirname(absolute); ; dir = path.dirname(dir)) {
    if (lstat(dir)) {
      const real = realpath(dir);
      if (!real) throw new Error("拒绝写入循环或无效符号链接目录: " + file);
      if (!stat(real)?.isDirectory()) throw new Error("目标父路径不是目录: " + file);
      const target = path.join(real, path.relative(dir, absolute));
      if (roots && (!inside(real, roots, true) || !inside(target, roots))) {
        throw new Error("拒绝在安全根目录外创建配置: " + file);
      }
      return [target, null];
    }
    if (dir === path.dirname(dir)) throw new Error("无法确定目标安全目录: " + file);
  }
}

function verifyCommitTarget(file, roots, final, opts) {
  const [currentTarget, currentStat] = writeTarget(file, roots);
  if (currentTarget !== final || (opts.expectedRealPath !== undefined && currentTarget !== opts.expectedRealPath)) throw conflictError(file, "realpath-drift");
  if (opts.expectedFingerprint !== undefined && !sameStat(currentStat, opts.expectedFingerprint)) throw conflictError(file, "fingerprint-mismatch");
}

function writeTextAtomic(file, content, opts = {}) {
  const roots = rootsFrom(opts);
  const [target, existing] = writeTarget(file, roots);
  if (opts.expectedRealPath !== undefined && target !== opts.expectedRealPath) throw conflictError(file, "realpath-drift");
  const dir = path.dirname(target);
  fs.mkdirSync(dir, { recursive: true, mode: opts.dirMode || 0o700 });
  const real = realpath(dir);
  if (!real) throw new Error("无法解析目标目录: " + dir);
  if (roots && !inside(real, roots, true)) throw new Error("拒绝写入越界目录: " + dir);
  const final = path.join(real, path.basename(target));
  const mode = typeof opts.mode === "number" ? opts.mode : Number((existing?.mode ?? 0o600n) & 0o777n);
  for (let attempt = 0; attempt < 8; attempt++) {
    const tmp = `${final}.t3hud.${process.pid}.${Date.now()}.${crypto.randomBytes(6).toString("hex")}.tmp`;
    let fd;
    try { fd = fs.openSync(tmp, "wx", mode); } catch (error) {
      if (error.code === "EEXIST" && attempt < 7) continue;
      throw error;
    }
    try {
      fs.writeFileSync(fd, String(content), "utf8");
      try { fs.fchmodSync(fd, mode); } catch {}
      fs.fsyncSync(fd);
      fs.closeSync(fd);
      fd = null;
      if (typeof opts.onBeforeCommit === "function") opts.onBeforeCommit({ file, target: final, tmp });
      verifyCommitTarget(file, roots, final, opts);
      fs.renameSync(tmp, final);
      return;
    } catch (error) {
      if (fd != null) tryRead(() => fs.closeSync(fd));
      tryRead(() => fs.unlinkSync(tmp));
      throw error;
    }
  }
}

function readConfig(file, st, max = MAX_CONFIG_BYTES) {
  return st?.isFile() && Number(st.size) <= max ? tryRead(() => fs.readFileSync(file, "utf8")) : null;
}
function readSnapshot(file, opts = {}) {
  const [realPath, existing] = writeTarget(file, rootsFrom(opts));
  if (!existing) return { exists: false, realPath, fingerprint: null, text: null };
  let fd;
  try {
    fd = fs.openSync(realPath, "r");
    const st = fs.fstatSync(fd, { bigint: true });
    if (!st.isFile() || Number(st.size) > (opts.maxBytes || MAX_CONFIG_BYTES)) {
      return { exists: true, realPath, fingerprint: fingerprintOf(st), text: null, error: st.isFile() ? "file-too-large" : "not-a-file" };
    }
    return { exists: true, realPath, fingerprint: fingerprintOf(st), text: fs.readFileSync(fd, "utf8") };
  } catch (error) {
    return error.code === "ENOENT" ? { exists: false, realPath, fingerprint: null, text: null }
      : { exists: true, realPath, fingerprint: fingerprintOf(existing), text: null, error: error.code || error.message };
  } finally {
    if (fd != null) tryRead(() => fs.closeSync(fd));
  }
}
function editConfig(file, enabled, opts, edit) {
  const snap = readSnapshot(file, opts);
  if (!snap.exists || snap.text == null) throw new Error("配置文件不存在或不可读");
  writeTextAtomic(file, edit(snap.text), { ...opts, expectedRealPath: snap.realPath, expectedFingerprint: snap.fingerprint });
  return { ok: true, enabled: Boolean(enabled) };
}

function redactSummary(raw) {
  return String(raw || "")
    .replace(/(\/\/)[^@\s/:]+:[^@\s/]+@/g, "$1***:***@")
    .replace(/(--?(?:api[-_]?key|token|secret|password)[=\s]+)([^\s"']+)/gi, "$1***")
    .replace(/\b((?:sk|ctx7sk|ghp|gho|Bearer)[-_A-Za-z0-9]{10,})\b/g, "***")
    .slice(0, 90);
}
function summarizeMcp(cfg) {
  if (!object(cfg)) return "";
  if (typeof cfg.url === "string") return redactSummary(cfg.url);
  const parts = Array.isArray(cfg.command) ? cfg.command : [cfg.command, ...array(cfg.args).slice(0, 2)];
  return redactSummary(parts.filter(Boolean).join(" "));
}

const stripBom = (text) => text.replace(/^\ufeff/, "");
const parseJson = (text) => {
  const value = text == null ? null : tryRead(() => JSON.parse(stripBom(text)));
  return record(value) ? value : null;
};
function parseJsonc(text) {
  if (text == null) return null;
  const clean = text.replace(/"(?:[^"\\]|\\[\s\S])*"|\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$)/g,
    (token) => token[0] === '"' ? token : "");
  return parseJson(clean.replace(/"(?:[^"\\]|\\[\s\S])*"|,(?=\s*[}\]])/g,
    (token) => token === "," ? "" : token));
}

const jsonParser = (file) => file.endsWith(".jsonc") ? parseJsonc : parseJson;

// Keep offsets into the original JSONC so native configs retain their formatting and comments.
function jsoncTree(text) {
  const lex = /[ \r\n\t]+|\/\/[^\n]*|\/\*[\s\S]*?\*\/|"(?:[^"\\]|\\[\s\S])*"|[{}\[\]:,]|[^ \r\n\t{}\[\]:,"/]+|\/(?![/*])/gy;
  const tokens = [];
  let pos = text.charCodeAt(0) === 0xfeff ? 1 : 0;
  lex.lastIndex = pos;
  while (pos < text.length) {
    const raw = lex.exec(text)?.[0];
    if (!raw) throw new Error("JSONC 记号无效");
    if (!/^(?:[ \r\n\t]|\/[/\*])/.test(raw)) tokens.push({ raw, start: pos, end: lex.lastIndex });
    pos = lex.lastIndex;
  }
  let i = 0;
  function node() {
    const token = tokens[i++];
    if (!token) throw new Error("JSONC 意外结束");
    const { raw, start, end } = token;
    if (raw !== "{" && raw !== "[") {
      if ("}],:".includes(raw)) throw new Error(`JSONC 意外的记号: ${raw}`);
      return { start, end };
    }
    const props = raw === "{" ? [] : null;
    const close = props ? "}" : "]";
    while (tokens[i]?.raw !== close) {
      const key = props ? tokens[i++] : null;
      if (props && (!key?.raw.startsWith('"') || tokens[i++]?.raw !== ":")) {
        throw new Error("JSONC 对象属性无效");
      }
      const value = node();
      const comma = tokens[i]?.raw === "," ? tokens[i++].start : -1;
      if (props) props.push({ key: JSON.parse(key.raw), start: key.start, value, comma });
      if (comma === -1) break;
    }
    const closing = tokens[i++];
    if (closing?.raw !== close) throw new Error("JSONC 容器未闭合");
    return { start, end: closing.end, props };
  }
  return tokens.length ? node() : null;
}

function editJsoncMcp(text, id, enabled) {
  const mcp = jsoncTree(text)?.props?.find((prop) => prop.key === "mcp")?.value;
  const target = mcp?.props?.find((prop) => prop.key === id)?.value;
  if (!target?.props) throw new Error(`未找到 MCP 条目: ${id}`);
  const edits = [];
  const add = (start, end, value = "") => edits.push({ start, end, value });
  const enabledProps = target.props.filter((prop) => prop.key === "enabled");
  const keep = target.props.filter((prop) => prop.key !== "disabled");
  const lineStart = (pos) => text.lastIndexOf("\n", pos - 1) + 1;
  if (enabledProps.length) {
    for (const { value } of enabledProps) add(value.start, value.end, String(enabled));
  } else {
    let insertion = ` "enabled": ${enabled}${keep.length ? "," : " "}`;
    if (text.slice(target.start, target.end).includes("\n")) {
      const ref = keep[0] || target.props[0];
      const indent = ref ? text.slice(lineStart(ref.start), ref.start) : null;
      const base = text.slice(lineStart(target.start), target.start).match(/^[ \t]*/)[0];
      const space = ref ? (lineStart(ref.start) && /^[ \t]*$/.test(indent) ? indent : "    ") : base + "  ";
      insertion = `${eolOf(text)}${space}"enabled": ${enabled}${keep.length ? "," : ""}`;
    }
    add(target.start + 1, target.start + 1, insertion);
  }
  let previous = null;
  for (const prop of target.props) {
    if (prop.key !== "disabled") {
      previous = prop;
      continue;
    }
    const end = prop.comma < 0 ? prop.value.end : prop.comma + 1;
    const startLine = lineStart(prop.start);
    const endLine = text.indexOf("\n", end) + 1 || text.length;
    const standalone = startLine > target.start && /^[ \t]*$/.test(text.slice(startLine, prop.start)) &&
      /^[ \t]*\r?\n$/.test(text.slice(end, endLine));
    add(standalone ? startLine : prop.start, standalone ? endLine : end);
    if (prop.comma < 0 && previous?.comma >= 0) add(previous.comma, previous.comma + 1);
  }
  edits.sort((a, b) => b.start - a.start || b.end - a.end);
  for (const { start, end, value } of edits) text = text.slice(0, start) + value + text.slice(end);
  const cfg = parseJsonc(text)?.mcp?.[id];
  if (cfg?.enabled !== enabled || own(cfg, "disabled")) throw new Error("JSONC 更新校验失败");
  return text;
}

function toggleJsoncMcpEnabled(filePath, id, nextEnabled, opts = {}) {
  return editConfig(filePath, nextEnabled, opts, (text) => editJsoncMcp(text, id, Boolean(nextEnabled)));
}

const TOML_QUOTED = /"(?:[^"\\]|\\[\s\S])*"|'[^']*'/y;
const TOML_KEY = /[A-Za-z0-9_-]+/y;
const TOML_ESCAPE = { b: "\b", f: "\f", n: "\n", r: "\r", t: "\t" };
const ENABLED_LINE = /^(\s*enabled\s*=\s*)(true|false)(\s*(?:#.*)?)$/;
function tomlString(raw) {
  if (raw[0] === "'") return raw.slice(1, -1);
  return raw.slice(1, -1).replace(/\\(?:u([0-9a-fA-F]{4})|U([0-9a-fA-F]{8})|([\s\S]))/g,
    (_, short, long, escape) => short || long ? String.fromCodePoint(parseInt(short || long, 16)) : TOML_ESCAPE[escape] ?? escape);
}
function matchAt(pattern, text, pos) {
  pattern.lastIndex = pos;
  return pattern.exec(text)?.[0];
}
function tomlHeader(line) {
  const text = line.trimStart();
  if (!text.startsWith("[")) return null;
  const isArray = text.startsWith("[[");
  const close = isArray ? "]]" : "]";
  const segments = [];
  let pos = isArray ? 2 : 1;
  while (pos < text.length) {
    while (text[pos] === " " || text[pos] === "\t") pos++;
    const bare = matchAt(TOML_KEY, text, pos);
    const key = bare || matchAt(TOML_QUOTED, text, pos);
    if (!key) return null;
    segments.push(bare || tomlString(key));
    pos += key.length;
    while (text[pos] === " " || text[pos] === "\t") pos++;
    if (text[pos] === ".") {
      pos++;
      continue;
    }
    if (!text.startsWith(close, pos)) return null;
    pos += close.length;
    break;
  }
  return segments.length && /^(?:#|$)/.test(text.slice(pos).trim()) ? { isArray, segments } : null;
}

function multilineEnd(line, quote, pos) {
  for (; pos < line.length; pos++) {
    if (quote === '"""' && line[pos] === "\\") pos++;
    else if (line.startsWith(quote, pos)) return pos + 3;
  }
  return -1;
}

function tomlDocument(text) {
  const lines = String(text || "").split(/\r?\n/);
  const sections = [];
  let multiline = null;
  for (const [start, line] of lines.entries()) {
    if (multiline) {
      if (multilineEnd(line, multiline, 0) >= 0) multiline = null;
      continue;
    }
    const header = tomlHeader(line);
    if (header) {
      if (sections.length) sections.at(-1).end = start;
      sections.push({ ...header, start, end: lines.length });
      continue;
    }
    for (let pos = 0; pos < line.length && line[pos] !== "#"; pos++) {
      if (line[pos] !== '"' && line[pos] !== "'") continue;
      const quote = line[pos].repeat(3);
      if (line.startsWith(quote, pos)) {
        const end = multilineEnd(line, quote, pos + 3);
        if (end < 0) {
          multiline = quote;
          break;
        }
        pos = end - 1;
      } else {
        const quoted = matchAt(TOML_QUOTED, line, pos);
        if (!quoted) break;
        pos += quoted.length - 1;
      }
    }
  }
  return { lines, sections };
}

function tomlEntries({ lines, sections }, prefix, isArray) {
  if (!prefix.length) return [];
  return sections.flatMap(({ segments, isArray: arraySection, start, end }) => {
    if (arraySection !== isArray || segments.length !== prefix.length + 1 ||
        !prefix.every((part, i) => segments[i] === part) || (isArray && segments.at(-1) !== "config")) return [];
    let enabled = true, value = null, valueLine = -1, enabledLine = -1;
    const field = isArray ? /^\s*path\s*=\s*(.+)$/ : /^\s*(?:url|command)\s*=\s*(.+)$/;
    for (let i = start + 1; i < end && (valueLine < 0 || enabledLine < 0); i++) {
      const flag = enabledLine < 0 && ENABLED_LINE.exec(lines[i]);
      if (flag) {
        enabled = flag[2] === "true";
        enabledLine = i;
      }
      const raw = valueLine < 0 && field.exec(lines[i])?.[1]?.trimStart();
      const quoted = raw && matchAt(TOML_QUOTED, raw, 0);
      if (quoted && /^(?:#|$)/.test(raw.slice(quoted.length).trim())) {
        value = tomlString(quoted);
        valueLine = i;
      }
    }
    return [{ key: segments.at(-1), start, end, enabled, value, valueLine, enabledLine }];
  });
}

const tableEntries = (doc, prefix) => tomlEntries(doc, String(prefix || "").split(".").filter(Boolean), false);
const skillEntries = (doc) => tomlEntries(doc, ["skills"], true);
function parseTomlTables(text, prefix) {
  return tableEntries(tomlDocument(text), prefix).map(({ key, start, end, enabled, value }) =>
    ({ key, start, end, enabled, summary: redactSummary(value) }));
}
function parseCodexSkillsConfig(text) {
  return skillEntries(tomlDocument(text)).map(({ value, enabled, start, end, valueLine, enabledLine }) =>
    ({ path: value, enabled, start, end, pathLineIndex: valueLine, enabledLineIndex: enabledLine }));
}
function editTomlFlags(lines, matches, enabled, isSkill = false) {
  for (const { start, enabledLine, valueLine } of matches.reverse()) {
    if (enabledLine >= 0) {
      lines[enabledLine] = lines[enabledLine].replace(ENABLED_LINE, (_, before, flag, after) => before + enabled + after);
    } else {
      lines.splice((isSkill && valueLine >= 0 ? valueLine : start) + 1, 0, "enabled = " + enabled);
    }
  }
}

function toggleTomlTableEnabled(filePath, prefix, key, nextEnabled, opts = {}) {
  return editConfig(filePath, nextEnabled, opts, (text) => {
    const updated = editTomlTable(text, prefix, key, Boolean(nextEnabled));
    if (updated == null) throw new Error("未找到配置项: " + prefix + "." + key);
    return updated;
  });
}

function skillLocation(rawPath, home) {
  home ||= os.homedir();
  const raw = String(rawPath || "");
  const expanded = raw === "~" ? home : /^~[/\\]/.test(raw) ? path.join(home, raw.slice(2)) : raw;
  const resolved = path.resolve(expanded);
  return path.basename(resolved) === "SKILL.md" ? resolved : path.join(resolved, "SKILL.md");
}

function skillKeys(raw, home, resolve = realpath) {
  if (typeof raw !== "string" || !raw) return [];
  const md = skillLocation(raw, home);
  const dir = path.dirname(md);
  const realMd = resolve(md);
  return [...new Set([dir, resolve(dir) || normalizedRealpath(dir), ...(realMd ? [path.dirname(realMd)] : [])])];
}

function toggleCodexSkillConfig(filePath, skillPath, nextEnabled, opts = {}) {
  return editConfig(filePath, nextEnabled, opts, (text) => {
    const doc = tomlDocument(text);
    const keys = new Set(skillKeys(skillPath, opts.homeDir));
    const matches = skillEntries(doc).filter(({ value }) => skillKeys(value, opts.homeDir).some((key) => keys.has(key)));
    const enabled = Boolean(nextEnabled);
    const eol = eolOf(text);
    if (matches.length) {
      editTomlFlags(doc.lines, matches, enabled, true);
      return doc.lines.join(eol);
    }
    const trimmed = text.replace(/(?:\r?\n)+$/, "");
    const quoted = '"' + skillLocation(skillPath, opts.homeDir).replace(/[\\"\b\f\n\r\t]/g,
      (ch) => ({ "\b": "\\b", "\f": "\\f", "\n": "\\n", "\r": "\\r", "\t": "\\t" })[ch] || "\\" + ch) + '"';
    const block = ["[[skills.config]]", "path = " + quoted, "enabled = " + enabled, ""].join(eol);
    return trimmed ? trimmed + eol + eol + block : block;
  });
}

function skillFrontmatter(md, st) {
  const head = st?.isFile() ? tryRead(() => {
    const fd = fs.openSync(md, "r");
    try {
      const buf = Buffer.alloc(Math.min(Number(st.size), 4096));
      return buf.subarray(0, fs.readSync(fd, buf, 0, buf.length, 0)).toString("utf8");
    } finally {
      fs.closeSync(fd);
    }
  }) : "";
  const fm = head?.match(/^---\r?\n([\s\S]*?)\r?\n---/)?.[1] || "";
  const field = (key) => (fm.match(key)?.[1] || "").trim().replace(/^["']|["']$/g, "");
  return { name: field(/^name:\s*(.+)$/m), description: field(/^description:\s*(.+)$/m).slice(0, 140) };
}

const byEnabled = (a, b) => Number(b.enabled) - Number(a.enabled) || a.name.localeCompare(b.name);
const row = (id, enabled, description, name = id) => ({ id, name, description, enabled });
function catalogRow(id, enabled) {
  const [name, ...catalog] = id.split("@");
  return row(id, enabled, catalog.join("@"), name || id);
}
function codexResources(text) {
  const doc = tomlDocument(text);
  const mcp = tableEntries(doc, "mcp_servers").map(({ key, enabled, value }) => row(key, enabled, redactSummary(value)));
  const plugins = tableEntries(doc, "plugins").map(({ key, enabled }) => catalogRow(key, enabled));
  return { mcp, plugins, skills: skillEntries(doc) };
}

function mergeFiles(rows) {
  const merged = new Map();
  for (const item of rows) {
    const previous = merged.get(item.id);
    if (!previous) {
      merged.set(item.id, { ...item, sourceFiles: [item.sourceFile] });
      continue;
    }
    if (!previous.sourceFiles.includes(item.sourceFile)) previous.sourceFiles.push(item.sourceFile);
    if (item.enabled && !previous.enabled) {
      previous.enabled = true;
      previous.sourceFile = item.sourceFile;
      if (item.description) previous.description = item.description;
    } else if (!previous.description) previous.description = item.description;
    if (previous.readonly && !item.readonly) previous.readonly = false;
  }
  return [...merged.values()].sort(byEnabled);
}
function jsonMcpRows(provider, obj) {
  const openCode = provider === "opencode";
  const servers = obj?.[openCode ? "mcp" : "mcpServers"];
  const disabled = new Set(openCode ? [] : array(obj?.disabledMcpjsonServers).map(String));
  return (record(servers) ? entries(servers) : []).filter(([, cfg]) => object(cfg)).map(([id, cfg]) => ({
    ...row(id, cfg.disabled !== true && cfg.enabled !== false && !disabled.has(id), summarizeMcp(cfg)),
    ...(openCode ? { readonly: false } : {}),
  }));
}

const pluginRows = {
  claude: (obj) => entries(obj?.enabledPlugins).map(([id, value]) => catalogRow(id, value !== false)),
  muse: (obj) => (record(obj?.plugins) ? entries(obj.plugins) : []).filter(([, item]) => object(item)).map(([id, item]) => {
    const name = typeof item.display_name === "string" ? item.display_name.trim() || id : id;
    const desc = typeof item.description === "string" ? item.description.trim().slice(0, 140) : "";
    return row(id, item.enabled !== false, desc || (item.version ? "v" + item.version : ""), name);
  }),
  opencode: (obj) => (Array.isArray(obj?.plugin) ? obj.plugin : array(obj?.plugins))
    .filter((value) => typeof value === "string" && value.trim()).map((value) => {
      const id = value.trim();
      const name = id.split("@")[0] || id;
      return { ...row(id, true, redactSummary(id.includes("@") ? id.slice(name.length + 1) : ""), name), readonly: true };
    }),
  devin: (obj) => array(obj?.resolved).filter((item) => typeof item?.name === "string" && item.name.trim()).map((item) => ({
    ...row(item.name.trim(), true, [item.spec?.source, item.version_dir && "v" + item.version_dir].filter(Boolean).join(" · ")),
    readonly: true,
  })),
};

function memo(cache, key, read) {
  if (!cache.has(key)) cache.set(key, read(key));
  return cache.get(key);
}
function statCache(cache, key, stamps, read) {
  const cached = cache.get(key);
  if (cached && stamps.every((st, i) => sameStat(st, cached.stamps[i]))) return cached.value;
  const value = read();
  cache.set(key, { stamps, value });
  return value;
}

function callContext() {
  const stats = new Map(), links = new Map(), reals = new Map();
  return {
    stats, links, skills: new Map(),
    stat: (file) => memo(stats, file, stat),
    lstat: (file) => memo(links, file, lstat),
    realpath: (file) => memo(reals, file, realpath),
  };
}
function snapshotValid({ watched }) {
  return watched.every(({ file, fingerprint, read }) => sameStat(fingerprint, read(file)));
}

function cloneSnapshot({ providers }) {
  return { ok: true, providers: providers.map((p) => ({
    ...p, counts: { ...p.counts },
    mcp: p.mcp.map((item) => ({ ...item, sourceFiles: item.sourceFiles.slice() })),
    skills: p.skills.map((item) => ({ ...item, sourceDirs: item.sourceDirs.slice() })),
    plugins: p.plugins.map((item) => ({ ...item, sourceFiles: item.sourceFiles.slice() })),
  })) };
}

function verifySafeSkillRoot(dir, roots) {
  const real = lstat(dir) && realpath(dir);
  if (!real || !stat(real)?.isDirectory() || !inside(real, roots)) throw new Error("拒绝操作越界或无效的技能目录: " + dir);
  return real;
}
function verifyDisabledSkillsDir(safeDir, roots, create) {
  const disDir = path.join(safeDir, DISABLED_SKILLS_DIRNAME);
  let st = lstat(disDir);
  if (!st) {
    if (!create) return null;
    fs.mkdirSync(disDir, { mode: 0o700 });
    st = lstat(disDir);
  }
  const real = st && !st.isSymbolicLink() && st.isDirectory() ? realpath(disDir) : null;
  if (!real || real !== disDir || !inside(real, roots)) throw new Error("拒绝操作非真实或越界的停用技能目录: " + disDir);
  return real;
}
function verifySkillEntry(src, roots) {
  const st = lstat(src);
  if (!st || (!st.isDirectory() && !st.isSymbolicLink())) throw new Error("目标技能条目不存在或不是目录/符号链接: " + src);
  const real = realpath(src);
  if (!real || !stat(real)?.isDirectory() || !inside(real, roots)) throw new Error("拒绝移动越界或无效的技能条目: " + src);
}
function moveSkillEntry(dir, id, enabled, roots) {
  const safeDir = verifySafeSkillRoot(dir, roots);
  let safeDisDir = verifyDisabledSkillsDir(safeDir, roots, false);
  const activePath = path.join(safeDir, id);
  const src = enabled ? (safeDisDir && path.join(safeDisDir, id)) : activePath;
  if (!src || !lstat(src) || (enabled ? lstat(activePath) : safeDisDir && lstat(path.join(safeDisDir, id)))) return false;
  verifySkillEntry(src, roots);
  if (!enabled && !safeDisDir) safeDisDir = verifyDisabledSkillsDir(safeDir, roots, true);
  const dest = enabled ? activePath : path.join(safeDisDir, id);
  if (lstat(dest)) return false;
  fs.renameSync(src, dest);
  return true;
}

function createProviderResourcesManager({ homeDir = os.homedir(), xdgConfigHome, xdgDataHome, stashFile, onBeforeCommit } = {}) {
  const home = path.resolve(homeDir);
  const localHome = home === path.resolve(os.homedir());
  const xdg = (explicit, env, fallback) => path.resolve(explicit || (localHome && process.env[env]) || path.join(home, fallback));
  const config = xdg(xdgConfigHome, "XDG_CONFIG_HOME", ".config");
  const data = xdg(xdgDataHome, "XDG_DATA_HOME", ".local/share");
  const stashPath = path.resolve(stashFile || path.join(home, ".t3/hub/disabled-cli-mcps.json"));
  const extras = [xdgConfigHome && config, xdgDataHome && data];
  const roots = allowedRoots(home, ...extras);
  const stashRoots = stashFile ? allowedRoots(home, ...extras, path.dirname(stashPath)) : roots;
  const writeOpts = { homeDir: home, allowedRoots: roots, ...(typeof onBeforeCommit === "function" ? { onBeforeCommit } : {}) };
  const files = new Map(), dirs = new Map(), frontmatter = new Map(), matchKeys = new Map();
  let snapshot = null;

  function read(file, parser, ctx, rootsForFile = roots) {
    const real = resolveConfig(file, rootsForFile, ctx);
    if (!real) return null;
    const fileEntry = statCache(files, real, [ctx.stat(real)], () => ({
      text: readConfig(real, ctx.stat(real)), parsed: new Map(),
    }));
    return memo(fileEntry.parsed, parser, (parse) => parse(fileEntry.text));
  }

  function listDirs(dir, ctx) {
    const st = ctx.stat(dir);
    if (!st?.isDirectory()) return [];
    return statCache(dirs, dir, [st], () => array(tryRead(() => fs.readdirSync(dir, { withFileTypes: true })))
      .filter((item) => !item.name.startsWith(".") && (item.isDirectory() || item.isSymbolicLink())));
  }

  function discover(ctx) {
    const at = (base, ...names) => names.map((name) => path.join(base, name));
    const inHome = (...names) => at(home, ...names);
    const instances = (driver) => {
      const dir = path.join(home, ".t3/userdata/providers", driver);
      return listDirs(dir, ctx).map((item) => path.join(dir, item.name));
    };
    const codex = instances("codex"), agy = instances("antigravity"), claude = instances("claudeAgent"), muse = instances("muse");
    const shared = path.join(home, ".agents/skills");
    const layouts = {
      codex: {
        mcp: [...inHome(".codex/config.toml"), ...codex.flatMap((dir) => at(dir, "config.toml"))],
        skills: [...inHome(".codex/skills"), shared, ...codex.flatMap((dir) => at(dir, "skills"))],
      },
      antigravity: {
        mcp: [...agy.flatMap((dir) => at(dir, "config/mcp_config.json")), ...inHome(".gemini/antigravity/mcp_config.json")],
        skills: [...agy.flatMap((dir) => at(dir, "config/skills")), ...inHome(".gemini/antigravity/skills")],
      },
      claude: {
        mcp: [...inHome(".claude/mcp.json", ".claude.json", ".claude/settings.json"),
          ...claude.flatMap((dir) => at(dir, "mcp.json", ".claude.json", "settings.json"))],
        skills: [...inHome(".claude/skills"), ...claude.flatMap((dir) => at(dir, "skills"))],
        plugins: [...inHome(".claude/settings.json"), ...claude.flatMap((dir) => at(dir, "settings.json"))],
      },
      muse: {
        mcp: [...at(config, "muse/settings.json", "muse/mcp.json"), ...inHome(".muse/mcp.json", ".muse/settings.json"),
          ...muse.flatMap((dir) => at(dir, "settings.json", "mcp.json"))],
        skills: [...at(config, "muse/skills"), shared, ...inHome(".muse/skills"), ...muse.flatMap((dir) => at(dir, "skills"))],
        plugins: [...at(data, "muse/plugins/installed.json"), ...inHome(".muse/plugins/installed.json"),
          ...muse.flatMap((dir) => at(dir, "plugins/installed.json"))],
      },
      opencode: {
        mcp: [...at(config, "opencode/opencode.json", "opencode/opencode.jsonc"), ...inHome(".opencode/opencode.json", ".opencode/opencode.jsonc")],
        skills: [...at(config, "opencode/skills"), ...inHome(".opencode/skills")],
      },
      devin: {
        mcp: [...at(config, "devin/mcp_config.json"), ...inHome(".devin/mcp_config.json")],
        skills: [...at(config, "devin/skills"), ...inHome(".devin/skills"), ...at(data, "devin/skills"), shared],
        plugins: at(data, "devin/cli/plugins/lock.json"),
      },
    };
    const cache = path.join(data, "devin/cli/plugins/cache");
    const readonly = listDirs(cache, ctx).flatMap(({ name }) => {
      const pkg = path.join(cache, name);
      return listDirs(pkg, ctx).map((version) => path.join(pkg, version.name, "skills"));
    });
    const safeFiles = (paths) => {
      const logicalByReal = new Map();
      for (const file of paths) {
        const real = resolveConfig(file, roots, ctx);
        if (real && !logicalByReal.has(real)) logicalByReal.set(real, file);
      }
      return [...logicalByReal.values()];
    };
    const existing = (paths) => [...new Set(paths)].filter((dir) => {
      if (!ctx.stat(dir)?.isDirectory()) return false;
      const real = ctx.realpath(dir);
      if (real && real !== dir) ctx.lstat(dir);
      return Boolean(real && inside(real, roots));
    });
    for (const [id, layout] of Object.entries(layouts)) {
      layout.mcp = safeFiles(layout.mcp);
      layout.plugins = layout.plugins ? safeFiles(layout.plugins) : (id === "codex" || id === "opencode" ? layout.mcp : []);
      layout.skills = existing(layout.skills);
    }
    layouts.devin.readonly = existing(readonly);
    return layouts;
  }

  function cachedSkillKeys(raw, ctx) {
    const md = skillLocation(raw, home);
    const dir = path.dirname(md);
    const st = ctx.stat(md);
    const stamps = [st, ctx.stat(path.dirname(dir)), st ? null : ctx.stat(dir)];
    return statCache(matchKeys, md, stamps, () => skillKeys(md, home, ctx.realpath));
  }

  function scannedSkills(dir, ctx) {
    return memo(ctx.skills, dir, () => {
      const items = new Map();
      const disabledDir = path.join(dir, DISABLED_SKILLS_DIRNAME);
      for (const root of [dir, disabledDir]) {
        if (root === disabledDir && ctx.stat(root)?.isDirectory()) {
          const dl = ctx.lstat(root);
          if (!dl || dl.isSymbolicLink() || !dl.isDirectory()) continue;
        }
        for (const item of listDirs(root, ctx)) {
          const id = item.name;
          if (items.has(id)) continue;
          const full = path.join(root, id);
          const md = path.join(full, "SKILL.md");
          if (item.isSymbolicLink()) ctx.lstat(full);
          const st = ctx.stat(md);
          const fm = statCache(frontmatter, md, [st], () => skillFrontmatter(md, st));
          items.set(id, { id, name: fm.name || id, description: fm.description, active: root === dir });
        }
      }
      return [...items.values()];
    });
  }

  function collectSkills(provider, { skills, readonly = [] }, ctx, indexes) {
    const merged = new Map(), disabled = new Set();
    for (const [directories, isReadonly] of [[skills, false], [readonly, true]]) {
      for (const dir of directories) {
        for (const { id, name, description, active } of scannedSkills(dir, ctx)) {
          const keys = indexes.length ? cachedSkillKeys(path.join(dir, id), ctx) : [];
          if (indexes.some((index) => keys.map((key) => index.get(key)).find((flag) => flag !== undefined) === false)) disabled.add(id);
          const item = merged.get(id);
          if (item) {
            if (!item.sourceDirs.includes(dir)) item.sourceDirs.push(dir);
            item.enabled ||= active;
            item.description ||= description;
          } else {
            merged.set(id, { id, name, description, enabled: active, provider, kind: "skills",
              sourceDir: dir, sourceDirs: [dir], ...(isReadonly ? { readonly: true } : {}) });
          }
        }
      }
    }
    for (const id of disabled) merged.get(id).enabled = false;
    return [...merged.values()].sort(byEnabled);
  }

  function save(file, text, opts = writeOpts) {
    writeTextAtomic(file, text, opts);
    snapshot = null;
  }
  const stashOpts = { allowedRoots: stashRoots, mode: 0o600, dirMode: 0o700 };
  function readStashSnapshot() {
    const snap = readSnapshot(stashPath, stashOpts);
    if (!snap.exists) return { ...snap, data: {} };
    const parsed = snap.text != null ? parseJson(snap.text) : null;
    if (!parsed) throw configParseError(stashPath, snap.error || "暂存文件 JSON 损坏");
    return { ...snap, data: parsed };
  }
  const saveStash = (stash, snap) => save(stashPath, jsonText(stash), snap ? {
    ...stashOpts, expectedRealPath: snap.realPath, expectedFingerprint: snap.fingerprint,
  } : stashOpts);
  const claudeEntry = (stash, file, id) => {
    const entry = own(stash[file], id) && stash[file][id];
    return entry?.provider === "claude" ? entry : null;
  };
  function removeStashEntry(stash, file, id) {
    if (!claudeEntry(stash, file, id)) return;
    delete stash[file][id];
    if (!Object.keys(stash[file]).length) delete stash[file];
  }

  function claudeStashedRows(files, rows, ctx) {
    const activeByFile = new Map();
    for (const item of rows) {
      const real = item.enabled && ctx.realpath(item.sourceFile);
      if (real) (activeByFile.get(real) || activeByFile.set(real, new Set()).get(real)).add(item.id);
    }
    const logical = new Map(files.map((file) => [ctx.realpath(file), file]));
    const stash = read(stashPath, parseJson, ctx, stashRoots) || {};
    let next;
    for (const [file, servers] of entries(stash)) {
      if (!record(servers)) continue;
      const canonical = ctx.realpath(file) || file;
      const activeHere = activeByFile.get(canonical);
      for (const [id, entry] of entries(servers)) {
        if (entry?.provider !== "claude") continue;
        if (activeHere?.has(id) && entry.pendingSync !== true) {
          next ??= tryRead(readStashSnapshot);
          if (next && claudeEntry(next.data, file, id)?.pendingSync !== true) removeStashEntry(next.data, file, id);
        } else {
          rows.push({ ...row(id, false, summarizeMcp(entry.config)), kind: "mcp", provider: "claude", sourceFile: logical.get(canonical) || file });
        }
      }
    }
    if (next) {
      try { saveStash(next.data, next); } catch (err) { if (err.code !== "CONFLICT_EXTERNAL_EDIT") throw err; }
    }
  }

  function listProviderResources() {
    if (snapshot && snapshotValid(snapshot)) return cloneSnapshot(snapshot.result);
    const ctx = callContext();
    const layouts = discover(ctx);
    const providers = Object.entries(PROVIDERS).map(([id, label]) => {
      const layout = layouts[id];
      const codex = id === "codex";
      const indexes = codex ? layout.mcp.map((file) => {
        const index = new Map();
        for (const { value, enabled } of read(file, codexResources, ctx)?.skills || []) {
          if (value) for (const key of cachedSkillKeys(value, ctx)) index.set(key, enabled);
        }
        return index;
      }).filter((index) => index.size) : [];
      const collect = (kind, decode) => layout[kind].flatMap((file) => {
        const obj = read(file, codex ? codexResources : jsonParser(file), ctx);
        return (codex ? obj?.[kind] || [] : decode(obj)).map((item) => ({ ...item, provider: id, kind, sourceFile: file }));
      });
      const mcp = collect("mcp", (obj) => jsonMcpRows(id, obj));
      if (id === "claude") claudeStashedRows(layout.mcp, mcp, ctx);
      const plugins = collect("plugins", pluginRows[id]);
      const result = { id, label, mcp: mergeFiles(mcp), skills: collectSkills(id, layout, ctx, indexes), plugins: mergeFiles(plugins) };
      return { ...result, counts: Object.fromEntries(KINDS.map((kind) => [kind, result[kind].length])) };
    });
    const result = { ok: true, providers };
    const watches = (stamps, read) => Array.from(stamps, ([file, fingerprint]) => ({ file, fingerprint, read }));
    snapshot = { watched: [...watches(ctx.stats, stat), ...watches(ctx.links, lstat)], result };
    return cloneSnapshot(result);
  }

  function validateSource(requested, files, extra = []) {
    if (!requested) return true;
    const absolute = path.resolve(requested);
    const real = resolveConfig(absolute, roots);
    if (real) return [...files, ...extra].some((file) => path.resolve(file) === absolute || resolveConfig(file, roots) === real);
    if (!extra.length) return false;
    const normalized = normalizedRealpath(absolute);
    return inside(normalized, roots) && extra.some((file) => path.resolve(file) === absolute ||
      normalizedRealpath(path.resolve(file)) === normalized);
  }

  function toggleSkills(layouts, provider, id, enabled, payload) {
    const active = (dir) => path.join(dir, id);
    const inactive = (dir) => path.join(dir, DISABLED_SKILLS_DIRNAME, id);
    const hasSkill = (dir) => lstat(active(dir)) || lstat(inactive(dir));
    const requested = payload.sourceDir ? path.resolve(payload.sourceDir) : null;
    const primary = layouts[provider].skills;
    const requestedDir = requested ? primary.find((dir) => dir === requested || (realpath(dir) && realpath(dir) === realpath(requested))) : null;
    if ((requested && (!requestedDir || !hasSkill(requestedDir))) || !primary.some(hasSkill)) {
      throw new Error("未找到该提供方的技能目录或条目");
    }
    const syncedFiles = new Set(), syncedProviders = [];
    const syncAll = payload.syncAllProviders === true;
    const targets = [provider, ...(syncAll ? Object.keys(PROVIDERS).filter((item) => item !== provider) : [])];
    for (const target of targets) {
      const directories = (target === provider && !syncAll && requestedDir) ? [requestedDir] : layouts[target].skills.filter(hasSkill);
      if (!directories.length) continue;
      syncedProviders.push(PROVIDERS[target]);
      const codexFiles = target === "codex" ? layouts.codex.mcp : [];
      for (const dir of directories) {
        if ((!codexFiles.length || (enabled && !lstat(active(dir)))) && moveSkillEntry(dir, id, enabled, roots)) snapshot = null;
        for (const file of codexFiles) {
          toggleCodexSkillConfig(file, path.join(active(dir), "SKILL.md"), enabled, writeOpts);
          snapshot = null;
          syncedFiles.add(file);
        }
      }
    }
    if (!syncedProviders.length) throw new Error(enabled ? "未找到已停用的技能目录" : "未找到该技能目录");
    return { ok: true, enabled, syncedFiles: [...syncedFiles], syncedProviders };
  }

  function toggleClaude(files, id, enabled, requested) {
    const initialStash = readStashSnapshot().data;
    const stashed = Object.keys(initialStash).filter((file) => claudeEntry(initialStash, file, id));
    if (!validateSource(requested, files, stashed)) throw new Error("未找到 Claude Code MCP 配置文件");
    const targets = new Map(files.map((file) => [resolveConfig(file, roots), file]));
    targets.delete(null);
    if (enabled) for (const real of stashed) if (!targets.has(real)) targets.set(real, null);
    const syncedFiles = [], failedFiles = [], failures = [];
    let firstError = null, matched = 0;
    const fail = (file, err) => {
      firstError ??= err;
      failedFiles.push(file);
      failures.push({ file, code: err.code || "WRITE_FAILED", message: err.message });
    };
    const updateStash = (mutate) => {
      const s = readStashSnapshot();
      mutate(s.data);
      saveStash(s.data, s);
    };
    for (const [real, logical] of targets) {
      const file = logical || real;
      let snap;
      try { snap = readSnapshot(file, writeOpts); } catch (err) { fail(file, err); continue; }
      const entry = claudeEntry(readStashSnapshot().data, real, id);
      let obj = {};
      if (snap.exists) {
        obj = snap.text != null ? parseJson(snap.text) : null;
        if (!obj) {
          if (entry || !enabled || (requested && path.resolve(requested) === path.resolve(file))) {
            fail(file, configParseError(file, snap.error || "JSON 解析失败"));
          }
          continue;
        }
        if (own(obj, "mcpServers") && obj.mcpServers !== undefined && !record(obj.mcpServers)) {
          fail(file, configParseError(file, "mcpServers 字段不是对象"));
          continue;
        }
      } else if (!(enabled && entry)) continue;
      const cfg = serverConfig(obj, "mcpServers", id);
      if (!cfg && !(enabled && entry)) continue;
      matched++;
      const next = { ...obj, mcpServers: { ...obj.mcpServers } };
      if (enabled) {
        next.mcpServers[id] = cleanClaude(logical && cfg ? cfg : entry.config);
      } else {
        try {
          updateStash((data) => {
            data[real] = { ...data[real], [id]: { provider: "claude", config: cleanClaude(cfg), disabledAt: new Date().toISOString(), pendingSync: true } };
          });
        } catch (err) { fail(file, err); continue; }
        delete next.mcpServers[id];
      }
      try {
        save(file, jsonText(logical ? clearDisabled(next, id) : next), { ...writeOpts, expectedRealPath: snap.realPath, expectedFingerprint: snap.fingerprint });
        syncedFiles.push(file);
      } catch (err) { fail(file, err); continue; }
      try {
        if (enabled) { if (entry) updateStash((data) => removeStashEntry(data, real, id)); }
        else updateStash((data) => { if (claudeEntry(data, real, id)) delete data[real][id].pendingSync; });
      } catch (err) { fail(file, err); }
    }
    if (firstError) throw Object.assign(firstError, { partial: syncedFiles.length > 0, syncedFiles, failedFiles, failures });
    if (!matched && (enabled || !stashed.length)) throw new Error("未找到 MCP 条目: " + id);
    return syncedFiles;
  }

  function toggleProviderResource(payload = {}) {
    const provider = String(payload.provider || "").trim().toLowerCase();
    const kind = String(payload.kind || "").trim().toLowerCase();
    const id = String(payload.id || "").trim();
    const enabled = Boolean(payload.enabled);
    if (!own(PROVIDERS, provider)) throw new Error("不支持的提供方: " + provider);
    if (!KINDS.includes(kind)) throw new Error("不支持的资源类型: " + kind);
    if (!validPath(id) || id.includes("..")) throw new Error("无效的资源标识");
    if (kind === "skills" && (id === "." || /[/\\]/.test(id))) throw new Error("无效的技能名称");

    const layouts = discover(callContext());
    if (kind === "skills") return toggleSkills(layouts, provider, id, enabled, payload);
    const finish = (syncedFiles) => ({ ok: true, enabled, syncedFiles, syncedProviders: [PROVIDERS[provider]] });
    const files = layouts[provider][kind];
    if (kind === "mcp" && provider === "claude") return finish(toggleClaude(files, id, enabled, payload.sourceFile));
    const rule = EDITORS[provider]?.[kind] || (kind === "mcp" ? STANDARD_MCP : null);
    if (!rule) throw new Error("当前提供方暂不支持切换该资源类型");
    if (!files.length || !validateSource(payload.sourceFile, files)) throw new Error(rule.missingFile);
    const syncedFiles = [];
    for (const file of files) {
      const snap = readSnapshot(file, writeOpts);
      if (!snap.exists || snap.text == null) continue;
      const updated = rule.edit(snap.text, id, enabled, file);
      if (updated == null) continue;
      try {
        save(file, updated, { ...writeOpts, expectedRealPath: snap.realPath, expectedFingerprint: snap.fingerprint });
      } catch (err) {
        throw syncedFiles.length ? Object.assign(err, { partial: true, syncedFiles, failedFiles: [file] }) : err;
      }
      syncedFiles.push(file);
    }
    if (!syncedFiles.length) throw new Error(rule.missing + id);
    return finish(syncedFiles);
  }

  return { listProviderResources, toggleProviderResource };
}

function cleanClaude(cfg) {
  const result = JSON.parse(JSON.stringify(cfg));
  if (object(result)) {
    delete result.disabled;
    if (result.enabled === false) delete result.enabled;
  }
  return result;
}
function clearDisabled(obj, id) {
  if (Array.isArray(obj.disabledMcpjsonServers)) obj.disabledMcpjsonServers = obj.disabledMcpjsonServers.filter((value) => value !== id);
  return obj;
}
function serverConfig(obj, key, id) {
  const map = obj?.[key];
  return own(map, id) && object(map[id]) ? map[id] : null;
}

const STANDARD_MCP = {
  missingFile: "未找到该提供方的 MCP 配置文件", missing: "未找到 MCP 条目: ",
  edit(text, id, enabled) {
    const obj = parseJson(text), cfg = serverConfig(obj, "mcpServers", id);
    if (!cfg) return null;
    const next = { ...cfg };
    if (enabled) {
      delete next.disabled;
      if (next.enabled === false) next.enabled = true;
      clearDisabled(obj, id);
    } else {
      next.disabled = true;
    }
    obj.mcpServers = { ...obj.mcpServers, [id]: next };
    return jsonText(obj);
  },
};

function editTomlTable(text, prefix, id, enabled) {
  const doc = tomlDocument(text);
  const matches = tableEntries(doc, prefix).filter((item) => item.key === id);
  if (!matches.length) return null;
  editTomlFlags(doc.lines, matches, enabled);
  return doc.lines.join(eolOf(text));
}
const tomlEditor = (prefix) => ({
  missingFile: "未找到 Codex 配置文件", missing: "未找到配置项: " + prefix + ".",
  edit: (text, id, enabled) => editTomlTable(text, prefix, id, enabled),
});
function pluginEditor(missingFile, key, change) {
  return { missingFile, missing: "未找到插件条目: ", edit(text, id, enabled) {
    const obj = parseJson(text);
    const plugins = obj?.[key];
    if (!own(plugins, id) || (key === "plugins" && !object(plugins[id]))) return null;
    return jsonText({ ...obj, [key]: { ...plugins, [id]: change(plugins[id], enabled) } });
  } };
}

const EDITORS = {
  codex: { mcp: tomlEditor("mcp_servers"), plugins: tomlEditor("plugins") },
  claude: { plugins: pluginEditor("未找到 Claude Code 配置文件", "enabledPlugins", (_, enabled) => enabled) },
  muse: { plugins: pluginEditor("未找到 Muse 插件配置文件", "plugins", (entry, enabled) => ({ ...entry, enabled })) },
  opencode: { mcp: { missingFile: "未找到 OpenCode 配置文件", missing: "未找到 MCP 条目: ",
    edit: (text, id, enabled, file) => serverConfig(jsonParser(file)(text), "mcp", id) ? editJsoncMcp(text, id, enabled) : null,
  } },
};

module.exports = {
  createProviderResourcesManager, parseTomlTables, toggleTomlTableEnabled, parseCodexSkillsConfig,
  toggleCodexSkillConfig, toggleJsoncMcpEnabled, resolveSafeConfigFile, DISABLED_SKILLS_DIRNAME,
};
