"use strict";

const assert = require("node:assert/strict");
const { execFileSync, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const REPO_ROOT = path.resolve(__dirname, "..");
const REF_MJS = path.join(os.homedir(), ".t3", "bin", "t3-gate.mjs");
const WRAPPER_MJS = path.join(REPO_ROOT, "scripts", "t3-gate.mjs");
const RELEASE_BIN = path.join(REPO_ROOT, "rust", "target", "release", "t3-hub");

function git(cwd, args) {
  return execFileSync("git", ["-c", "core.quotepath=false", ...args], {
    cwd,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
}

function makeTempRepo(t, { remoteUrl = null } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "t3gate-parity-"));
  t.after(() => {
    fs.rmSync(dir, { recursive: true, force: true });
  });
  git(dir, ["init", "-q"]);
  git(dir, ["config", "user.email", "parity@t3.local"]);
  git(dir, ["config", "user.name", "T3 Parity"]);
  if (remoteUrl) {
    git(dir, ["remote", "add", "origin", remoteUrl]);
  }
  fs.mkdirSync(path.join(dir, "src"), { recursive: true });
  fs.mkdirSync(path.join(dir, "tests"), { recursive: true });
  fs.writeFileSync(path.join(dir, "README.md"), "# Demo\n", "utf8");
  fs.writeFileSync(path.join(dir, "src", "app.js"), "export function hello() {\n  return 1;\n}\n", "utf8");
  fs.writeFileSync(
    path.join(dir, "package.json"),
    JSON.stringify(
      {
        name: "demo-parity",
        version: "1.0.0",
        scripts: {
          lint: "eslint .",
          test: "node --test",
        },
      },
      null,
      2
    ) + "\n",
    "utf8"
  );
  const testLines = [
    "import assert from 'node:assert/strict';",
    "function runTests() {",
    ...Array.from({ length: 24 }, (_, idx) => `  assert.equal(${idx + 1}, ${idx + 1});`),
    "}",
    "runTests();",
    "",
  ];
  fs.writeFileSync(path.join(dir, "tests", "app.test.js"), testLines.join("\n"), "utf8");
  git(dir, ["add", "-A"]);
  git(dir, ["commit", "-q", "-m", "initial"]);
  return dir;
}

function runBoth(args, extraEnv = {}) {
  // Isolate T3_DOTS_POLICY_PATH by default so host ~/.t3/hub/dots-policy.json never leaks into tests.
  const env = {
    ...process.env,
    T3_DOTS_POLICY_PATH: path.join(os.tmpdir(), "nonexistent-t3-dots-policy-parity.json"),
    ...extraEnv,
  };
  const ref = spawnSync(process.execPath, [REF_MJS, ...args], {
    encoding: "utf8",
    env,
  });
  const rust = spawnSync(RELEASE_BIN, ["gate", ...args], {
    encoding: "utf8",
    env,
  });
  return { ref, rust };
}

function assertExactParity(args, extraEnv = {}, label = "") {
  const { ref, rust } = runBoth(args, extraEnv);
  assert.equal(
    rust.status,
    ref.status,
    `${label} exit code mismatch: rust=${rust.status} (stderr=${rust.stderr}) ref=${ref.status} (stderr=${ref.stderr})`
  );
  if (ref.status === 0 || ref.status === 2) {
    const refJson = JSON.parse(ref.stdout);
    const rustJson = JSON.parse(rust.stdout);
    assert.deepEqual(rustJson, refJson, `${label} JSON mismatch`);
    assert.deepEqual(
      Object.keys(rustJson),
      Object.keys(refJson),
      `${label} JSON key order mismatch`
    );
    if (ref.status === 2) {
      assert.equal(rust.stderr.trim(), ref.stderr.trim(), `${label} drift stderr mismatch`);
    }
    return rustJson;
  }
  return { ref, rust };
}

test("01. clean repository & --release without diff parity", (t) => {
  const repo = makeTempRepo(t);
  const out = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "clean neon");
  assert.equal(out.lane, "CLEAN");
  assert.equal(out.reviewer, null);
  assert.equal(out.fileCount, 0);

  const { ref, rust } = runBoth(["--cwd", repo, "--author", "neon", "--release"]);
  assert.equal(ref.status, 1);
  assert.equal(rust.status, 1);
  assert.match(ref.stderr, /RELEASE_NO_DIFF/);
  assert.match(rust.stderr, /RELEASE_NO_DIFF/);
});

