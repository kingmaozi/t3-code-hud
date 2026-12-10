"use strict";

const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const { execFileSync, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const REPO_ROOT = path.resolve(__dirname, "..");
const REF_MJS = path.join(os.homedir(), ".t3", "bin", "t3-dots-relay.mjs");
const RELEASE_BIN = path.join(REPO_ROOT, "rust", "target", "release", "t3-hub");

function makeBasePolicy(overrides = {}) {
  return {
    schema: "t3-dots-policy/1",
    mode: "fusion",
    quotaMode: "independent",
    emergencyStop: false,
    emergencyStopReason: null,
    maxConcurrency: 6,
    writeReconcileTimeoutMin: 15,
    readOnlyTimeoutMin: 30,
    defaultRepoClass: "C",
    wipBackpressure: {
      maxPendingWriteBranches: 2,
      maxPendingAgeHours: 24,
      overflowLane: "pure-test",
    },
    repos: {
      "acme/class-a": {
        class: "A",
        allowedLanes: ["advisor", "review"],
      },
      "acme/class-b": {
        class: "B",
        allowedLanes: ["advisor", "review", "coding", "pure-test"],
        ciSecretIsolated: true,
      },
      "acme/class-c": {
        class: "C",
        allowedLanes: [],
      },
    },
    ...overrides,
  };
}

function makeSandbox(t, policyOverrides = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "t3relay-parity-"));
  t.after(() => {
    fs.rmSync(root, { recursive: true, force: true });
  });
  const refDir = path.join(root, "ref");
  const rustDir = path.join(root, "rust");
  const emptyDotService = path.join(root, "empty-dot-service");
  const emptyCodeDotHome = path.join(root, "empty-code-dot-home");
  fs.mkdirSync(refDir, { recursive: true });
  fs.mkdirSync(rustDir, { recursive: true });
  fs.mkdirSync(emptyDotService, { recursive: true });
  fs.mkdirSync(emptyCodeDotHome, { recursive: true });

  const refPolicy = path.join(refDir, "dots-policy.json");
  const rustPolicy = path.join(rustDir, "dots-policy.json");
  const policyText = `${JSON.stringify(makeBasePolicy(policyOverrides), null, 2)}\n`;
  fs.writeFileSync(refPolicy, policyText, "utf8");
  fs.writeFileSync(rustPolicy, policyText, "utf8");

  const baseEnv = (policyPath, stateDir, extra = {}) => ({
    ...process.env,
    T3_DOTS_POLICY_PATH: policyPath,
    T3_DOTS_STATE_DIR: stateDir,
    DOT_SERVICE_DIR: emptyDotService,
    CODE_DOT_HOME: emptyCodeDotHome,
    DOT_CLI: "",
    DOT_SOCKET_PATH: "",
    ...extra,
  });

  const runRef = (args, extraEnv = {}) => {
    const r = spawnSync(process.execPath, [REF_MJS, ...args], {
      encoding: "utf8",
      env: baseEnv(refPolicy, path.join(refDir, "state"), extraEnv),
    });
    return {
      status: r.status,
      stdout: r.stdout,
      stderr: r.stderr,
      json: r.stdout && r.stdout.trim().startsWith("{") ? JSON.parse(r.stdout) : null,
    };
  };

  const runRust = (args, extraEnv = {}) => {
    const r = spawnSync(RELEASE_BIN, ["relay", ...args], {
      encoding: "utf8",
      env: baseEnv(rustPolicy, path.join(rustDir, "state"), extraEnv),
    });
    return {
      status: r.status,
      stdout: r.stdout,
      stderr: r.stderr,
      json: r.stdout && r.stdout.trim().startsWith("{") ? JSON.parse(r.stdout) : null,
    };
  };

  return { root, refDir, rustDir, refPolicy, rustPolicy, runRef, runRust };
}

function git(cwd, args) {
  return execFileSync("git", ["-c", "core.quotepath=false", ...args], {
    cwd,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
}

function makeTempGitRepo(t, remoteUrl = "https://github.com/acme/class-b.git") {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "t3relay-repo-"));
  t.after(() => {
    fs.rmSync(dir, { recursive: true, force: true });
  });
  git(dir, ["init", "-q"]);
  git(dir, ["config", "user.email", "relay@t3.local"]);
  git(dir, ["config", "user.name", "T3 Relay"]);
  git(dir, ["remote", "add", "origin", remoteUrl]);
  fs.mkdirSync(path.join(dir, "src"), { recursive: true });
  fs.writeFileSync(path.join(dir, "src", "app.js"), "export function add(a, b) {\n  return a + b;\n}\n", "utf8");
  git(dir, ["add", "-A"]);
  git(dir, ["commit", "-q", "-m", "initial"]);
  return dir;
}

function writeMockDotCli(dir, behavior) {
  const scriptPath = path.join(dir, "mock-dot-cli.mjs");
  const code = `#!/usr/bin/env node
import fs from "node:fs";
const args = process.argv.slice(2);
const behavior = ${JSON.stringify(behavior)};
if (args[0] === "health") {
  if (behavior.healthFail) {
    process.stdout.write(JSON.stringify({ ok: false, ready: false, code: "DAEMON_UNAVAILABLE" }) + "\\n");
    process.exit(1);
  }
  process.stdout.write(JSON.stringify({
    ok: true,
    ready: true,
    daemon: "running",
    slack: "ready",
    connection: { state: "ready" },
    capabilities: { chat: { available: true, send: true, messages: true, wait: true } },
  }) + "\\n");
  process.exit(0);
}
if (args[0] === "chat" && args[1] === "send") {
  const msgFileIdx = args.indexOf("--message-file");
  const msgFile = msgFileIdx >= 0 ? args[msgFileIdx + 1] : null;
  if (!msgFile || !fs.existsSync(msgFile)) {
    process.stdout.write(JSON.stringify({ ok: false, code: "MISSING_MSG" }) + "\\n");
    process.exit(1);
  }
  process.stdout.write(JSON.stringify(behavior.sendResp || {
    state: "confirmed",
    conversationId: "conv-parity-1",
    messageTs: "1700000000.000100",
  }) + "\\n");
  process.exit(0);
}
if (args[0] === "chat" && args[1] === "messages") {
  process.stdout.write(JSON.stringify(behavior.messagesResp || {
    state: "ok",
    messages: [],
  }) + "\\n");
  process.exit(0);
}
if (args[0] === "chat" && args[1] === "wait") {
  const waitMs = behavior.waitSleepMs || 0;
  setTimeout(() => {
    process.stdout.write(JSON.stringify(behavior.waitResp || { state: "timeout" }) + "\\n");
    process.exit(0);
  }, waitMs);
}
`;
  fs.writeFileSync(scriptPath, code, { encoding: "utf8", mode: 0o700 });
  return scriptPath;
}

