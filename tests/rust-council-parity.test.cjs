"use strict";

const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const REPO_ROOT = path.resolve(__dirname, "..");
const REF_MJS = path.join(os.homedir(), ".t3", "bin", "t3-council.mjs");
const WRAPPER_MJS = path.join(REPO_ROOT, "scripts", "t3-council.mjs");
const RELEASE_BIN = path.join(REPO_ROOT, "rust", "target", "release", "t3-hub");

function makeTempDir(t, prefix = "t3council-parity-") {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), prefix));
  t.after(() => {
    fs.rmSync(dir, { recursive: true, force: true });
  });
  return dir;
}

function writeJson(filePath, obj) {
  fs.writeFileSync(filePath, JSON.stringify(obj, null, 2) + "\n", "utf8");
  return filePath;
}

function runRef(args, env = {}) {
  return spawnSync(process.execPath, [REF_MJS, ...args], {
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
}

function runRust(args, env = {}) {
  return spawnSync(RELEASE_BIN, ["council", ...args], {
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
}

function runWrapper(args, env = {}) {
  return spawnSync(process.execPath, [WRAPPER_MJS, ...args], {
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
}

function assertDeepKeyOrder(actual, expected, pathPrefix = "$") {
  if (actual === null || expected === null || typeof actual !== "object" || typeof expected !== "object") {
    return;
  }
  if (Array.isArray(expected)) {
    assert.ok(Array.isArray(actual), `${pathPrefix}: expected array`);
    assert.equal(actual.length, expected.length, `${pathPrefix}: array length mismatch`);
    for (let i = 0; i < expected.length; i++) {
      assertDeepKeyOrder(actual[i], expected[i], `${pathPrefix}[${i}]`);
    }
    return;
  }
  assert.deepEqual(
    Object.keys(actual),
    Object.keys(expected),
    `${pathPrefix}: JSON object key order mismatch`
  );
  for (const key of Object.keys(expected)) {
    assertDeepKeyOrder(actual[key], expected[key], `${pathPrefix}.${key}`);
  }
}

function assertExactParity(args, label = "", env = {}) {
  const ref = runRef(args, env);
  const rust = runRust(args, env);
  assert.equal(
    rust.status,
    ref.status,
    `${label} exit code mismatch: rust=${rust.status} (stdout=${rust.stdout}, stderr=${rust.stderr}) vs ref=${ref.status} (stdout=${ref.stdout}, stderr=${ref.stderr})`
  );
  const refJson = JSON.parse(ref.stdout);
  const rustJson = JSON.parse(rust.stdout);
  assert.deepEqual(rustJson, refJson, `${label} JSON payload mismatch`);
  assertDeepKeyOrder(rustJson, refJson, label || "$");
  assert.equal(rust.stdout, ref.stdout, `${label} pretty-printed stdout mismatch`);
  return { status: rust.status, json: rustJson };
}

test("01. plan: missing quota file (normal vs --strict-stale) & isolated HOME", (t) => {
  const dir = makeTempDir(t);
  const missingQuota = path.join(dir, "does-not-exist.json");
  const now = "2026-12-10T10:00:00.000Z";

  const normal = assertExactParity(
    ["plan", "--quota-file", missingQuota, "--now", now],
    "plan missing quota normal"
  );
  assert.equal(normal.status, 0);
  assert.equal(normal.json.mode, "full_council_3");
  assert.equal(normal.json.quotaAvailable, false);
  assert.equal(normal.json.seats[0].activeSourceId, "devin-opus");
  assert.equal(normal.json.seats[0].fallbackReady, true);

  const strict = assertExactParity(
    ["plan", "--quota-file", missingQuota, "--strict-stale", "--now", now],
    "plan missing quota strict-stale"
  );
  assert.equal(strict.status, 0);
  assert.equal(strict.json.mode, "dual_domain_2");
  assert.equal(strict.json.seats[0].fallbackReady, false);
  assert.equal(strict.json.seats[2].status, "absent");
  assert.equal(strict.json.seats[2].reason, "quota_stale");

  // Default quota path with isolated HOME (never touches real ~/.t3)
  const fakeHome = path.join(dir, "fake-home");
  fs.mkdirSync(fakeHome, { recursive: true });
  assertExactParity(["plan", "--now", now], "plan default quota isolated HOME", { HOME: fakeHome });
});

test("02. plan: multi-instance quota selection, threshold breach, --opus-order failover, and stale/incomplete modes", (t) => {
  const dir = makeTempDir(t);
  const now = "2026-12-10T10:00:00.000Z";

  const quotaFile = writeJson(path.join(dir, "quota.json"), {
    instances: {
      "older-inst": {
        usageLimits: {
          checkedAt: "2026-12-09T10:00:00.000Z",
          windows: [{ id: "3p-5h", usedPercent: 10 }],
        },
      },
      "latest-inst": {
        usageLimits: {
          checkedAt: "2026-12-10T08:15:00.000Z",
          windows: [
            { id: "3p-5h", usedPercent: 88 },
            { id: "3p-weekly", usedPercent: 42.5 },
            { id: "gemini-5h", usedPercent: 30 },
            { id: "gemini-weekly", usedPercent: 55 },
          ],
        },
      },
      "bad-date-inst": {
        usageLimits: {
          checkedAt: "not-a-date",
          windows: [],
        },
      },
    },
  });

  // Exact threshold boundary (88 >= 88) breaches agy-opus
  const defaultOrder = assertExactParity(
    ["plan", "--quota-file", quotaFile, "--now", now],
    "plan threshold boundary default order"
  );
  assert.equal(defaultOrder.json.selectedInstanceId, "latest-inst");
  assert.equal(defaultOrder.json.staleHours, 1.75);
  assert.equal(defaultOrder.json.seats[0].fallbackReady, false);
  assert.equal(defaultOrder.json.seats[0].fallbackTarget.unavailableReason, "quota_threshold_exceeded");

  // Reversed opus-order: agy breached -> automatic failover to devin
  const failover = assertExactParity(
    ["plan", "--quota-file", quotaFile, "--opus-order", "agy,devin", "--now", now],
    "plan agy,devin failover"
  );
  assert.equal(failover.json.seats[0].activeSourceId, "devin-opus");
  assert.equal(failover.json.seats[0].failoverTriggered, true);
  assert.equal(failover.json.seats[0].failedOverFrom, "agy-opus");
  assert.equal(failover.json.seats[0].primaryUnavailableReason, "quota_threshold_exceeded");

  // Single agy source breached -> opus absent
  const singleAgyAbsent = assertExactParity(
    ["plan", "--quota-file", quotaFile, "--opus-order", "agy", "--now", now],
    "plan single agy absent"
  );
  assert.equal(singleAgyAbsent.json.seats[0].status, "absent");
  assert.equal(singleAgyAbsent.json.mode, "dual_domain_2");

  // Mixed opus absent reasons: devin manual_absent + agy quota_threshold_exceeded
  const mixedAbsent = assertExactParity(
    ["plan", "--quota-file", quotaFile, "--absent", "devin-opus", "--now", now],
    "plan mixed opus absent reasons"
  );
  assert.equal(
    mixedAbsent.json.seats[0].reason,
    "devin-opus:manual_absent;agy-opus:quota_threshold_exceeded"
  );

  // Higher custom threshold lets agy-opus pass as primary
  const raisedThreshold = assertExactParity(
    ["plan", "--quota-file", quotaFile, "--opus-order", "agy,devin", "--threshold", "90.5", "--now", now],
    "plan raised threshold agy primary"
  );
  assert.equal(raisedThreshold.json.seats[0].activeSourceId, "agy-opus");
  assert.equal(raisedThreshold.json.seats[0].failoverTriggered, false);
  assert.equal(raisedThreshold.json.seats[0].fallbackReady, true);

  // Stale quota (> max-stale-hours) with and without --strict-stale
  assertExactParity(
    ["plan", "--quota-file", quotaFile, "--max-stale-hours", "1", "--now", now],
    "plan stale without strict"
  );
  assertExactParity(
    ["plan", "--quota-file", quotaFile, "--max-stale-hours", "1", "--strict-stale", "--now", now],
    "plan stale with strict"
  );

  // Incomplete quota windows under --strict-stale vs normal
  const incompleteQuota = writeJson(path.join(dir, "incomplete-quota.json"), {
    instances: {
      "inst-a": {
        usageLimits: {
          checkedAt: "2026-12-10T09:30:00.000Z",
          windows: [{ id: "3p-5h", usedPercent: 20 }],
        },
      },
    },
  });
  assertExactParity(
    ["plan", "--quota-file", incompleteQuota, "--now", now],
    "plan incomplete windows normal"
  );
  assertExactParity(
    ["plan", "--quota-file", incompleteQuota, "--strict-stale", "--now", now],
    "plan incomplete windows strict-stale"
  );

  // Malformed JSON and missing instances map
  const badJson = path.join(dir, "bad.json");
  fs.writeFileSync(badJson, "{not valid json", "utf8");
  assertExactParity(["plan", "--quota-file", badJson, "--now", now], "plan malformed quota json");

  const noInstances = writeJson(path.join(dir, "no-instances.json"), { hello: "world" });
  assertExactParity(["plan", "--quota-file", noInstances, "--now", now], "plan missing instances");

  const emptyInstances = writeJson(path.join(dir, "empty-instances.json"), { instances: {} });
  assertExactParity(["plan", "--quota-file", emptyInstances, "--now", now], "plan empty instances");
});

test("03. plan: absent quorum modes, admission screening, timezone --now, and R0 oversize warning", (t) => {
  const dir = makeTempDir(t);
  const quotaFile = writeJson(path.join(dir, "fresh.json"), {
    instances: {
      "inst-1": {
        usageLimits: {
          checkedAt: "2026-12-10T17:30:00+08:00",
          windows: [
            { id: "3p-5h", usedPercent: 10 },
            { id: "3p-weekly", usedPercent: 10 },
            { id: "gemini-5h", usedPercent: 10 },
            { id: "gemini-weekly", usedPercent: 10 },
          ],
        },
      },
    },
  });

  const smallR0 = path.join(dir, "small-r0.md");
  fs.writeFileSync(smallR0, "# R0\nCompact brief\n", "utf8");
  const bigR0 = path.join(dir, "big-r0.md");
  fs.writeFileSync(bigR0, "x".repeat(4097), "utf8");

  const nowOffset = "2026-12-10T18:00:00+08:00";
  const withSmallR0 = assertExactParity(
    ["plan", "--quota-file", quotaFile, "--r0-file", smallR0, "--now", nowOffset],
    "plan small R0 +08:00"
  );
  assert.equal(withSmallR0.json.r0Oversize, false);

  const withBigR0 = assertExactParity(
    ["plan", "--quota-file", quotaFile, "--r0-file", bigR0, "--now", nowOffset],
    "plan oversize R0"
  );
  assert.equal(withBigR0.json.r0Oversize, true);
  assert.equal(withBigR0.json.r0Bytes, 4097);

  // Single fault domain (agy-opus + agy-carbon, codex-sol absent)
  const singleDomain = assertExactParity(
    [
      "plan",
      "--quota-file",
      quotaFile,
      "--opus-order",
      "agy",
      "--absent",
      "codex-sol",
      "--now",
      nowOffset,
    ],
    "plan single domain risk only"
  );
  assert.equal(singleDomain.json.mode, "single_domain_risk_only");
  assert.equal(singleDomain.json.quorumMet, false);
  assert.equal(singleDomain.json.freezeIrreversible, true);

  // All seats absent (repeatable + comma-separated --absent)
  const allAbsent = assertExactParity(
    [
      "plan",
      "--quota-file",
      quotaFile,
      "--absent",
      "opus,codex-sol",
      "--absent",
      "agy-carbon",
      "--now",
      nowOffset,
    ],
    "plan all seats absent"
  );
  assert.equal(allAbsent.json.mode, "suspended_no_quorum");
  assert.equal(allAbsent.json.shouldConvene, false);
  assert.equal(allAbsent.json.skipReason, "no_available_seats");

  // Admission screening variants
  assertExactParity(
    ["plan", "--quota-file", quotaFile, "--pure-calc", "--urgent-mins", "5", "--now", nowOffset],
    "plan pure-calc beats urgent-mins"
  );
  assertExactParity(
    ["plan", "--quota-file", quotaFile, "--urgent-mins", "10", "--now", nowOffset],
    "plan urgent under 15m"
  );
  assertExactParity(
    ["plan", "--quota-file", quotaFile, "--urgent-mins", "15", "--now", nowOffset],
    "plan urgent exactly 15m convenes"
  );
  assertExactParity(
    [
      "plan",
      "--quota-file",
      quotaFile,
      "--reversible-hours",
      "2",
      "--max-loss-cny",
      "4999.99",
      "--now",
      nowOffset,
    ],
    "plan reversible low loss skips"
  );
  assertExactParity(
    [
      "plan",
      "--quota-file",
      quotaFile,
      "--reversible-hours",
      "2",
      "--max-loss-cny",
      "5000",
      "--now",
      nowOffset,
    ],
    "plan loss 5000 convenes"
  );
});

test("04. prepare-r2: deterministic blinding shuffle, order-independence, unanimous/non-unanimous, 2-seat, refuse, single-domain, identity leaks, r0-hash", (t) => {
  const dir = makeTempDir(t);
  const r0Hash = "a1b2c3d4e5f60718";

  const r1FullA = writeJson(path.join(dir, "r1-full-a.json"), {
    r0Hash,
    stances: [
      { seatId: "devin-opus", stance: "approve", summary: "核心风险已受控，建议分阶段上线。" },
      { seatId: "codex-sol", stance: "conditional", summary: "需补充异常回滚演练与熔断指标。" },
      { seatId: "agy-carbon", stance: "reject", summary: "存在更轻量的存量接口复用路径。" },
    ],
  });

  // Same seats in reversed input order -> must yield identical shuffle for same seed!
  const r1FullB = writeJson(path.join(dir, "r1-full-b.json"), {
    r0Hash,
    stances: [
      { seatId: "agy-carbon", stance: "reject", summary: "存在更轻量的存量接口复用路径。" },
      { seatId: "codex-sol", stance: "conditional", summary: "需补充异常回滚演练与熔断指标。" },
      { seatId: "devin-opus", stance: "approve", summary: "核心风险已受控，建议分阶段上线。" },
    ],
  });

  const outA = assertExactParity(
    ["prepare-r2", "--input", r1FullA, "--seed", "parity-seed-2026", "--r0-hash", r0Hash.toUpperCase()],
    "prepare-r2 3-seat order A"
  );
  const outB = assertExactParity(
    ["prepare-r2", "--input", r1FullB, "--seed", "parity-seed-2026", "--r0-hash", r0Hash],
    "prepare-r2 3-seat order B"
  );
  assert.deepEqual(outA.json.blindMap, outB.json.blindMap);
  assert.deepEqual(outA.json.anonymousStances, outB.json.anonymousStances);
  assert.deepEqual(Object.keys(outA.json.blindMap), ["甲", "乙", "丙"]);
  assert.equal(outA.json.unanimousDetected, false);

  // Test another seed to confirm shuffle permutations match JS bit-for-bit across multiple seeds
  for (const seed of ["s1", "s2", "s3", "alpha-beta-gamma", "00000000"]) {
    assertExactParity(
      ["prepare-r2", "--input", r1FullA, "--seed", seed],
      `prepare-r2 seed=${seed}`
    );
  }

  // Unanimous 3-seat triggers Devil's Advocate
  const r1Unanimous = writeJson(path.join(dir, "r1-unanimous.json"), {
    r0Hash,
    stances: [
      { seatId: "opus", faultDomain: "devin", stance: "approve", summary: "方案边界清晰且具备灰度回滚能力。" },
      { seatId: "codex-sol", stance: "approve", summary: "账本校验逻辑完备，无越界风险。" },
      { seatId: "agy-carbon", stance: "approve", summary: "整体架构紧凑，无多余依赖。" },
    ],
  });
  const unanOut = assertExactParity(
    ["prepare-r2", "--input", r1Unanimous, "--seed", "unanimous-seed"],
    "prepare-r2 unanimous 3-seat"
  );
  assert.equal(unanOut.json.unanimousDetected, true);
  assert.equal(unanOut.json.rebuttalAssignments[0].forcedDevilsAdvocate, true);

  // 2-seat dual-domain with unanimous stances
  const r1Dual = writeJson(path.join(dir, "r1-dual.json"), {
    stances: [
      { seatId: "opus", faultDomain: "antigravity", stance: "conditional", summary: "需要补充压力测试数据。" },
      { seatId: "codex-sol", stance: "conditional", summary: "需要验证边界并发场景。" },
    ],
  });
  const dualOut = assertExactParity(
    ["prepare-r2", "--input", r1Dual, "--seed", "dual-seed"],
    "prepare-r2 dual-domain 2-seat"
  );
  assert.equal(dualOut.json.mode, "dual_domain_2");
  assert.equal(dualOut.json.rebuttalAssignments[0].secondaryTarget, null);
  assert.equal(dualOut.json.rebuttalAssignments[0].forcedDevilsAdvocate, true);

  // Random seed mode (no --seed) produces valid 16-hex seed
  const randRust = runRust(["prepare-r2", "--input", r1Dual]);
  assert.equal(randRust.status, 0);
  const randJson = JSON.parse(randRust.stdout);
  assert.match(randJson.seed, /^[0-9a-f]{16}$/);

  // Refusing seat stops R2
  const r1Refuse = writeJson(path.join(dir, "r1-refuse.json"), {
    r0Hash,
    stances: [
      { seatId: "devin-opus", stance: "refuse_insufficient_evidence", summary: "缺少历史坏账率数据。" },
      { seatId: "codex-sol", stance: "approve", summary: "现有估算可控。" },
    ],
  });
  assertExactParity(["prepare-r2", "--input", r1Refuse], "prepare-r2 refuse_insufficient_evidence");

  // Single-domain halts R2
  const r1SingleDomain = writeJson(path.join(dir, "r1-single-domain.json"), {
    r0Hash,
    stances: [
      { seatId: "agy-opus", stance: "approve", summary: "建议执行。" },
      { seatId: "agy-carbon", stance: "conditional", summary: "建议小范围试点。" },
    ],
  });
  assertExactParity(["prepare-r2", "--input", r1SingleDomain], "prepare-r2 single domain halt");

  // Summary identity leak blocked (exact leaks array + hint)
  const r1Leak = writeJson(path.join(dir, "r1-leak.json"), {
    r0Hash,
    stances: [
      { seatId: "devin-opus", stance: "approve", summary: "作为红队我认为风险可控。" },
      { seatId: "codex-sol", stance: "conditional", summary: "同意 gpt-6.2 的账本口径。" },
    ],
  });
  const leakRes = assertExactParity(["prepare-r2", "--input", r1Leak, "--seed", "x"], "prepare-r2 identity leak");
  assert.equal(leakRes.status, 2);
  assert.equal(leakRes.json.error, "SUMMARY_IDENTITY_LEAK");

  // r0Hash mismatch
  const mismatchRes = assertExactParity(
    ["prepare-r2", "--input", r1FullA, "--r0-hash", "ffffffffffffffff"],
    "prepare-r2 r0-hash mismatch"
  );
  assert.equal(mismatchRes.status, 2);
  assert.equal(mismatchRes.json.error, "R0_HASH_MISMATCH");

  // Bare opus without faultDomain -> fail-closed
  const r1BareOpus = writeJson(path.join(dir, "r1-bare-opus.json"), {
    stances: [
      { seatId: "opus", stance: "approve", summary: "可行。" },
      { seatId: "codex-sol", stance: "approve", summary: "可行。" },
    ],
  });
  assertExactParity(["prepare-r2", "--input", r1BareOpus], "prepare-r2 bare opus missing faultDomain");

  // Duplicate canonical seat (devin-opus + agy-opus)
  const r1DupSeat = writeJson(path.join(dir, "r1-dup.json"), {
    stances: [
      { seatId: "devin-opus", stance: "approve", summary: "可行。" },
      { seatId: "agy-opus", stance: "reject", summary: "不可行。" },
    ],
  });
  assertExactParity(["prepare-r2", "--input", r1DupSeat], "prepare-r2 duplicate canonical seat");
});

test("05. verify-r0: match, mismatch, missing file, and invalid hash format", (t) => {
  const dir = makeTempDir(t);
  const r0File = path.join(dir, "brief.md");
  fs.writeFileSync(r0File, "# Decision Brief\nExact bytes 12345\n", "utf8");

  const planRes = assertExactParity(
    ["plan", "--quota-file", path.join(dir, "none.json"), "--r0-file", r0File, "--now", "2026-12-10T10:00:00.000Z"],
    "plan to obtain r0Hash"
  );
  const hash = planRes.json.r0Hash;
  assert.match(hash, /^[0-9a-f]{16}$/);

  const okRes = assertExactParity(
    ["verify-r0", "--r0-file", r0File, "--expected-hash", hash.toUpperCase()],
    "verify-r0 exact match"
  );
  assert.equal(okRes.status, 0);
  assert.equal(okRes.json.ok, true);

  const driftRes = assertExactParity(
    ["verify-r0", "--r0-file", r0File, "--expected-hash", "deadbeefdeadbeef"],
    "verify-r0 mismatch"
  );
  assert.equal(driftRes.status, 2);
  assert.equal(driftRes.json.error, "R0_HASH_MISMATCH");

  assertExactParity(
    ["verify-r0", "--r0-file", path.join(dir, "missing.md"), "--expected-hash", hash],
    "verify-r0 missing file"
  );
  assertExactParity(
    ["verify-r0", "--r0-file", r0File, "--expected-hash", "not-hex"],
    "verify-r0 invalid hash"
  );
});

test("06. security guards: credential files, symlinks, text patterns, JSON keys, 1 MiB cap, and directories", (t) => {
  const dir = makeTempDir(t);

  // Forbidden basename (.env, rpc.json, config.toml)
  const envFile = path.join(dir, ".env.local");
  fs.writeFileSync(envFile, "HELLO=world\n", "utf8");
  assertExactParity(
    ["verify-r0", "--r0-file", envFile, "--expected-hash", "0123456789abcdef"],
    "guard forbidden basename .env.local"
  );

  // Symlink pointing to forbidden basename
  const safeAlias = path.join(dir, "innocent.md");
  fs.symlinkSync(envFile, safeAlias);
  assertExactParity(
    ["verify-r0", "--r0-file", safeAlias, "--expected-hash", "0123456789abcdef"],
    "guard forbidden symlink target"
  );

  // Credential text rules
  const pemFile = path.join(dir, "pem.md");
  fs.writeFileSync(pemFile, "-----BEGIN PRIVATE KEY-----\nabc\n", "utf8");
  assertExactParity(
    ["verify-r0", "--r0-file", pemFile, "--expected-hash", "0123456789abcdef"],
    "guard pem_private_key"
  );

  const kvFile = path.join(dir, "kv.md");
  fs.writeFileSync(kvFile, "api_key = abcdef123456\n", "utf8");
  assertExactParity(
    ["verify-r0", "--r0-file", kvFile, "--expected-hash", "0123456789abcdef"],
    "guard credential_kv_assignment"
  );

  const tokFile = path.join(dir, "tok.md");
  fs.writeFileSync(tokFile, "leaked token ghp_1234567890abcdef here\n", "utf8");
  assertExactParity(
    ["verify-r0", "--r0-file", tokFile, "--expected-hash", "0123456789abcdef"],
    "guard secret_token_prefix"
  );

  const bearerFile = path.join(dir, "bearer.md");
  fs.writeFileSync(bearerFile, "Header: Bearer abcdefghijklmnop1234\n", "utf8");
  assertExactParity(
    ["verify-r0", "--r0-file", bearerFile, "--expected-hash", "0123456789abcdef"],
    "guard bearer_header"
  );

  // Forbidden JSON key (not matched by text rule because value is object)
  const credJson = writeJson(path.join(dir, "cred-key.json"), {
    nested: { secret: { nestedVal: true } },
    stances: [],
  });
  assertExactParity(
    ["prepare-r2", "--input", credJson],
    "guard forbidden JSON key"
  );

  // 1 MiB file cap
  const bigFile = path.join(dir, "over-1mib.md");
  fs.writeFileSync(bigFile, Buffer.alloc(1024 * 1024 + 1, 0x61));
  const bigRes = assertExactParity(
    ["verify-r0", "--r0-file", bigFile, "--expected-hash", "0123456789abcdef"],
    "guard > 1 MiB cap"
  );
  assert.equal(bigRes.status, 2);
  assert.equal(bigRes.json.error, "FILE_TOO_LARGE");

  // Directory rejected as non-regular file
  assertExactParity(
    ["verify-r0", "--r0-file", dir, "--expected-hash", "0123456789abcdef"],
    "guard directory unsupported file type"
  );
});

test("07. CLI fail-closed parameter validation parity", () => {
  const cases = [
    [[], "missing subcommand"],
    [["unknown-cmd"], "unknown subcommand"],
    [["plan", "positional"], "unexpected positional token"],
    [["plan", "--no-such-flag"], "unknown flag"],
    [["plan", "--threshold"], "missing value at EOL"],
    [["plan", "--threshold", "--strict-stale"], "flag swallowing"],
    [["plan", "--threshold="], "empty inline value"],
    [["plan", "--threshold", "   "], "whitespace-only value"],
    [["plan", "--strict-stale=maybe"], "invalid bool option"],
    [["plan", "--strict-stale", "--strict-stale"], "duplicate bool option"],
    [["plan", "--threshold", "80", "--threshold", "90"], "duplicate value option"],
    [["plan", "--threshold", "abc"], "non-numeric threshold"],
    [["plan", "--threshold", "0"], "threshold <= 0"],
    [["plan", "--threshold", "100.1"], "threshold > 100"],
    [["plan", "--max-stale-hours", "0"], "max-stale-hours <= 0"],
    [["plan", "--reversible-hours", "-1"], "negative reversible-hours"],
    [["plan", "--now", "invalid-iso"], "invalid --now"],
    [["plan", "--opus-order", "foo"], "unknown opus-order"],
    [["plan", "--opus-order", "devin,devin"], "duplicate opus-order"],
    [["plan", "--absent", "nonexistent"], "unknown absent seatId"],
    [["prepare-r2"], "prepare-r2 missing --input"],
    [["verify-r0"], "verify-r0 missing --r0-file"],
    [["verify-r0", "--r0-file", "/tmp/x"], "verify-r0 missing --expected-hash"],
  ];

  for (const [args, label] of cases) {
    const res = assertExactParity(args, `cli fail-closed: ${label}`);
    assert.equal(res.status, 2);
    assert.equal(res.json.ok, false);
  }
});

test("08. thin wrapper scripts/t3-council.mjs capability check and forwarding", (t) => {
  const dir = makeTempDir(t);
  const now = "2026-12-10T10:00:00.000Z";
  const missingQuota = path.join(dir, "missing.json");

  // 1) T3_HUB_BIN pointing to release binary forwards identically
  const ref = runRef(["plan", "--quota-file", missingQuota, "--now", now]);
  const wrapped = runWrapper(
    ["plan", "--quota-file", missingQuota, "--now", now],
    { T3_HUB_BIN: RELEASE_BIN }
  );
  assert.equal(wrapped.status, ref.status);
  assert.equal(wrapped.stdout, ref.stdout);

  // 2) Mock binary WITHOUT capabilities.council === true must be rejected fail-closed
  const mockNoCap = path.join(dir, "mock-old-t3-hub");
  fs.writeFileSync(
    mockNoCap,
    `#!/bin/sh
if [ "$1" = "version" ]; then
  echo '{"ok":true,"version":"0.1.0","capabilities":{"gate":true,"council":false}}'
  exit 0
fi
echo "SHOULD_NOT_EXECUTE"
exit 99
`,
    "utf8"
  );
  fs.chmodSync(mockNoCap, 0o755);

  const rejected = runWrapper(["plan"], { T3_HUB_BIN: mockNoCap });
  assert.equal(rejected.status, 2);
  const rejJson = JSON.parse(rejected.stdout);
  assert.equal(rejJson.ok, false);
  assert.equal(rejJson.error, "COUNCIL_BINARY_UNAVAILABLE");

  // 3) Nonexistent T3_HUB_BIN fails closed with COUNCIL_BINARY_UNAVAILABLE
  const missingBin = runWrapper(["plan"], { T3_HUB_BIN: path.join(dir, "no-such-bin") });
  assert.equal(missingBin.status, 2);
  const missJson = JSON.parse(missingBin.stdout);
  assert.equal(missJson.ok, false);
  assert.equal(missJson.error, "COUNCIL_BINARY_UNAVAILABLE");
});

test("09. adversarial boundary parity: UTF-8 --now, TZ=Asia/Singapore naive timestamps, instances array & tied key order, exact 1 MiB R0", (t) => {
  const dir = makeTempDir(t);

  // 1) Non-ASCII UTF-8 `--now 2026-12-1日` must fail closed with INVALID_NOW exit 2 (never panic)
  const utf8Now = assertExactParity(
    ["plan", "--now", "2026-12-1日"],
    "adversarial UTF-8 --now 2026-12-1日"
  );
  assert.equal(utf8Now.status, 2);
  assert.equal(utf8Now.json.ok, false);
  assert.equal(utf8Now.json.error, "INVALID_NOW");

  for (const badNow of [
    "2026-12-10T18:00:00+08",
    "2026-12-10T18:00:00+25:00",
    "2026-12-10T18:00:00+08:60",
    "2026-12-10T18:00:00XYZ",
  ]) {
    const res = assertExactParity(
      ["plan", "--now", badNow],
      `adversarial invalid tz offset --now ${badNow}`
    );
    assert.equal(res.status, 2);
    assert.equal(res.json.error, "INVALID_NOW");
  }

  // 2) TZ=Asia/Singapore with naive checkedAt (`2026-12-10T18:00:00`) matches Node 100%
  const naiveQuota = writeJson(path.join(dir, "naive-quota.json"), {
    instances: {
      "sg-inst": {
        usageLimits: {
          checkedAt: "2026-12-10T18:00:00",
          windows: [
            { id: "3p-5h", usedPercent: 20 },
            { id: "3p-weekly", usedPercent: 30 },
            { id: "gemini-5h", usedPercent: 25 },
            { id: "gemini-weekly", usedPercent: 35 },
          ],
        },
      },
    },
  });

  // In TZ=Asia/Singapore (+08:00), 2026-12-10T18:00:00 == 2026-12-10T10:00:00.000Z.
  // At now = 2026-12-10T22:30:00.000Z, staleHours = 12.5 > 12 => stale!
  // (Buggy UTC parsing would miscompute 4.5h and treat it as fresh.)
  const sgStale = assertExactParity(
    ["plan", "--quota-file", naiveQuota, "--strict-stale", "--now", "2026-12-10T22:30:00.000Z"],
    "TZ=Asia/Singapore naive checkedAt stale verdict",
    { TZ: "Asia/Singapore" }
  );
  assert.equal(sgStale.status, 0);
  assert.equal(sgStale.json.staleHours, 12.5);
  assert.equal(sgStale.json.quotaStale, true);
  assert.equal(sgStale.json.seats[2].status, "absent");
  assert.equal(sgStale.json.seats[2].reason, "quota_stale");

  // Exact 0h match under TZ=Asia/Singapore
  const sgFresh = assertExactParity(
    ["plan", "--quota-file", naiveQuota, "--now", "2026-12-10T10:00:00.000Z"],
    "TZ=Asia/Singapore naive checkedAt exact 0h",
    { TZ: "Asia/Singapore" }
  );
  assert.equal(sgFresh.json.staleHours, 0);
  assert.equal(sgFresh.json.quotaStale, false);

  // Naive --now & pure-date YYYY-MM-DD (UTC) under TZ=Asia/Singapore and TZ=America/New_York
  assertExactParity(
    ["plan", "--quota-file", naiveQuota, "--now", "2026-12-10T18:00:00"],
    "TZ=Asia/Singapore naive --now",
    { TZ: "Asia/Singapore" }
  );
  assertExactParity(
    ["plan", "--quota-file", naiveQuota, "--now", "2026-12-10"],
    "TZ=Asia/Singapore date-only --now stays UTC",
    { TZ: "Asia/Singapore" }
  );
  assertExactParity(
    ["plan", "--quota-file", naiveQuota, "--now", "2026-12-10T18:00:00"],
    "TZ=America/New_York naive --now",
    { TZ: "America/New_York" }
  );

  // 3) `instances` as JSON array containing an over-threshold AGY Carbon snapshot
  const arrayQuota = writeJson(path.join(dir, "array-quota.json"), {
    instances: [
      {
        usageLimits: {
          checkedAt: "2026-12-1日",
          windows: [{ id: "gemini-5h", usedPercent: 10 }],
        },
      },
      {
        usageLimits: {
          checkedAt: "2026-12-10T09:30:00.000Z",
          windows: [
            { id: "3p-5h", usedPercent: 25 },
            { id: "3p-weekly", usedPercent: 30 },
            { id: "gemini-5h", usedPercent: 95 },
            { id: "gemini-weekly", usedPercent: 40 },
          ],
        },
      },
    ],
  });
  const arrRes = assertExactParity(
    ["plan", "--quota-file", arrayQuota, "--now", "2026-12-10T10:00:00.000Z"],
    "instances array over-threshold AGY Carbon"
  );
  assert.equal(arrRes.status, 0);
  assert.equal(arrRes.json.quotaAvailable, true);
  assert.equal(arrRes.json.selectedInstanceId, "1");
  assert.equal(arrRes.json.seats[2].status, "absent");
  assert.equal(arrRes.json.seats[2].reason, "quota_threshold_exceeded");
  assert.equal(arrRes.json.mode, "dual_domain_2");

  // 4) `instances` as JSON object with tied `checkedAt` and non-alphabetical key order
  // (`z-inst` before `a-inst`): must preserve document key order and select `z-inst`
  const tieQuotaPath = path.join(dir, "tie-key-order-quota.json");
  fs.writeFileSync(
    tieQuotaPath,
    JSON.stringify(
      {
        instances: {
          "z-inst": {
            usageLimits: {
              checkedAt: "2026-12-10T09:00:00.000Z",
              windows: [
                { id: "3p-5h", usedPercent: 96 },
                { id: "3p-weekly", usedPercent: 40 },
                { id: "gemini-5h", usedPercent: 96 },
                { id: "gemini-weekly", usedPercent: 40 },
              ],
            },
          },
          "a-inst": {
            usageLimits: {
              checkedAt: "2026-12-10T09:00:00.000Z",
              windows: [
                { id: "3p-5h", usedPercent: 10 },
                { id: "3p-weekly", usedPercent: 10 },
                { id: "gemini-5h", usedPercent: 10 },
                { id: "gemini-weekly", usedPercent: 10 },
              ],
            },
          },
        },
      },
      null,
      2
    ) + "\n",
    "utf8"
  );
  const tieRes = assertExactParity(
    [
      "plan",
      "--quota-file",
      tieQuotaPath,
      "--opus-order",
      "agy",
      "--absent",
      "codex-sol",
      "--now",
      "2026-12-10T10:00:00.000Z",
    ],
    "instances object tied checkedAt preserves z-inst before a-inst"
  );
  assert.equal(tieRes.status, 0);
  assert.equal(tieRes.json.selectedInstanceId, "z-inst");
  assert.equal(tieRes.json.mode, "suspended_no_quorum");
  assert.equal(tieRes.json.freezeIrreversible, true);

  // 5) Exact 1,048,576-byte (1 MiB) r0 file boundary succeeds in both plan and verify-r0
  const exact1MiB = path.join(dir, "exact-1mib.md");
  fs.writeFileSync(exact1MiB, Buffer.alloc(1024 * 1024, 0x61));
  const exactPlan = assertExactParity(
    [
      "plan",
      "--quota-file",
      path.join(dir, "missing.json"),
      "--r0-file",
      exact1MiB,
      "--now",
      "2026-12-10T10:00:00.000Z",
    ],
    "plan exact 1 MiB r0 boundary succeeds"
  );
  assert.equal(exactPlan.status, 0);
  assert.equal(exactPlan.json.r0Bytes, 1048576);
  assert.equal(exactPlan.json.r0Oversize, true);

  const exactVerify = assertExactParity(
    ["verify-r0", "--r0-file", exact1MiB, "--expected-hash", exactPlan.json.r0Hash],
    "verify-r0 exact 1 MiB r0 boundary succeeds"
  );
  assert.equal(exactVerify.status, 0);
  assert.equal(exactVerify.json.ok, true);
  assert.equal(exactVerify.json.r0Bytes, 1048576);
});
