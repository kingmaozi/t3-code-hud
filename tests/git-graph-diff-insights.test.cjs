"use strict";

const { describe, it, before, after } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { execFileSync } = require("node:child_process");
const { DatabaseSync } = require("node:sqlite");

// Isolate from live host ~/.t3/userdata/statev2.sqlite before loading backend.cjs
const ISOLATED_T3_HOME = fs.mkdtempSync(path.join(os.tmpdir(), "t3-hub-git-insights-home-"));
process.env.T3CODE_HOME = ISOLATED_T3_HOME;
process.on("exit", () => {
  try { fs.rmSync(ISOLATED_T3_HOME, { recursive: true, force: true }); } catch {}
});

const {
  isTestFilePath,
  computeDiffStats,
  analyzeCommitDiff,
  resolveGitRepoPath,
  getGitGraph,
  getCommitDetail,
  getBranchDiffDetail,
  hubCall,
} = require("../src/backend.cjs");

function git(cwd, args) {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Test Bot",
      GIT_AUTHOR_EMAIL: "test@example.com",
      GIT_COMMITTER_NAME: "Test Bot",
      GIT_COMMITTER_EMAIL: "test@example.com",
    },
  }).trim();
}

function makeDiff(filePath, addedLines, startLine = 1) {
  const body = addedLines.map((l) => `+${l}`).join("\n");
  return [
    `diff --git a/${filePath} b/${filePath}`,
    `--- a/${filePath}`,
    `+++ b/${filePath}`,
    `@@ -0,0 +${startLine},${addedLines.length} @@`,
    body,
    "",
  ].join("\n");
}

describe("isTestFilePath", () => {
  it("recognizes multi-language test directories and filenames", () => {
    const positives = [
      "tests/git-graph.test.cjs",
      "test/helper.js",
      "src/__tests__/app.tsx",
      "src/__mocks__/fs.js",
      "src/__fixtures__/sample.json",
      "spec/models/user.rb",
      "specs/api.ts",
      "e2e/login.spec.ts",
      "cypress/integration/home.js",
      "playwright/checkout.ts",
      "test_auth.py",
      "pkg/sub/test_parser.py",
      "src/utils.test.js",
      "src/utils.spec.ts",
      "src/utils_test.go",
      "src/utils-spec.mjs",
      "src/utils.tests.cjs",
      "src/utils_specs.rb",
      "src/main/java/UserServiceTest.java",
      "app/src/AuthTests.kt",
      "Sources/AppTests.swift",
      "Tests/OrderSpec.cs",
      "pkg/RouterTest.go",
      "lib/OrderSpecs.rb",
      "src/InvoiceTest.php",
    ];
    for (const p of positives) {
      assert.equal(isTestFilePath(p), true, `expected test path: ${p}`);
    }
  });

  it("normalizes backslashes and git rename syntax (uses target path)", () => {
    assert.equal(isTestFilePath("src\\__tests__\\widget.ts"), true);
    assert.equal(isTestFilePath("src\\core\\widget.ts"), false);
    assert.equal(isTestFilePath("src/{app.js => app.test.js}"), true);
    assert.equal(isTestFilePath("src/{app.test.js => app.js}"), false);
    assert.equal(isTestFilePath("src/{ => tests}/foo.js"), true);
    assert.equal(isTestFilePath("src/{tests => }/foo.js"), false);
    assert.equal(isTestFilePath("old/foo.js => tests/foo.js"), true);
    assert.equal(isTestFilePath("tests/foo.js => src/foo.js"), false);
  });

  it("classifies non-test and invalid paths as code (false)", () => {
    const negatives = [
      "src/backend.cjs",
      "src/renderer-ui.js",
      "src/testing-utils.js",
      "src/contest.js",
      "docs/README.md",
      "package.json",
      "",
      null,
      undefined,
    ];
    for (const p of negatives) {
      assert.equal(isTestFilePath(p), false, `expected code path: ${String(p)}`);
    }
  });
});

describe("computeDiffStats", () => {
  it("splits code vs test, counts binary files as 0 lines + 1 file, and preserves total === code + test", () => {
    const stats = computeDiffStats([
      { path: "src/backend.cjs", added: 42, deleted: 10 },
      { path: "assets/logo.png", added: null, deleted: null },
      { path: "tests/backend.test.cjs", added: 85, deleted: 5 },
      { path: "tests/fixture.bin", added: null, deleted: null },
      { path: "src/{a.js => a.spec.js}", added: 15, deleted: 3 },
    ]);

    assert.deepEqual(stats, {
      code: { added: 42, deleted: 10, files: 2 },
      test: { added: 100, deleted: 8, files: 3 },
      total: { added: 142, deleted: 18, files: 5 },
    });
    assert.equal(stats.total.added, stats.code.added + stats.test.added);
    assert.equal(stats.total.deleted, stats.code.deleted + stats.test.deleted);
    assert.equal(stats.total.files, stats.code.files + stats.test.files);
  });

  it("handles empty or non-array inputs safely", () => {
    const empty = { code: { added: 0, deleted: 0, files: 0 }, test: { added: 0, deleted: 0, files: 0 }, total: { added: 0, deleted: 0, files: 0 } };
    assert.deepEqual(computeDiffStats([]), empty);
    assert.deepEqual(computeDiffStats(null), empty);
  });
});