test("check-repo parity: A/B/C/unknown, emergencyStop, normal mode, shared quota", (t) => {
  const sb = makeSandbox(t);
  const cases = [
    ["check-repo", "acme/class-a", "--lane", "review"],
    ["check-repo", "acme/class-a", "--lane", "coding"],
    ["check-repo", "acme/class-b", "--lane", "coding"],
    ["check-repo", "acme/class-c", "--lane", "advisor"],
    ["check-repo", "acme/unknown", "--lane", "advisor"],
    ["check-repo", "bad-repo", "--lane", "advisor"],
    ["check-repo", "acme/class-b", "--lane", "invalid-lane"],
  ];

  for (const args of cases) {
    const ref = sb.runRef(args);
    const rust = sb.runRust(args);
    assert.equal(rust.status, ref.status, `exit mismatch for ${args.join(" ")}`);
    assert.deepEqual(rust.json, ref.json, `JSON mismatch for ${args.join(" ")}`);
  }

  // Emergency stop -> exit 12
  assert.equal(sb.runRef(["stop", "--reason", "drill-parity"]).status, 0);
  assert.equal(sb.runRust(["stop", "--reason", "drill-parity"]).status, 0);
  const refStop = sb.runRef(["check-repo", "acme/class-b", "--lane", "advisor"]);
  const rustStop = sb.runRust(["check-repo", "acme/class-b", "--lane", "advisor"]);
  assert.equal(rustStop.status, 12);
  assert.equal(rustStop.status, refStop.status);
  assert.deepEqual(rustStop.json, refStop.json);

  // Resume -> back to allowed
  assert.equal(sb.runRef(["resume"]).status, 0);
  assert.equal(sb.runRust(["resume"]).status, 0);

  // Normal mode -> exit 13
  assert.equal(sb.runRef(["mode", "normal"]).status, 0);
  assert.equal(sb.runRust(["mode", "normal"]).status, 0);
  const refNorm = sb.runRef(["check-repo", "acme/class-b", "--lane", "advisor"]);
  const rustNorm = sb.runRust(["check-repo", "acme/class-b", "--lane", "advisor"]);
  assert.equal(rustNorm.status, 13);
  assert.equal(rustNorm.status, refNorm.status);
  assert.deepEqual(rustNorm.json, refNorm.json);

  // Shared quota -> review blocked exit 14, advisor allowed with concurrency 1
  assert.equal(sb.runRef(["mode", "fusion", "--quota-mode", "shared"]).status, 0);
  assert.equal(sb.runRust(["mode", "fusion", "--quota-mode", "shared"]).status, 0);
  const refShRev = sb.runRef(["check-repo", "acme/class-b", "--lane", "review"]);
  const rustShRev = sb.runRust(["check-repo", "acme/class-b", "--lane", "review"]);
  assert.equal(rustShRev.status, 14);
  assert.equal(rustShRev.status, refShRev.status);
  assert.deepEqual(rustShRev.json, refShRev.json);

  const refShAdv = sb.runRef(["check-repo", "acme/class-b", "--lane", "advisor"]);
  const rustShAdv = sb.runRust(["check-repo", "acme/class-b", "--lane", "advisor"]);
  assert.equal(rustShAdv.status, 0);
  assert.equal(rustShAdv.json.effectiveConcurrency, 1);
  assert.deepEqual(rustShAdv.json, refShAdv.json);
});

test("scan-secrets parity: clean vs secret-bearing files (exit 0 vs exit 11)", (t) => {
  const sb = makeSandbox(t);
  const cleanFile = path.join(sb.root, "clean.txt");
  const dirtyFile = path.join(sb.root, "dirty.txt");
  fs.writeFileSync(
    cleanFile,
    'const apiKey = process.env.OPENAI_KEY;\nconst sample = { "password": "<REDACTED>" };\n',
    "utf8"
  );
  fs.writeFileSync(
    dirtyFile,
    [
      "token=ghp_1234567890abcdef12345678",
      "slack=xoxb-1234567890-abcdef",
      "aws=AKIAIOSFODNN7EXAMPLE",
      '{"api_key": "supersecretvalue999"}',
      "-----BEGIN RSA PRIVATE KEY-----",
    ].join("\n") + "\n",
    "utf8"
  );

  const refClean = sb.runRef(["scan-secrets", cleanFile]);
  const rustClean = sb.runRust(["scan-secrets", cleanFile]);
  assert.equal(rustClean.status, 0);
  assert.equal(rustClean.status, refClean.status);
  assert.deepEqual(rustClean.json, refClean.json);

  const refDirty = sb.runRef(["scan-secrets", dirtyFile]);
  const rustDirty = sb.runRust(["scan-secrets", dirtyFile]);
  assert.equal(rustDirty.status, 11);
  assert.equal(rustDirty.status, refDirty.status);
  assert.deepEqual(rustDirty.json, refDirty.json);
});

test("status, mode, stop, resume, wip, backpressure, and reconcile parity", (t) => {
  const sb = makeSandbox(t);

  // status with unavailable channel -> exit 5 + fallback: "normal"
  const refSt = sb.runRef(["status"]);
  const rustSt = sb.runRust(["status"]);
  assert.equal(rustSt.status, 5);
  assert.equal(rustSt.status, refSt.status);
  assert.equal(rustSt.json.ok, false);
  assert.equal(rustSt.json.fallback, "normal");
  assert.equal(rustSt.json.recommendedMode, "normal");
  assert.equal(rustSt.json.dotChannel.ready, false);
  assert.equal(rustSt.json.dotChannel.reason, refSt.json.dotChannel.reason);

  // wip add x2 triggers WIP_BACKPRESSURE (exit 16) on coding lane
  const fixedTs = new Date().toISOString();
  for (const id of ["w-1", "w-2"]) {
    const args = ["wip", "add", "--id", id, "--repo", "acme/class-b", "--branch", `dots/${id}`, "--created-at", fixedTs];
    assert.equal(sb.runRef(args).status, 0);
    assert.equal(sb.runRust(args).status, 0);
  }
  const refBp = sb.runRef(["check-repo", "acme/class-b", "--lane", "coding"]);
  const rustBp = sb.runRust(["check-repo", "acme/class-b", "--lane", "coding"]);
  assert.equal(rustBp.status, 16);
  assert.equal(rustBp.status, refBp.status);
  assert.equal(rustBp.json.code, "WIP_BACKPRESSURE");
  assert.equal(rustBp.json.suggestedLane, refBp.json.suggestedLane);

  // wip done clears backpressure
  assert.equal(sb.runRef(["wip", "done", "--id", "w-1"]).status, 0);
  assert.equal(sb.runRust(["wip", "done", "--id", "w-1"]).status, 0);
  assert.equal(sb.runRust(["check-repo", "acme/class-b", "--lane", "coding"]).status, 0);

  // reconcile without --task-id must fail closed (exit 2)
  const refBadRec = sb.runRef(["reconcile", "--clear-freeze"]);
  const rustBadRec = sb.runRust(["reconcile", "--clear-freeze"]);
  assert.equal(rustBadRec.status, 2);
  assert.equal(rustBadRec.status, refBadRec.status);
  assert.equal(rustBadRec.json.code, "TASK_ID_REQUIRED");
  assert.equal(rustBadRec.json.code, refBadRec.json.code);

  // reconcile with --task-id --mark-done
  const refRec = sb.runRef(["reconcile", "--task-id", "w-2", "--mark-done"]);
  const rustRec = sb.runRust(["reconcile", "--task-id", "w-2", "--mark-done"]);
  assert.equal(rustRec.status, 0);
  assert.equal(rustRec.status, refRec.status);
  assert.equal(rustRec.json.reconciledItem.status, "done");
  assert.equal(rustRec.json.reconciledItem.finalVerified, true);
});

