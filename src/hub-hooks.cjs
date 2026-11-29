"use strict";
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { execFileSync } = require("node:child_process");

const EVENTS = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SubagentStop"];
const SCOPES = ["global", "project", "off"];
const MARK = "_t3HubHookId";
const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
const quote = s => "'" + String(s).replace(/'/g, "'\\''") + "'";
const quotePath = s => '"' + String(s).replace(/[\\"$`]/g, "\\$&") + '"';
const mkdir = dir => fs.mkdirSync(dir, { recursive: true });
function readJson(file, fallback) {
  try {
    const value = JSON.parse(fs.readFileSync(file, "utf8"));
    if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("expected object");
    return value;
  } catch (error) {
    if (error.code === "ENOENT") return fallback;
    throw new Error(`Cannot safely merge ${file}: ${error.message}`);
  }
}
function atomic(file, text) {
  mkdir(path.dirname(file));
  const tmp = `${file}.tmp-${process.pid}-${Math.random().toString(16).slice(2)}`;
  try { fs.writeFileSync(tmp, text, { mode: 0o600 }); fs.renameSync(tmp, file); }
  finally { try { fs.unlinkSync(tmp); } catch {} }
}
function backupOnce(file) {
  if (!fs.existsSync(file)) return;
  try { fs.copyFileSync(file, file + ".bak-t3hub", fs.constants.COPYFILE_EXCL); }
  catch (error) { if (error.code !== "EEXIST") throw error; }
}
function validateScope(scope, projectRoot) {
  if (!SCOPES.includes(scope)) throw new Error("invalid hook scope");
  if (scope === "project" && (typeof projectRoot !== "string" || !path.isAbsolute(projectRoot))) throw new Error("projectRoot required for project hook");
}
function validateHook(item) {
  if (typeof item.id !== "string" || !/^[a-zA-Z0-9][a-zA-Z0-9._:-]{0,200}$/.test(item.id)) throw new Error("invalid hook id");
  if (!Array.isArray(item.events) || !item.events.length || item.events.some(e => !EVENTS.includes(e))) throw new Error("invalid hook event");
  if (item.matcher != null && typeof item.matcher !== "string") throw new Error("invalid hook matcher");
  if (item.matcher && item.matcher !== "*") { try { new RegExp(item.matcher); } catch { throw new Error("invalid hook matcher"); } }
  if (item.handlers) {
    if (!Array.isArray(item.handlers) || !item.handlers.length) throw new Error("hook handlers required");
    for (const h of item.handlers) {
      if (!h || !["command", "prompt", "agent", "http", "mcp_tool"].includes(h.type)) throw new Error("invalid plugin hook handler");
      if (h.type === "command" && (typeof h.command !== "string" || !h.command.trim())) throw new Error("hook command required");
    }
  } else if (typeof item.command !== "string" || !item.command.trim()) throw new Error("hook command required");
  validateScope(item.scope, item.projectRoot);
}

function createHooksManager({ homeDir = process.env.HOME || os.homedir(), hubDir = process.env.T3_HUB_DIR || path.join(homeDir, ".t3", "hub"), binDir = path.join(homeDir, ".t3", "bin") } = {}) {
  const statePath = path.join(hubDir, "hooks-state.json");
  const defaults = [
    { id: "memory-stop-guard", title: "收尾再记忆守门员 (热缓存防漏记)", events: ["Stop", "SubagentStop"], command: `node ${quotePath(path.join(binDir, "memory-stop-hook.mjs"))}`, scope: "off" },
    { id: "subagent-route-guard", title: "子智能体配置实时生效拦截器", events: ["PreToolUse"], matcher: ".*delegate_task.*", command: `node ${quotePath(path.join(binDir, "subagent-route-guard.mjs"))}`, scope: "off" },
    { id: "secret-commit-guard", title: "敏感文件提交守门员", events: ["PreToolUse"], matcher: "Bash", command: `node ${quotePath(__filename)} --builtin secret`, scope: "off" },
    { id: "js-syntax-postcheck", title: "JavaScript 编辑后语法检查", events: ["PostToolUse"], matcher: "Write|Edit", command: `node ${quotePath(__filename)} --builtin syntax`, scope: "off" },
  ].map(h => ({ ...h, builtin: true, readonly: false, source: "hub" }));

  function load() {
    const state = readJson(statePath, { version: 1, hooks: [], projectRoots: [] });
    if (!Array.isArray(state.hooks) || !Array.isArray(state.projectRoots)) throw new Error("invalid hooks state");
    const hooks = defaults.map(d => {
      const saved = state.hooks.find(h => h.id === d.id);
      const item = { ...d, scope: saved?.scope || "off", projectRoot: saved?.projectRoot || null };
      Object.defineProperty(item, "_saved", { value: !!saved });
      return item;
    });
    hooks.push(...state.hooks.filter(h => !defaults.some(d => d.id === h.id)));
    return { ...state, hooks };
  }
  function files(projectRoot) {
    return projectRoot ? [path.join(projectRoot, ".claude", "settings.local.json"), path.join(projectRoot, ".codex", "hooks.json")]
      : [path.join(homeDir, ".claude", "settings.json"), path.join(homeDir, ".codex", "hooks.json")];
  }
  function ensureExclude(projectRoot) {
    const git = path.join(projectRoot, ".git");
    let gitDir = git;
    try {
      if (fs.statSync(git).isFile()) {
        const match = fs.readFileSync(git, "utf8").match(/^gitdir:\s*(.+)$/m);
        if (!match) return;
        gitDir = path.resolve(projectRoot, match[1].trim());
      }
      if (!fs.statSync(gitDir).isDirectory()) return;
    } catch { return; }
    const file = path.join(gitDir, "info", "exclude");
    let original = "";
    try { original = fs.readFileSync(file, "utf8"); } catch (e) { if (e.code !== "ENOENT") throw e; }
    const entries = ["/.claude/settings.local.json", "/.claude/settings.local.json.bak-t3hub", "/.codex/hooks.json", "/.codex/hooks.json.bak-t3hub"];
    const missing = entries.filter(e => !original.split(/\r?\n/).includes(e));
    if (missing.length) atomic(file, original + (original && !original.endsWith("\n") ? "\n" : "") + missing.join("\n") + "\n");
  }
  function cleanGroup(group) {
    if (!group || typeof group !== "object") return group;
    const tagged = own(group, MARK);
    if (!Array.isArray(group.hooks)) return tagged ? null : group;
    const hooks = group.hooks.filter(h => !h || typeof h !== "object" || !own(h, MARK));
    if (!hooks.length && (tagged || hooks.length !== group.hooks.length)) return null;
    if (!tagged && hooks.length === group.hooks.length) return group;
    const copy = { ...group, hooks }; delete copy[MARK]; return copy;
  }
  function merge(file, hooks) {
    const original = readJson(file, {}), next = { ...original };
    if (original.hooks != null && (typeof original.hooks !== "object" || Array.isArray(original.hooks))) throw new Error(`Cannot safely merge hooks in ${file}`);
    // Detach nested groups too; otherwise appending to a shared array mutates
    // `original` and the equality check can suppress a required file write.
    const events = JSON.parse(JSON.stringify(original.hooks || {}));
    // Strip only our markers, including orphaned entries from removed plugins.
    for (const [event, groups] of Object.entries(events)) {
      if (!Array.isArray(groups)) throw new Error(`Cannot safely merge ${event} hooks in ${file}`);
      if (!groups.some(g => g && typeof g === "object" && (own(g, MARK) || (Array.isArray(g.hooks) && g.hooks.some(h => h && own(h, MARK)))))) continue;
      events[event] = groups.map(cleanGroup).filter(g => g !== null);
      if (!events[event].length) delete events[event];
    }
    for (const h of hooks) for (const event of h.events) {
      const handlers = h.handlers || [{ type: "command", command: h.command, timeout: 10 }];
      const group = { ...(h.groupOptions || {}), [MARK]: h.id, ...(h.matcher != null ? { matcher: h.matcher } : {}), hooks: handlers.map(handler => {
        if (handler.type !== "command") return { ...handler, [MARK]: h.id };
        let command = handler.command;
        if (h.builtin && ["memory-stop-guard", "subagent-route-guard"].includes(h.id)) command = `T3_HUB_DIR=${quote(hubDir)} ${command}`;
        if (h.installPath) command = `CLAUDE_PLUGIN_ROOT=${quote(h.installPath)} PLUGIN_ROOT=${quote(h.installPath)} ${command}`;
        return { ...handler, command, [MARK]: h.id };
      }) };
      (events[event] ||= []).push(group);
    }
    next.hooks = events;
    const text = JSON.stringify(next, null, 2) + "\n";
    // Leave files with no Hub entries untouched, including whitespace and empty groups.
    if (!hooks.length && JSON.stringify(original.hooks || {}) === JSON.stringify(events)) return null;
    if (JSON.stringify(original) === JSON.stringify(next)) return null;
    return { file, text };
  }
  function synchronize(state, { global = false, projectRoots = [] } = {}) {
    const projects = new Set(projectRoots.filter(root => typeof root === "string" && path.isAbsolute(root)).map(root => path.resolve(root)));
    const changes = [];
    for (const project of [...(global ? [null] : []), ...projects]) {
      const hooks = state.hooks.filter(h => project ? h.scope === "project" && path.resolve(h.projectRoot) === project : h.scope === "global");
      for (const file of files(project)) { const change = merge(file, hooks); if (change) changes.push(change); }
    }
    // Validate every destination before making any changes.
    for (const { file } of changes) backupOnce(file);
    for (const { file, text } of changes) atomic(file, text);
    for (const project of projects) {
      if (state.hooks.some(h => h.scope === "project" && h.projectRoot && path.resolve(h.projectRoot) === project)) ensureExclude(project);
    }
    state.projectRoots = [...new Set([...(state.projectRoots || []), ...projects])];
    atomic(statePath, JSON.stringify(state, null, 2) + "\n");
  }
  function externalHooks(file, source, scope) {
    const config = readJson(file, {}), result = [], managed = new Map();
    const noteManaged = (id, event, kind) => {
      if (typeof id !== "string") return;
      if (!managed.has(id)) managed.set(id, new Map());
      const byEvent = managed.get(id);
      if (!byEvent.has(event)) byEvent.set(event, { groups: 0, handlers: 0 });
      byEvent.get(event)[kind]++;
    };
    for (const [event, groups] of Object.entries(config.hooks || {})) {
      if (!Array.isArray(groups)) continue;
      groups.forEach((group, i) => {
        const groupId = group && typeof group === "object" ? group[MARK] : null;
        noteManaged(groupId, event, "groups");
        (group?.hooks || []).forEach((handler, j) => {
          const handlerId = handler && typeof handler === "object" ? handler[MARK] : null;
          noteManaged(handlerId, event, "handlers");
          if (typeof groupId === "string" || typeof handlerId === "string") return;
          result.push({ id: `external:${scope}:${source}:${event}:${i}:${j}`, title: handler.statusMessage || handler.command || event, event, events: [event], matcher: group.matcher, command: handler.command, scope, readonly: true, source, file, enabled: true, configured: true, configurationStatus: "configured" });
        });
      });
    }
    return { items: result, managed };
  }
  function listHooks({ projectRoot = null } = {}) {
    const state = load();
    const requestedProject = typeof projectRoot === "string" && path.isAbsolute(projectRoot) ? path.resolve(projectRoot) : null;
    const visible = state.hooks.filter(h => {
      if (h.projectRoot) return requestedProject !== null && path.resolve(h.projectRoot) === requestedProject;
      return h.scope !== "project";
    });
    const managed = { global: new Map(), project: new Map() }, hostsByScope = { global: [], project: [] };
    const recordConfiguration = (owner, host, definitions) => {
      const target = managed[owner];
      hostsByScope[owner].push({ host, definitions });
      for (const [id, events] of definitions) {
        if (!target.has(id)) target.set(id, new Map());
        const byEvent = target.get(id);
        for (const [event, counts] of events) {
          if (!byEvent.has(event)) byEvent.set(event, { groups: 0, handlers: 0 });
          const total = byEvent.get(event);
          total.groups += counts.groups;
          total.handlers += counts.handlers;
        }
      }
    };
    const externals = [];
    for (const project of [null, ...(requestedProject ? [requestedProject] : [])]) files(project).forEach((file, i) => {
      const host = i ? "codex" : "claude", owner = project ? "project" : "global";
      const found = externalHooks(file, host, owner);
      externals.push(...found.items);
      recordConfiguration(owner, host, found.managed);
    });
    const items = [...visible.map(h => {
      let scope = h.scope, itemProjectRoot = h.projectRoot || null;
      // If state predates explicit registration, infer only from files in the
      // requested visible scopes. A list call never creates or rewrites state.
      if (h.builtin && !h._saved) {
        if (managed.global.has(h.id)) scope = "global";
        else if (requestedProject && managed.project.has(h.id)) { scope = "project"; itemProjectRoot = requestedProject; }
      }
      const owner = scope === "project" ? "project" : "global";
      const checkOwner = scope === "off" ? null : owner;
      const candidateOwners = checkOwner ? [checkOwner] : ["global", ...(requestedProject ? ["project"] : [])];
      const events = h.events || [];
      const expectedHandlers = (h.handlers || [{ command: h.command }]).length;
      const completeIn = [], partialIn = [];
      for (const candidateOwner of candidateOwners) for (const { host, definitions } of hostsByScope[candidateOwner]) {
        const byEvent = definitions.get(h.id) || new Map();
        const presentEvents = events.map(event => byEvent.get(event)).filter(Boolean);
        const complete = events.length > 0 && events.every(event => {
          const counts = byEvent.get(event);
          return counts && counts.groups > 0 && counts.handlers >= expectedHandlers;
        });
        const partial = presentEvents.length > 0 || [...byEvent.values()].some(counts => counts.groups > 0 || counts.handlers > 0);
        if (complete) completeIn.push(host);
        else if (partial) partialIn.push(host);
      }
      const hosts = [...new Set(completeIn)];
      const partialHosts = [...new Set(partialIn)];
      const configurationStatus = hosts.length === 2 ? "configured" : hosts.length || partialHosts.length ? "partial" : "not-configured";
      const actual = scope === "off" ? hosts.length > 0 : hosts.length > 0;
      const { _saved, ...item } = h;
      return { ...item, scope, projectRoot: itemProjectRoot, enabled: actual, configured: hosts.length > 0, configuredIn: hosts, partialIn: partialHosts, configurationStatus, readonly: scope === "project" || h.readonly === true };
    }), ...externals];
    return { ok: true, projectRoot: requestedProject, events: [...EVENTS], items, hooks: items };
  }
  function toggleHook(args = {}) {
    const state = load();
    const requestedRoot = typeof args.projectRoot === "string" && path.isAbsolute(args.projectRoot) ? path.resolve(args.projectRoot) : null;
    const item = (args.scope === "project" && requestedRoot
      ? state.hooks.find(h => h.id === args.id && h.projectRoot && path.resolve(h.projectRoot) === requestedRoot)
      : null) || state.hooks.find(h => h.id === args.id && !h.projectRoot) || state.hooks.find(h => h.id === args.id);
    if (!item) throw new Error("unknown or readonly hook");
    const scope = args.scope || (args.enabled === false || (args.enabled == null && item.scope !== "off") ? "off" : "global");
    const projectRoot = args.projectRoot || item.projectRoot;
    validateScope(scope, projectRoot);
    const previousProject = item.projectRoot ? path.resolve(item.projectRoot) : null;
    const nextProject = scope === "project" ? path.resolve(projectRoot) : null;
    if (previousProject && (scope !== "project" || nextProject !== previousProject)) throw new Error("project-scoped hook is read-only outside its owning project");
    if (previousProject && args.projectRoot && path.resolve(args.projectRoot) !== previousProject) throw new Error("project-scoped hook belongs to another project");
    const affectedProjects = [...new Set([previousProject, nextProject].filter(Boolean))];
    for (const project of affectedProjects) if (!state.projectRoots.includes(project)) state.projectRoots.push(project);
    item.scope = scope; item.projectRoot = scope === "project" ? path.resolve(projectRoot) : null;
    synchronize(state, { global: !previousProject, projectRoots: affectedProjects });
    return { ok: true, item, ...listHooks({ projectRoot: args.projectRoot || nextProject }) };
  }
  function saveCustomHook(args = {}) {
    const state = load(), input = args.item || args;
    const id = input.id || args.id;
    const requestedRoot = args.projectRoot || input.projectRoot || null;
    const previous = state.hooks.find(h => h.id === id && (requestedRoot
      ? h.projectRoot && path.resolve(h.projectRoot) === path.resolve(requestedRoot)
      : !h.projectRoot)) || state.hooks.find(h => h.id === id);
    if (previous && !previous.custom) throw new Error("cannot replace builtin or plugin hook");
    const item = { ...previous, ...input, id, title: input.title || previous?.title || id, scope: args.scope || input.scope || previous?.scope || "global", projectRoot: args.projectRoot || input.projectRoot || previous?.projectRoot || null, custom: true, builtin: false, source: "custom", readonly: false };
    if (input.event) item.events = [input.event];
    if (!item.events) item.events = ["Stop"];
    validateHook(item);
    const previousProject = previous?.projectRoot ? path.resolve(previous.projectRoot) : null;
    if (item.scope !== "project") item.projectRoot = null;
    const nextProject = item.scope === "project" ? path.resolve(item.projectRoot) : null;
    if (previousProject && (item.scope !== "project" || nextProject !== previousProject)) throw new Error("project-scoped hook is read-only outside its owning project");
    const affectedProjects = [...new Set([previousProject, nextProject].filter(Boolean))];
    for (const project of affectedProjects) if (!state.projectRoots.includes(project)) state.projectRoots.push(project);
    state.hooks = state.hooks.filter(h => h !== previous).concat(item);
    synchronize(state, { global: previous ? !previousProject || item.scope === "global" : item.scope === "global", projectRoots: affectedProjects });
    return { ok: true, item };
  }
  function deleteCustomHook({ id, scope, projectRoot = null } = {}) {
    const state = load();
    const candidates = state.hooks.filter(h => h.id === id);
    const requestedRoot = typeof projectRoot === "string" && path.isAbsolute(projectRoot) ? path.resolve(projectRoot) : null;
    if (projectRoot != null && !requestedRoot) throw new Error("invalid projectRoot");
    if (scope === "project" && !requestedRoot) throw new Error("projectRoot required for project hook");
    if (scope === "global" && requestedRoot) throw new Error("global hook removal cannot target a project root");
    const wantsProject = scope === "project" || requestedRoot !== null;
    let item = wantsProject
      ? candidates.find(h => h.projectRoot && path.resolve(h.projectRoot) === requestedRoot)
      : candidates.find(h => !h.projectRoot && h.scope !== "project");
    if (!item && candidates.some(h => h.projectRoot || h.scope === "project")) throw new Error("project-scoped hook requires its owning project");
    if (item && !item.custom) throw new Error("cannot delete builtin or plugin hook");
    if (!item) return { ok: true, deleted: false };
    const project = item.projectRoot ? path.resolve(item.projectRoot) : null;
    if (project && !state.projectRoots.includes(project)) state.projectRoots.push(project);
    state.hooks = state.hooks.filter(h => h !== item);
    synchronize(state, { global: !project, projectRoots: project ? [project] : [] }); return { ok: true, deleted: true };
  }
  function setPluginHooks({ pluginId, id, hooks = {}, scope = "global", projectRoot = null, installPath } = {}) {
    pluginId ||= id;
    if (!pluginId || !/^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(pluginId)) throw new Error("invalid plugin id");
    validateScope(scope, projectRoot);
    const state = load();
    const nextProject = scope === "project" || (scope === "off" && projectRoot) ? path.resolve(projectRoot) : null;
    const matchesTarget = h => h.pluginId === pluginId && (nextProject
      ? h.scope === "project" && h.projectRoot && path.resolve(h.projectRoot) === nextProject
      : h.scope !== "project" && !h.projectRoot);
    const previous = state.hooks.filter(matchesTarget);
    const oldProjects = [...new Set(previous.map(h => h.projectRoot && path.resolve(h.projectRoot)).filter(Boolean))];
    for (const project of [...oldProjects, ...(nextProject ? [nextProject] : [])]) if (!state.projectRoots.includes(project)) state.projectRoots.push(project);
    state.hooks = state.hooks.filter(h => !matchesTarget(h));
    if (scope !== "off") {
      const events = hooks.hooks || hooks;
      for (const [event, groups] of Object.entries(events)) {
        if (!EVENTS.includes(event) || !Array.isArray(groups)) throw new Error("invalid plugin hook event");
        groups.forEach((group, index) => {
          const { hooks: handlers, matcher, ...groupOptions } = group;
          const item = { id: `plugin:${pluginId}:${event}:${index}`, title: `${pluginId} · ${event}`, pluginId, events: [event], matcher, handlers, groupOptions, scope, projectRoot: scope === "project" ? path.resolve(projectRoot) : null, installPath, source: "plugin", builtin: false };
          validateHook(item); state.hooks.push(item);
        });
      }
    }
    synchronize(state, { global: !nextProject, projectRoots: [...new Set([...oldProjects, ...(nextProject ? [nextProject] : [])])] });
    return { ok: true, pluginId, scope };
  }
  return { homeDir, hubDir, binDir, statePath, listHooks, toggleHook, saveCustomHook, deleteCustomHook, setPluginHooks };
}

// The optional builtins live in this module to keep installation self-contained.
const HOOK_STDIN_MAX_BYTES = 1 * 1024 * 1024;
async function runBuiltin(kind) {
  let text = "";
  let stdinOverflow = false;
  if (process.stdin.isTTY) return;
  await new Promise(resolve => {
    const timer = setTimeout(resolve, 250);
    const done = () => { clearTimeout(timer); resolve(); };
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", chunk => {
      if (stdinOverflow) return;
      text += chunk;
      if (text.length > HOOK_STDIN_MAX_BYTES || Buffer.byteLength(text, "utf8") > HOOK_STDIN_MAX_BYTES) {
        stdinOverflow = true;
        text = "";
        done();
        return;
      }
      try { JSON.parse(text); done(); } catch {}
    });
    process.stdin.once("end", done); process.stdin.once("error", done);
  });
  if (stdinOverflow) return;
  process.stdin.pause();
  let payload; try { payload = JSON.parse(text); } catch { return; }
  const input = payload.tool_input || {}, cwd = payload.cwd || process.cwd();
  if (kind === "secret") {
    const command = input.command || "";
    if (!/\bgit\b[\s\S]*\b(?:add|commit)\b/.test(command)) return;
    const STRICT_UTF8_DECODER = new TextDecoder("utf-8", { fatal: true });
    const MAX_FIXTURE_INSPECT_BYTES = 1024 * 1024;
    const TEST_FIXTURE_DIRS = new Set(["tests", "test", "fixtures", "__fixtures__", "__tests__"]);
    const baseName = p => (process.platform === "win32" ? path.win32.basename(String(p || "")) : path.posix.basename(String(p || "")));
    const isAlwaysSecretName = p => /^(?:\.env(?:\..+)?|keys\.env|id_(?:rsa|dsa|ecdsa|ed25519)(?:\..+)?|.*\.(?:p12|pfx))$/i.test(baseName(p));
    const isPemOrKeyName = p => /\.(?:pem|key)$/i.test(baseName(p));
    const privateKey = text => /-----BEGIN (?:[A-Z0-9-]+ ){0,3}PRIVATE KEY-----/.test(text);
    const hasBinaryOrControlChar = text => /[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/.test(text);
    const isCleanFixtureBuffer = buf => {
      if (!Buffer.isBuffer(buf) || buf.length > MAX_FIXTURE_INSPECT_BYTES) return false;
      if (buf.includes(0)) return false;
      let decoded;
      try { decoded = STRICT_UTF8_DECODER.decode(buf); } catch { return false; }
      if (hasBinaryOrControlChar(decoded)) return false;
      return !privateKey(decoded);
    };
    const readWorktreeFull = (baseDir, targetPath) => {
      let fd = null;
      try {
        const file = path.resolve(baseDir, targetPath);
        const st = fs.lstatSync(file);
        if (st.isSymbolicLink() || !st.isFile() || st.size > MAX_FIXTURE_INSPECT_BYTES) return null;
        fd = fs.openSync(file, fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0));
        const opened = fs.fstatSync(fd);
        if (!opened.isFile() || opened.dev !== st.dev || opened.ino !== st.ino || opened.size > MAX_FIXTURE_INSPECT_BYTES) return null;
        const buf = Buffer.allocUnsafe(opened.size);
        let total = 0;
        while (total < opened.size) {
          const n = fs.readSync(fd, buf, total, opened.size - total, total);
          if (n <= 0) break;
          total += n;
        }
        const extra = Buffer.allocUnsafe(1);
        if (fs.readSync(fd, extra, 0, 1, total) > 0) return null;
        return buf.subarray(0, total);
      } catch {
        return null;
      } finally {
        if (fd !== null) { try { fs.closeSync(fd); } catch {} }
      }
    };
    const readWorktreePrefixText = (baseDir, targetPath) => {
      let fd = null;
      try {
        const file = path.resolve(baseDir, targetPath);
        if (!fs.statSync(file).isFile()) return null;
        fd = fs.openSync(file, "r");
        const buffer = Buffer.alloc(65536);
        return buffer.subarray(0, fs.readSync(fd, buffer, 0, buffer.length, 0)).toString();
      } catch {
        return null;
      } finally {
        if (fd !== null) { try { fs.closeSync(fd); } catch {} }
      }
    };
    const readStagedFull = (gitDir, name) => {
      try {
        const buf = execFileSync("git", ["-C", gitDir, "show", ":" + name], {
          encoding: "buffer",
          timeout: 1000,
          maxBuffer: MAX_FIXTURE_INSPECT_BYTES + 1,
          stdio: ["ignore", "pipe", "ignore"],
        });
        return Buffer.isBuffer(buf) && buf.length <= MAX_FIXTURE_INSPECT_BYTES ? buf : null;
      } catch {
        return null;
      }
    };
    const hasFixtureDirSegment = (rel, usePosixSep) => {
      if (!rel || rel === ".") return false;
      const parts = usePosixSep ? rel.split("/") : (process.platform === "win32" ? rel.split(/[\/\\]/) : rel.split("/"));
      if (parts.length < 2) return false;
      if (parts.some(seg => seg === "..")) return false;
      return parts.slice(0, -1).some(seg => TEST_FIXTURE_DIRS.has(seg));
    };
    const tokens = (command.match(/"[^"]*"|'[^']*'|&&|\|\||[;&|]|[^\s;&|]+/g) || []).map(s => s.replace(/^["']|["']$/g, ""));
    let workingDir = cwd, blocked = false;
    const segments = [[]];
    for (const token of tokens) {
      if (["&&", "||", ";", "&", "|"].includes(token)) segments.push([]);
      else segments[segments.length - 1].push(token);
    }
    for (const words of segments) {
      if (words[0] === "cd" && words[1]) { workingDir = path.resolve(workingDir, words[1]); continue; }
      const gi = words.findIndex(w => w === "git" || w.endsWith("/git"));
      if (gi < 0) continue;
      let gitCwd = workingDir, op = gi + 1;
      while (op < words.length && !["add", "commit"].includes(words[op])) {
        if (words[op] === "-C" && words[op + 1]) { gitCwd = path.resolve(gitCwd, words[++op]); }
        op++;
      }
      if (op === words.length) continue;
      const operation = words[op], args = words.slice(op + 1);
      const gitNames = gitArgs => {
        try { return execFileSync("git", ["-C", gitCwd, ...gitArgs], { encoding: "utf8", timeout: 1000, maxBuffer: 2 * 1024 * 1024, stdio: ["ignore", "pipe", "ignore"] }).split("\0").filter(Boolean); } catch { return []; }
      };
      let repoRoot;
      const getRepoRoot = () => {
        if (repoRoot === undefined) {
          try {
            const rawRoot = execFileSync("git", ["-C", gitCwd, "rev-parse", "--show-toplevel"], { encoding: "utf8", timeout: 1000, stdio: ["ignore", "pipe", "ignore"] }).trim();
            repoRoot = rawRoot ? fs.realpathSync(rawRoot) : "";
          } catch { repoRoot = ""; }
        }
        return repoRoot;
      };
      const isFixtureCandidate = (p, repoRelativeAlready = false) => {
        const root = getRepoRoot();
        if (!root) return false;
        if (isAlwaysSecretName(p) || !isPemOrKeyName(p)) return false;
        if (repoRelativeAlready) {
          const normalized = path.posix.normalize(String(p || ""));
          if (!normalized || normalized.startsWith("..") || path.posix.isAbsolute(normalized)) return false;
          return hasFixtureDirSegment(normalized, true);
        }
        let resolvedCwd;
        try { resolvedCwd = fs.realpathSync(gitCwd); } catch { return false; }
        let abs = path.resolve(resolvedCwd, p);
        if (path.isAbsolute(p)) {
          try { abs = fs.realpathSync(p); }
          catch {
            try { abs = path.join(fs.realpathSync(path.dirname(p)), path.basename(p)); } catch { return false; }
          }
        }
        const rel = path.relative(root, abs);
        if (!rel || rel === "." || rel.startsWith("..") || path.isAbsolute(rel)) return false;
        return hasFixtureDirSegment(rel, false);
      };
      const staged = gitNames(["diff", "--cached", "--name-only", "-z"]);
      const stagedSet = new Set(staged);
      const isCommitAll = operation === "commit" && args.some(a => a === "--all" || /^-[^-]*a/.test(a));
      const unstaged = isCommitAll ? gitNames(["diff", "--name-only", "-z"]) : [];
      let candidates = staged;
      if (operation === "add") {
        let afterDash = false;
        const specs = args.filter(a => { if (a === "--") { afterDash = true; return false; } return afterDash || !a.startsWith("-"); });
        candidates = gitNames(["ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", ...specs]);
        for (const spec of specs) {
          if (isAlwaysSecretName(spec)) { blocked = true; break; }
          if (isPemOrKeyName(spec)) {
            if (!isFixtureCandidate(spec, false) || !isCleanFixtureBuffer(readWorktreeFull(gitCwd, spec))) {
              blocked = true;
              break;
            }
          }
        }
        if (blocked) break;
      } else if (isCommitAll) {
        candidates = [...new Set([...staged, ...unstaged])];
      }
      for (const name of candidates) {
        if (isAlwaysSecretName(name)) { blocked = true; break; }
        const pemOrKey = isPemOrKeyName(name);
        const fixtureCandidate = pemOrKey ? isFixtureCandidate(name, operation !== "add") : false;
        if (pemOrKey && !fixtureCandidate) { blocked = true; break; }
        if (operation === "commit") {
          if (stagedSet.has(name)) {
            if (fixtureCandidate) {
              if (!isCleanFixtureBuffer(readStagedFull(gitCwd, name))) { blocked = true; break; }
            } else {
              try {
                const content = execFileSync("git", ["-C", gitCwd, "show", ":" + name], { encoding: "utf8", timeout: 1000, maxBuffer: 1024 * 1024, stdio: ["ignore", "pipe", "ignore"] });
                if (privateKey(content)) { blocked = true; break; }
              } catch {}
            }
          }
          if (isCommitAll) {
            const root = getRepoRoot();
            if (fixtureCandidate) {
              if (!root || !isCleanFixtureBuffer(readWorktreeFull(root, name))) { blocked = true; break; }
            } else {
              const worktreeText = readWorktreePrefixText(root || gitCwd, name);
              if (worktreeText !== null && privateKey(worktreeText)) { blocked = true; break; }
            }
          }
        } else {
          if (fixtureCandidate) {
            if (!isCleanFixtureBuffer(readWorktreeFull(gitCwd, name))) { blocked = true; break; }
          } else {
            const worktreeText = readWorktreePrefixText(gitCwd, name);
            if (worktreeText !== null && privateKey(worktreeText)) { blocked = true; break; }
          }
        }
      }
      if (blocked) break;
    }
    if (blocked) console.log(JSON.stringify({ hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: "[T3 敏感文件守门员] 此提交/暂存可能包含 .env、keys.env 或私钥，请移除敏感文件后重试。" } }));
  } else if (kind === "syntax") {
    const names = new Set([input.file_path, input.path]);
    if (typeof input.command === "string") for (const match of input.command.matchAll(/^\*\*\* (?:Add|Update) File: (.+)$/gm)) names.add(match[1].trim());
    const failures = [];
    for (const name of names) {
      if (typeof name !== "string" || !/\.(?:js|cjs|mjs)$/.test(name)) continue;
      try { execFileSync(process.execPath, ["--check", path.resolve(cwd, name)], { timeout: 3000, stdio: ["ignore", "pipe", "pipe"] }); }
      catch (error) { failures.push(`${name}: ${String(error.stderr || error.message).slice(0, 2000)}`); }
    }
    if (failures.length) console.log(JSON.stringify({ decision: "block", reason: "[T3 JS 语法检查] " + failures.join("\n") }));
  }
}
let singleton;
const get = () => singleton ||= createHooksManager();
module.exports = { createHooksManager, EVENTS, listHooks: a => get().listHooks(a), toggleHook: a => get().toggleHook(a), saveCustomHook: a => get().saveCustomHook(a), deleteCustomHook: a => get().deleteCustomHook(a), setPluginHooks: a => get().setPluginHooks(a) };
if (require.main === module && process.argv[2] === "--builtin") runBuiltin(process.argv[3]).catch(() => { process.exitCode = 0; });