test("02. docs-only change vs cross-boundary rename to docs", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(path.join(repo, "README.md"), "# Demo\n\nUpdated docs.\n", "utf8");
  const out = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "docs-only");
  assert.equal(out.lane, "GREEN_DOCS");
  assert.equal(out.reviewer, "EXEMPT_AFTER_LOCAL_GATE");

  // Rename production code into a markdown file: must still count on production side!
  git(repo, ["mv", "src/app.js", "notes.md"]);
  const renamedOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "cross-boundary rename");
  assert.equal(renamedOut.lane, "GREEN");
  assert.equal(renamedOut.prodFileCount, 1);
});

test("03. GREEN lane across neon, ember, gpt, frontend, ds and rounds R1/R2/R3/--final", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(
    path.join(repo, "src", "app.js"),
    "export function hello() {\n  return 42;\n}\n",
    "utf8"
  );

  for (const author of ["neon", "ember", "gpt", "sol", "frontend", "ds"]) {
    for (const round of ["1", "2", "3"]) {
      const out = assertExactParity(
        ["--cwd", repo, "--author", author, "--round", round],
        {},
        `green ${author} R${round}`
      );
      assert.equal(out.lane, "GREEN");
    }
  }
  const finalOut = assertExactParity(
    ["--cwd", repo, "--author", "neon", "--round", "1", "--final"],
    {},
    "green final"
  );
  assert.equal(finalOut.regressionScope, "FULL_GREEN_CERT");
});

test("04. pure new tests for ember & ds, and non-bypass return in newly added helper", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(
    path.join(repo, "tests", "extra.test.js"),
    [
      "function helper() {",
      "  return 123;",
      "}",
      "console.log(helper());",
      "",
    ].join("\n"),
    "utf8"
  );

  const emberOut = assertExactParity(["--cwd", repo, "--author", "ember"], {}, "pure new test ember");
  assert.equal(emberOut.lane, "GREEN");
  assert.equal(emberOut.prodFileCount, 0);

  const dsOut = assertExactParity(["--cwd", repo, "--author", "ds"], {}, "pure new test ds");
  assert.equal(dsOut.lane, "GREEN");
});

test("05. worker-safe files for ember within and exceeding 12f/800L cap", (t) => {
  const repo = makeTempRepo(t);
  fs.mkdirSync(path.join(repo, "scripts"), { recursive: true });
  // Create a 350-line script: exceeds SMALL_PROD_LINES_CAP (300) so neon -> YELLOW,
  // while ember stays GREEN via allWorkerSafe (<=12f/800L).
  const body = Array.from({ length: 350 }, (_, i) => `const v${i} = ${i};`).join("\n") + "\n";
  fs.writeFileSync(path.join(repo, "scripts", "gen.mjs"), body, "utf8");

  const emberOut = assertExactParity(["--cwd", repo, "--author", "ember"], {}, "worker-safe ember");
  assert.equal(emberOut.lane, "GREEN");

  const neonOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "worker-safe neon -> YELLOW");
  assert.equal(neonOut.lane, "YELLOW");
});

test("06. YELLOW config/lock, sensitive path, binary file, and symlink", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(path.join(repo, "tsconfig.json"), '{"compilerOptions":{"strict":true}}\n', "utf8");
  const cfgOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "yellow tsconfig");
  assert.equal(cfgOut.lane, "YELLOW");
  assert.ok(cfgOut.yellowReasons.includes("config_or_lock:tsconfig.json"));

  fs.unlinkSync(path.join(repo, "tsconfig.json"));
  fs.mkdirSync(path.join(repo, "scripts"), { recursive: true });
  fs.writeFileSync(path.join(repo, "scripts", "deploy-prod.sh"), "#!/bin/sh\necho ok\n", "utf8");
  const sensOut = assertExactParity(["--cwd", repo, "--author", "neon", "--round", "2"], {}, "yellow sensitive R2");
  assert.equal(sensOut.lane, "YELLOW");
  assert.ok(sensOut.yellowReasons.includes("sensitive_path:scripts/deploy-prod.sh"));

  fs.unlinkSync(path.join(repo, "scripts", "deploy-prod.sh"));
  fs.writeFileSync(path.join(repo, "src", "blob.bin"), Buffer.from([0x00, 0x01, 0x02, 0xff]));
  const binOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "yellow binary");
  assert.equal(binOut.lane, "YELLOW");
  assert.ok(binOut.yellowReasons.includes("binary:src/blob.bin"));

  fs.unlinkSync(path.join(repo, "src", "blob.bin"));
  fs.symlinkSync("src/app.js", path.join(repo, "app-link.js"));
  const symOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "yellow symlink");
  assert.equal(symOut.lane, "YELLOW");
  assert.ok(symOut.yellowReasons.includes("symlink:app-link.js"));
});

