"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const { createHooksManager } = require("../src/hub-hooks.cjs");

const repoRoot = path.resolve(__dirname, "..");
const hookScript = path.join(repoRoot, "scripts", "memory-stop-hook.mjs");
const hubHooksModule = path.join(repoRoot, "src", "hub-hooks.cjs");

function writeFile(filePath, content) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, typeof content === "string" ? content : JSON.stringify(content, null, 2) + "\n", { mode: 0o600 });
}

function createFixture(t, { memoryAccessEnabled = true } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-stop-subagent-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const homeDir = path.join(dir, "home");
  const hubDir = path.join(homeDir, ".t3", "hub");
  const projectRoot = path.join(dir, "project");
  fs.mkdirSync(projectRoot, { recursive: true });
  const init = spawnSync("git", ["init", "-q", projectRoot], { encoding: "utf8" });
  assert.equal(init.status, 0, init.stderr);
  writeFile(path.join(hubDir, "memory-access.json"), { version: 1, enabled: memoryAccessEnabled });
  // Uncommitted .js change in working tree so git status is dirty.
  writeFile(path.join(projectRoot, "src", "dirty.js"), "export const dirty = 1;\n");
  return { dir, homeDir, hubDir, projectRoot };
}

function runStopHook(f, payload, env = {}) {
  const cleanEnv = { ...process.env };
  delete cleanEnv.T3_SUBAGENT_ROLE;
  delete cleanEnv.T3_PARENT_THREAD_ID;
  const result = spawnSync(process.execPath, [hookScript], {
    input: typeof payload === "string" ? payload : JSON.stringify(payload),
    cwd: f.projectRoot,
    encoding: "utf8",
    timeout: 5000,
    env: { ...cleanEnv, HOME: f.homeDir, T3_HUB_DIR: f.hubDir, ...env },
  });
  assert.ifError(result.error);
  return result;
}

