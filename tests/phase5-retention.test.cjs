"use strict";

const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const REPO_ROOT = path.resolve(__dirname, "..");
const RUST_BIN = path.join(REPO_ROOT, "rust", "target", "release", "t3-hub");
const SECONDS_PER_DAY = 86_400;

function makeTempDir(t, prefix = "t3-phase5-retention-") {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}

function setMtime(targetPath, epochSecs) {
  fs.lutimesSync(targetPath, epochSecs, epochSecs);
}

function runCli(args, envOverrides = {}) {
  assert.ok(fs.existsSync(RUST_BIN), `Missing compiled release binary: ${RUST_BIN}`);
  return spawnSync(RUST_BIN, args, {
    cwd: REPO_ROOT,
    encoding: "utf8",
    env: {
      ...process.env,
      ...envOverrides,
    },
  });
}

test("t3-hub version advertises retentionMaintenance capability and repo hygiene holds", () => {
  const res = runCli(["version"]);
  assert.equal(res.status, 0, `version failed: ${res.stderr}`);
  const payload = JSON.parse(res.stdout.trim());
  assert.equal(payload.ok, true);
  assert.equal(payload.capabilities.retentionMaintenance, true);

  // Repo root must not contain .handoff-local/ and .gitignore must exclude it.
  assert.equal(
    fs.existsSync(path.join(REPO_ROOT, ".handoff-local")),
    false,
    "repository root must not contain .handoff-local/",
  );
  const gitignore = fs.readFileSync(path.join(REPO_ROOT, ".gitignore"), "utf8");
  assert.ok(
    gitignore.split(/\r?\n/).some((line) => line.trim() === ".handoff-local/"),
    ".gitignore must contain .handoff-local/",
  );
});