test("07. existing test edits: minor edit stays GREEN with hint; bulk delete & bypass escalate to YELLOW", (t) => {
  const repo = makeTempRepo(t);
  // Minor edit (-2L): stays GREEN with test diff prompt hint
  const orig = fs.readFileSync(path.join(repo, "tests", "app.test.js"), "utf8").split("\n");
  const minor = [...orig.slice(0, 2), ...orig.slice(4)].join("\n");
  fs.writeFileSync(path.join(repo, "tests", "app.test.js"), minor, "utf8");
  const minorOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "minor test edit");
  assert.equal(minorOut.lane, "GREEN");
  assert.ok(minorOut.reviewPromptHints.some((h) => h.includes("本次微调既有测试文件")));

  // Early return bypassing existing assertions -> YELLOW
  const bypassed = [
    orig[0],
    orig[1],
    "  if (true) return;",
    ...orig.slice(2),
  ].join("\n");
  fs.writeFileSync(path.join(repo, "tests", "app.test.js"), bypassed, "utf8");
  const bypassOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "test early return bypass");
  assert.equal(bypassOut.lane, "YELLOW");
  assert.ok(bypassOut.yellowReasons.includes("existing_test_or_fixture:tests/app.test.js"));

  // Bulk deletion (>15L) -> YELLOW
  const bulkDel = [orig[0], orig[1], "  assert.equal(1, 1);", "}", "runTests();", ""].join("\n");
  fs.writeFileSync(path.join(repo, "tests", "app.test.js"), bulkDel, "utf8");
  const bulkOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "bulk test delete");
  assert.equal(bulkOut.lane, "YELLOW");
  assert.ok(bulkOut.yellowReasons.includes("existing_test_or_fixture:tests/app.test.js"));
});

test("08. package.json safe custom script vs unsafe lifecycle hook & dependency edits", (t) => {
  const repo = makeTempRepo(t);
  const pkgPath = path.join(repo, "package.json");
  const basePkg = JSON.parse(fs.readFileSync(pkgPath, "utf8"));

  // Safe non-lifecycle script addition -> GREEN
  const safePkg = structuredClone(basePkg);
  safePkg.scripts["check:parity"] = "node --test";
  fs.writeFileSync(pkgPath, JSON.stringify(safePkg, null, 2) + "\n", "utf8");
  const safeOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "pkg safe script");
  assert.equal(safeOut.lane, "GREEN");

  // Stage safe script too -> still GREEN
  git(repo, ["add", "package.json"]);
  const stagedSafeOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "pkg staged safe script");
  assert.equal(stagedSafeOut.lane, "GREEN");

  // Unsafe lifecycle hook (postinstall) -> YELLOW
  const hookPkg = structuredClone(basePkg);
  hookPkg.scripts.postinstall = "echo hi";
  fs.writeFileSync(pkgPath, JSON.stringify(hookPkg, null, 2) + "\n", "utf8");
  const hookOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "pkg postinstall hook");
  assert.equal(hookOut.lane, "YELLOW");
  assert.ok(hookOut.yellowReasons.includes("config_or_lock:package.json"));

  // Unsafe dependency change -> YELLOW
  const depPkg = structuredClone(basePkg);
  depPkg.dependencies = { lodash: "^4.17.21" };
  fs.writeFileSync(pkgPath, JSON.stringify(depPkg, null, 2) + "\n", "utf8");
  const depOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "pkg dependencies change");
  assert.equal(depOut.lane, "YELLOW");
});

