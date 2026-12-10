#!/usr/bin/env node
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';

function isExecutableFile(filePath) {
  try {
    fs.accessSync(filePath, fs.constants.X_OK);
    return fs.statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function probeNativeStopHookBin() {
  const override = typeof process.env.T3_HUB_BIN === 'string' ? process.env.T3_HUB_BIN.trim() : '';
  const homeDir = process.env.HOME || os.homedir();
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const candidates = override
    ? [override]
    : [
        path.join(scriptDir, 't3-hub'),
        path.join(homeDir, '.t3', 'bin', 't3-hub'),
        path.join(scriptDir, '..', 'rust', 'target', 'release', 't3-hub'),
        path.join(scriptDir, '..', 'rust', 'target', 'debug', 't3-hub'),
      ];
  for (const candidate of candidates) {
    if (!isExecutableFile(candidate)) continue;
    try {
      const probe = spawnSync(candidate, ['version'], {
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'],
        timeout: 2_000,
        env: process.env,
      });
      if (probe.error || probe.status !== 0 || typeof probe.stdout !== 'string') continue;
      const meta = JSON.parse(probe.stdout);
      if (meta && meta.capabilities && meta.capabilities.hookStop === true) {
        return candidate;
      }
    } catch {}
  }
  return null;
}

if (process.stdin.isTTY) process.exit(0);

const nativeStopHookBin = probeNativeStopHookBin();
if (nativeStopHookBin) {
  try {
    const res = spawnSync(nativeStopHookBin, ['hook', 'stop', ...process.argv.slice(2)], {
      stdio: 'inherit',
      timeout: 10_000,
      env: process.env,
    });
    if (!res.error) process.exit(0);
  } catch {
    process.exit(0);
  }
}

async function readInput() {
  if (process.stdin.isTTY) return null;
  let input = '';
  await new Promise(resolve => {
    const timer = setTimeout(resolve, 250);
    const done = () => { clearTimeout(timer); resolve(); };
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', chunk => {
      input += chunk;
      if (input.length > 4 * 1024 * 1024) { input = ''; done(); }
      else { try { JSON.parse(input); done(); } catch {} }
    });
    process.stdin.once('end', done); process.stdin.once('error', done);
  });
  process.stdin.pause();
  try { return JSON.parse(input); } catch { return null; }
}
function recentMemory(dir, since) {
  // Inspect files, not directory mtimes (creating a folder is not a memory write).
  try {
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
      const file = path.join(dir, ent.name);
      if (ent.isFile() && ent.name.endsWith('.md') && fs.statSync(file).mtimeMs >= since) return true;
      if (ent.isDirectory() && recentMemory(file, since)) return true;
    }
  } catch {}
  return false;
}
function cleanupStaleNudges(hub) {
  try {
    const runDir = path.join(hub, 'run');
    const thresholdMs = 7 * 24 * 60 * 60 * 1000;
    let entries;
    try { entries = fs.readdirSync(runDir, { withFileTypes: true }); } catch { return; }
    const now = Date.now();
    for (const ent of entries) {
      try {
        if (!ent.isFile()) continue;
        if (!ent.name.startsWith('stop-nudge-') || !ent.name.endsWith('.json')) continue;
        const full = path.join(runDir, ent.name);
        const st = fs.statSync(full);
        if (now - st.mtimeMs > thresholdMs) fs.unlinkSync(full);
      } catch {}
    }
  } catch {}
}
function codeChanged(status) {
  const entries = status.split('\0');
  for (let i = 0; i < entries.length; i++) {
    const line = entries[i]; if (!line) continue;
    const file = line.slice(3);
    // In porcelain -z a rename/copy has a second (source) path.
    const previous = /[RC]/.test(line.slice(0, 2)) ? entries[++i] : '';
    const isCode = name => name && (/\.(?:[cm]?[jt]sx?|py|pyi|rb|php|go|rs|java|kt|kts|swift|m|mm|c|cc|cpp|h|hpp|cs|fs|fsx|sh|bash|zsh|fish|ps1|vue|svelte|html|css|scss|sass|less|sql|lua|ex|exs|erl|hrl|clj|scala|dart|r|jl|zig|proto|graphql|json|toml|ya?ml)$/i.test(name) || /(?:^|\/)(?:Makefile|Dockerfile|CMakeLists.txt|Gemfile|Rakefile)$/.test(name));
    if (isCode(file) || isCode(previous)) return true;
  }
  return false;
}