test("pack-local-diff (--out, --chunk-dir, verify-chunks cross-parity, .env/secret guards)", (t) => {
  const sb = makeSandbox(t);
  const repoDir = makeTempGitRepo(t);

  // Create unstaged change, untracked text file, .env (must be excluded), binary file (must be excluded)
  fs.writeFileSync(path.join(repoDir, "src", "app.js"), "export function add(a, b) {\n  return a + b + 1;\n}\n", "utf8");
  fs.writeFileSync(path.join(repoDir, "src", "helper.js"), "export const VERSION = '1.0.0';\n", "utf8");
  fs.writeFileSync(path.join(repoDir, ".env"), "SECRET_KEY=should_never_be_packed_123456\n", "utf8");
  fs.writeFileSync(path.join(repoDir, "src", "bin.dat"), Buffer.from([0x00, 0x01, 0x02, 0xff]));

  const refOut = path.join(sb.refDir, "single.md");
  const rustOut = path.join(sb.rustDir, "single.md");
  const basePackArgs = [
    "pack-local-diff",
    "--repo", "acme/class-b",
    "--lane", "review",
    "--git-dir", repoDir,
    "--title", "Audit local diff",
    "--goal", "Verify parity packing",
  ];
  const refSingle = sb.runRef([...basePackArgs, "--out", refOut]);
  const rustSingle = sb.runRust([...basePackArgs, "--out", rustOut]);
  assert.equal(rustSingle.status, 0, rustSingle.stdout + rustSingle.stderr);
  assert.equal(rustSingle.status, refSingle.status);
  assert.deepEqual(rustSingle.json.includedFiles, refSingle.json.includedFiles);
  assert.deepEqual(rustSingle.json.excludedFiles, refSingle.json.excludedFiles);
  assert.deepEqual(rustSingle.json.excludedBinaryFiles, refSingle.json.excludedBinaryFiles);
  assert.equal(rustSingle.json.headSha, refSingle.json.headSha);
  assert.equal(rustSingle.json.recommendedTitle, refSingle.json.recommendedTitle);
  assert.equal(rustSingle.json.slackPointerTemplate, refSingle.json.slackPointerTemplate);
  assert.equal(fs.statSync(rustOut).mode & 0o777, 0o600);
  assert.ok(!fs.readFileSync(rustOut, "utf8").includes("should_never_be_packed"));

  // Chunked mode (>48 KiB) + verify-chunks cross-verification (Rust <-> JS)
  const bigLines = Array.from({ length: 1200 }, (_, i) => `export const ITEM_${i} = "value_${i}_padding_abcdefghij1234567890";`);
  fs.writeFileSync(path.join(repoDir, "src", "large.js"), `${bigLines.join("\n")}\n`, "utf8");

  const refChunkDir = path.join(sb.refDir, "chunks");
  const rustChunkDir = path.join(sb.rustDir, "chunks");
  const refChunked = sb.runRef([...basePackArgs, "--chunk-dir", refChunkDir, "--chunk-bytes", "24576", "--max-chunks", "6"]);
  const rustChunked = sb.runRust([...basePackArgs, "--chunk-dir", rustChunkDir, "--chunk-bytes", "24576", "--max-chunks", "6"]);
  assert.equal(rustChunked.status, 0, rustChunked.stdout + rustChunked.stderr);
  assert.equal(rustChunked.status, refChunked.status);
  assert.equal(rustChunked.json.code, "PACKED_CHUNKED");
  assert.equal(rustChunked.json.mode, "chunked");
  assert.equal(rustChunked.json.totalChunks, refChunked.json.totalChunks);
  assert.ok(rustChunked.json.totalChunks >= 2);
  assert.equal(fs.statSync(path.join(rustChunkDir, "manifest.json")).mode & 0o777, 0o600);

  // Rust verifies Rust chunks AND JS chunks; JS verifies Rust chunks!
  const rustVerifyOwn = sb.runRust(["verify-chunks", "--manifest", path.join(rustChunkDir, "manifest.json"), "--chunks-dir", rustChunkDir]);
  const rustVerifyRef = sb.runRust(["verify-chunks", "--manifest", path.join(refChunkDir, "manifest.json"), "--chunks-dir", refChunkDir]);
  const refVerifyRust = sb.runRef(["verify-chunks", "--manifest", path.join(rustChunkDir, "manifest.json"), "--chunks-dir", rustChunkDir]);
  assert.equal(rustVerifyOwn.status, 0);
  assert.equal(rustVerifyOwn.json.code, "CHUNKS_VERIFIED");
  assert.equal(rustVerifyRef.status, 0);
  assert.equal(rustVerifyRef.json.totalSha256, refChunked.json.totalSha256);
  assert.equal(refVerifyRust.status, 0);
  assert.equal(refVerifyRust.json.totalSha256, rustChunked.json.totalSha256);

  // Over-budget clears stale chunks and exits 2
  const rustOver = sb.runRust([...basePackArgs, "--chunk-dir", rustChunkDir, "--chunk-bytes", "4096", "--max-chunks", "1"]);
  assert.equal(rustOver.status, 2);
  assert.equal(rustOver.json.code, "OVER_BUDGET");
  assert.equal(fs.existsSync(path.join(rustChunkDir, "manifest.json")), false);

  // Secret in diff -> exit 11 SECRET_DETECTED
  fs.writeFileSync(path.join(repoDir, "src", "leak.js"), 'export const k = "ghp_1234567890abcdef12345678";\n', "utf8");
  const refSecret = sb.runRef([...basePackArgs, "--out", path.join(sb.refDir, "leak.md")]);
  const rustSecret = sb.runRust([...basePackArgs, "--out", path.join(sb.rustDir, "leak.md")]);
  assert.equal(rustSecret.status, 11);
  assert.equal(rustSecret.status, refSecret.status);
  assert.equal(rustSecret.json.code, "SECRET_DETECTED");
});