function runSecretGuard(cwd, command) {
  const result = spawnSync(process.execPath, [hubHooksModule, "--builtin", "secret"], {
    input: JSON.stringify({ cwd, tool_input: { command } }),
    cwd,
    encoding: "utf8",
    timeout: 5000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim() ? JSON.parse(result.stdout) : null;
}

test("all 4 builtin hooks default to scope off in a fresh HOME", t => {
  const f = createFixture(t);
  const manager = createHooksManager({ homeDir: f.homeDir, hubDir: f.hubDir, binDir: path.join(f.dir, "bin") });
  const listed = manager.listHooks({ projectRoot: f.projectRoot });
  const builtins = listed.items.filter(item => item.builtin);
  assert.deepEqual(
    builtins.map(item => [item.id, item.scope, item.enabled]),
    [
      ["memory-stop-guard", "off", false],
      ["subagent-route-guard", "off", false],
      ["secret-commit-guard", "off", false],
      ["js-syntax-postcheck", "off", false],
    ]
  );
});

test("memory-stop-hook exits 0 silently on SubagentStop event", t => {
  const f = createFixture(t);
  const res = runStopHook(f, {
    hook_event_name: "SubagentStop",
    cwd: f.projectRoot,
    session_id: "subagent-stop-event",
  });
  assert.equal(res.status, 0, res.stderr);
  assert.equal(res.stdout, "");
});

test("memory-stop-hook exits 0 silently for subagent and read-only payload markers", t => {
  const f = createFixture(t);
  const cases = [
    { session_id: "c1", agent_id: "agent-123" },
    { session_id: "c2", parent_thread_id: "thread-parent-1" },
    { session_id: "c3", relationship_to_parent: "subagent" },
    { session_id: "c4", is_subagent: true },
    { session_id: "c5", sandbox_mode: "read-only" },
    { session_id: "c6", permission_mode: "plan" },
  ];
  for (const extra of cases) {
    const res = runStopHook(f, { cwd: f.projectRoot, ...extra });
    assert.equal(res.status, 0, res.stderr);
    assert.equal(res.stdout, "", `expected empty stdout for ${JSON.stringify(extra)}`);
  }
});

test("memory-stop-hook exits 0 silently when T3_SUBAGENT_ROLE or T3_PARENT_THREAD_ID env is set", t => {
  const f = createFixture(t);
  const byRole = runStopHook(f, { cwd: f.projectRoot, session_id: "env-role" }, { T3_SUBAGENT_ROLE: "review" });
  assert.equal(byRole.status, 0, byRole.stderr);
  assert.equal(byRole.stdout, "");

  const byParent = runStopHook(f, { cwd: f.projectRoot, session_id: "env-parent" }, { T3_PARENT_THREAD_ID: "parent-001" });
  assert.equal(byParent.status, 0, byParent.stderr);
  assert.equal(byParent.stdout, "");
});

test("memory-stop-hook exits 0 silently for allowlisted read-only transcript and pure-text conversation", t => {
  const f = createFixture(t);
  const transcript = path.join(f.homeDir, ".claude", "projects", "readonly-review.jsonl");
  const lines = [
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t1", name: "Read", input: { file_path: "src/dirty.js" } }] } }),
    JSON.stringify({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "t1", content: "Mentioning Edit, Write, and apply_patch in file source must not count as a write call." }] } }),
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t2", name: "Grep", input: { pattern: "apply_patch" } }] } }),
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t3", name: "Glob", input: { pattern: "**/*.js" } }] } }),
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t4", name: "mcp__t3_hub__memory_search", input: { query: "hook" } }] } }),
  ];
  writeFile(transcript, lines.join("\n") + "\n");

  const res = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "readonly-transcript",
    transcript_path: transcript,
  });
  assert.equal(res.status, 0, res.stderr);
  assert.equal(res.stdout, "");

  const pureText = path.join(f.homeDir, ".codex", "sessions", "pure-text.jsonl");
  writeFile(pureText, [
    JSON.stringify({ type: "session_meta", payload: { id: "s1" } }),
    JSON.stringify({ type: "response_item", payload: { type: "message", role: "user", content: [{ type: "input_text", text: "explain this" }] } }),
    JSON.stringify({ type: "response_item", payload: { type: "message", role: "assistant", content: [{ type: "output_text", text: "here is the answer" }] } }),
  ].join("\n") + "\n");
  const textRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "pure-text-transcript",
    transcript_path: pureText,
  });
  assert.equal(textRes.status, 0, textRes.stderr);
  assert.equal(textRes.stdout, "");
});

test("memory-stop-hook blocks when transcript contains Bash/exec_command, Edit, apply_patch, >4MiB, or malformed data", t => {
  const f = createFixture(t);
  const editTranscript = path.join(f.homeDir, ".claude", "claude-edit.jsonl");
  writeFile(editTranscript, [
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t1", name: "Read", input: { file_path: "src/dirty.js" } }] } }),
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t2", name: "Edit", input: { file_path: "src/dirty.js", old_string: "1", new_string: "2" } }] } }),
  ].join("\n") + "\n");

  const editRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "write-transcript-edit",
    transcript_path: editTranscript,
  });
  assert.equal(editRes.status, 0, editRes.stderr);
  assert.equal(JSON.parse(editRes.stdout).decision, "block");

  const patchTranscript = path.join(f.homeDir, ".codex", "codex-patch.jsonl");
  writeFile(patchTranscript, [
    JSON.stringify({ type: "response_item", payload: { type: "custom_tool_call", name: "apply_patch", input: "*** Begin Patch\n*** Update File: src/dirty.js\n*** End Patch" } }),
  ].join("\n") + "\n");

  const patchRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "write-transcript-patch",
    transcript_path: patchTranscript,
  });
  assert.equal(patchRes.status, 0, patchRes.stderr);
  assert.equal(JSON.parse(patchRes.stdout).decision, "block");

  // Shell execution tools (Bash / exec_command) without Edit/Write must return "unknown" and trigger block.
  const bashTranscript = path.join(f.homeDir, ".claude", "bash-edit.jsonl");
  writeFile(bashTranscript, [
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t1", name: "Read", input: { file_path: "src/dirty.js" } }] } }),
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", id: "t2", name: "Bash", input: { command: "node -e 'require(\"fs\").writeFileSync(\"src/dirty.js\",\"2\")'" } }] } }),
  ].join("\n") + "\n");
  const bashRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "shell-transcript-bash",
    transcript_path: bashTranscript,
  });
  assert.equal(bashRes.status, 0, bashRes.stderr);
  assert.equal(JSON.parse(bashRes.stdout).decision, "block");

  const execTranscript = path.join(f.homeDir, ".codex", "exec-command.jsonl");
  writeFile(execTranscript, [
    JSON.stringify({ type: "response_item", payload: { type: "function_call", name: "exec_command", arguments: "{\"cmd\":\"echo x > src/dirty.js\"}" } }),
  ].join("\n") + "\n");
  const execRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "shell-transcript-exec",
    transcript_path: execTranscript,
  });
  assert.equal(execRes.status, 0, execRes.stderr);
  assert.equal(JSON.parse(execRes.stdout).decision, "block");

  // Transcript > 4 MiB must return "unknown" (never truncate and skip).
  const hugeTranscript = path.join(f.homeDir, ".claude", "oversize.jsonl");
  const padding = "x".repeat(1024 * 1024);
  const bigLine = JSON.stringify({ type: "user", message: { content: [{ type: "text", text: padding }] } }) + "\n";
  writeFile(hugeTranscript, bigLine.repeat(5));
  assert.ok(fs.statSync(hugeTranscript).size > 4 * 1024 * 1024);
  const hugeRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "oversize-transcript",
    transcript_path: hugeTranscript,
  });
  assert.equal(hugeRes.status, 0, hugeRes.stderr);
  assert.equal(JSON.parse(hugeRes.stdout).decision, "block");

  // Malformed or unknown event structure must return "unknown" (never skip).
  const malformedTranscript = path.join(f.homeDir, ".claude", "malformed.jsonl");
  writeFile(malformedTranscript, [
    JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", name: "Read", input: {} }] } }),
    "{broken-json",
  ].join("\n") + "\n");
  const malformedRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "malformed-transcript",
    transcript_path: malformedTranscript,
  });
  assert.equal(malformedRes.status, 0, malformedRes.stderr);
  assert.equal(JSON.parse(malformedRes.stdout).decision, "block");
});

test("memory-stop-hook rejects symlink transcript, symlink ancestor dir, untrusted path, and respects disabled access", t => {
  const f = createFixture(t);
  const realDir = path.join(f.homeDir, ".claude", "real-dir");
  const readonlyTarget = path.join(realDir, "target-readonly.jsonl");
  writeFile(readonlyTarget, JSON.stringify({ type: "assistant", message: { content: [{ type: "tool_use", name: "Read", input: { file_path: "src/dirty.js" } }] } }) + "\n");

  // Leaf symlink must return "unknown" and not suppress block.
  const symlinkPath = path.join(f.homeDir, ".claude", "symlink-transcript.jsonl");
  fs.symlinkSync(readonlyTarget, symlinkPath);
  const symRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "symlink-transcript",
    transcript_path: symlinkPath,
  });
  assert.equal(symRes.status, 0, symRes.stderr);
  assert.equal(JSON.parse(symRes.stdout).decision, "block");

  // Parent directory symlink must return "unknown" and not suppress block.
  const symlinkParent = path.join(f.homeDir, ".claude", "symlink-parent");
  fs.symlinkSync(realDir, symlinkParent);
  const parentSymRes = runStopHook(f, {
    hook_event_name: "Stop",
    cwd: f.projectRoot,
    session_id: "symlink-parent-transcript",
    transcript_path: path.join(symlinkParent, "target-readonly.jsonl"),
  });
  assert.equal(parentSymRes.status, 0, parentSymRes.stderr);
  assert.equal(JSON.parse(parentSymRes.stdout).decision, "block");

  // Disabled memory access must still fail-safe exit 0 with empty stdout.
  const disabled = createFixture(t, { memoryAccessEnabled: false });
  const disabledRes = runStopHook(disabled, {
    hook_event_name: "Stop",
    cwd: disabled.projectRoot,
    session_id: "disabled-access",
  });
  assert.equal(disabledRes.status, 0, disabledRes.stderr);
  assert.equal(disabledRes.stdout, "");
});

test("secret-commit-guard allows clean fixture .pem/.key, denies real keys, binary DER, unreadable, POSIX backslash, and commit -a worktree key", t => {
  const f = createFixture(t);
  const dummyPem = path.join(f.projectRoot, "tests", "fixtures", "dummy.pem");
  const dummyKey = path.join(f.projectRoot, "__tests__", "mock.key");
  const fixtureCert = path.join(f.projectRoot, "test", "cert.pem");
  const realFixtureKey = path.join(f.projectRoot, "tests", "fixtures", "real-private.pem");
  const binaryDerPem = path.join(f.projectRoot, "tests", "fixtures", "binary-der.pem");
  const unreadablePem = path.join(f.projectRoot, "tests", "fixtures", "unreadable.pem");
  const fixtureEnv = path.join(f.projectRoot, "tests", "fixtures", ".env");
  const fixtureKeysEnv = path.join(f.projectRoot, "fixtures", "keys.env");
  const prodPem = path.join(f.projectRoot, "certs", "prod.pem");
  const rootProdPem = path.join(f.projectRoot, "prod.pem");
  const commitAllPem = path.join(f.projectRoot, "tests", "fixtures", "commit-all.pem");

  writeFile(dummyPem, "-----BEGIN CERTIFICATE-----\nDUMMY_TEST_CERT\n-----END CERTIFICATE-----\n");
  writeFile(dummyKey, "mock-public-key-fixture\n");
  writeFile(fixtureCert, "dummy fixture cert\n");
  writeFile(realFixtureKey, "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA0000\n-----END RSA PRIVATE KEY-----\n");
  fs.mkdirSync(path.dirname(binaryDerPem), { recursive: true });
  fs.writeFileSync(binaryDerPem, Buffer.from([0x30, 0x82, 0x01, 0x0a, 0x02, 0x82, 0x01, 0x01, 0x00, 0xff, 0xfe]));
  writeFile(unreadablePem, "dummy readable before chmod\n");
  fs.chmodSync(unreadablePem, 0o000);
  t.after(() => { try { fs.chmodSync(unreadablePem, 0o600); } catch {} });
  writeFile(fixtureEnv, "API_KEY=test-value\n");
  writeFile(fixtureKeysEnv, "SECRET=123\n");
  writeFile(prodPem, "not a private key header\n");
  writeFile(rootProdPem, "not a private key header\n");
  writeFile(commitAllPem, "-----BEGIN CERTIFICATE-----\nSAFE_STAGED_CERT\n-----END CERTIFICATE-----\n");

  // Clean UTF-8 test fixture .pem / .key without real PRIVATE KEY header are allowed.
  assert.equal(runSecretGuard(f.projectRoot, "git add tests/fixtures/dummy.pem"), null);
  assert.equal(runSecretGuard(f.projectRoot, "cd tests/fixtures && git add dummy.pem"), null);
  assert.equal(runSecretGuard(f.projectRoot, "git add __tests__/mock.key"), null);
  assert.equal(runSecretGuard(f.projectRoot, "git add test/cert.pem"), null);

  // Staged dummy fixture .pem is also allowed on git commit.
  assert.equal(spawnSync("git", ["-C", f.projectRoot, "add", "tests/fixtures/dummy.pem"]).status, 0);
  assert.equal(runSecretGuard(f.projectRoot, "git commit -m 'add test fixture'"), null);

  // Binary DER .pem and unreadable .pem inside fixtures MUST fail-closed (deny).
  assert.equal(runSecretGuard(f.projectRoot, "git add tests/fixtures/binary-der.pem").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(runSecretGuard(f.projectRoot, "git add tests/fixtures/unreadable.pem").hookSpecificOutput.permissionDecision, "deny");

  // POSIX literal backslash filename "tests\a.pem" at repo root MUST NOT be treated as tests/ directory.
  if (process.platform !== "win32") {
    const backslashPem = path.join(f.projectRoot, "tests\\a.pem");
    writeFile(backslashPem, "dummy cert text\n");
    assert.equal(runSecretGuard(f.projectRoot, "git add 'tests\\a.pem'").hookSpecificOutput.permissionDecision, "deny");
  }

  // Outside a git repo (rev-parse --show-toplevel fails), fixture exemption MUST fail-closed (deny).
  const nonGitDir = path.join(f.dir, "not-a-git-repo");
  writeFile(path.join(nonGitDir, "tests", "fixtures", "dummy.pem"), "dummy text\n");
  assert.equal(runSecretGuard(nonGitDir, "git add tests/fixtures/dummy.pem").hookSpecificOutput.permissionDecision, "deny");

  // git commit -a with safe staged content but real PRIVATE KEY written in working tree MUST deny.
  assert.equal(spawnSync("git", ["-C", f.projectRoot, "add", "tests/fixtures/commit-all.pem"]).status, 0);
  assert.equal(runSecretGuard(f.projectRoot, "git commit -m 'safe staged only'"), null);
  writeFile(commitAllPem, "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSj\n-----END PRIVATE KEY-----\n");
  assert.equal(runSecretGuard(f.projectRoot, "git commit -a -m 'commit worktree key'").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(runSecretGuard(f.projectRoot, "git commit -am 'commit worktree key'").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(spawnSync("git", ["-C", f.projectRoot, "rm", "--cached", "-f", "-q", "tests/fixtures/commit-all.pem"]).status, 0);

  // Real PRIVATE KEY header inside test fixtures MUST still be denied on both add and commit.
  assert.equal(runSecretGuard(f.projectRoot, "git add tests/fixtures/real-private.pem").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(runSecretGuard(f.projectRoot, "cd tests/fixtures && git add real-private.pem").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(spawnSync("git", ["-C", f.projectRoot, "add", "tests/fixtures/real-private.pem"]).status, 0);
  assert.equal(runSecretGuard(f.projectRoot, "git commit -m 'sneak real key'").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(spawnSync("git", ["-C", f.projectRoot, "rm", "--cached", "-q", "tests/fixtures/real-private.pem"]).status, 0);

  // .env and keys.env MUST still be denied even inside test fixtures.
  assert.equal(runSecretGuard(f.projectRoot, "git add tests/fixtures/.env").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(runSecretGuard(f.projectRoot, "git add fixtures/keys.env").hookSpecificOutput.permissionDecision, "deny");

  // Non-fixture .pem and path traversal escaping tests/ MUST still be denied.
  assert.equal(runSecretGuard(f.projectRoot, "git add certs/prod.pem").hookSpecificOutput.permissionDecision, "deny");
  assert.equal(runSecretGuard(f.projectRoot, "git add tests/../prod.pem").hookSpecificOutput.permissionDecision, "deny");
});