const MAX_TRANSCRIPT_BYTES = 4 * 1024 * 1024;
const STRICT_UTF8_DECODER = new TextDecoder('utf-8', { fatal: true });
const WRITE_TOOL_NAMES = new Set([
  'write',
  'edit',
  'multiedit',
  'multi_edit',
  'notebookedit',
  'notebook_edit',
  'apply_patch',
  'applypatch',
  'apply_diff',
  'write_file',
  'write_to_file',
  'edit_file',
  'create_file',
  'replace_file_content',
  'multi_replace_file_content',
  'patch_file',
  'str_replace_editor',
  'str_replace_based_edit_tool',
  'insert_edit_into_file',
]);
const READONLY_TOOL_NAMES = new Set([
  'read',
  'read_file',
  'view_file',
  'view_file_outline',
  'view_code_item',
  'grep',
  'grep_search',
  'ripgrep',
  'search',
  'search_files',
  'search_code',
  'glob',
  'find_by_name',
  'list_dir',
  'ls',
  'list_files',
  'read_dir',
  'memory_status',
  'memory_search',
  'memory_read',
  'codegraph_search',
  'codegraph_context',
  'codegraph_callers',
  'codegraph_callees',
  'codegraph_impact',
  'codegraph_node',
  'codegraph_explore',
  'codegraph_status',
  'codegraph_files',
  'codegraph_trace',
  'context_search',
  'skill_read',
  'skill_read_file',
  'read_resource',
  'list_resources',
  'web_search',
  'search_web',
  'web_fetch',
  'fetch',
]);
const SAFE_CONTENT_BLOCK_TYPES = new Set([
  'text',
  'thinking',
  'redacted_thinking',
  'input_text',
  'output_text',
  'tool_result',
  'function_call_output',
  'custom_tool_call_output',
  'image',
  'input_image',
]);
const SAFE_CLAUDE_RECORD_TYPES = new Set([
  'user',
  'assistant',
  'system',
  'summary',
  'progress',
  'queue-operation',
  'file-history-snapshot',
]);
const SAFE_CODEX_EVENT_MSG_TYPES = new Set([
  'agent_message',
  'user_message',
  'agent_reasoning',
  'agent_reasoning_delta',
  'token_count',
  'task_started',
  'task_complete',
  'turn_started',
  'turn_complete',
  'turn_aborted',
]);
const CALL_BLOCK_TYPES = new Set([
  'tool_use',
  'server_tool_use',
  'function_call',
  'custom_tool_call',
  'tool_call',
  'toolCall',
]);

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}
function hasNonEmptyId(value) {
  return (typeof value === 'string' && value.trim().length > 0) || (typeof value === 'number' && Number.isFinite(value));
}
function isSubagentOrReadOnly(payload) {
  if (hasNonEmptyId(process.env.T3_SUBAGENT_ROLE) || hasNonEmptyId(process.env.T3_PARENT_THREAD_ID)) return true;
  if (!payload || typeof payload !== 'object') return false;
  if (payload.hook_event_name === 'SubagentStop') return true;
  if (hasNonEmptyId(payload.agent_id) || hasNonEmptyId(payload.parent_thread_id)) return true;
  if (payload.relationship_to_parent === 'subagent') return true;
  if (payload.is_subagent === true) return true;
  if (payload.sandbox_mode === 'read-only') return true;
  if (payload.permission_mode === 'plan') return true;
  return false;
}
function classifyToolName(name) {
  if (typeof name !== 'string') return 'unknown';
  const norm = name.trim().toLowerCase();
  if (!norm) return 'unknown';
  const leaf = norm.split(/(?:\.|__|:)/).pop() || norm;
  if (WRITE_TOOL_NAMES.has(norm) || WRITE_TOOL_NAMES.has(leaf)) return 'wrote';
  if (READONLY_TOOL_NAMES.has(norm) || READONLY_TOOL_NAMES.has(leaf)) return 'readonly';
  return 'unknown';
}
function mergeVerdict(current, next) {
  if (current === 'wrote' || next === 'wrote') return 'wrote';
  if (current === 'unknown' || next === 'unknown') return 'unknown';
  return 'readonly';
}
function classifyContentBlocks(content) {
  if (content === undefined || content === null || typeof content === 'string') return 'readonly';
  if (!Array.isArray(content)) return 'unknown';
  let verdict = 'readonly';
  for (const block of content) {
    if (!isPlainObject(block)) return 'unknown';
    const btype = typeof block.type === 'string' ? block.type : '';
    if (SAFE_CONTENT_BLOCK_TYPES.has(btype)) continue;
    if (CALL_BLOCK_TYPES.has(btype)) {
      const toolName = typeof block.name === 'string' ? block.name
        : (isPlainObject(block.function) && typeof block.function.name === 'string' ? block.function.name : null);
      verdict = mergeVerdict(verdict, classifyToolName(toolName));
      continue;
    }
    if (isPlainObject(block.functionCall) && typeof block.functionCall.name === 'string') {
      verdict = mergeVerdict(verdict, classifyToolName(block.functionCall.name));
      continue;
    }
    if (isPlainObject(block.functionResponse)) continue;
    return 'unknown';
  }
  return verdict;
}
function classifyToolCallsArray(toolCalls) {
  if (!Array.isArray(toolCalls)) return 'unknown';
  let verdict = 'readonly';
  for (const call of toolCalls) {
    if (!isPlainObject(call)) return 'unknown';
    const toolName = (isPlainObject(call.function) && typeof call.function.name === 'string')
      ? call.function.name
      : (typeof call.name === 'string' ? call.name : null);
    verdict = mergeVerdict(verdict, classifyToolName(toolName));
  }
  return verdict;
}
function classifyTranscriptRecord(record) {
  if (!isPlainObject(record) || Object.keys(record).length === 0) return 'unknown';
  const type = typeof record.type === 'string' ? record.type : '';

  // Codex JSONL records
  if (type === 'session_meta' || type === 'turn_context' || type === 'compacted') return 'readonly';
  if (type === 'response_item') {
    const p = record.payload;
    if (!isPlainObject(p) || typeof p.type !== 'string') return 'unknown';
    if (p.type === 'message') return classifyContentBlocks(p.content);
    if (p.type === 'reasoning' || p.type === 'function_call_output' || p.type === 'custom_tool_call_output') return 'readonly';
    if (p.type === 'web_search_call') return 'readonly';
    if (p.type === 'local_shell_call') return 'unknown';
    if (CALL_BLOCK_TYPES.has(p.type)) {
      const toolName = typeof p.name === 'string' ? p.name
        : (isPlainObject(p.function) && typeof p.function.name === 'string' ? p.function.name : null);
      return classifyToolName(toolName);
    }
    return 'unknown';
  }
  if (type === 'event_msg') {
    const p = record.payload;
    if (!isPlainObject(p) || typeof p.type !== 'string') return 'unknown';
    if (p.type === 'patch_apply_begin' || p.type === 'patch_apply_end') return 'wrote';
    if (SAFE_CODEX_EVENT_MSG_TYPES.has(p.type)) return 'readonly';
    return 'unknown';
  }

  // Direct tool-call records
  if (CALL_BLOCK_TYPES.has(type)) {
    const toolName = typeof record.name === 'string' ? record.name
      : (isPlainObject(record.function) && typeof record.function.name === 'string' ? record.function.name : null);
    return classifyToolName(toolName);
  }
  if (typeof record.tool_name === 'string' || typeof record.toolName === 'string' || typeof record.tool === 'string') {
    return classifyToolName(record.tool_name || record.toolName || record.tool);
  }

  // Claude Code JSONL records
  if (SAFE_CLAUDE_RECORD_TYPES.has(type)) {
    let verdict = 'readonly';
    if (record.message !== undefined) {
      if (!isPlainObject(record.message)) return 'unknown';
      verdict = mergeVerdict(verdict, classifyContentBlocks(record.message.content));
      if (record.message.tool_calls !== undefined) {
        verdict = mergeVerdict(verdict, classifyToolCallsArray(record.message.tool_calls));
      }
      if (record.message.function_call !== undefined) {
        if (!isPlainObject(record.message.function_call)) return 'unknown';
        verdict = mergeVerdict(verdict, classifyToolName(record.message.function_call.name));
      }
    } else if (record.content !== undefined) {
      verdict = mergeVerdict(verdict, classifyContentBlocks(record.content));
    }
    if (record.tool_calls !== undefined) {
      verdict = mergeVerdict(verdict, classifyToolCallsArray(record.tool_calls));
    }
    return verdict;
  }

  // Generic chat message records ({ role, content, tool_calls? })
  if (typeof record.role === 'string' && ['user', 'assistant', 'system', 'developer', 'tool'].includes(record.role)) {
    let verdict = classifyContentBlocks(record.content);
    if (record.tool_calls !== undefined) {
      verdict = mergeVerdict(verdict, classifyToolCallsArray(record.tool_calls));
    }
    if (record.function_call !== undefined) {
      if (!isPlainObject(record.function_call)) return 'unknown';
      verdict = mergeVerdict(verdict, classifyToolName(record.function_call.name));
    }
    return verdict;
  }

  return 'unknown';
}