describe("analyzeCommitDiff static rules", () => {
  it("detects rule 1: deep-defensive-chain (>=4 ?. or >=2 ?. with >=2 ??/||)", () => {
    const diff = makeDiff("src/parser.js", [
      "const a = obj?.foo?.bar?.baz?.qux;",
      "const b = cfg?.host?.port ?? env?.port ?? 8080;",
      "const ok = cfg?.host?.port ?? 8080;",
    ], 10);
    const res = analyzeCommitDiff([{ path: "src/parser.js", added: 3, deleted: 0 }], diff);
    const ins = res.insights.find((i) => i.id === "deep-defensive-chain");
    assert.ok(ins);
    assert.equal(ins.category, "over_defensive");
    assert.equal(ins.severity, "warn");
    assert.equal(ins.count, 2);
    assert.deepEqual(ins.locations.map((l) => l.line), [10, 11]);
    assert.equal(res.fileInsightCounts["src/parser.js"], 2);
  });

  it("detects rule 2: empty-catch (single-line, commented, and multi-line) without catching real handlers", () => {
    const diff = makeDiff("src/io.js", [
      "try { a(); } catch {}",
      "try { b(); } catch (err) { /* ignore */ }",
      "try { c(); } catch (err) {",
      "  // ignore",
      "}",
      "try { d(); } catch (err) {",
      "  reportError(err);",
      "}",
    ], 20);
    const res = analyzeCommitDiff([{ path: "src/io.js", added: 8, deleted: 0 }], diff);
    const ins = res.insights.find((i) => i.id === "empty-catch");
    assert.ok(ins);
    assert.equal(ins.category, "over_defensive");
    assert.equal(ins.severity, "warn");
    assert.equal(ins.count, 3);
    assert.deepEqual(ins.locations.map((l) => l.line), [20, 21, 22]);
  });

  it("detects rule 3: redundant-guard and avoids false positives on standard typeof checks", () => {
    const diff = makeDiff("src/guard.js", [
      'if (typeof onDone === "function") onDone?.(1);',
      'const label = typeof raw === "string" ? (raw ?? "") : "";',
      'if (typeof val !== "undefined" && val !== undefined) use(val);',
      'if (typeof obj === "object" && obj !== null) use(obj);',
      'const objName = typeof obj === "object" && obj !== null ? obj.name || "" : "";',
      'const name = typeof x === "string" ? x : (fallback ?? "");',
      'if (typeof a === "string" || typeof b === "string" || typeof c === "string") ok();',
      '// if (typeof commented === "function") commented?.();',
    ], 1);
    const res = analyzeCommitDiff([{ path: "src/guard.js", added: 8, deleted: 0 }], diff);
    const ins = res.insights.find((i) => i.id === "redundant-guard");
    assert.ok(ins);
    assert.equal(ins.category, "over_defensive");
    assert.equal(ins.severity, "warn");
    assert.equal(ins.count, 3);
    assert.deepEqual(ins.locations.map((l) => l.line), [1, 2, 3]);
  });

  it("detects rule 4: repeated-type-guards per single file (>=6) and ignores split counts (<6 each)", () => {
    const lines6 = [
      'if (typeof a === "string") {}',
      'if (typeof b === "number") {}',
      "if (Array.isArray(c)) {}",
      "if (Number.isFinite(d)) {}",
      "if (e != null) {}",
      "if (f !== undefined) {}",
    ];
    const diffHit = makeDiff("src/many-guards.js", lines6, 1);
    const resHit = analyzeCommitDiff([{ path: "src/many-guards.js", added: 6, deleted: 0 }], diffHit);
    const insHit = resHit.insights.find((i) => i.id === "repeated-type-guards");
    assert.ok(insHit);
    assert.equal(insHit.category, "over_defensive");
    assert.equal(insHit.severity, "info");
    assert.equal(insHit.count, 6);

    const diffSplit =
      makeDiff("src/file-a.js", lines6.slice(0, 3), 1) +
      makeDiff("src/file-b.js", lines6.slice(3, 6), 1);
    const resSplit = analyzeCommitDiff(
      [
        { path: "src/file-a.js", added: 3, deleted: 0 },
        { path: "src/file-b.js", added: 3, deleted: 0 },
      ],
      diffSplit
    );
    assert.equal(resSplit.insights.find((i) => i.id === "repeated-type-guards"), undefined);
  });

  it("detects rule 5: test-heavy-ratio on both branches and respects thresholds", () => {
    const res1 = analyzeCommitDiff(
      [
        { path: "src/a.js", added: 20, deleted: 0 },
        { path: "tests/a.test.js", added: 90, deleted: 0 },
      ],
      ""
    );
    const ins1 = res1.insights.find((i) => i.id === "test-heavy-ratio");
    assert.ok(ins1);
    assert.equal(ins1.category, "optimizable");
    assert.equal(ins1.severity, "warn");

    const res2 = analyzeCommitDiff([{ path: "tests/a.test.js", added: 150, deleted: 0 }], "");
    assert.ok(res2.insights.find((i) => i.id === "test-heavy-ratio"));

    const resNeg1 = analyzeCommitDiff(
      [
        { path: "src/a.js", added: 50, deleted: 0 },
        { path: "tests/a.test.js", added: 90, deleted: 0 },
      ],
      ""
    );
    assert.equal(resNeg1.insights.find((i) => i.id === "test-heavy-ratio"), undefined);

    const resNeg2 = analyzeCommitDiff([{ path: "tests/a.test.js", added: 149, deleted: 0 }], "");
    assert.equal(resNeg2.insights.find((i) => i.id === "test-heavy-ratio"), undefined);
  });

  it("detects rule 6: large-net-growth on commit-wide net growth or single business file", () => {
    const resCommit = analyzeCommitDiff(
      [
        { path: "src/a.js", added: 100, deleted: 5 },
        { path: "src/b.js", added: 100, deleted: 5 },
      ],
      ""
    );
    const insCommit = resCommit.insights.find((i) => i.id === "large-net-growth");
    assert.ok(insCommit);
    assert.equal(insCommit.category, "optimizable");
    assert.equal(insCommit.severity, "info");

    const resSingle = analyzeCommitDiff(
      [
        { path: "src/new-feature.js", added: 150, deleted: 10 },
        { path: "src/old-cleanup.js", added: 0, deleted: 120 },
      ],
      ""
    );
    assert.ok(resSingle.insights.find((i) => i.id === "large-net-growth"));

    const resNeg = analyzeCommitDiff(
      [
        { path: "src/refactor.js", added: 220, deleted: 60 },
        { path: "tests/big.test.js", added: 300, deleted: 0 },
      ],
      ""
    );
    assert.equal(resNeg.insights.find((i) => i.id === "large-net-growth"), undefined);
  });

  it("detects rule 7: long-or-deep-code (>=3) and excludes URL/data/<path/#t3- lines", () => {
    const longCode = "const payload = " + "x".repeat(220) + ";";
    const deepSpace = " ".repeat(14) + "doWork();";
    const deepTab = "\t".repeat(7) + "doTabWork();";
    const diffHit = makeDiff("src/layout.js", [longCode, deepSpace, deepTab], 5);
    const resHit = analyzeCommitDiff([{ path: "src/layout.js", added: 3, deleted: 0 }], diffHit);
    const ins = resHit.insights.find((i) => i.id === "long-or-deep-code");
    assert.ok(ins);
    assert.equal(ins.category, "optimizable");
    assert.equal(ins.severity, "info");
    assert.equal(ins.count, 3);
    assert.ok(ins.locations[0].snippet.length <= 120);

    const diffExcluded = makeDiff("src/assets.js", [
      'const u = "https://example.com/' + "a".repeat(230) + '";',
      'const d = "data:image/svg+xml;base64,' + "b".repeat(230) + '";',
      'const svg = "<path d=\\"' + "M10 10 ".repeat(40) + '\\"/>";',
      'const css = "#t3-panel { color: red; /* ' + "c".repeat(230) + ' */ }";',
      longCode,
      deepSpace,
    ], 1);
    const resExcl = analyzeCommitDiff([{ path: "src/assets.js", added: 6, deleted: 0 }], diffExcluded);
    assert.equal(resExcl.insights.find((i) => i.id === "long-or-deep-code"), undefined);
  });

  it("detects rule 8: debug-statements in business code while ignoring bin/, scripts/, tests/, and comments", () => {
    const diff =
      makeDiff("src/service.js", [
        'console.log("hello");',
        "console.debug(state);",
        "console.trace();",
        "debugger;",
        'console.error("keep");',
        '// console.log("commented out");',
        "obj.debugger;",
      ], 1) +
      makeDiff("bin/cli.js", ['console.log("cli output");'], 1) +
      makeDiff("scripts/build.mjs", ['console.log("build done");'], 1) +
      makeDiff("tests/service.test.js", ['console.log("test"); debugger;'], 1);

    const res = analyzeCommitDiff(
      [
        { path: "src/service.js", added: 6, deleted: 0 },
        { path: "bin/cli.js", added: 1, deleted: 0 },
        { path: "scripts/build.mjs", added: 1, deleted: 0 },
        { path: "tests/service.test.js", added: 1, deleted: 0 },
      ],
      diff
    );
    const ins = res.insights.find((i) => i.id === "debug-statements");
    assert.ok(ins);
    assert.equal(ins.category, "optimizable");
    assert.equal(ins.severity, "warn");
    assert.equal(ins.count, 4);
    assert.deepEqual(ins.locations.map((l) => l.line), [1, 2, 3, 4]);
    assert.equal(res.fileInsightCounts["bin/cli.js"], undefined);
    assert.equal(res.fileInsightCounts["scripts/build.mjs"], undefined);
    assert.equal(res.fileInsightCounts["tests/service.test.js"], undefined);
  });

  it("ignores skipped files, deleted/context lines, caps locations at 6, and returns empty insights on clean diff", () => {
    const noisySkipped =
      makeDiff("package-lock.json", ['console.log("x"); catch {}'], 1) +
      makeDiff("dist/bundle.js", ['console.log("x"); catch {}'], 1) +
      makeDiff("vendor/lib.js", ['console.log("x"); catch {}'], 1) +
      makeDiff("public/app.min.js", ['console.log("x"); catch {}'], 1) +
      [
        "diff --git a/src/clean.js b/src/clean.js",
        "--- a/src/clean.js",
        "+++ b/src/clean.js",
        "@@ -1,3 +1,3 @@",
        '-console.log("removed");',
        ' console.log("context");',
        "+const sum = (a, b) => a + b;",
        "",
      ].join("\n");

    const cleanRes = analyzeCommitDiff([{ path: "src/clean.js", added: 1, deleted: 1 }], noisySkipped);
    assert.deepEqual(cleanRes.insights, []);
    assert.deepEqual(cleanRes.fileInsightCounts, {});

    const manyLogs = Array.from({ length: 9 }, (_, i) => `console.log("hit ${i}");`);
    const capRes = analyzeCommitDiff(
      [{ path: "src/cap.js", added: 9, deleted: 0 }],
      makeDiff("src/cap.js", manyLogs, 1)
    );
    const capIns = capRes.insights.find((i) => i.id === "debug-statements");
    assert.ok(capIns);
    assert.equal(capIns.count, 9);
    assert.equal(capIns.locations.length, 6);

    // Multi-hunk line number tracking
    const multiHunkDiff = [
      "diff --git a/src/multi.js b/src/multi.js",
      "--- a/src/multi.js",
      "+++ b/src/multi.js",
      "@@ -10,2 +10,3 @@",
      " const a = 1;",
      '+console.log("hunk1");',
      " const b = 2;",
      "@@ -50,2 +51,3 @@",
      " const c = 3;",
      "-const oldLine = 0;",
      '+try { work(); } catch {}',
      " const d = 4;",
      "",
    ].join("\n");
    const mhRes = analyzeCommitDiff([{ path: "src/multi.js", added: 2, deleted: 1 }], multiHunkDiff);
    assert.equal(mhRes.insights.find((i) => i.id === "debug-statements").locations[0].line, 11);
    assert.equal(mhRes.insights.find((i) => i.id === "empty-catch").locations[0].line, 52);
    assert.equal(mhRes.fileInsightCounts["src/multi.js"], 2);
  });
});