test("09. RED_HARD path, content, block-comment tracking, multiplication line, and .env", (t) => {
  const repo = makeTempRepo(t);

  // Comment-only mention of payment/wallet inside /* ... */ must NOT trigger RED!
  fs.writeFileSync(
    path.join(repo, "src", "app.js"),
    [
      "/* payment wallet",
      " * priceFen",
      " */",
      "export function hello() {",
      "  return 2;",
      "}",
      "",
    ].join("\n"),
    "utf8"
  );
  const commentSafe = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "block comment safe");
  assert.equal(commentSafe.lane, "GREEN");

  // Standalone multiplication `* priceFen` outside block comment MUST trigger RED_HARD!
  fs.writeFileSync(
    path.join(repo, "src", "app.js"),
    [
      "export function calc(qty, priceFen) {",
      "  return qty",
      "  * priceFen;",
      "}",
      "",
    ].join("\n"),
    "utf8"
  );
  const multRed = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "multiplication priceFen RED_HARD");
  assert.equal(multRed.lane, "RED");
  assert.equal(multRed.reviewStance, "STRICT_REDLINE");

  // Also verify R1/R2/R3 across gpt, ember, frontend on RED_HARD path
  fs.writeFileSync(path.join(repo, "src", "walletService.js"), "export const x = 1;\n", "utf8");
  for (const author of ["neon", "gpt", "ember", "frontend"]) {
    for (const round of ["1", "2", "3"]) {
      assertExactParity(
        ["--cwd", repo, "--author", author, "--round", round],
        {},
        `red-hard ${author} R${round}`
      );
    }
  }

  // .env file inside tests/ still triggers RED_HARD (isEnvSecretPath wins over isTestPath)
  fs.writeFileSync(path.join(repo, "tests", ".env.local"), "TOKEN=abc\n", "utf8");
  const envOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "env secret path");
  assert.equal(envOut.lane, "RED");
  assert.ok(envOut.redHits.includes("path:tests/.env.local"));
});

test("10. RED_OPS path and content classification", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(
    path.join(repo, "src", "app.js"),
    "export function submit() {\n  return writeRemark('ok');\n}\n",
    "utf8"
  );
  for (const author of ["neon", "gpt", "ember", "frontend"]) {
    for (const round of ["1", "2"]) {
      const out = assertExactParity(
        ["--cwd", repo, "--author", author, "--round", round],
        {},
        `red-ops ${author} R${round}`
      );
      assert.equal(out.lane, "RED");
      assert.equal(out.reviewStance, "ANTI_BLOAT_MINIMAL");
    }
  }
});

test("11. --release with --base <ref> & invalid --base error parity", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export function hello() {\n  return 99;\n}\n", "utf8");
  git(repo, ["add", "-A"]);
  git(repo, ["commit", "-q", "-m", "feat: return 99"]);

  for (const author of ["neon", "gpt", "ember", "frontend"]) {
    for (const round of ["1", "2", "3"]) {
      const out = assertExactParity(
        ["--cwd", repo, "--author", author, "--round", round, "--release", "--base", "HEAD~1"],
        {},
        `release ${author} R${round}`
      );
      assert.equal(out.lane, "RELEASE");
      assert.equal(out.release, true);
      assert.equal(out.base, "HEAD~1");
    }
  }

  const { ref, rust } = runBoth(["--cwd", repo, "--author", "neon", "--base", "nonexistent-ref-xyz"]);
  assert.equal(ref.status, 1);
  assert.equal(rust.status, 1);
  assert.match(ref.stderr, /INVALID_BASE/);
  assert.match(rust.stderr, /INVALID_BASE/);
});

test("12. --verify-hash match (exit 0) and drift (exit 2) with and without --author", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const v = 1;\n", "utf8");

  const initial = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "initial snapshot");
  const matchOnly = assertExactParity(
    ["--cwd", repo, "--verify-hash", initial.snapshotHash],
    {},
    "verify-hash match without author"
  );
  assert.equal(matchOnly.lane, "VERIFY_HASH");
  assert.equal(matchOnly.drift, false);
  assert.equal(matchOnly.author, null);

  // Mutate file -> drift detected -> exit code 2
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const v = 2;\n", "utf8");
  const driftOut = assertExactParity(
    ["--cwd", repo, "--verify-hash", initial.snapshotHash],
    {},
    "verify-hash drift"
  );
  assert.equal(driftOut.drift, true);
  assert.equal(driftOut.expectedHash, initial.snapshotHash);
});