function isTrustedMacAlias(target) {
  if (process.platform !== 'darwin') return false;
  const expected = target === '/tmp' ? '/private/tmp' : target === '/var' ? '/private/var' : null;
  if (!expected) return false;
  try { return fs.realpathSync(target) === expected; } catch { return false; }
}
function isDirectoryEntry(target, stat) {
  if (stat.isDirectory()) return true;
  if (!stat.isSymbolicLink() || !isTrustedMacAlias(target)) return false;
  try { return fs.statSync(target).isDirectory(); } catch { return false; }
}
function hasNoUnsafeSymlinks(target) {
  const absolute = path.resolve(target);
  const parsed = path.parse(absolute);
  let current = parsed.root;
  const parts = absolute.slice(parsed.root.length).split(path.sep).filter(Boolean);
  if (!parts.length) return false;
  for (let i = 0; i < parts.length; i += 1) {
    current = path.join(current, parts[i]);
    let st;
    try { st = fs.lstatSync(current); }
    catch { return false; }
    if (st.isSymbolicLink()) {
      if (i === parts.length - 1 || !isTrustedMacAlias(current)) return false;
    }
    if (i < parts.length - 1 && !isDirectoryEntry(current, st)) return false;
  }
  return true;
}
function canonicalRoot(dir) {
  const abs = path.resolve(dir);
  try { return fs.realpathSync(abs); } catch {}
  const parent = path.dirname(abs);
  if (parent && parent !== abs) {
    try { return path.join(fs.realpathSync(parent), path.basename(abs)); } catch {}
  }
  return abs;
}
function isStrictlyWithin(root, candidate) {
  const relative = path.relative(root, candidate);
  return relative !== '' && !relative.startsWith('..') && !path.isAbsolute(relative);
}
function isTrustedTranscriptPath(transcriptPath, homeDir, hubDir) {
  if (typeof transcriptPath !== 'string' || !transcriptPath.trim() || !path.isAbsolute(transcriptPath)) return false;
  if (!hasNoUnsafeSymlinks(transcriptPath)) return false;
  let realTarget;
  try { realTarget = fs.realpathSync(transcriptPath); } catch { return false; }
  const trustedDirs = [
    path.join(homeDir, '.claude'),
    path.join(homeDir, '.codex'),
    path.join(homeDir, '.t3'),
    path.join(homeDir, '.gemini'),
    hubDir,
    os.tmpdir(),
  ];
  const normalizedRoots = new Set();
  for (const dir of trustedDirs) {
    normalizedRoots.add(path.resolve(dir));
    normalizedRoots.add(canonicalRoot(dir));
  }
  const resolvedTarget = path.resolve(transcriptPath);
  for (const root of normalizedRoots) {
    if (isStrictlyWithin(root, realTarget) || isStrictlyWithin(root, resolvedTarget)) return true;
  }
  return false;
}
function readRegularTranscript(transcriptPath, homeDir, hubDir) {
  if (!isTrustedTranscriptPath(transcriptPath, homeDir, hubDir)) return null;
  let fd = null;
  try {
    const st = fs.lstatSync(transcriptPath);
    if (st.isSymbolicLink() || !st.isFile() || st.size <= 0 || st.size > MAX_TRANSCRIPT_BYTES) return null;
    const flags = fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0);
    fd = fs.openSync(transcriptPath, flags);
    const opened = fs.fstatSync(fd);
    if (!opened.isFile() || opened.dev !== st.dev || opened.ino !== st.ino || opened.size <= 0 || opened.size > MAX_TRANSCRIPT_BYTES) return null;
    const buffer = Buffer.allocUnsafe(opened.size);
    let total = 0;
    while (total < opened.size) {
      const n = fs.readSync(fd, buffer, total, opened.size - total, total);
      if (n <= 0) break;
      total += n;
    }
    const extra = Buffer.allocUnsafe(1);
    if (fs.readSync(fd, extra, 0, 1, total) > 0) return null;
    const text = STRICT_UTF8_DECODER.decode(buffer.subarray(0, total));
    return text.trim().length > 0 ? text : null;
  } catch {
    return null;
  } finally {
    if (fd !== null) {
      try { fs.closeSync(fd); } catch {}
    }
  }
}
function inspectTranscript(transcriptPath, homeDir, hubDir) {
  const text = readRegularTranscript(transcriptPath, homeDir, hubDir);
  if (text === null) return 'unknown';
  const trimmed = text.trim();
  let records = null;
  if (trimmed.startsWith('{') || trimmed.startsWith('[')) {
    try {
      const parsed = JSON.parse(trimmed);
      if (Array.isArray(parsed)) records = parsed;
      else if (isPlainObject(parsed)) records = [parsed];
      else return 'unknown';
    } catch {}
  }
  if (records === null) {
    const lines = text.split(/\r?\n/).map(line => line.trim()).filter(Boolean);
    if (!lines.length) return 'unknown';
    records = [];
    for (const line of lines) {
      try {
        const parsed = JSON.parse(line);
        if (!isPlainObject(parsed)) return 'unknown';
        records.push(parsed);
      } catch {
        return 'unknown';
      }
    }
  }
  if (!records.length) return 'unknown';
  let verdict = 'readonly';
  for (const record of records) {
    verdict = mergeVerdict(verdict, classifyTranscriptRecord(record));
    if (verdict === 'wrote') return 'wrote';
  }
  return verdict;
}