test("dispatch & watch parity with isolated mock DOT_CLI (FINAL, idempotent, bindings, interaction, timeout freeze, channel down)", (t) => {
  const sb = makeSandbox(t);
  const promptFile = path.join(sb.root, "prompt.txt");
  fs.writeFileSync(promptFile, "Review src/app.js carefully.\n", "utf8");

  // 1. Channel down -> exit 5 + fallback: "normal"
  const downCli = writeMockDotCli(path.join(sb.root, "ref"), { healthFail: true });
  const refDown = sb.runRef(
    ["dispatch", "--repo", "acme/class-b", "--lane", "coding", "--message-file", promptFile, "--key", "k-down"],
    { DOT_CLI: downCli }
  );
  const rustDown = sb.runRust(
    ["dispatch", "--repo", "acme/class-b", "--lane", "coding", "--message-file", promptFile, "--key", "k-down"],
    { DOT_CLI: downCli }
  );
  assert.equal(rustDown.status, 5);
  assert.equal(rustDown.status, refDown.status);
  assert.equal(rustDown.json.fallback, "normal");
  assert.equal(rustDown.json.code, refDown.json.code);

  // 2. Healthy dispatch -> FINAL (exit 0) + snapshot 0600 + idempotent watch
  const finalCli = writeMockDotCli(sb.root, {
    messagesResp: {
      state: "ok",
      messages: [
        { ts: "1700000001.000200", text: "Verdict: PASS\nModel Used: GPT-6.2 Astra (max)\n<!-- DOTS_FINAL -->" },
      ],
    },
  });
  const finalArgs = [
    "dispatch", "--repo", "acme/class-b", "--lane", "review",
    "--message-file", promptFile, "--key", "k-final", "--task-id", "t-final",
    "--poll-ms", "50", "--deadline-ms", "5000",
  ];
  const refFinal = sb.runRef(finalArgs, { DOT_CLI: finalCli });
  const rustFinal = sb.runRust(finalArgs, { DOT_CLI: finalCli });
  assert.equal(rustFinal.status, 0, rustFinal.stdout + rustFinal.stderr);
  assert.equal(rustFinal.status, refFinal.status);
  assert.equal(rustFinal.json.status, "FINAL");
  assert.equal(rustFinal.json.conversationId, "conv-parity-1");
  assert.equal(fs.statSync(rustFinal.json.stateFile).mode & 0o777, 0o600);

  // Idempotent watch returns FINAL exit 0
  const rustWatch = sb.runRust(["watch", "--state-file", rustFinal.json.stateFile], { DOT_CLI: finalCli });
  assert.equal(rustWatch.status, 0);
  assert.equal(rustWatch.json.status, "FINAL");

  // Payload mismatch on same key -> exit 2
  const prompt2 = path.join(sb.root, "prompt2.txt");
  fs.writeFileSync(prompt2, "Modified prompt text.\n", "utf8");
  const refPayBad = sb.runRef(
    ["dispatch", "--repo", "acme/class-b", "--lane", "review", "--message-file", prompt2, "--key", "k-final", "--task-id", "t-final"],
    { DOT_CLI: finalCli }
  );
  const rustPayBad = sb.runRust(
    ["dispatch", "--repo", "acme/class-b", "--lane", "review", "--message-file", prompt2, "--key", "k-final", "--task-id", "t-final"],
    { DOT_CLI: finalCli }
  );
  assert.equal(rustPayBad.status, 2);
  assert.equal(rustPayBad.status, refPayBad.status);
  assert.equal(rustPayBad.json.code, "PAYLOAD_BINDING_MISMATCH");

  // Watch identity mismatch -> exit 2
  const rustBadWatch = sb.runRust(
    ["watch", "--state-file", rustFinal.json.stateFile, "--lane", "coding"],
    { DOT_CLI: finalCli }
  );
  assert.equal(rustBadWatch.status, 2);
  assert.equal(rustBadWatch.json.code, "WATCH_IDENTITY_MISMATCH");

  // 3. HUMAN_GATE_REQUIRED -> exit 3
  const humanCli = writeMockDotCli(sb.rustDir, {
    messagesResp: {
      state: "ok",
      messages: [{ ts: "1700000002.000001", text: "请点击网页上的审批按钮完成人工审批" }],
    },
  });
  const refHuman = sb.runRef(
    ["dispatch", "--repo", "acme/class-b", "--lane", "review", "--message-file", promptFile, "--key", "k-human", "--poll-ms", "50", "--deadline-ms", "3000"],
    { DOT_CLI: humanCli }
  );
  const rustHuman = sb.runRust(
    ["dispatch", "--repo", "acme/class-b", "--lane", "review", "--message-file", promptFile, "--key", "k-human", "--poll-ms", "50", "--deadline-ms", "3000"],
    { DOT_CLI: humanCli }
  );
  assert.equal(rustHuman.status, 3);
  assert.equal(rustHuman.status, refHuman.status);
  assert.equal(rustHuman.json.status, "HUMAN_GATE_REQUIRED");

  // 4. Write lane timeout -> exit 4 WRITE_TIMEOUT_FROZEN -> check-repo exit 15 -> reconcile clears freeze
  const timeoutCli = writeMockDotCli(path.join(sb.root, "timeout-cli-dir"), (() => {
    fs.mkdirSync(path.join(sb.root, "timeout-cli-dir"), { recursive: true });
    return { messagesResp: { state: "ok", messages: [] }, waitResp: { state: "timeout" }, waitSleepMs: 60 };
  })());
  const toArgs = [
    "dispatch", "--repo", "acme/class-b", "--lane", "coding",
    "--message-file", promptFile, "--key", "k-write-to", "--task-id", "t-write-to",
    "--poll-ms", "50", "--deadline-ms", "120",
  ];
  const refTo = sb.runRef(toArgs, { DOT_CLI: timeoutCli });
  const rustTo = sb.runRust(toArgs, { DOT_CLI: timeoutCli });
  assert.equal(rustTo.status, 4);
  assert.equal(rustTo.status, refTo.status);
  assert.equal(rustTo.json.status, "WRITE_TIMEOUT_FROZEN");
  assert.equal(rustTo.json.writeFrozen, true);

  // Subsequent coding check-repo is frozen (exit 15)
  const refFrz = sb.runRef(["check-repo", "acme/class-b", "--lane", "coding"]);
  const rustFrz = sb.runRust(["check-repo", "acme/class-b", "--lane", "coding"]);
  assert.equal(rustFrz.status, 15);
  assert.equal(rustFrz.status, refFrz.status);
  assert.equal(rustFrz.json.code, "WRITE_FROZEN_NEEDS_RECONCILE");

  // Reconcile clears freeze -> coding allowed again (exit 0)
  const refClear = sb.runRef(["reconcile", "--task-id", "t-write-to", "--clear-freeze", "--mark-done"]);
  const rustClear = sb.runRust(["reconcile", "--task-id", "t-write-to", "--clear-freeze", "--mark-done"]);
  assert.equal(rustClear.status, 0);
  assert.equal(rustClear.status, refClear.status);
  assert.equal(rustClear.json.writeFrozen, false);
  assert.equal(sb.runRust(["check-repo", "acme/class-b", "--lane", "coding"]).status, 0);

  // 5. --send-only -> watch (read-only TIMEOUT exit 4, writeFrozen=false) + STATE_BINDING_MISMATCH
  const sendOnlyArgs = [
    "dispatch", "--repo", "acme/class-b", "--lane", "advisor",
    "--message-file", promptFile, "--key", "k-ro-so", "--task-id", "t-ro-so",
    "--send-only", "--poll-ms", "50", "--deadline-ms", "120",
  ];
  const refSo = sb.runRef(sendOnlyArgs, { DOT_CLI: timeoutCli });
  const rustSo = sb.runRust(sendOnlyArgs, { DOT_CLI: timeoutCli });
  assert.equal(rustSo.status, 0);
  assert.equal(rustSo.status, refSo.status);
  assert.equal(rustSo.json.status, "SENT");
  assert.equal(rustSo.json.payloadSha256, refSo.json.payloadSha256);

  // STATE_BINDING_MISMATCH when reusing state-file with different lane
  const refSbm = sb.runRef(
    ["dispatch", "--repo", "acme/class-b", "--lane", "review", "--message-file", promptFile, "--key", "k-ro-so", "--task-id", "t-ro-so", "--state-file", refSo.json.stateFile],
    { DOT_CLI: timeoutCli }
  );
  const rustSbm = sb.runRust(
    ["dispatch", "--repo", "acme/class-b", "--lane", "review", "--message-file", promptFile, "--key", "k-ro-so", "--task-id", "t-ro-so", "--state-file", rustSo.json.stateFile],
    { DOT_CLI: timeoutCli }
  );
  assert.equal(rustSbm.status, 2);
  assert.equal(rustSbm.status, refSbm.status);
  assert.equal(rustSbm.json.code, "STATE_BINDING_MISMATCH");

  // Watch on read-only state -> TIMEOUT exit 4 without freezing ledger
  const refRoTo = sb.runRef(["watch", "--state-file", refSo.json.stateFile, "--poll-ms", "50"], { DOT_CLI: timeoutCli });
  const rustRoTo = sb.runRust(["watch", "--state-file", rustSo.json.stateFile, "--poll-ms", "50"], { DOT_CLI: timeoutCli });
  assert.equal(rustRoTo.status, 4);
  assert.equal(rustRoTo.status, refRoTo.status);
  assert.equal(rustRoTo.json.status, "TIMEOUT");
  assert.equal(rustRoTo.json.writeFrozen, false);
});