test("13. Fusion A / B / C policies, fail-closed malformed policy, and --no-fusion", (t) => {
  const policyDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3gate-policy-"));
  t.after(() => fs.rmSync(policyDir, { recursive: true, force: true }));

  const validPolicyPath = path.join(policyDir, "valid.json");
  fs.writeFileSync(
    validPolicyPath,
    JSON.stringify({
      schema: "t3-dots-policy/1",
      emergencyStop: false,
      mode: "fusion",
      quotaMode: "independent",
      defaultRepoClass: "C",
      repos: {
        "KingMaoZi/repo-a": { class: "A", allowedLanes: ["advisor", "review"] },
        "KingMaoZi/repo-b": { class: "B", allowedLanes: ["advisor", "review", "coding"] },
        "KingMaoZi/repo-c": { class: "C", allowedLanes: [] },
      },
    }),
    "utf8"
  );

  // Class A repo (YELLOW R1 prioritizes Dots Astra review for neon, but NOT for gpt!)
  const repoA = makeTempRepo(t, { remoteUrl: "git@github.com:kingmaozi/repo-a.git" });
  fs.writeFileSync(path.join(repoA, "tsconfig.json"), "{}\n", "utf8");
  const aNeon = assertExactParity(
    ["--cwd", repoA, "--author", "neon"],
    { T3_DOTS_POLICY_PATH: validPolicyPath },
    "fusion A neon yellow"
  );
  assert.equal(aNeon.fusion.repoClass, "A");
  assert.equal(aNeon.fusion.reviewPrioritized, true);

  const aGpt = assertExactParity(
    ["--cwd", repoA, "--author", "gpt"],
    { T3_DOTS_POLICY_PATH: validPolicyPath },
    "fusion A gpt yellow"
  );
  assert.equal(aGpt.fusion.advisorFirst, false);
  assert.equal(aGpt.fusion.reviewPrioritized, false);

  // --no-fusion disables fusion
  const aDisabled = assertExactParity(
    ["--cwd", repoA, "--author", "neon", "--no-fusion"],
    { T3_DOTS_POLICY_PATH: validPolicyPath },
    "fusion A --no-fusion"
  );
  assert.equal(aDisabled.fusion, undefined);

  // Class B repo (RED_HARD R2 prioritizes Dots Astra review)
  const repoB = makeTempRepo(t, { remoteUrl: "https://github.com/KingMaoZi/repo-b.git" });
  fs.writeFileSync(path.join(repoB, "src", "wallet.js"), "export const w = 1;\n", "utf8");
  const bR2 = assertExactParity(
    ["--cwd", repoB, "--author", "neon", "--round", "2"],
    { T3_DOTS_POLICY_PATH: validPolicyPath },
    "fusion B neon red-hard R2"
  );
  assert.equal(bR2.fusion.repoClass, "B");
  assert.equal(bR2.fusion.reviewPrioritized, true);

  // Class C repo -> inactive
  const repoC = makeTempRepo(t, { remoteUrl: "ssh://git@github.com/KingMaoZi/repo-c.git" });
  fs.writeFileSync(path.join(repoC, "tsconfig.json"), "{}\n", "utf8");
  const cOut = assertExactParity(
    ["--cwd", repoC, "--author", "neon"],
    { T3_DOTS_POLICY_PATH: validPolicyPath },
    "fusion C inactive"
  );
  assert.equal(cOut.fusion, undefined);

  // Malformed policy (Class A with coding lane) -> fail-closed inactive
  const badPolicyPath = path.join(policyDir, "bad.json");
  fs.writeFileSync(
    badPolicyPath,
    JSON.stringify({
      schema: "t3-dots-policy/1",
      emergencyStop: false,
      mode: "fusion",
      quotaMode: "independent",
      defaultRepoClass: "C",
      repos: {
        "KingMaoZi/repo-a": { class: "A", allowedLanes: ["review", "coding"] },
      },
    }),
    "utf8"
  );
  const badOut = assertExactParity(
    ["--cwd", repoA, "--author", "neon"],
    { T3_DOTS_POLICY_PATH: badPolicyPath },
    "fusion malformed fail-closed"
  );
  assert.equal(badOut.fusion, undefined);
});

test("14. staged + worktree + untracked + UTF-8 Chinese path + --diff-out parity", (t) => {
  const repo = makeTempRepo(t);
  const diffDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3gate-diff-"));
  t.after(() => fs.rmSync(diffDir, { recursive: true, force: true }));

  fs.writeFileSync(path.join(repo, "src", "app.js"), "export function hello() {\n  return 10;\n}\n", "utf8");
  git(repo, ["add", "src/app.js"]);
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export function hello() {\n  return 20;\n}\n", "utf8");
  fs.writeFileSync(path.join(repo, "src", "中文模块.js"), "export const zh = '你好';\n", "utf8");

  const refDiff = path.join(diffDir, "ref.diff");
  const rustDiff = path.join(diffDir, "rust.diff");
  const env = {
    ...process.env,
    T3_DOTS_POLICY_PATH: path.join(os.tmpdir(), "nonexistent-t3-dots-policy-parity.json"),
  };
  const ref = spawnSync(
    process.execPath,
    [REF_MJS, "--cwd", repo, "--author", "neon", "--diff-out", refDiff],
    { encoding: "utf8", env }
  );
  const rust = spawnSync(
    RELEASE_BIN,
    ["gate", "--cwd", repo, "--author", "neon", "--diff-out", rustDiff],
    { encoding: "utf8", env }
  );
  assert.equal(ref.status, 0);
  assert.equal(rust.status, 0);
  assert.deepEqual(JSON.parse(rust.stdout), JSON.parse(ref.stdout));
  assert.equal(fs.readFileSync(rustDiff, "utf8"), fs.readFileSync(refDiff, "utf8"));
});