test("maintenance prune enforces 3-bucket bounded retention, dry-run accuracy, and zero-touch on memory & main configs", (t) => {
  const root = makeTempDir(t, "t3-p5-prune-");
  const t3Dir = path.join(root, ".t3");
  const hudDir = path.join(t3Dir, "hud-plugin");
  const runDir = path.join(hudDir, "run");
  const hubDir = path.join(t3Dir, "hub");
  const backupsDir = path.join(hubDir, "backups");
  const retiredDir = path.join(hubDir, "retired-agents");
  const memoryDir = path.join(hubDir, "memory");

  for (const d of [runDir, backupsDir, retiredDir, memoryDir]) {
    fs.mkdirSync(d, { recursive: true });
  }

  const nowSecs = Math.floor(Date.now() / 1000);
  const oldBase = nowSecs - 14 * SECONDS_PER_DAY;
  const freshBase = nowSecs - 2 * SECONDS_PER_DAY;

  // Protected files (memory + main configs + runtime files), all backdated > 30 days.
  const protectedFiles = [
    path.join(memoryDir, "vault.sqlite"),
    path.join(memoryDir, "project-notes.md"),
    path.join(hudDir, "config.json"),
    path.join(hudDir, "renderer-ui.js"),
    path.join(hudDir, "bootstrap.cjs"),
    path.join(runDir, "hub-bridge.json"),
    path.join(hubDir, "subagents.json"),
    path.join(hubDir, "orchestration-config.json"),
    path.join(hubDir, "dots-policy.json"),
  ];
  for (const file of protectedFiles) {
    fs.writeFileSync(file, `protected:${path.basename(file)}`);
    setMtime(file, nowSecs - 35 * SECONDS_PER_DAY);
  }

  // Bucket 1 (hud-plugin/.backup-*): 7 old entries (>7d) -> top 5 kept, 2 oldest pruned.
  for (let i = 1; i <= 7; i += 1) {
    const dir = path.join(hudDir, `.backup-snap-${i}`);
    fs.mkdirSync(path.join(dir, "sub"), { recursive: true });
    fs.writeFileSync(path.join(dir, "sub", "bundle.js"), `snap-${i}`);
    setMtime(dir, oldBase + i * 60);
  }

  // Bucket 2 (hub/backups/*): 6 fresh entries (<=7d) + 2 old entries (>7d) -> all 6 fresh kept, 2 old pruned.
  for (let i = 1; i <= 6; i += 1) {
    const file = path.join(backupsDir, `fresh-${i}.json`);
    fs.writeFileSync(file, `fresh-${i}`);
    setMtime(file, freshBase + i * 60);
  }
  for (let i = 1; i <= 2; i += 1) {
    const dir = path.join(backupsDir, `old-dir-${i}`);
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, "state.json"), `old-${i}`);
    setMtime(dir, oldBase + i * 60);
  }

  // Bucket 3 (hub/retired-agents/*): 7 old regular files + 1 old subdirectory (must be skipped).
  for (let i = 1; i <= 7; i += 1) {
    const file = path.join(retiredDir, `agent-${i}.md`);
    fs.writeFileSync(file, `agent-${i}`);
    setMtime(file, oldBase + i * 60);
  }
  const retiredSubdir = path.join(retiredDir, "keep-subdir");
  fs.mkdirSync(retiredSubdir, { recursive: true });
  fs.writeFileSync(path.join(retiredSubdir, "nested.md"), "must-stay");
  setMtime(retiredSubdir, oldBase);

  // Expected bytes across the 6 expired candidates:
  // hud: "snap-1" (6) + "snap-2" (6) = 12
  // hub/backups: "old-1" (5) + "old-2" (5) = 10
  // retired-agents: "agent-1" (7) + "agent-2" (7) = 14
  // Total = 36 bytes
  const expectedFreedBytes =
    Buffer.byteLength("snap-1") +
    Buffer.byteLength("snap-2") +
    Buffer.byteLength("old-1") +
    Buffer.byteLength("old-2") +
    Buffer.byteLength("agent-1") +
    Buffer.byteLength("agent-2");

  // 1. Dry-run mode reports exact candidates & releasable bytes, sets pruned=0, and deletes nothing.
  const dryRes = runCli(
    [
      "maintenance",
      "prune",
      "--t3-dir",
      t3Dir,
      "--keep",
      "5",
      "--max-age-days",
      "7",
      "--dry-run",
      "--json",
    ],
    { HOME: root },
  );
  assert.equal(dryRes.status, 0, `dry-run failed: ${dryRes.stderr}`);
  const dryJson = JSON.parse(dryRes.stdout.trim());
  assert.equal(dryJson.ok, true);
  assert.equal(dryJson.policy.dryRun, true);
  assert.equal(dryJson.totalPruned, 0);
  assert.equal(dryJson.totalFreedBytes, 0);
  assert.equal(dryJson.totalWouldPrune, 6); // 2 hud + 2 hub/backups + 2 retired-agents
  assert.equal(dryJson.totalWouldFreeBytes, expectedFreedBytes);

  const dryHudBucket = dryJson.buckets.find((b) => b.bucket === "hud-plugin-backups");
  const dryBakBucket = dryJson.buckets.find((b) => b.bucket === "hub-backups");
  const dryRetBucket = dryJson.buckets.find((b) => b.bucket === "hub-retired-agents");
  assert.deepEqual(dryHudBucket.wouldPruneItems, [".backup-snap-2", ".backup-snap-1"]);
  assert.deepEqual(dryBakBucket.wouldPruneItems, ["old-dir-2", "old-dir-1"]);
  assert.deepEqual(dryRetBucket.wouldPruneItems, ["agent-2.md", "agent-1.md"]);
  assert.deepEqual(dryHudBucket.prunedItems, []);
  assert.deepEqual(dryBakBucket.prunedItems, []);
  assert.deepEqual(dryRetBucket.prunedItems, []);

  // Human-readable dry-run distinguishes would_prune= and would_free_bytes=.
  const dryHumanRes = runCli(
    [
      "maintenance",
      "prune",
      "--t3-dir",
      t3Dir,
      "--keep",
      "5",
      "--max-age-days",
      "7",
      "--dry-run",
    ],
    { HOME: root },
  );
  assert.equal(dryHumanRes.status, 0, `dry-run human failed: ${dryHumanRes.stderr}`);
  assert.match(
    dryHumanRes.stdout,
    new RegExp(`would_prune=6 would_free_bytes=${expectedFreedBytes}`),
  );

  // All 6 candidate entries must still be 100% intact after dry-run.
  assert.equal(fs.readFileSync(path.join(hudDir, ".backup-snap-1", "sub", "bundle.js"), "utf8"), "snap-1");
  assert.equal(fs.readFileSync(path.join(hudDir, ".backup-snap-2", "sub", "bundle.js"), "utf8"), "snap-2");
  assert.equal(fs.readFileSync(path.join(backupsDir, "old-dir-1", "state.json"), "utf8"), "old-1");
  assert.equal(fs.readFileSync(path.join(backupsDir, "old-dir-2", "state.json"), "utf8"), "old-2");
  assert.equal(fs.readFileSync(path.join(retiredDir, "agent-1.md"), "utf8"), "agent-1");
  assert.equal(fs.readFileSync(path.join(retiredDir, "agent-2.md"), "utf8"), "agent-2");

  // 2. Real prune removes the exact 6 expired entries and reports exact freedBytes.
  const realRes = runCli(
    [
      "maintenance",
      "prune",
      "--t3-dir",
      t3Dir,
      "--keep",
      "5",
      "--max-age-days",
      "7",
      "--json",
    ],
    { HOME: root },
  );
  assert.equal(realRes.status, 0, `real prune failed: ${realRes.stderr}`);
  const realJson = JSON.parse(realRes.stdout.trim());
  assert.equal(realJson.ok, true);
  assert.equal(realJson.policy.dryRun, false);
  assert.equal(realJson.totalWouldPrune, 0);
  assert.equal(realJson.totalWouldFreeBytes, 0);
  assert.equal(realJson.totalPruned, 6);
  assert.equal(realJson.totalFreedBytes, expectedFreedBytes);
  const realHudBucket = realJson.buckets.find((b) => b.bucket === "hud-plugin-backups");
  const realBakBucket = realJson.buckets.find((b) => b.bucket === "hub-backups");
  const realRetBucket = realJson.buckets.find((b) => b.bucket === "hub-retired-agents");
  assert.deepEqual(realHudBucket.prunedItems, [".backup-snap-2", ".backup-snap-1"]);
  assert.deepEqual(realBakBucket.prunedItems, ["old-dir-2", "old-dir-1"]);
  assert.deepEqual(realRetBucket.prunedItems, ["agent-2.md", "agent-1.md"]);

  // Verify bucket 1
  assert.equal(fs.existsSync(path.join(hudDir, ".backup-snap-1")), false);
  assert.equal(fs.existsSync(path.join(hudDir, ".backup-snap-2")), false);
  for (let i = 3; i <= 7; i += 1) {
    assert.equal(fs.existsSync(path.join(hudDir, `.backup-snap-${i}`)), true);
  }

  // Verify bucket 2
  assert.equal(fs.existsSync(path.join(backupsDir, "old-dir-1")), false);
  assert.equal(fs.existsSync(path.join(backupsDir, "old-dir-2")), false);
  for (let i = 1; i <= 6; i += 1) {
    assert.equal(fs.existsSync(path.join(backupsDir, `fresh-${i}.json`)), true);
  }

  // Verify bucket 3 + preserved subdirectory
  assert.equal(fs.existsSync(path.join(retiredDir, "agent-1.md")), false);
  assert.equal(fs.existsSync(path.join(retiredDir, "agent-2.md")), false);
  for (let i = 3; i <= 7; i += 1) {
    assert.equal(fs.existsSync(path.join(retiredDir, `agent-${i}.md`)), true);
  }
  assert.equal(fs.existsSync(path.join(retiredSubdir, "nested.md")), true);

  // Verify all protected files 100% untouched.
  for (const file of protectedFiles) {
    assert.equal(fs.readFileSync(file, "utf8"), `protected:${path.basename(file)}`);
  }

  // 3. Re-running in human-readable mode (no --json) succeeds cleanly with 0 pruned & 0 freed_bytes.
  const humanRes = runCli(["maintenance", "prune", "--t3-dir", t3Dir], { HOME: root });
  assert.equal(humanRes.status, 0, `human mode failed: ${humanRes.stderr}`);
  assert.match(humanRes.stdout, /pruned=0 freed_bytes=0/);
});