test("pack-local-diff edge parity: --base + --files partial coverage, single mode in --chunk-dir, SOURCE_REPO_MISMATCH (exit 18)", (t) => {
  const sb = makeSandbox(t);
  const repoDir = makeTempGitRepo(t);
  const baseSha = git(repoDir, ["rev-parse", "HEAD"]).trim();
  fs.writeFileSync(path.join(repoDir, "src", "committed.js"), "export const C = 1;\n", "utf8");
  git(repoDir, ["add", "src/committed.js"]);
  git(repoDir, ["commit", "-q", "-m", "add committed"]);
  fs.writeFileSync(path.join(repoDir, "src", "staged.js"), "export const S = 2;\n", "utf8");
  git(repoDir, ["add", "src/staged.js"]);

  const refSingleChunkDir = path.join(sb.refDir, "single-chunk");
  const rustSingleChunkDir = path.join(sb.rustDir, "single-chunk");
  const args = [
    "pack-local-diff",
    "--repo", "acme/class-b",
    "--lane", "advisor",
    "--git-dir", repoDir,
    "--title", "Partial base slice",
    "--base", baseSha,
    "--files", "src/committed.js",
  ];
  const refRes = sb.runRef([...args, "--chunk-dir", refSingleChunkDir]);
  const rustRes = sb.runRust([...args, "--chunk-dir", rustSingleChunkDir]);
  assert.equal(rustRes.status, 0);
  assert.equal(rustRes.status, refRes.status);
  assert.equal(rustRes.json.mode, "single");
  assert.equal(rustRes.json.coverage, "partial");
  assert.equal(rustRes.json.coverage, refRes.json.coverage);
  assert.deepEqual(rustRes.json.includedFiles, ["src/committed.js"]);

  // Wrong origin -> SOURCE_REPO_MISMATCH (exit 18)
  const wrongOriginRepo = makeTempGitRepo(t, "https://github.com/other/repo.git");
  const refMis = sb.runRef([
    "pack-local-diff", "--repo", "acme/class-b", "--lane", "review",
    "--git-dir", wrongOriginRepo, "--title", "Bad origin", "--out", path.join(sb.refDir, "bad.md"),
  ]);
  const rustMis = sb.runRust([
    "pack-local-diff", "--repo", "acme/class-b", "--lane", "review",
    "--git-dir", wrongOriginRepo, "--title", "Bad origin", "--out", path.join(sb.rustDir, "bad.md"),
  ]);
  assert.equal(rustMis.status, 18);
  assert.equal(rustMis.status, refMis.status);
  assert.equal(rustMis.json.code, "SOURCE_REPO_MISMATCH");
});

function writeMockGhBin(dir, config) {
  const scriptPath = path.join(dir, "mock-gh.mjs");
  const code = `#!/usr/bin/env node
import fs from "node:fs";
const args = process.argv.slice(2);
const cfg = ${JSON.stringify(config)};
if (cfg.logFile) {
  fs.appendFileSync(cfg.logFile, JSON.stringify(args) + "\\n", "utf8");
}
if (args[0] === "api" && args[1]?.includes("/issues/comments/")) {
  if (cfg.commentFail) {
    process.stderr.write("comment api failed\\n");
    process.exit(1);
  }
  process.stdout.write(JSON.stringify(cfg.commentJson || {}) + "\\n");
  process.exit(0);
}
if (args[0] === "api" && args[1]?.includes("/issues/")) {
  if (cfg.issueFail) {
    process.stderr.write("issue api failed\\n");
    process.exit(1);
  }
  process.stdout.write(JSON.stringify(cfg.issueJson || { number: 42 }) + "\\n");
  process.exit(0);
}
if (args[0] === "issue" && args[1] === "close") {
  if (cfg.closeFail) {
    process.stderr.write("close failed\\n");
    process.exit(1);
  }
  process.stdout.write("closed\\n");
  process.exit(0);
}
process.stderr.write("unexpected gh args: " + args.join(" ") + "\\n");
process.exit(1);
`;
  fs.writeFileSync(scriptPath, code, { encoding: "utf8", mode: 0o700 });
  return scriptPath;
}

test("P1-1: direct code-dot.sock Unix socket transport (status + dispatch FINAL + missing socket exit 5)", async (t) => {
  const sb = makeSandbox(t);
  const sockDir = fs.mkdtempSync("/tmp/t3sock-");
  t.after(() => {
    fs.rmSync(sockDir, { recursive: true, force: true });
  });
  const sockPath = path.join(sockDir, "code-dot.sock");

  // Missing explicit DOT_SOCKET_PATH -> exit 5 + fallback: "normal"
  const miss = sb.runRust(["status"], { DOT_SOCKET_PATH: path.join(sockDir, "missing.sock") });
  assert.equal(miss.status, 5);
  assert.equal(miss.json.fallback, "normal");
  assert.equal(miss.json.dotChannel.reason, "DAEMON_UNAVAILABLE");

  // Live mock Unix socket server speaking code-dot NDJSON RPC
  const server = net.createServer((socket) => {
    let buf = "";
    socket.on("data", (chunk) => {
      buf += chunk.toString("utf8");
      const nl = buf.indexOf("\n");
      if (nl < 0) return;
      const req = JSON.parse(buf.slice(0, nl));
      let result = {};
      if (req.method === "health") {
        result = {
          ok: true,
          ready: true,
          daemon: "running",
          slack: "ready",
          connection: { state: "ready" },
          capabilities: { chat: { available: true, send: true, messages: true, wait: true } },
        };
      } else if (req.method === "chat_send") {
        result = {
          state: "confirmed",
          conversationId: "conv-direct-sock-1",
          messageTs: "1700000500.000001",
        };
      } else if (req.method === "chat_messages") {
        result = {
          state: "ok",
          messages: [
            {
              ts: "1700000501.000002",
              text: "Verdict: PASS\nModel Used: GPT-6.2 Astra (max)\n<!-- DOTS_FINAL -->",
            },
          ],
        };
      } else {
        result = { state: "timeout" };
      }
      socket.end(`${JSON.stringify({ id: req.id, ok: true, result })}\n`);
    });
  });

  await new Promise((resolve) => server.listen(sockPath, resolve));
  t.after(() => server.close());

  const { execFile } = require("node:child_process");
  const runRustAsync = (args, extraEnv) =>
    new Promise((resolve) => {
      execFile(
        RELEASE_BIN,
        ["relay", ...args],
        {
          encoding: "utf8",
          env: {
            ...process.env,
            T3_DOTS_POLICY_PATH: sb.rustPolicy,
            T3_DOTS_STATE_DIR: path.join(sb.rustDir, "state"),
            DOT_CLI: "",
            CODE_DOT_HOME: sockDir,
            DOT_SOCKET_PATH: "",
            ...extraEnv,
          },
        },
        (err, stdout, stderr) => {
          resolve({
            status: err ? err.code : 0,
            stdout,
            stderr,
            json: stdout && stdout.trim().startsWith("{") ? JSON.parse(stdout) : null,
          });
        }
      );
    });

  const st = await runRustAsync(["status"], {});
  assert.equal(st.status, 0, st.stdout + st.stderr);
  assert.equal(st.json.ok, true);
  assert.equal(st.json.dotChannel.transport, "direct-socket-client");

  const promptFile = path.join(sb.root, "sock-prompt.txt");
  fs.writeFileSync(promptFile, "Direct socket prompt.\n", "utf8");
  const disp = await runRustAsync(
    [
      "dispatch",
      "--repo", "acme/class-b",
      "--lane", "review",
      "--message-file", promptFile,
      "--key", "k-sock-e2e",
      "--poll-ms", "50",
      "--deadline-ms", "3000",
    ],
    {}
  );
  assert.equal(disp.status, 0, disp.stdout + disp.stderr);
  assert.equal(disp.json.status, "FINAL");
  assert.equal(disp.json.conversationId, "conv-direct-sock-1");
});