test("15. CLI argument validation errors & --log metrics output parity", (t) => {
  const repo = makeTempRepo(t);
  const cases = [
    [["--cwd", repo, "--author", "coding"], /AMBIGUOUS_AUTHOR/],
    [["--cwd", repo, "--author", "neon", "--unknown-flag"], /UNKNOWN_FLAG/],
    [["--cwd", repo], /MISSING_AUTHOR/],
    [["--cwd", repo, "--author", "neon", "--round", "0"], /INVALID_ROUND/],
    [["--cwd", repo, "--author", "neon", "--wall-sec", "abc"], /INVALID_NUMBER/],
    [["--cwd", repo, "--author", "neon", "--final=maybe"], /INVALID_ARG/],
  ];
  for (const [args, pattern] of cases) {
    const { ref, rust } = runBoth(args);
    assert.equal(ref.status, 1);
    assert.equal(rust.status, 1);
    assert.match(ref.stderr, pattern);
    assert.match(rust.stderr, pattern);
  }

  // Test --log in isolated HOME directories so ~/.t3/hub/metrics.jsonl is untouched
  const fakeHomeRef = fs.mkdtempSync(path.join(os.tmpdir(), "t3gate-home-ref-"));
  const fakeHomeRust = fs.mkdtempSync(path.join(os.tmpdir(), "t3gate-home-rust-"));
  t.after(() => {
    fs.rmSync(fakeHomeRef, { recursive: true, force: true });
    fs.rmSync(fakeHomeRust, { recursive: true, force: true });
  });
  const commonArgs = [
    "--cwd",
    repo,
    "--author",
    "neon",
    "--log",
    "--wall-sec",
    "12",
    "--rejects",
    "1",
    "--rereads",
    "2.5",
    "--task",
    "parity-check",
  ];
  const baseEnv = {
    ...process.env,
    T3_DOTS_POLICY_PATH: path.join(os.tmpdir(), "nonexistent-t3-dots-policy-parity.json"),
  };
  const r1 = spawnSync(process.execPath, [REF_MJS, ...commonArgs], {
    encoding: "utf8",
    env: { ...baseEnv, HOME: fakeHomeRef },
  });
  const r2 = spawnSync(RELEASE_BIN, ["gate", ...commonArgs], {
    encoding: "utf8",
    env: { ...baseEnv, HOME: fakeHomeRust },
  });
  assert.equal(r1.status, 0);
  assert.equal(r2.status, 0);
  const rowRef = JSON.parse(
    fs.readFileSync(path.join(fakeHomeRef, ".t3", "hub", "metrics.jsonl"), "utf8").trim()
  );
  const rowRust = JSON.parse(
    fs.readFileSync(path.join(fakeHomeRust, ".t3", "hub", "metrics.jsonl"), "utf8").trim()
  );
  assert.match(rowRust.ts, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/);
  rowRef.ts = "NORM";
  rowRust.ts = "NORM";
  assert.deepEqual(rowRust, rowRef);
});

test("16. thin wrapper scripts/t3-gate.mjs forwards args, T3_HUB_BIN, stdout, stderr, and exit codes", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const wrap = true;\n", "utf8");
  const env = {
    ...process.env,
    T3_HUB_BIN: RELEASE_BIN,
    T3_DOTS_POLICY_PATH: path.join(os.tmpdir(), "nonexistent-t3-dots-policy-parity.json"),
  };
  const direct = spawnSync(RELEASE_BIN, ["gate", "--cwd", repo, "--author", "neon"], {
    encoding: "utf8",
    env,
  });
  const wrapped = spawnSync(process.execPath, [WRAPPER_MJS, "--cwd", repo, "--author", "neon"], {
    encoding: "utf8",
    env,
  });
  assert.equal(wrapped.status, 0);
  assert.equal(wrapped.stdout, direct.stdout);

  // Verify exit code 2 propagation on drift
  const driftWrapped = spawnSync(
    process.execPath,
    [WRAPPER_MJS, "--cwd", repo, "--verify-hash", "0000000000000000"],
    { encoding: "utf8", env }
  );
  assert.equal(driftWrapped.status, 2);
  assert.match(driftWrapped.stderr, /DRIFT_DETECTED/);
});