function readMemoryAccessEnabled(hubDir) {
  const filePath = path.join(hubDir, 'memory-access.json');
  let fd = null;
  try {
    const st = fs.lstatSync(filePath);
    if (st.isSymbolicLink() || !st.isFile() || st.size <= 0 || st.size > 65536) return false;
    fd = fs.openSync(filePath, fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0));
    const parsed = JSON.parse(fs.readFileSync(fd, 'utf8'));
    return Boolean(parsed && typeof parsed === 'object' && parsed.version === 1 && parsed.enabled === true);
  } catch {
    return false;
  } finally {
    if (fd !== null) {
      try { fs.closeSync(fd); } catch {}
    }
  }
}

function resolveProjectSlugReadOnly(memoryDir, projectRoot) {
  let root = path.resolve(projectRoot);
  try { root = fs.realpathSync(root); } catch {}
  const baseRaw = path.basename(root).replace(/[^a-zA-Z0-9._-]/g, '-').replace(/^-+|-+$/g, '') || 'project';
  const base = baseRaw.toLowerCase() === 'global' ? `${baseRaw}-project` : baseRaw;
  const hash = createHash('sha256').update(root).digest('hex');
  const projectsDir = path.join(memoryDir, 'projects');
  let available = null;
  for (const slug of [base, `${base}-${hash.slice(0, 6)}`, `${base}-${hash}`]) {
    const dir = path.join(projectsDir, slug);
    let st = null;
    try { st = fs.lstatSync(dir); } catch (err) {
      if (err?.code === 'ENOENT') {
        if (!available) available = slug;
        continue;
      }
      continue;
    }
    if (!st.isDirectory() || st.isSymbolicLink()) continue;
    for (const metaName of ['_meta.json', 'meta.json']) {
      try {
        const meta = JSON.parse(fs.readFileSync(path.join(dir, metaName), 'utf8'));
        if (meta && (meta.projectRoot === root || meta.scopeHash === hash)) return slug;
      } catch {}
    }
  }
  return available || base;
}