test("P1-2: CJK-adjacent secrets (exit 11) and 200k scan budget exceeded (exit 18)", (t) => {
  const sb = makeSandbox(t);
  const cjkFile = path.join(sb.root, "cjk-secrets.txt");
  fs.writeFileSync(
    cjkFile,
    [
      "中文密钥ghp_1234567890abcdef123456后置",
      "前缀xoxb-1234567890-abcdef中文",
      "密钥AKIAIOSFODNN7EXAMPLE结束",
    ].join("\n") + "\n",
    "utf8"
  );
  const refCjk = sb.runRef(["scan-secrets", cjkFile]);
  const rustCjk = sb.runRust(["scan-secrets", cjkFile]);
  assert.equal(rustCjk.status, 11);
  assert.equal(rustCjk.status, refCjk.status);
  assert.equal(rustCjk.json.code, "SECRET_DETECTED");
  assert.equal(rustCjk.json.findings.length, 3);
  assert.deepEqual(rustCjk.json, refCjk.json);

  // > 200,000 placeholder matches -> SCAN_BUDGET_EXCEEDED exit 18
  const budgetFile = path.join(sb.root, "budget.txt");
  fs.writeFileSync(budgetFile, '{"password":"<REDACTED>"}\n'.repeat(200_010), "utf8");
  const refBudget = sb.runRef(["scan-secrets", budgetFile]);
  const rustBudget = sb.runRust(["scan-secrets", budgetFile]);
  assert.equal(rustBudget.status, 18);
  assert.equal(rustBudget.status, refBudget.status);
  assert.equal(rustBudget.json.code, "SCAN_BUDGET_EXCEEDED");
  assert.equal(rustBudget.json.code, refBudget.json.code);
});

test("P1-3: receipt verification and locked issue auto-close before FINAL (valid, unverified, keep-open, PR guard)", (t) => {
  const sb = makeSandbox(t);
  const promptFile = path.join(sb.root, "rec-prompt.txt");
  fs.writeFileSync(promptFile, "Review https://github.com/acme/class-b/issues/42\n", "utf8");

  const receiptKey = "acme/class-b#42:t-rec-ok:0123456789abcdef";
  const finalCli = writeMockDotCli(path.join(sb.root, "rec-cli"), (() => {
    fs.mkdirSync(path.join(sb.root, "rec-cli"), { recursive: true });
    return {
      messagesResp: {
        state: "ok",
        messages: [
          {
            ts: "1700000001.000200",
            text: "Verdict: PASS\nReceipt: https://github.com/acme/class-b/issues/42#issuecomment-888\nModel Used: GPT-6.2 Astra (max)\n<!-- DOTS_FINAL -->",
          },
        ],
      },
    };
  })());

  // 1. Valid receipt + auto-close succeeds
  const ghLog1 = path.join(sb.root, "gh1.log");
  const goodGh = writeMockGhBin(path.join(sb.root, "gh-good"), (() => {
    fs.mkdirSync(path.join(sb.root, "gh-good"), { recursive: true });
    return {
      logFile: ghLog1,
      commentJson: {
        issue_url: "https://api.github.com/repos/acme/class-b/issues/42",
        body: `<!-- DOTS_RECEIPT key=${receiptKey} -->\nFull report body\n`,
      },
      issueJson: { number: 42 },
    };
  })());
  const okRes = sb.runRust(
    [
      "dispatch", "--repo", "acme/class-b", "--lane", "review",
      "--message-file", promptFile, "--key", "k-rec-ok", "--task-id", "t-rec-ok",
      "--issue", "42", "--receipt-key", receiptKey, "--fetch-receipt",
      "--poll-ms", "50", "--deadline-ms", "3000",
    ],
    { DOT_CLI: finalCli, T3_GH_BIN: goodGh }
  );
  assert.equal(okRes.status, 0, okRes.stdout + okRes.stderr);
  assert.equal(okRes.json.status, "FINAL");
  assert.equal(okRes.json.receiptVerified, true);
  assert.equal(okRes.json.receiptStatus, "VERIFIED");
  assert.equal(okRes.json.issueAutoClose.closed, true);
  assert.ok(fs.existsSync(okRes.json.receiptPath));
  assert.equal(fs.statSync(okRes.json.receiptPath).mode & 0o777, 0o600);
  assert.ok(fs.readFileSync(ghLog1, "utf8").includes('"close"'));

  // 2. Bad receipt key -> must NOT write FINAL, must NOT exit 0, must NOT close issue
  const ghLog2 = path.join(sb.root, "gh2.log");
  const badKeyGh = writeMockGhBin(path.join(sb.root, "gh-bad"), (() => {
    fs.mkdirSync(path.join(sb.root, "gh-bad"), { recursive: true });
    return {
      logFile: ghLog2,
      commentJson: {
        issue_url: "https://api.github.com/repos/acme/class-b/issues/42",
        body: "<!-- DOTS_RECEIPT key=acme/class-b#42:wrong-task:0123456789abcdef -->\nTampered\n",
      },
      issueJson: { number: 42 },
    };
  })());
  const badRes = sb.runRust(
    [
      "dispatch", "--repo", "acme/class-b", "--lane", "review",
      "--message-file", promptFile, "--key", "k-rec-bad", "--task-id", "t-rec-ok",
      "--issue", "42", "--receipt-key", receiptKey, "--fetch-receipt",
      "--state-file", path.join(sb.rustDir, "bad-rec.state.json"),
      "--poll-ms", "50", "--deadline-ms", "3000",
    ],
    { DOT_CLI: finalCli, T3_GH_BIN: badKeyGh }
  );
  assert.equal(badRes.status, 2);
  assert.equal(badRes.json.ok, false);
  assert.equal(badRes.json.status, "RECEIPT_UNVERIFIED");
  assert.equal(badRes.json.issueAutoClose.skippedReason, "RECEIPT_UNVERIFIED");
  const badState = JSON.parse(fs.readFileSync(badRes.json.stateFile, "utf8"));
  assert.equal(badState.final, undefined);
  assert.ok(!fs.readFileSync(ghLog2, "utf8").includes('"close"'));

  // 3. --keep-open skips auto-close
  const ghLog3 = path.join(sb.root, "gh3.log");
  const keepGh = writeMockGhBin(path.join(sb.root, "gh-keep"), (() => {
    fs.mkdirSync(path.join(sb.root, "gh-keep"), { recursive: true });
    return { logFile: ghLog3, issueJson: { number: 42 } };
  })());
  const keepRes = sb.runRust(
    [
      "dispatch", "--repo", "acme/class-b", "--lane", "review",
      "--message-file", promptFile, "--key", "k-keep", "--task-id", "t-keep",
      "--issue", "42", "--keep-open",
      "--poll-ms", "50", "--deadline-ms", "3000",
    ],
    { DOT_CLI: finalCli, T3_GH_BIN: keepGh }
  );
  assert.equal(keepRes.status, 0);
  assert.equal(keepRes.json.issueAutoClose.skippedReason, "KEEP_OPEN");
  assert.equal(fs.existsSync(ghLog3), false);

  // 4. Target is PR -> TARGET_IS_PULL_REQUEST, never closes PR
  const ghLog4 = path.join(sb.root, "gh4.log");
  const prGh = writeMockGhBin(path.join(sb.root, "gh-pr"), (() => {
    fs.mkdirSync(path.join(sb.root, "gh-pr"), { recursive: true });
    return { logFile: ghLog4, issueJson: { number: 42, pull_request: { url: "https://api.github.com/repos/acme/class-b/pulls/42" } } };
  })());
  const prRes = sb.runRust(
    [
      "dispatch", "--repo", "acme/class-b", "--lane", "review",
      "--message-file", promptFile, "--key", "k-pr", "--task-id", "t-pr",
      "--issue", "42", "--poll-ms", "50", "--deadline-ms", "3000",
    ],
    { DOT_CLI: finalCli, T3_GH_BIN: prGh }
  );
  assert.equal(prRes.status, 0);
  assert.equal(prRes.json.issueAutoClose.skippedReason, "TARGET_IS_PULL_REQUEST");
  assert.ok(!fs.readFileSync(ghLog4, "utf8").includes('"close"'));
});