test("maintenance prune never traverses bucket-root, top-level, nested, or t3-dir symlinks", (t) => {
  const root = makeTempDir(t, "t3-p5-sym-");
  const outside = path.join(root, "outside");
  const outsideDir = path.join(outside, "external-dir");
  fs.mkdirSync(outsideDir, { recursive: true });

  const outsideFile = path.join(outside, "secret.txt");
  const outsideDirFile = path.join(outsideDir, "precious.txt");
  fs.writeFileSync(outsideFile, "never-delete-file");
  fs.writeFileSync(outsideDirFile, "never-delete-dir-file");

  const oldSecs = Math.floor(Date.now() / 1000) - 30 * SECONDS_PER_DAY;
  setMtime(outsideFile, oldSecs);
  setMtime(outsideDirFile, oldSecs);

  const t3Dir = path.join(root, ".t3");
  const hudDir = path.join(t3Dir, "hud-plugin");
  const hubDir = path.join(t3Dir, "hub");
  const retiredDir = path.join(hubDir, "retired-agents");
  fs.mkdirSync(hudDir, { recursive: true });
  fs.mkdirSync(retiredDir, { recursive: true });

  // 1. Bucket root symlink: hub/backups -> outsideDir
  fs.symlinkSync(outsideDir, path.join(hubDir, "backups"));

  // 2. Top-level child symlinks
  fs.symlinkSync(outsideFile, path.join(hudDir, ".backup-top-sym"));
  fs.symlinkSync(outsideFile, path.join(retiredDir, "retired-sym.md"));

  // 3. Nested symlinks inside an expired backup directory
  const nestedDir = path.join(hudDir, ".backup-nested-sym");
  fs.mkdirSync(nestedDir, { recursive: true });
  fs.writeFileSync(path.join(nestedDir, "local.txt"), "local");
  fs.symlinkSync(outsideFile, path.join(nestedDir, "escape-file"));
  fs.symlinkSync(outsideDir, path.join(nestedDir, "escape-dir"));
  setMtime(nestedDir, oldSecs);

  const res = runCli([
    "maintenance",
    "prune",
    "--t3-dir",
    t3Dir,
    "--keep",
    "0",
    "--max-age-days",
    "7",
    "--json",
  ]);
  assert.equal(res.status, 0, `symlink prune failed: ${res.stderr}`);
  const report = JSON.parse(res.stdout.trim());
  assert.equal(report.ok, true);
  assert.equal(report.totalPruned, 0);
  assert.equal(report.totalSkippedSymlinks, 5);

  const hubBackupsBucket = report.buckets.find((b) => b.bucket === "hub-backups");
  assert.ok(hubBackupsBucket);
  assert.equal(hubBackupsBucket.skippedReason, "symlink_bucket_root");

  // External targets 100% alive and unchanged.
  assert.equal(fs.readFileSync(outsideFile, "utf8"), "never-delete-file");
  assert.equal(fs.readFileSync(outsideDirFile, "utf8"), "never-delete-dir-file");
  assert.equal(fs.existsSync(path.join(nestedDir, "local.txt")), true);

  // 4. Symlinked --t3-dir itself must fail closed (exit 1, ok: false).
  const symT3 = path.join(root, "sym-t3");
  fs.symlinkSync(t3Dir, symT3);
  const symRootRes = runCli(["maintenance", "prune", "--t3-dir", symT3, "--json"]);
  assert.equal(symRootRes.status, 1);
  const symRootJson = JSON.parse(symRootRes.stdout.trim());
  assert.equal(symRootJson.ok, false);
  assert.equal(symRootJson.code, "RETENTION_PRUNE_ERROR");
  assert.equal(fs.readFileSync(outsideFile, "utf8"), "never-delete-file");
});