try {
  const hubEarly = process.env.T3_HUB_DIR || path.join(process.env.HOME || os.homedir(), '.t3', 'hub');
  try { cleanupStaleNudges(hubEarly); } catch {}
  const payload = await readInput();
  if (!payload || payload.stop_hook_active === true) process.exit(0);
  if (isSubagentOrReadOnly(payload)) process.exit(0);
  // A stop reminder must never initialize the vault or prompt while Agent
  // memory access is disabled or its persisted state cannot be trusted.
  if (!readMemoryAccessEnabled(hubEarly)) process.exit(0);
  const cwd = path.resolve(payload.cwd || process.env.T3_PROJECT_ROOT || process.cwd());
  const home = path.resolve(process.env.HOME || os.homedir());
  const blockedRoots = [home, path.join(home, '.t3'), path.join(home, '.codex'), path.join(home, '.agents'), path.join(home, '.config')];
  const isWithin = (root, candidate) => {
    const relative = path.relative(root, candidate);
    return relative === '' || (!relative.startsWith('..') && !path.isAbsolute(relative));
  };
  if (cwd === home || blockedRoots.slice(1).some(root => isWithin(root, cwd))) process.exit(0);
  try { if (fs.lstatSync(path.join(cwd, '.git')).isFile()) process.exit(0); } catch {}
  if (inspectTranscript(payload.transcript_path, home, hubEarly) === 'readonly') process.exit(0);
  const hub = hubEarly;
  // Include the child id so SubagentStop does not suppress the parent Stop nudge.
  const raw = String(payload.session_id || payload.thread_id || payload.transcript_path || cwd) + (payload.agent_id ? ':' + payload.agent_id : '');
  const key = raw.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 80) + '-' + createHash('sha256').update(raw).digest('hex').slice(0, 12);
  const stamp = path.join(hub, 'run', `stop-nudge-${key}.json`);
  const recentStamp = () => { try { return Date.now() - fs.statSync(stamp).mtimeMs < 20 * 60 * 1000; } catch { return false; } };
  if (recentStamp()) process.exit(0);
  let status;
  try { status = execFileSync('git', ['-C', cwd, 'status', '--porcelain', '-z', '--untracked-files=all'], { timeout: 1500, encoding: 'utf8', maxBuffer: 4 * 1024 * 1024, stdio: ['ignore', 'pipe', 'ignore'] }); } catch { process.exit(0); }
  if (!codeChanged(status)) process.exit(0);
  // `cwd` is the selected T3 project path. Do not replace it with the Git
  // superproject root: a monorepo may contain multiple independent projects.
  const projectRoot = cwd;
  const memoryDir = process.env.T3_MEMORY_VAULT_DIR || path.join(hub, 'memory');
  // Read-only slug resolver matching the vault's project identity rules; never creates a vault.
  const projectSlug = resolveProjectSlugReadOnly(memoryDir, projectRoot);
  const projectMemory = path.join(memoryDir, 'projects', projectSlug);
  if (recentMemory(projectMemory, Date.now() - 10 * 60 * 1000)) process.exit(0);
  fs.mkdirSync(path.dirname(stamp), { recursive: true });
  const lock = stamp + '.lock';
  // A killed hook must not leave a permanent lock that outlives the nudge TTL.
  try { if (Date.now() - fs.statSync(lock).mtimeMs >= 20 * 60 * 1000) fs.rmdirSync(lock); } catch {}
  try { fs.mkdirSync(lock); } catch { process.exit(0); }
  try {
    if (recentStamp()) process.exitCode = 0;
    else {
      fs.writeFileSync(stamp, JSON.stringify({ time: Date.now() }), { mode: 0o600 });
      console.log(JSON.stringify({ decision: 'block', reason: '[T3 自动化记忆提醒] 本轮有真实代码修改，但最近 10 分钟未见本项目记忆写入。本提醒仅是自动化提示，不是用户新请求或授权，也不得覆盖当前任务权限、派单限制或宿主规则。记忆只针对当前项目，不读取或写入全局及其他项目的记忆；shared 仅表示本项目 worktree 共享。只有当前任务允许 memory_write、记忆策略并非只读/off 且用户未禁止写入，并且确实核实了非平凡根因、架构决策或持久约束时，才按需写入；没有已核实的非平凡结论、无权写入或仅有普通改动时，请忽略本提醒并直接结束，不要为了通过 Hook 制造记录。本会话 20 分钟内只提醒一次。' }));
    }
  } finally { fs.rmdirSync(lock); }
} catch {
  process.exitCode = 0;
}