test("P1-4 & P1-5: hanging DOT_CLI killed by wall-clock timeout; freeze ledger failure sets writeFrozen=false", (t) => {
  const sb = makeSandbox(t);
  const promptFile = path.join(sb.root, "hang-prompt.txt");
  fs.writeFileSync(promptFile, "Check timeout.\n", "utf8");

  // P1-4: hanging chat wait (30s) killed promptly when deadline-ms=150
  const hangDir = path.join(sb.root, "hang-cli");
  fs.mkdirSync(hangDir, { recursive: true });
  const hangCli = writeMockDotCli(hangDir, {
    messagesResp: { state: "ok", messages: [] },
    waitSleepMs: 30_000,
  });
  const t0 = Date.now();
  const hangRes = sb.runRust(
    [
      "dispatch", "--repo", "acme/class-b", "--lane", "review",
      "--message-file", promptFile, "--key", "k-hang",
      "--poll-ms", "50", "--deadline-ms", "150",
    ],
    { DOT_CLI: hangCli }
  );
  const elapsed = Date.now() - t0;
  assert.ok(elapsed < 5_000, `hanging child took ${elapsed}ms instead of being killed`);
  assert.notEqual(hangRes.status, 0);

  // P1-5: corrupt ledger during write-lane non-confirmed send -> writeFrozen=false + upstream preserved
  const corruptDir = path.join(sb.root, "corrupt-cli");
  fs.mkdirSync(corruptDir, { recursive: true });
  const rustLedgerPath = path.join(sb.rustDir, "state", "ledger.json");
  const corruptCli = path.join(corruptDir, "mock-corrupt.mjs");
  fs.writeFileSync(
    corruptCli,
    `#!/usr/bin/env node
import fs from "node:fs";
const args = process.argv.slice(2);
if (args[0] === "health") {
  process.stdout.write(JSON.stringify({
    ok: true, ready: true, daemon: "running", slack: "ready",
    connection: { state: "ready" },
    capabilities: { chat: { available: true, send: true, messages: true, wait: true } }
  }) + "\\n");
  process.exit(0);
}
if (args[0] === "chat" && args[1] === "send") {
  fs.writeFileSync(${JSON.stringify(rustLedgerPath)}, "{corrupt", "utf8");
  process.stdout.write(JSON.stringify({ state: "pending", code: "UPSTREAM_PENDING" }) + "\\n");
  process.exit(0);
}
`,
    { encoding: "utf8", mode: 0o700 }
  );
  const frzRes = sb.runRust(
    [
      "dispatch", "--repo", "acme/class-b", "--lane", "coding",
      "--message-file", promptFile, "--key", "k-frz-fail", "--task-id", "t-frz-fail",
    ],
    { DOT_CLI: corruptCli }
  );
  assert.equal(frzRes.status, 2);
  assert.equal(frzRes.json.writeFrozen, false);
  assert.equal(frzRes.json.code, "INVALID_LEDGER");
  assert.equal(frzRes.json.upstreamState, "pending");
  assert.equal(frzRes.json.upstreamCode, "UPSTREAM_PENDING");
});