test("maintenance prune rejects missing/invalid/flag-swallowing/overflow CLI arguments with exit code 2 in isolated HOME", (t) => {
  const isolatedHome = makeTempDir(t, "t3-p5-invalid-home-");
  const invalidInvocations = [
    ["maintenance"],
    ["maintenance", "unknown"],
    ["maintenance", "prune", "--t3-dir"],
    ["maintenance", "prune", "--t3-dir", "--dry-run"],
    ["maintenance", "prune", "--t3-dir", "-x"],
    ["maintenance", "prune", "--t3-dir="],
    ["maintenance", "prune", "--keep"],
    ["maintenance", "prune", "--keep", "--json"],
    ["maintenance", "prune", "--keep", "not-a-number"],
    ["maintenance", "prune", "--keep", "-1"],
    ["maintenance", "prune", "--max-age-days"],
    ["maintenance", "prune", "--max-age-days", "--dry-run"],
    ["maintenance", "prune", "--max-age-days", "-7"],
    ["maintenance", "prune", "--max-age-days", "213503982334602"],
    ["maintenance", "prune", "--max-age-days=213503982334602"],
    ["maintenance", "prune", "--bogus-flag"],
  ];

  for (const args of invalidInvocations) {
    const res = runCli(args, { HOME: isolatedHome });
    assert.equal(
      res.status,
      2,
      `expected exit 2 for [${args.join(" ")}], got ${res.status} (stdout=${res.stdout}, stderr=${res.stderr})`,
    );
  }
  // Ensure isolated HOME had zero side-effects (no .t3 created by invalid args).
  assert.equal(fs.existsSync(path.join(isolatedHome, ".t3")), false);
});