test("17. release t3-hub gate latency budget (< 15ms single run)", (t) => {
  const repo = makeTempRepo(t);
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const perf = 1;\n", "utf8");
  const env = {
    ...process.env,
    T3_DOTS_POLICY_PATH: path.join(os.tmpdir(), "nonexistent-t3-dots-policy-parity.json"),
  };
  // Warm up OS file/binary cache
  const warm = spawnSync(RELEASE_BIN, ["gate", "--cwd", repo, "--author", "neon"], {
    encoding: "utf8",
    env,
  });
  assert.equal(warm.status, 0);

  const runs = [];
  for (let i = 0; i < 7; i++) {
    const t0 = performance.now();
    const res = spawnSync(RELEASE_BIN, ["gate", "--cwd", repo, "--author", "neon"], {
      encoding: "utf8",
      env,
    });
    const dt = performance.now() - t0;
    assert.equal(res.status, 0);
    runs.push(dt);
  }
  runs.sort((a, b) => a - b);
  const median = runs[Math.floor(runs.length / 2)];
  assert.ok(
    median < 15,
    `expected t3-hub gate median latency < 15ms, got ${median.toFixed(2)}ms (samples: ${runs.map((n) => n.toFixed(2)).join(", ")})`
  );
});

test("18. edge cases: unborn repo (NO_HEAD), subdir --cwd, split bulk test deletion, and red symlink target", (t) => {
  // 18a. Unborn repository (no commits yet)
  const unborn = fs.mkdtempSync(path.join(os.tmpdir(), "t3gate-unborn-"));
  t.after(() => fs.rmSync(unborn, { recursive: true, force: true }));
  git(unborn, ["init", "-q"]);
  fs.writeFileSync(path.join(unborn, "index.js"), "export const a = 1;\n", "utf8");
  git(unborn, ["add", "index.js"]);
  fs.writeFileSync(path.join(unborn, "extra.js"), "export const b = 2;\n", "utf8");
  const unbornOut = assertExactParity(["--cwd", unborn, "--author", "neon"], {}, "unborn repo");
  assert.equal(unbornOut.head, "NO_HEAD");
  assert.equal(unbornOut.lane, "GREEN");

  // 18b. Subdirectory --cwd + split bulk test deletion across 2 files (9 + 9 = 18 > 15 -> YELLOW)
  const repo = makeTempRepo(t);
  const test2Lines = [
    "import assert from 'node:assert/strict';",
    ...Array.from({ length: 12 }, (_, idx) => `assert.equal(${idx + 1}, ${idx + 1});`),
    "",
  ];
  fs.writeFileSync(path.join(repo, "tests", "second.test.js"), test2Lines.join("\n"), "utf8");
  git(repo, ["add", "-A"]);
  git(repo, ["commit", "-q", "-m", "add second test"]);

  const t1Orig = fs.readFileSync(path.join(repo, "tests", "app.test.js"), "utf8").split("\n");
  fs.writeFileSync(
    path.join(repo, "tests", "app.test.js"),
    [...t1Orig.slice(0, 2), ...t1Orig.slice(11)].join("\n"),
    "utf8"
  );
  const t2Orig = fs.readFileSync(path.join(repo, "tests", "second.test.js"), "utf8").split("\n");
  fs.writeFileSync(
    path.join(repo, "tests", "second.test.js"),
    [t2Orig[0], ...t2Orig.slice(10)].join("\n"),
    "utf8"
  );
  const splitOut = assertExactParity(
    ["--cwd", path.join(repo, "src"), "--author", "neon"],
    {},
    "subdir cwd + split bulk test delete"
  );
  assert.equal(splitOut.lane, "YELLOW");
  assert.ok(splitOut.yellowReasons.includes("existing_test_or_fixture:tests/app.test.js"));
  assert.ok(splitOut.yellowReasons.includes("existing_test_or_fixture:tests/second.test.js"));

  // 18c. Symlink pointing to a secret/red-hard target
  fs.symlinkSync("../secrets/prod.env", path.join(repo, "link-to-secret.txt"));
  const symRedOut = assertExactParity(["--cwd", repo, "--author", "neon"], {}, "red symlink target");
  assert.equal(symRedOut.lane, "RED");
  assert.ok(symRedOut.redHits.includes("symlink_target:../secrets/prod.env"));
});