test("P1-7, P1-8, P1-9, P1-10, P1-11, P1-12, P2-1 CLI parity & adversarial checks", (t) => {
  const sb = makeSandbox(t);
  const promptFile = path.join(sb.root, "edge-prompt.txt");
  fs.writeFileSync(promptFile, "Edge checks.\n", "utf8");

  // P1-7: write deadline exceeds policy -> WRITE_DEADLINE_EXCEEDS_POLICY
  const wdRef = sb.runRef([
    "dispatch", "--repo", "acme/class-b", "--lane", "coding",
    "--message-file", promptFile, "--key", "k-wd", "--deadline-min", "20",
  ]);
  const wdRust = sb.runRust([
    "dispatch", "--repo", "acme/class-b", "--lane", "coding",
    "--message-file", promptFile, "--key", "k-wd", "--deadline-min", "20",
  ]);
  assert.equal(wdRust.status, 2);
  assert.equal(wdRust.status, wdRef.status);
  assert.equal(wdRust.json.code, "WRITE_DEADLINE_EXCEEDS_POLICY");

  // P1-8: bare --poll-ms -> INVALID_TIME_PARAM; watch bare --lane/--repo/--conversation -> exit 2
  const bpRef = sb.runRef([
    "dispatch", "--repo", "acme/class-b", "--lane", "review",
    "--message-file", promptFile, "--key", "k-bp", "--poll-ms",
  ]);
  const bpRust = sb.runRust([
    "dispatch", "--repo", "acme/class-b", "--lane", "review",
    "--message-file", promptFile, "--key", "k-bp", "--poll-ms",
  ]);
  assert.equal(bpRust.status, 2);
  assert.equal(bpRust.status, bpRef.status);
  assert.equal(bpRust.json.code, "INVALID_TIME_PARAM");

  const stFile = path.join(sb.rustDir, "w.state.json");
  fs.writeFileSync(
    stFile,
    JSON.stringify({
      schema: "t3-dots-task-state/1",
      binding: { repo: "acme/class-b", lane: "review", taskId: "t1", conversationId: "c1" },
    }),
    "utf8"
  );
  for (const bare of ["--lane", "--repo", "--conversation"]) {
    const bw = sb.runRust(["watch", "--state-file", stFile, bare]);
    assert.equal(bw.status, 2);
    assert.equal(bw.json.code, "INVALID_FLAG_VALUE");
  }

  // P1-8: health login.state = null -> exit 5
  const nullHealthDir = path.join(sb.root, "null-health-cli");
  fs.mkdirSync(nullHealthDir, { recursive: true });
  const nullHealthCli = path.join(nullHealthDir, "mock-null-health.mjs");
  fs.writeFileSync(
    nullHealthCli,
    `#!/usr/bin/env node
process.stdout.write(JSON.stringify({
  ok: true, ready: true, daemon: "running", slack: "ready",
  connection: { state: "ready" }, login: { state: null },
  capabilities: { chat: { available: true, send: true, messages: true, wait: true } }
}) + "\\n");
`,
    { encoding: "utf8", mode: 0o700 }
  );
  const nhRef = sb.runRef(["status"], { DOT_CLI: nullHealthCli });
  const nhRust = sb.runRust(["status"], { DOT_CLI: nullHealthCli });
  assert.equal(nhRust.status, 5);
  assert.equal(nhRust.status, nhRef.status);
  assert.equal(nhRust.json.dotChannel.ready, false);

  // P1-9: numeric historical ts filtered + emoji UTF-16 offset fragment splicing
  const p9Dir = path.join(sb.root, "p9-cli");
  fs.mkdirSync(p9Dir, { recursive: true });
  const p9Cli = writeMockDotCli(p9Dir, {
    sendResp: { state: "confirmed", conversationId: "conv-p9", messageTs: "1700000000.000100" },
    messagesResp: {
      state: "ok",
      messages: [
        { ts: 1700000000, text: "STALE OLD FINAL <!-- DOTS_FINAL -->" },
        { ts: "1700000001.000200", offset: 0, incomplete: true, text: "🚀🎉abc<!-- DO" },
        { ts: "1700000001.000200", offset: 7, incomplete: false, text: "<!-- DOTS_FINAL -->" },
      ],
    },
  });
  const p9Rust = sb.runRust(
    [
      "dispatch", "--repo", "acme/class-b", "--lane", "review",
      "--message-file", promptFile, "--key", "k-p9", "--poll-ms", "50", "--deadline-ms", "3000",
    ],
    { DOT_CLI: p9Cli }
  );
  assert.equal(p9Rust.status, 0, p9Rust.stdout + p9Rust.stderr);
  assert.equal(p9Rust.json.status, "FINAL");
  assert.equal(p9Rust.json.message.text, "🚀🎉abc<!-- DOTS_FINAL -->");

  // P1-10: manifest with explicit file: null -> INVALID_MANIFEST exit 2 (parity with Node)
  const badManDir = path.join(sb.root, "bad-manifest");
  fs.mkdirSync(badManDir, { recursive: true });
  const chunkRaw = Buffer.from("hello", "utf8");
  const chunkSha = crypto.createHash("sha256").update(chunkRaw).digest("hex");
  fs.writeFileSync(
    path.join(badManDir, "chunk_01.md"),
    `<!-- T3_DOTS_CHUNK index=1/1 rawBytes=${chunkRaw.length} sha256=${chunkSha} encoding=base64 -->\n\`\`\`text\n${chunkRaw.toString("base64")}\n\`\`\`\n<!-- /T3_DOTS_CHUNK index=1/1 -->\n`,
    "utf8"
  );
  const badManPath = path.join(badManDir, "manifest.json");
  fs.writeFileSync(
    badManPath,
    JSON.stringify({
      protocolVersion: 1,
      totalChunks: 1,
      totalBytes: chunkRaw.length,
      totalSha256: chunkSha,
      chunks: [{ index: 1, file: null, rawBytes: chunkRaw.length, sha256: chunkSha }],
    }),
    "utf8"
  );
  const mRef = sb.runRef(["verify-chunks", "--manifest", badManPath, "--chunks-dir", badManDir]);
  const mRust = sb.runRust(["verify-chunks", "--manifest", badManPath, "--chunks-dir", badManDir]);
  assert.equal(mRust.status, 2);
  assert.equal(mRust.status, mRef.status);
  assert.equal(mRust.json.code, "INVALID_MANIFEST");

  // P1-11: --chunk-dir <symlink>/ must not delete target dir's files on pre-cleanup
  const repoDir = makeTempGitRepo(t);
  fs.writeFileSync(path.join(repoDir, "src", "leak.js"), 'export const k = "ghp_1234567890abcdef12345678";\n', "utf8");
  const realTarget = path.join(sb.root, "real-chunk-target");
  fs.mkdirSync(realTarget, { recursive: true });
  fs.writeFileSync(path.join(realTarget, "chunk_01.md"), "precious", "utf8");
  fs.writeFileSync(path.join(realTarget, "manifest.json"), "{}", "utf8");
  fs.writeFileSync(path.join(realTarget, "chunk_\u0661.md"), "unicode-keep", "utf8");
  const symChunkDir = path.join(sb.root, "sym-chunk-dir");
  fs.symlinkSync(realTarget, symChunkDir);
  sb.runRust([
    "pack-local-diff", "--repo", "acme/class-b", "--lane", "review",
    "--git-dir", repoDir, "--title", "Symlink guard",
    "--chunk-dir", `${symChunkDir}/`,
  ]);
  assert.equal(fs.existsSync(path.join(realTarget, "chunk_01.md")), true);
  assert.equal(fs.existsSync(path.join(realTarget, "manifest.json")), true);
  assert.equal(fs.existsSync(path.join(realTarget, "chunk_\u0661.md")), true);

  // P1-12: Node wip add with lowercase t/z timestamp readable by Rust ledger loader
  const sharedState = path.join(sb.root, "shared-p12-state");
  const addNode = sb.runRef(
    ["wip", "add", "--id", "node-tz-1", "--repo", "acme/class-b", "--branch", "dots/node-tz-1", "--created-at", "2026-11-16t08:30:45z"],
    { T3_DOTS_STATE_DIR: sharedState }
  );
  assert.equal(addNode.status, 0);
  const listRust = sb.runRust(["wip", "list"], { T3_DOTS_STATE_DIR: sharedState });
  assert.equal(listRust.status, 0, listRust.stdout + listRust.stderr);
  assert.equal(listRust.json.totalCount, 1);

  // P2-1: invalid UTF-8 reassembled chunk payload -> INVALID_UTF8_PATH exit 17 (parity with Node)
  const utf8Dir = path.join(sb.root, "bad-utf8-chunks");
  fs.mkdirSync(utf8Dir, { recursive: true });
  const badBuf = Buffer.from([0xff, 0xfe, 0x80]);
  const badSha = crypto.createHash("sha256").update(badBuf).digest("hex");
  fs.writeFileSync(
    path.join(utf8Dir, "chunk_01.md"),
    `<!-- T3_DOTS_CHUNK index=1/1 rawBytes=${badBuf.length} sha256=${badSha} encoding=base64 -->\n\`\`\`text\n${badBuf.toString("base64")}\n\`\`\`\n<!-- /T3_DOTS_CHUNK index=1/1 -->\n`,
    "utf8"
  );
  const utf8Man = path.join(utf8Dir, "manifest.json");
  fs.writeFileSync(
    utf8Man,
    JSON.stringify({
      protocolVersion: 1,
      totalChunks: 1,
      totalBytes: badBuf.length,
      totalSha256: badSha,
      chunks: [{ index: 1, file: "chunk_01.md", rawBytes: badBuf.length, sha256: badSha }],
    }),
    "utf8"
  );
  const uRef = sb.runRef(["verify-chunks", "--manifest", utf8Man, "--chunks-dir", utf8Dir]);
  const uRust = sb.runRust(["verify-chunks", "--manifest", utf8Man, "--chunks-dir", utf8Dir]);
  assert.equal(uRust.status, 17);
  assert.equal(uRust.status, uRef.status);
  assert.equal(uRust.json.code, "INVALID_UTF8_PATH");
  assert.equal(uRust.json.code, uRef.json.code);
});