describe("Git repository integration: getGitGraph, getCommitDetail, getBranchDiffDetail & hubCall", () => {
  let repoDir;
  let baseCommitHash;
  let featureCommitHash;
  let mergeCommitHash;

  before(() => {
    repoDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-hub-git-insights-"));
    git(repoDir, ["init", "-b", "main"]);
    fs.mkdirSync(path.join(repoDir, "src"), { recursive: true });
    fs.mkdirSync(path.join(repoDir, "tests"), { recursive: true });

    fs.writeFileSync(path.join(repoDir, "src/core.js"), "function add(a, b) {\n  return a + b;\n}\nmodule.exports = { add };\n");
    fs.writeFileSync(path.join(repoDir, "tests/core.test.js"), "const assert = require('node:assert');\nassert.equal(1 + 1, 2);\n");
    git(repoDir, ["add", "."]);
    git(repoDir, ["commit", "-m", "feat: initial core and tests"]);
    baseCommitHash = git(repoDir, ["rev-parse", "HEAD"]);
  });

  after(() => {
    if (repoDir) fs.rmSync(repoDir, { recursive: true, force: true });
  });

  it("attaches per-commit diffStats and probes clean vs worktree branchDiff on main", async () => {
    const cleanGraph = await getGitGraph(null, 20, repoDir);
    assert.equal(cleanGraph.ok, true);
    assert.equal(cleanGraph.branchDiff, null);
    assert.equal(cleanGraph.commits.length, 1);
    assert.deepEqual(cleanGraph.commits[0].diffStats, {
      code: { added: 4, deleted: 0, files: 1 },
      test: { added: 2, deleted: 0, files: 1 },
      total: { added: 6, deleted: 0, files: 2 },
    });

    // Make an uncommitted tracked change on main
    fs.appendFileSync(path.join(repoDir, "src/core.js"), "console.log('dirty');\n");
    const wtGraph = await getGitGraph(null, 20, repoDir);
    assert.equal(wtGraph.ok, true);
    assert.ok(wtGraph.branchDiff);
    assert.equal(wtGraph.branchDiff.baseRef, "HEAD");
    assert.equal(wtGraph.branchDiff.kind, "worktree");
    assert.deepEqual(wtGraph.branchDiff.diffStats, {
      code: { added: 1, deleted: 0, files: 1 },
      test: { added: 0, deleted: 0, files: 0 },
      total: { added: 1, deleted: 0, files: 1 },
    });

    const wtDetail = await hubCall(
      "git:branchDiffDetail",
      { baseRef: "HEAD", fallbackCwd: repoDir },
      { trustedLocalAdmin: false }
    );
    assert.equal(wtDetail.ok, true);
    assert.equal(wtDetail.isBranchDiff, true);
    assert.equal(wtDetail.baseRef, "HEAD");
    assert.equal(wtDetail.hash, "HEAD");
    assert.ok(wtDetail.insights.some((i) => i.id === "debug-statements"));
    assert.equal(wtDetail.files[0].category, "code");
    assert.equal(wtDetail.files[0].insightCount, 1);

    // Clean worktree back to HEAD
    git(repoDir, ["checkout", "--", "src/core.js"]);
  });

  it("handles branch commits, merge commits, getCommitDetail insights, and git:branchDiffDetail RPC", async () => {
    // Create side branch + merge to verify merge commit has diffStats: null
    git(repoDir, ["checkout", "-b", "side"]);
    fs.writeFileSync(path.join(repoDir, "src/side.js"), "module.exports = 42;\n");
    git(repoDir, ["add", "src/side.js"]);
    git(repoDir, ["commit", "-m", "feat: side module"]);

    git(repoDir, ["checkout", "main"]);
    git(repoDir, ["checkout", "-b", "feature/insights"]);
    fs.writeFileSync(
      path.join(repoDir, "src/feature.js"),
      [
        "function run(x, fn) {",
        '  if (typeof fn === "function") fn?.();',
        "  try { return x?.a?.b?.c?.d; } catch {}",
        '  console.log("debug");',
        "}",
        "module.exports = { run };",
        "",
      ].join("\n")
    );
    fs.writeFileSync(path.join(repoDir, "tests/feature.test.js"), "const ok = true;\n");
    git(repoDir, ["add", "."]);
    git(repoDir, ["commit", "-m", "feat: add feature with defensive code"]);
    featureCommitHash = git(repoDir, ["rev-parse", "HEAD"]);

    git(repoDir, ["merge", "--no-ff", "side", "-m", "merge side into feature"]);
    mergeCommitHash = git(repoDir, ["rev-parse", "HEAD"]);

    const graph = await getGitGraph(null, 30, repoDir);
    assert.equal(graph.ok, true);
    assert.equal(graph.currentBranch, "feature/insights");
    assert.ok(graph.branchDiff);
    assert.equal(graph.branchDiff.baseRef, "main");
    assert.equal(graph.branchDiff.kind, "branch");
    assert.equal(graph.branchDiff.diffStats.code.files, 2);
    assert.equal(graph.branchDiff.diffStats.test.files, 1);
    assert.equal(graph.branchDiff.diffStats.total.files, 3);

    const mergeCommit = graph.commits.find((c) => c.hash === mergeCommitHash);
    assert.ok(mergeCommit);
    assert.equal(mergeCommit.parents.length, 2);
    assert.equal(mergeCommit.diffStats, null);

    const featCommit = graph.commits.find((c) => c.hash === featureCommitHash);
    assert.ok(featCommit);
    assert.deepEqual(featCommit.diffStats, {
      code: { added: 6, deleted: 0, files: 1 },
      test: { added: 1, deleted: 0, files: 1 },
      total: { added: 7, deleted: 0, files: 2 },
    });

    // getCommitDetail
    const detail = await getCommitDetail(null, featureCommitHash, repoDir);
    assert.equal(detail.ok, true);
    assert.deepEqual(detail.diffStats, featCommit.diffStats);
    const insightIds = detail.insights.map((i) => i.id);
    assert.ok(insightIds.includes("deep-defensive-chain"));
    assert.ok(insightIds.includes("empty-catch"));
    assert.ok(insightIds.includes("redundant-guard"));
    assert.ok(insightIds.includes("debug-statements"));

    const codeFile = detail.files.find((f) => f.path === "src/feature.js");
    const testFile = detail.files.find((f) => f.path === "tests/feature.test.js");
    assert.equal(codeFile.category, "code");
    assert.ok(codeFile.insightCount >= 4);
    assert.equal(testFile.category, "test");
    assert.equal(testFile.insightCount, 0);

    // hubCall("git:branchDiffDetail") read-only without admin
    const branchDetail = await hubCall(
      "git:branchDiffDetail",
      { baseRef: "main", cwd: repoDir },
      { trustedLocalAdmin: false }
    );
    assert.equal(branchDetail.ok, true);
    assert.equal(branchDetail.isBranchDiff, true);
    assert.equal(branchDetail.hash, "main");
    assert.equal(branchDetail.baseRef, "main");
    assert.deepEqual(branchDetail.diffStats, graph.branchDiff.diffStats);
    assert.ok(branchDetail.insights.some((i) => i.id === "empty-catch"));
    assert.ok(branchDetail.patch.includes("src/feature.js"));

    // Also works via getGitGraph("__HUB_RPC__", ...)
    const rpcDetail = await getGitGraph("__HUB_RPC__", "git:branchDiffDetail", {
      baseRef: "main",
      fallbackCwd: repoDir,
    });
    assert.equal(rpcDetail.ok, true);
    assert.equal(rpcDetail.isBranchDiff, true);
    assert.equal(rpcDetail.baseRef, "main");

    // origin/main priority check
    git(repoDir, ["update-ref", "refs/remotes/origin/main", baseCommitHash]);
    const originGraph = await getGitGraph(null, 30, repoDir);
    assert.equal(originGraph.ok, true);
    assert.equal(originGraph.branchDiff.baseRef, "origin/main");
    assert.equal(originGraph.branchDiff.kind, "branch");
  });

  it("strictly rejects illegal baseRef values in getBranchDiffDetail and hubCall", async () => {
    const badRefs = [
      "",
      null,
      undefined,
      "HEAD~1",
      "main..HEAD",
      "feature/insights",
      "--exec=id",
      "-p",
      "main; echo pwn",
      "origin/dev",
      " main",
      "main\n",
    ];
    for (const bad of badRefs) {
      const direct = await getBranchDiffDetail(null, bad, repoDir);
      assert.equal(direct.ok, false, `expected direct rejection for ${String(bad)}`);
      const viaRpc = await hubCall(
        "git:branchDiffDetail",
        { baseRef: bad, fallbackCwd: repoDir },
        { trustedLocalAdmin: false }
      );
      assert.equal(viaRpc.ok, false, `expected hubCall rejection for ${String(bad)}`);
    }

    for (const badSha of ["", "abc", "not-a-sha", "--help", "zzzzzz"]) {
      const res = await getCommitDetail(null, badSha, repoDir);
      assert.equal(res.ok, false, `expected SHA rejection for ${badSha}`);
    }
  });

  it("analyzes full rawDiff before 36000-char patch truncation in getCommitDetail", async () => {
    // Write a >38KB padding file plus a trailing debug statement at the end
    const padLines = Array.from({ length: 500 }, (_, i) => `const line_${i} = "${"p".repeat(65)}";`);
    padLines.push('console.log("past-truncation-boundary");');
    fs.writeFileSync(path.join(repoDir, "src/large.js"), padLines.join("\n") + "\n");
    git(repoDir, ["add", "src/large.js"]);
    git(repoDir, ["commit", "-m", "feat: large file with trailing debug statement"]);
    const largeSha = git(repoDir, ["rev-parse", "HEAD"]);

    const detail = await getCommitDetail(null, largeSha, repoDir);
    assert.equal(detail.ok, true);
    assert.ok(detail.patch.includes("... (Diff 已截断)"));
    const dbg = detail.insights.find((i) => i.id === "debug-statements");
    assert.ok(dbg, "debug-statements past 36000-byte truncation boundary must still be detected");
    assert.equal(dbg.locations[0].line, 501);
    assert.equal(detail.files[0].category, "code");
    assert.ok(detail.files[0].insightCount >= 1);
  });

  it("P2 #2: aligns isTestFilePath with frontend rules (test.js, spec.ts, core.e2e.ts)", () => {
    const unifiedPositives = [
      "test.js",
      "spec.ts",
      "src/test.js",
      "src/spec.mjs",
      "core.e2e.ts",
      "src/core.e2e.ts",
      "src/checkout_e2e.js",
      "src/login-e2e.tsx",
    ];
    for (const p of unifiedPositives) {
      assert.equal(isTestFilePath(p), true, `expected unified test path: ${p}`);
    }
    assert.equal(isTestFilePath("src/e2eHelper.ts"), false);
    assert.equal(isTestFilePath("src/latest.js"), false);
  });

  it("P1 #3: handles 20000-space empty-catch adversarial line in <150ms and still counts long-or-deep-code", () => {
    const adversarial = "catch (e) {" + " ".repeat(20000) + "x";
    const diff = makeDiff(
      "src/redos.js",
      [adversarial, adversarial, adversarial],
      10
    );
    const start = Date.now();
    const res = analyzeCommitDiff([{ path: "src/redos.js", added: 3, deleted: 0 }], diff);
    const elapsedMs = Date.now() - start;
    assert.ok(elapsedMs < 150, `expected <150ms, took ${elapsedMs}ms`);
    assert.equal(res.insights.find((i) => i.id === "empty-catch"), undefined);
    const longIns = res.insights.find((i) => i.id === "long-or-deep-code");
    assert.ok(longIns, "adversarial >220-char lines must still be counted in long-or-deep-code");
    assert.equal(longIns.count, 3);
    assert.deepEqual(longIns.locations.map((l) => l.line), [10, 11, 12]);

    // Also verify the pure O(n) catch scanner directly under the 4000-char pattern cap
    const underCapAdversarial = "catch (e) {" + " ".repeat(3500) + "x";
    const t0 = Date.now();
    const res2 = analyzeCommitDiff(
      [{ path: "src/redos-under.js", added: 1, deleted: 0 }],
      makeDiff("src/redos-under.js", [underCapAdversarial], 1)
    );
    const elapsed2 = Date.now() - t0;
    assert.ok(elapsed2 < 100, `expected O(n) scanner <100ms, took ${elapsed2}ms`);
    assert.equal(res2.insights.find((i) => i.id === "empty-catch"), undefined);
  });

  it("P2 #1: tracks hunk line counts so +++ notes and --- notes inside hunks are not misread as file headers", () => {
    const diff = [
      "diff --git a/src/counter.js b/src/counter.js",
      "--- a/src/counter.js",
      "+++ b/src/counter.js",
      "@@ -1,2 +1,4 @@",
      " const a = 1;",
      "+++ notes",
      '+console.log("x");',
      " const b = 2;",
      "@@ -10 +12,2 @@",
      "--- oldNotes",
      "\\ No newline at end of file",
      "+++ newNotes",
      '+console.log("y");',
      "\\ No newline at end of file",
      "",
    ].join("\n");

    const res = analyzeCommitDiff([{ path: "src/counter.js", added: 4, deleted: 1 }], diff);
    const dbg = res.insights.find((i) => i.id === "debug-statements");
    assert.ok(dbg, "debug-statements after +++ notes must still be detected");
    assert.equal(dbg.count, 2);
    assert.deepEqual(dbg.locations.map((l) => l.line), [3, 13]);
    assert.equal(res.fileInsightCounts["src/counter.js"], 2);
  });

  it("P1 #1: enforces RPC environmentId conflict rejection, preserves top-level environmentId, and blocks remote UUID routes without fallbackCwd", async () => {
    const envIdPath = path.join(ISOLATED_T3_HOME, "environment-id");
    const dbPath = path.join(ISOLATED_T3_HOME, "statev2.sqlite");
    const localEnvId = "aaaaaaaa-1111-2222-3333-444444444444";
    const remoteEnvId = "bbbbbbbb-5555-6666-7777-888888888888";
    const remoteRoute = `/${remoteEnvId}/cccccccc-9999-aaaa-bbbb-cccccccccccc`;
    const localRoute = `/${localEnvId}/dddddddd-9999-aaaa-bbbb-dddddddddddd`;

    // Seed local projection_projects with repoDir so any improper fallback would leak local repo
    const db = new DatabaseSync(dbPath);
    db.exec(`
      CREATE TABLE IF NOT EXISTS projection_projects (
        project_id TEXT PRIMARY KEY,
        title TEXT,
        workspace_root TEXT,
        updated_at TEXT
      );
    `);
    db.prepare(
      "INSERT OR REPLACE INTO projection_projects (project_id, title, workspace_root, updated_at) VALUES (?, ?, ?, ?)"
    ).run("proj-local-1", "Local Test Repo", repoDir, new Date().toISOString());
    db.close();

    try {
      // 1. Missing local environment-id: remote UUID route with no fallbackCwd MUST return remoteOnly: true
      try { fs.unlinkSync(envIdPath); } catch {}
      const noEnvGraph = await getGitGraph(remoteRoute, 20, null);
      assert.equal(noEnvGraph.ok, false);
      assert.equal(noEnvGraph.remoteOnly, true);

      const noEnvCommit = await getCommitDetail(remoteRoute, featureCommitHash, null);
      assert.equal(noEnvCommit.ok, false);
      assert.equal(noEnvCommit.remoteOnly, true);

      const noEnvBranch = await getBranchDiffDetail(remoteRoute, "main", null);
      assert.equal(noEnvBranch.ok, false);
      assert.equal(noEnvBranch.remoteOnly, true);

      // 2. Write local environment-id: mismatched remote UUID route still blocked with remoteOnly: true
      fs.writeFileSync(envIdPath, localEnvId + "\n", "utf8");
      const remoteResolved = await resolveGitRepoPath(remoteRoute, null);
      assert.equal(remoteResolved.ok, false);
      assert.equal(remoteResolved.remoteOnly, true);

      const remoteGraph = await getGitGraph(remoteRoute, 20, null);
      assert.equal(remoteGraph.ok, false);
      assert.equal(remoteGraph.remoteOnly, true);

      // Matching local UUID route succeeds
      const localResolved = await resolveGitRepoPath(localRoute, repoDir);
      assert.equal(localResolved.ok, true);
      assert.equal(localResolved.repoPath, repoDir);

      // 3. Conflicting environmentId in hubCall("git:branchDiffDetail") is rejected immediately
      const conflictRes = await hubCall(
        "git:branchDiffDetail",
        {
          baseRef: "main",
          environmentId: localEnvId,
          fallbackCwd: { cwd: repoDir, environmentId: remoteEnvId },
        },
        { trustedLocalAdmin: false }
      );
      assert.equal(conflictRes.ok, false);
      assert.equal(conflictRes.error, "Conflicting environmentId");

      // 4. Top-level environmentId MUST NOT be lost when fallbackCwd is a string or an object without environmentId
      const topEnvWithStringFb = await hubCall(
        "git:branchDiffDetail",
        {
          baseRef: "main",
          environmentId: remoteEnvId,
          fallbackCwd: repoDir,
        },
        { trustedLocalAdmin: false }
      );
      assert.equal(topEnvWithStringFb.ok, false);
      assert.equal(topEnvWithStringFb.remoteOnly, true);

      const topEnvWithObjFb = await hubCall(
        "git:branchDiffDetail",
        {
          baseRef: "main",
          environmentId: remoteEnvId,
          fallbackCwd: { cwd: repoDir },
        },
        { trustedLocalAdmin: false }
      );
      assert.equal(topEnvWithObjFb.ok, false);
      assert.equal(topEnvWithObjFb.remoteOnly, true);
    } finally {
      try { fs.unlinkSync(envIdPath); } catch {}
      try { fs.unlinkSync(dbPath); } catch {}
    }
  });

  it("P1 #2 & P2 #3: marks diffUnavailable/insightsUnavailable on patch failure and degrades getGitGraph on --numstat failure", async () => {
    const realGit = execFileSync("which", ["git"], { encoding: "utf8" }).trim();
    const shimDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-hub-git-shim-"));
    const shimGit = path.join(shimDir, "git");
    const logFile = path.join(shimDir, "invocations.log");
    const origPath = process.env.PATH || "";

    const writeShim = (mode) => {
      const script = [
        "#!/bin/sh",
        `printf '%s\\n' "$*" >> "${logFile}"`,
        `if [ "${mode}" = "fail-unified" ]; then`,
        '  for arg in "$@"; do',
        '    if [ "$arg" = "--unified=2" ]; then',
        '      echo "simulated maxBuffer failure" >&2',
        "      exit 1",
        "    fi",
        "  done",
        `elif [ "${mode}" = "fail-log-numstat" ]; then`,
        '  if [ "$1" = "log" ]; then',
        '    for arg in "$@"; do',
        '      if [ "$arg" = "--numstat" ]; then',
        '        echo "simulated numstat timeout" >&2',
        "        exit 1",
        "      fi",
        "    done",
        "  fi",
        "fi",
        `exec "${realGit}" "$@"`,
        "",
      ].join("\n");
      fs.writeFileSync(shimGit, script, { mode: 0o755 });
    };

    try {
      process.env.PATH = `${shimDir}:${origPath}`;

      // P1 #2: patch read fails while --numstat succeeds in getCommitDetail & getBranchDiffDetail
      // Also confirms detail calls do NOT invoke `git log` or `git status` (resolveGitRepoPath optimization)
      writeShim("fail-unified");
      fs.writeFileSync(logFile, "", "utf8");

      const commitRes = await getCommitDetail(null, featureCommitHash, repoDir);
      assert.equal(commitRes.ok, true);
      assert.equal(commitRes.diffUnavailable, true);
      assert.equal(commitRes.insightsUnavailable, true);
      assert.deepEqual(commitRes.insights, []);
      assert.equal(commitRes.patch, "");
      assert.ok(typeof commitRes.patchError === "string" && commitRes.patchError.length > 0);
      assert.deepEqual(commitRes.diffStats, {
        code: { added: 6, deleted: 0, files: 1 },
        test: { added: 1, deleted: 0, files: 1 },
        total: { added: 7, deleted: 0, files: 2 },
      });
      assert.equal(commitRes.files.length, 2);
      for (const f of commitRes.files) {
        assert.ok(f.category === "code" || f.category === "test");
        assert.equal(f.insightCount, 0);
      }

      const branchRes = await getBranchDiffDetail(null, "main", repoDir);
      assert.equal(branchRes.ok, true);
      assert.equal(branchRes.diffUnavailable, true);
      assert.equal(branchRes.insightsUnavailable, true);
      assert.deepEqual(branchRes.insights, []);
      assert.equal(branchRes.patch, "");
      assert.ok(typeof branchRes.patchError === "string" && branchRes.patchError.length > 0);
      assert.ok(branchRes.diffStats.total.files >= 3);
      for (const f of branchRes.files) {
        assert.ok(f.category === "code" || f.category === "test");
        assert.equal(f.insightCount, 0);
      }

      const detailCalls = fs.readFileSync(logFile, "utf8").split("\n").filter(Boolean);
      assert.equal(
        detailCalls.some((c) => c.startsWith("log ") || c.startsWith("status ")),
        false,
        `detail calls must not rerun git log/status, saw: ${detailCalls.join(" | ")}`
      );

      // P2 #3: getGitGraph falls back to plain git log when --numstat fails, preserving topology + statsDegraded: true
      writeShim("fail-log-numstat");
      const degradedGraph = await getGitGraph(null, 30, repoDir);
      assert.equal(degradedGraph.ok, true);
      assert.equal(degradedGraph.statsDegraded, true);
      assert.ok(degradedGraph.commits.length >= 4);
      assert.ok(degradedGraph.maxLanes >= 1);
      for (const c of degradedGraph.commits) {
        assert.equal(c.diffStats, null);
      }
    } finally {
      process.env.PATH = origPath;
      try { fs.rmSync(shimDir, { recursive: true, force: true }); } catch {}
    }
  });
});