test("19. adversarial boundaries: option-shaped --base, stage-like tab untracked filename, and UTF-8 remote URL", (t) => {
  // 19a. Option-shaped --base (e.g. --base=--no-renames) must fail with INVALID_BASE exit 1
  const repo = makeTempRepo(t);
  fs.writeFileSync(path.join(repo, "src", "app.js"), "export const v = 9;\n", "utf8");
  const { ref: badBaseRef, rust: badBaseRust } = runBoth([
    "--cwd",
    repo,
    "--author",
    "neon",
    "--release",
    "--base=--no-renames",
  ]);
  assert.equal(badBaseRef.status, 1);
  assert.equal(badBaseRust.status, 1);
  assert.match(badBaseRef.stderr, /INVALID_BASE/);
  assert.match(badBaseRust.stderr, /INVALID_BASE/);

  // Also test option-shaped --base that git rev-parse itself would interpret as a flag without --end-of-options
  const badBaseVerify = spawnSync(
    RELEASE_BIN,
    ["gate", "--cwd", repo, "--author", "neon", "--release", "--base=--verify"],
    {
      encoding: "utf8",
      env: {
        ...process.env,
        T3_DOTS_POLICY_PATH: path.join(os.tmpdir(), "nonexistent-t3-dots-policy-parity.json"),
      },
    }
  );
  assert.equal(badBaseVerify.status, 1);
  assert.match(badBaseVerify.stderr, /INVALID_BASE/);

  // 19b. Untracked filename containing '\t' and prefixed like `git ls-files --stage` metadata
  // must NEVER be misclassified as a stage entry; it must enter files, content scan, and snapshotHash.
  const tabRepo = makeTempRepo(t);
  const fakeStageName = "100644 e69de29bb2d1d6434b8b29ae775ad8c2e48c5391 0\ttricky-untracked.js";
  const fakeStagePath = path.join(tabRepo, fakeStageName);
  fs.writeFileSync(
    fakeStagePath,
    "export function charge(qty, priceFen) {\n  return qty * priceFen;\n}\n",
    "utf8"
  );
  const tabOut = assertExactParity(
    ["--cwd", tabRepo, "--author", "neon"],
    {},
    "stage-like tab untracked file"
  );
  assert.ok(tabOut.files.includes(fakeStageName), "untracked stage-like tab file must be in files");
  assert.equal(tabOut.lane, "RED", "untracked stage-like tab file content must be scanned for RED_HARD");
  assert.ok(tabOut.redHits.some((h) => h.includes("pricefen")));

  // Mutating the untracked tab file must change snapshotHash (proving it is hashed)
  fs.writeFileSync(
    fakeStagePath,
    "export function charge(qty, priceFen) {\n  return qty * priceFen + 1;\n}\n",
    "utf8"
  );
  const tabDrift = assertExactParity(
    ["--cwd", tabRepo, "--verify-hash", tabOut.snapshotHash],
    {},
    "stage-like tab untracked drift"
  );
  assert.equal(tabDrift.drift, true);

  // 19c. Multi-byte UTF-8 GitHub remote URL must NOT panic (exit 101) and must fall back cleanly to local lane
  const policyDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3gate-utf8-policy-"));
  t.after(() => fs.rmSync(policyDir, { recursive: true, force: true }));
  const policyPath = path.join(policyDir, "policy.json");
  fs.writeFileSync(
    policyPath,
    JSON.stringify({
      schema: "t3-dots-policy/1",
      emergencyStop: false,
      mode: "fusion",
      quotaMode: "independent",
      defaultRepoClass: "C",
      repos: {
        "org/repo-a": { class: "A", allowedLanes: ["advisor", "review"] },
      },
    }),
    "utf8"
  );

  for (const remoteUrl of [
    "https://github.com/org/中文仓库",
    "https://github.com/org/中文",
  ]) {
    const utf8Repo = makeTempRepo(t, { remoteUrl });
    fs.writeFileSync(path.join(utf8Repo, "tsconfig.json"), "{}\n", "utf8");
    const utf8Out = assertExactParity(
      ["--cwd", utf8Repo, "--author", "neon"],
      { T3_DOTS_POLICY_PATH: policyPath },
      `utf8 remote ${remoteUrl}`
    );
    assert.equal(utf8Out.lane, "YELLOW");
    assert.equal(utf8Out.fusion, undefined);
  }
});
