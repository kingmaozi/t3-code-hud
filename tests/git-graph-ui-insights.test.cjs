"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const repo = path.resolve(__dirname, "..");
const rendererSource = fs.readFileSync(path.join(repo, "src/renderer-ui.js"), "utf8");

const XSS_PAYLOADS = [
  '<img src=x onerror=alert(1)>',
  '" autofocus onfocus="alert(1)',
  "'</textarea><svg onload=alert(1)>&",
  'src/foo" onclick="alert(1).js',
];

function assertInertHtml(html) {
  const s = String(html || "");
  for (const payload of XSS_PAYLOADS) {
    assert.ok(!s.includes(payload), `raw XSS payload must not appear in HTML: ${payload}`);
  }
  for (const [tag] of s.matchAll(/<[A-Za-z](?:"[^"]*"|'[^']*'|[^"'<>])*>/g)) {
    assert.doesNotMatch(tag, /^<(?:img|svg|script)\b/i, `unexpected dangerous tag: ${tag}`);
    const stripped = tag.replace(/"[^"]*"|'[^']*'/g, '""');
    assert.doesNotMatch(stripped, /\s(?:on\w+|autofocus)\s*(?:=|>)/i, `unescaped event/autofocus attribute in tag: ${tag}`);
  }
  assert.doesNotMatch(s, /(?:src|href)\s*=\s*["'](?:javascript|vbscript|file):/i);
}

function extractFnSource(name) {
  const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = rendererSource.match(new RegExp(`  (?:async )?function ${escaped}\\([\\s\\S]*?\\n  \\}`));
  assert.ok(match, `missing function ${name} in src/renderer-ui.js`);
  return match[0];
}

function makeNode(attrs = {}) {
  const classes = new Set();
  const attrMap = new Map(Object.entries(attrs).map(([k, v]) => [k, String(v)]));
  const el = {
    innerHTML: "",
    textContent: "",
    style: {},
    scrolledWith: null,
    classList: {
      add: (...cs) => cs.forEach((c) => classes.add(c)),
      remove: (...cs) => cs.forEach((c) => classes.delete(c)),
      toggle: (c, on) => (on ? classes.add(c) : classes.delete(c)),
      contains: (c) => classes.has(c),
    },
    setAttribute: (k, v) => attrMap.set(k, String(v)),
    getAttribute: (k) => (attrMap.has(k) ? attrMap.get(k) : null),
    scrollIntoView: (opts) => {
      el.scrolledWith = opts;
    },
    querySelectorAll: () => [],
  };
  return el;
}

const I18N_ZH = {
  diffCode: "代码",
  diffTest: "测试",
  diffTotal: "总计",
  branchChanges: "改动",
  worktreeChanges: "工作区改动",
  compareVs: "对比",
  clickToInspect: "点击体检",
  codeHealth: "代码体检",
  insightOverDefensive: "过度防御",
  insightOptimizable: "可优化",
  insightClean: "未检出明显过度防御或冗余信号",
  insightUnavailable: "补丁未加载或已截断，代码体检不可用",
  insightHits: "项",
  filesCount: "个文件",
  noMessage: "(无提交说明)",
  loadingBranchDiff: "加载改动体检中...",
};

const I18N_EN = {
  diffCode: "Code",
  diffTest: "Tests",
  diffTotal: "Total",
  branchChanges: "Changes",
  worktreeChanges: "Working tree",
  compareVs: "vs",
  clickToInspect: "Inspect",
  codeHealth: "Code Health",
  insightOverDefensive: "Over-defensive",
  insightOptimizable: "Optimizable",
  insightClean: "No obvious over-defensive or redundant patterns",
  insightUnavailable: "Patch unavailable or truncated — code health check skipped",
  insightHits: "hits",
  filesCount: "files",
  noMessage: "(no message)",
  loadingBranchDiff: "Loading diff insights...",
};

function createGitUiSandbox(extra = {}) {
  const lang = extra.hudLang || "zh";
  const dict = lang === "en" ? I18N_EN : I18N_ZH;
  const ctx = {
    hudLang: lang,
    t: (k) => dict[k] || k,
    BRANCH_DIFF_SELECTION_KEY: "__t3_branch_diff__",
    selectedCommitHash: null,
    selectedCommitDetail: null,
    activeDetailJumpKey: null,
    activeStatPopoverTrigger: null,
    detailReqSeq: 0,
    branchDiffReqSeq: 0,
    drawerOpen: true,
    latestGraph: null,
    lastRemotePayload: null,
    commitPane: makeNode(),
    commitMsgEl: makeNode(),
    commitMetaEl: makeNode(),
    commitBodyEl: makeNode(),
    branchDiffBarEl: makeNode(),
    gitStatPopoverEl: makeNode(),
    ...extra,
  };
  const fnNames = [
    "escapeHtml",
    "isTestFilePath",
    "normalizeDiffBucket",
    "hasValidDiffStats",
    "computeDiffStatsFromFiles",
    "resolveDiffStats",
    "computeGitStatPopoverPos",
    "buildGitStatPopoverHtml",
    "renderBranchDiffBar",
    "formatColoredPatch",
    "renderCommitDetail",
    "clearPatchJumpHighlight",
    "jumpToPatchLocation",
  ];
  const bundle = fnNames.map(extractFnSource).join("\n") + "\n" + fnNames.map((n) => `this.${n} = ${n};`).join("\n");
  vm.createContext(ctx);
  vm.runInContext(bundle, ctx);
  return ctx;
}

test("HUD speed indicator dot uses emerald breathing animation while running and respects prefers-reduced-motion", () => {
  const runningCss = rendererSource.match(/\.t3-hud-dot\.running\s*\{[\s\S]*?\}/)?.[0] || "";
  assert.match(runningCss, /background:\s*#10b981;/, "light mode running dot should be emerald #10b981");
  assert.match(runningCss, /animation:\s*t3HudBreath 1\.6s ease-in-out infinite;/);
  assert.match(runningCss, /rgba\(16,\s*185,\s*129,\s*0\.52\)/);

  assert.match(
    rendererSource,
    /html\.dark \.t3-hud-dot\.running[\s\S]*?background:\s*#34d399;/,
    "dark mode running dot should use translucent emerald #34d399"
  );

  const readyCss = rendererSource.match(/\.t3-hud-dot\.ready\s*\{[\s\S]*?\}/)?.[0] || "";
  assert.match(readyCss, /background:\s*var\(--hud-fg\);/);
  assert.doesNotMatch(readyCss, /t3HudBreath|t3HudPulse/, "idle ready dot must stay calm without breathing animation");

  const keyframes = rendererSource.match(/@keyframes t3HudBreath\s*\{[\s\S]*?\n    \}/)?.[0] || "";
  assert.match(keyframes, /0%,\s*100%\s*\{[\s\S]*?box-shadow:\s*0 0 0 0 rgba\(16, 185, 129, 0\.52\), 0 0 6px rgba\(16, 185, 129, 0\.42\);[\s\S]*?transform:\s*scale\(1\);[\s\S]*?opacity:\s*1;/);
  assert.match(keyframes, /50%\s*\{[\s\S]*?box-shadow:\s*0 0 0 4\.5px rgba\(16, 185, 129, 0\), 0 0 10px rgba\(16, 185, 129, 0\.22\);[\s\S]*?transform:\s*scale\(1\.1\);[\s\S]*?opacity:\s*0\.85;/);

  const reducedMotion = rendererSource.match(/@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{[\s\S]*?\n    \}/)?.[0] || "";
  assert.match(reducedMotion, /\.t3-hud-dot\.running[\s\S]*?animation:\s*none;/, "reduced motion must disable breathing animation while preserving green indicator");
  assert.doesNotMatch(reducedMotion, /background:\s*transparent|display:\s*none|opacity:\s*0/, "reduced motion must keep green dot visible");
});

test("CSS & template contract: popover placement, branchDiff bar, 48% detail pane, green/red diff colors, monochrome palette", () => {
  // Popover mounted outside drawer (direct child of #t3-hud-root) to avoid overflow clipping
  const popIdx = rendererSource.indexOf('<div id="t3-git-stat-popover"');
  const drawerIdx = rendererSource.indexOf('<aside id="t3-hud-git-drawer"');
  assert.ok(popIdx > 0 && drawerIdx > popIdx, "#t3-git-stat-popover must be outside #t3-hud-git-drawer");

  // Branch diff bar placed inside drawer right before #t3-git-list
  const barIdx = rendererSource.indexOf('id="t3-git-branch-diff-bar"');
  const listIdx = rendererSource.indexOf('id="t3-git-list"');
  assert.ok(barIdx > drawerIdx && barIdx < listIdx, "#t3-git-branch-diff-bar must sit between header and #t3-git-list");

  // Popover CSS
  const popCss = rendererSource.match(/#t3-git-stat-popover\s*\{[\s\S]*?\}/)?.[0] || "";
  assert.match(popCss, /position:\s*fixed/);
  assert.match(popCss, /z-index:\s*2147483002/);
  assert.match(popCss, /pointer-events:\s*none/);
  assert.match(popCss, /border-radius:\s*12px/);
  assert.match(popCss, /padding:\s*10px 14px/);
  assert.match(popCss, /border:\s*1px solid var\(--hud-border\)/);
  assert.match(popCss, /background:\s*var\(--hud-bg-solid\)/);
  assert.match(popCss, /box-shadow:\s*var\(--hud-shadow\)/);

  // Detail pane default height 48%
  const paneCss = rendererSource.match(/#t3-hud-commit-pane\s*\{[\s\S]*?\}/)?.[0] || "";
  assert.match(paneCss, /flex:\s*0 0 48%/);
  assert.match(paneCss, /max-height:\s*48%/);

  // Readable green/red diff colors in light & dark mode
  assert.match(rendererSource, /\.t3-diff-add\s*\{\s*color:\s*#059669;\s*\}/);
  assert.match(rendererSource, /\.t3-diff-del\s*\{\s*color:\s*#dc2626;\s*\}/);
  assert.match(rendererSource, /html\.dark \.t3-diff-add[\s\S]*?color:\s*#34d399;/);
  assert.match(rendererSource, /html\.dark \.t3-diff-del[\s\S]*?color:\s*#f87171;/);

  // Insight badge tones: amber for over_defensive, slate-gray for optimizable
  const overTagCss = rendererSource.match(/\.t3-insight-tag\.over-defensive\s*\{[\s\S]*?\}/)?.[0] || "";
  const optTagCss = rendererSource.match(/\.t3-insight-tag\.optimizable\s*\{[\s\S]*?\}/)?.[0] || "";
  assert.match(overTagCss, /#b45309|217,\s*119,\s*6/, "over_defensive badge should use amber tone");
  assert.match(optTagCss, /#475569|100,\s*116,\s*139/, "optimizable badge should use slate-gray tone");

  // No blue accents in the new git diff / insights CSS blocks
  const newCssStart = rendererSource.indexOf(".t3-git-branch-diff-bar {");
  const newCssEnd = rendererSource.indexOf(".t3-empty-msg {", newCssStart);
  assert.ok(newCssStart > 0 && newCssEnd > newCssStart);
  const newCssBlock = rendererSource.slice(newCssStart, newCssEnd);
  assert.doesNotMatch(newCssBlock, /#2563eb|#3b82f6|#60a5fa|#0284c7|var\(--hud-blue\)/i, "no blue accents in Git Graph UI");

  // Branch diff detail RPC wiring
  const branchDetailFn = extractFnSource("openBranchDiffDetail");
  assert.match(branchDetailFn, /callBackend\("getGitGraph",\s*"__HUB_RPC__",\s*"git:branchDiffDetail"/);
  assert.match(branchDetailFn, /threadHint:/);
  assert.match(branchDetailFn, /baseRef:/);
  assert.match(branchDetailFn, /fallbackCwd:/);

  // Scroll & leave listeners hide stat popover immediately
  assert.match(rendererSource, /gitListEl\.addEventListener\("scroll",\s*hideGitStatPopover/);
  assert.match(rendererSource, /gitListEl\.addEventListener\("mouseleave",\s*hideGitStatPopover/);
});

test("isTestFilePath and resolveDiffStats accurately split code vs tests and handle fallback without diffStats", () => {
  const ctx = createGitUiSandbox();

  // Test paths
  for (const p of [
    "tests/git-graph-ui-insights.test.cjs",
    "src/__tests__/helper.js",
    "pkg/server_test.go",
    "app/login.spec.tsx",
    "app/utils.test.ts",
    "py/test_parser.py",
    "java/AuthTest.java",
    "e2e/checkout.ts",
    "specs/model_spec.rb",
    "src/foo-test.js",
    "src/{old.js => new.spec.ts}",
  ]) {
    assert.equal(ctx.isTestFilePath(p), true, `${p} should be classified as test`);
  }

  // Non-test code paths (including tricky substrings like contest/latest/attestation)
  for (const p of [
    "src/renderer-ui.js",
    "src/backend.cjs",
    "src/contest.js",
    "src/latest.ts",
    "src/attestation.go",
    "docs/HANDOFF.md",
  ]) {
    assert.equal(ctx.isTestFilePath(p), false, `${p} should be classified as code`);
  }

  // Fallback when remote commit omits diffStats
  const files = [
    { path: "src/renderer-ui.js", added: 500, deleted: 110 },
    { path: "src/contest.js", added: 26, deleted: 9 },
    { path: "tests/git-graph-ui-insights.test.cjs", added: 218, deleted: 2 },
  ];
  const fallback = ctx.resolveDiffStats(null, files);
  assert.deepEqual(JSON.parse(JSON.stringify(fallback)), {
    code: { added: 526, deleted: 119, files: 2 },
    test: { added: 218, deleted: 2, files: 1 },
    total: { added: 744, deleted: 121, files: 3 },
  });

  // Explicit category overrides heuristic
  const override = ctx.resolveDiffStats(undefined, [
    { path: "src/custom-harness.js", added: 10, deleted: 1, category: "test" },
    { path: "tests/fixture-prod.js", added: 5, deleted: 2, category: "code" },
  ]);
  assert.equal(override.test.added, 10);
  assert.equal(override.code.added, 5);
  assert.equal(override.total.added, 15);
});

test("hover popover renders Code/Tests/Total breakdown in zh & en and flips/clamps within viewport", () => {
  const stats = {
    code: { added: 526, deleted: 119, files: 4 },
    test: { added: 218, deleted: 2, files: 2 },
    total: { added: 744, deleted: 121, files: 6 },
  };
  const zhCtx = createGitUiSandbox({ hudLang: "zh" });
  const zhHtml = zhCtx.buildGitStatPopoverHtml(stats);
  assert.match(zhHtml, /代码[\s\S]*\+526[\s\S]*-119/);
  assert.match(zhHtml, /测试[\s\S]*\+218[\s\S]*-2/);
  assert.match(zhHtml, /t3-git-stat-pop-sep/);
  assert.match(zhHtml, /总计[\s\S]*\+744[\s\S]*-121/);

  const enCtx = createGitUiSandbox({ hudLang: "en" });
  const enHtml = enCtx.buildGitStatPopoverHtml(stats);
  assert.match(enHtml, /Code[\s\S]*\+526[\s\S]*-119/);
  assert.match(enHtml, /Tests[\s\S]*\+218[\s\S]*-2/);
  assert.match(enHtml, /Total[\s\S]*\+744[\s\S]*-121/);

  // Below trigger normally
  const below = zhCtx.computeGitStatPopoverPos(
    { left: 300, top: 100, bottom: 124, width: 120 },
    { width: 200, height: 100 },
    { width: 1000, height: 700 }
  );
  assert.equal(below.flipped, false);
  assert.equal(below.top, 130);
  assert.equal(below.left, 260);

  // Flips above trigger when near viewport bottom, and clamps horizontally near right edge
  const flipped = zhCtx.computeGitStatPopoverPos(
    { left: 900, top: 640, bottom: 666, width: 80 },
    { width: 210, height: 110 },
    { width: 1000, height: 700 }
  );
  assert.equal(flipped.flipped, true);
  assert.equal(flipped.top, 524);
  assert.equal(flipped.left, 782);
});

test("top branchDiff bar renders branch and worktree modes cleanly and escapes baseRef", () => {
  const ctx = createGitUiSandbox({ hudLang: "zh" });
  ctx.latestGraph = {
    ok: true,
    branchDiff: {
      baseRef: "origin/main",
      kind: "branch",
      diffStats: {
        code: { added: 526, deleted: 119, files: 3 },
        test: { added: 218, deleted: 2, files: 1 },
        total: { added: 744, deleted: 121, files: 4 },
      },
    },
  };
  ctx.renderBranchDiffBar();
  assert.equal(ctx.branchDiffBarEl.classList.contains("hidden"), false);
  assert.match(ctx.branchDiffBarEl.innerHTML, /改动/);
  assert.match(ctx.branchDiffBarEl.innerHTML, /对比 origin\/main/);
  assert.match(ctx.branchDiffBarEl.innerHTML, /\+744/);
  assert.match(ctx.branchDiffBarEl.innerHTML, /-121/);
  assert.match(ctx.branchDiffBarEl.innerHTML, /点击体检/);

  // Worktree mode + XSS payload in baseRef
  ctx.latestGraph = {
    ok: true,
    branchDiff: {
      baseRef: XSS_PAYLOADS[0],
      kind: "worktree",
      diffStats: {
        code: { added: 10, deleted: 3, files: 1 },
        test: { added: 0, deleted: 0, files: 0 },
        total: { added: 10, deleted: 3, files: 1 },
      },
    },
  };
  ctx.renderBranchDiffBar();
  assert.match(ctx.branchDiffBarEl.innerHTML, /工作区改动/);
  assertInertHtml(ctx.branchDiffBarEl.innerHTML);

  // Hidden when branchDiff is absent
  ctx.latestGraph = { ok: true, branchDiff: null };
  ctx.renderBranchDiffBar();
  assert.equal(ctx.branchDiffBarEl.classList.contains("hidden"), true);
});

test("renderCommitDetail renders fallback stats, insights, clean state, file badges, and patch jump highlights", () => {
  const patch = [
    "diff --git a/src/app.js b/src/app.js",
    "--- a/src/app.js",
    "+++ b/src/app.js",
    "@@ -10,2 +10,3 @@ function run() {",
    " const a = 1;",
    "+const b = x?.y?.z ?? null;",
    " return a;",
    "diff --git a/tests/app.test.js b/tests/app.test.js",
    "--- a/tests/app.test.js",
    "+++ b/tests/app.test.js",
    "@@ -1,1 +1,2 @@",
    " test();",
    "+expect(1);",
  ].join("\n");

  const ctx = createGitUiSandbox({ hudLang: "zh" });
  // Intentionally omit diffStats to verify automatic client-side fallback calculation
  ctx.renderCommitDetail({
    ok: true,
    hash: "abcdef1234567890",
    authorName: "Alice",
    message: "feat: upgrade git graph",
    files: [
      { path: "src/app.js", added: 12, deleted: 3 },
      { path: "tests/app.test.js", added: 8, deleted: 1 },
    ],
    insights: [
      {
        id: "dup-loop",
        category: "optimizable",
        severity: "info",
        titleZh: "重复遍历数组",
        titleEn: "Redundant array traversal",
        detailZh: "可合并为单次循环",
        detailEn: "Can merge into one loop",
        count: 1,
        locations: [{ file: "src/app.js", line: 12, snippet: "return a;" }],
      },
      {
        id: "over-guard",
        category: "over_defensive",
        severity: "warn",
        titleZh: "过度兜底判空",
        titleEn: "Excessive null-guard fallback",
        detailZh: "上游已保证非空",
        detailEn: "Upstream already guarantees non-null",
        count: 2,
        locations: [{ file: "src/app.js", line: 11, snippet: "const b = x?.y?.z ?? null;" }],
      },
    ],
    patch,
  });

  const html = ctx.commitBodyEl.innerHTML;
  // Summary breakdown card computed from files (12/3 code, 8/1 test, 20/4 total)
  assert.match(html, /t3-commit-summary-card/);
  assert.match(html, /t3-commit-ratio-bar/);
  assert.match(html, /\+12[\s\S]*-3/);
  assert.match(html, /\+8[\s\S]*-1/);
  assert.match(html, /\+20[\s\S]*-4/);

  // Insights ordered with over_defensive first
  const overPos = html.indexOf("过度防御");
  const optPos = html.indexOf("可优化");
  assert.ok(overPos > 0 && optPos > overPos, "over_defensive insights should appear before optimizable");
  assert.match(html, /src\/app\.js:11/);
  assert.match(html, /t3-file-cat-badge code/);
  assert.match(html, /t3-file-cat-badge test/);
  assert.match(html, /t3-file-insight-badge/);
  assert.match(html, /data-diff-file="src\/app\.js"/);
  assert.match(html, /data-patch-file="src\/app\.js"/);
  assert.match(html, /data-patch-line="11"/);

  // Clean insights state
  ctx.renderCommitDetail({
    ok: true,
    isBranchDiff: true,
    kind: "branch",
    baseRef: "origin/main",
    files: [{ path: "src/app.js", added: 1, deleted: 0 }],
    insights: [],
    patch,
  });
  assert.match(ctx.commitBodyEl.innerHTML, /t3-insights-clean/);
  assert.match(ctx.commitBodyEl.innerHTML, /未检出明显过度防御或冗余信号/);
  assert.equal(ctx.commitMetaEl.textContent, "对比 origin/main · 1 个文件");

  // Patch jump & toggle highlight behavior
  const fileRow = makeNode({ "data-file-path": "src/app.js" });
  const locBtn = makeNode({ "data-jump-file": "src/app.js", "data-jump-line": "11" });
  const patchLine11 = makeNode({ "data-patch-line": "11" });
  const patchFileSec = makeNode({ "data-diff-file": "src/app.js", "data-patch-file": "src/app.js" });
  patchFileSec.querySelectorAll = (sel) => (sel === ".t3-patch-line" ? [patchLine11] : []);
  ctx.commitBodyEl.querySelectorAll = (sel) => {
    if (sel === ".t3-commit-file") return [fileRow];
    if (sel === ".t3-patch-file") return [patchFileSec];
    if (sel === ".is-active") return [fileRow, locBtn].filter((n) => n.classList.contains("is-active"));
    if (sel === ".is-highlighted") return [patchFileSec].filter((n) => n.classList.contains("is-highlighted"));
    if (sel === ".is-line-highlighted") return [patchLine11].filter((n) => n.classList.contains("is-line-highlighted"));
    return [];
  };

  ctx.jumpToPatchLocation("src/app.js", "11", locBtn);
  assert.equal(patchFileSec.classList.contains("is-highlighted"), true);
  assert.equal(patchLine11.classList.contains("is-line-highlighted"), true);
  assert.equal(fileRow.classList.contains("is-active"), true);
  assert.equal(patchLine11.scrolledWith?.block, "nearest");

  // Clicking the same location again clears highlights
  ctx.jumpToPatchLocation("src/app.js", "11", locBtn);
  assert.equal(patchFileSec.classList.contains("is-highlighted"), false);
  assert.equal(patchLine11.classList.contains("is-line-highlighted"), false);
  assert.equal(fileRow.classList.contains("is-active"), false);
});

test("renderGitGraphList renders inline +X -Y stat badges for commits with diffStats and omits empty ones", () => {
  const gitListEl = makeNode();
  const drawer = makeNode();
  drawer.style.setProperty = () => {};
  const ctx = createGitUiSandbox({
    hudLang: "zh",
    drawer,
    gitListEl,
    repoTitleEl: makeNode(),
    branchPillEl: makeNode(),
    statusBadgeEl: makeNode(),
    dirtyBadge: makeNode(),
    branchBtnText: makeNode(),
    searchInput: { value: "" },
    window: { innerWidth: 1200, innerHeight: 800 },
    GIT_BRANCH_ICON: "",
    graphColumnWidth: () => 48,
    scheduleLayoutSync: () => {},
    displayCommitRefs: () => [],
    buildRowSvg: () => "",
    formatCommitDate: () => "12/08 20:00",
    hideGitStatPopover: () => {},
  });
  const listBundle = [
    extractFnSource("gitTableHeader"),
    extractFnSource("renderGitGraphList"),
    "this.renderGitGraphList = renderGitGraphList;",
  ].join("\n");
  vm.runInContext(listBundle, ctx);

  ctx.latestGraph = {
    ok: true,
    maxLanes: 1,
    currentBranch: "main",
    workingTree: { clean: true, total: 0, modified: 0, untracked: 0 },
    branchDiff: {
      baseRef: "origin/main",
      kind: "branch",
      diffStats: {
        code: { added: 40, deleted: 10, files: 2 },
        test: { added: 20, deleted: 5, files: 1 },
        total: { added: 60, deleted: 15, files: 3 },
      },
    },
    commits: [
      {
        hash: "1111111111111111",
        shortHash: "1111111",
        subject: "feat: with stats",
        author: "Alice",
        relTime: "2m ago",
        refs: [],
        diffStats: {
          code: { added: 526, deleted: 119, files: 3 },
          test: { added: 218, deleted: 2, files: 1 },
          total: { added: 744, deleted: 121, files: 4 },
        },
      },
      {
        hash: "2222222222222222",
        shortHash: "2222222",
        subject: "chore: empty commit",
        author: "Bob",
        relTime: "5m ago",
        refs: [],
        diffStats: null,
      },
    ],
  };

  ctx.renderGitGraphList();
  assert.match(gitListEl.innerHTML, /class="t3-git-row-stat"[^>]*data-stat-hash="1111111111111111"/);
  assert.match(gitListEl.innerHTML, /\+744[\s\S]*-121/);
  assert.doesNotMatch(gitListEl.innerHTML, /data-stat-hash="2222222222222222"/);
  assert.match(ctx.branchDiffBarEl.innerHTML, /\+60[\s\S]*-15/);
});

test("XSS hardening: malicious filenames, snippets, insight texts, and diff lines are fully escaped", () => {
  for (const hudLang of ["zh", "en"]) {
    const ctx = createGitUiSandbox({ hudLang });
    const maliciousFiles = XSS_PAYLOADS.map((payload, idx) => ({
      path: payload,
      added: idx === 0 ? payload : idx + 1,
      deleted: idx === 1 ? payload : idx,
      insightCount: 1,
    }));
    const maliciousInsights = XSS_PAYLOADS.map((payload, idx) => ({
      id: payload,
      category: idx % 2 === 0 ? "over_defensive" : payload,
      severity: payload,
      titleZh: payload,
      titleEn: payload,
      detailZh: payload,
      detailEn: payload,
      count: 1,
      locations: [{ file: payload, line: payload, snippet: payload }],
    }));
    const maliciousPatch = [
      `diff --git a/${XSS_PAYLOADS[0]} b/${XSS_PAYLOADS[0]}`,
      `--- a/${XSS_PAYLOADS[0]}`,
      `+++ b/${XSS_PAYLOADS[0]}`,
      "@@ -1,1 +1,2 @@",
      `+${XSS_PAYLOADS[1]}`,
      `-${XSS_PAYLOADS[2]}`,
    ].join("\n");

    ctx.renderCommitDetail({
      ok: true,
      isBranchDiff: true,
      baseRef: XSS_PAYLOADS[2],
      message: XSS_PAYLOADS[0],
      files: maliciousFiles,
      insights: maliciousInsights,
      patch: maliciousPatch,
    });
    assertInertHtml(ctx.commitBodyEl.innerHTML);
    assert.ok(ctx.commitBodyEl.innerHTML.includes("&lt;img src=x onerror=alert(1)&gt;"), "escaped payload text must remain visible");
  }
});

test("P1 #1: clearGitDrawerDom and route switches immediately invalidate branchDiff bar, remote graphs block RPC, and stale async responses are discarded", async () => {
  const sampleStats = {
    code: { added: 20, deleted: 4, files: 2 },
    test: { added: 10, deleted: 1, files: 1 },
    total: { added: 30, deleted: 5, files: 3 },
  };
  const rpcCalls = [];
  let routeHint = "/local-thread-1";
  let pendingBranchResolve = null;
  let pendingStatsResolve = null;

  const ctx = createGitUiSandbox({
    hudLang: "zh",
    gitListEl: makeNode(),
    lastLoadedGraphThreadId: "local-thread-1",
    latestStats: { ok: true, threadId: "local-thread-1" },
    lastTopbarSig: "sig-1",
    statsInFlight: false,
    statsRequestSeq: 0,
    pendingFastRefresh: false,
    disposed: false,
    turnSpeedState: {},
    document: { hidden: false },
    getRouteHint: () => routeHint,
    onRouteMaybeChanged: () => false,
    readLiveT3State: () => ({ selectedProvider: "", selectedModel: "" }),
    resetLiveStreamSampler: () => {},
    resolveHudTurnSpeed: () => {},
    renderTopbarStats: () => {},
    isCurrentStatsSnapshot: (reqId, seq, h, cur) => reqId === seq && h === cur,
    renderGitGraphList: () => {},
    refreshGitGraph: () => {},
    callBackend: (...args) => {
      rpcCalls.push(args);
      if (args[0] === "getThreadStats") {
        return new Promise((resolve) => {
          pendingStatsResolve = resolve;
        });
      }
      if (args[2] === "git:branchDiffDetail") {
        return new Promise((resolve) => {
          pendingBranchResolve = resolve;
        });
      }
      return Promise.resolve({ ok: true });
    },
  });

  const extraFns = [
    "hideGitStatPopover",
    "clearCommitPaneDom",
    "clearGitDrawerDom",
    "getFallbackCwd",
    "openBranchDiffDetail",
    "refreshStats",
  ];
  vm.runInContext(
    extraFns.map(extractFnSource).join("\n") + "\n" + extraFns.map((n) => `this.${n} = ${n};`).join("\n"),
    ctx
  );

  // 1) clearGitDrawerDom() immediately hides/clears branchDiff bar, popover, commitPane and latestGraph
  ctx.latestGraph = {
    ok: true,
    branchDiff: { baseRef: "origin/main", kind: "branch", diffStats: sampleStats },
  };
  ctx.renderBranchDiffBar();
  ctx.gitStatPopoverEl.classList.add("visible");
  ctx.commitPane.classList.remove("hidden");
  assert.equal(ctx.branchDiffBarEl.classList.contains("hidden"), false);
  assert.ok(ctx.branchDiffBarEl.innerHTML.length > 0);

  ctx.clearGitDrawerDom();
  assert.equal(ctx.branchDiffBarEl.classList.contains("hidden"), true);
  assert.equal(ctx.branchDiffBarEl.innerHTML, "");
  assert.equal(ctx.latestGraph, null);
  assert.equal(ctx.gitStatPopoverEl.classList.contains("visible"), false);
  assert.equal(ctx.commitPane.classList.contains("hidden"), true);

  await ctx.openBranchDiffDetail();
  assert.equal(rpcCalls.length, 0, "cleared drawer state must not fire branchDiffDetail RPC");

  // 2) Route switch (refreshStats(true)) invalidates old local branchDiff bar BEFORE new stats/graph return
  ctx.latestGraph = {
    ok: true,
    branchDiff: { baseRef: "origin/main", kind: "branch", diffStats: sampleStats },
  };
  ctx.renderBranchDiffBar();
  ctx.gitStatPopoverEl.classList.add("visible");
  ctx.commitPane.classList.remove("hidden");
  assert.equal(ctx.branchDiffBarEl.classList.contains("hidden"), false);

  routeHint = "/_t3_env_/remote-env-1/remote-thread-2";
  const statsPromise = ctx.refreshStats(true);
  // Immediately check before getThreadStats resolves
  assert.equal(ctx.branchDiffBarEl.classList.contains("hidden"), true, "branchDiff bar must hide immediately on route switch");
  assert.equal(ctx.branchDiffBarEl.innerHTML, "", "branchDiff bar content must clear immediately on route switch");
  assert.equal(ctx.latestGraph, null, "latestGraph must be cleared immediately on route switch");
  assert.equal(ctx.gitStatPopoverEl.classList.contains("visible"), false, "stat popover must hide immediately on route switch");
  assert.equal(ctx.commitPane.classList.contains("hidden"), true, "commit pane must close immediately on route switch");

  await ctx.openBranchDiffDetail();
  assert.equal(
    rpcCalls.filter((c) => c[2] === "git:branchDiffDetail").length,
    0,
    "clicking old branchDiff during route switch must not trigger local RPC"
  );
  pendingStatsResolve({ ok: false, nonThreadRoute: "remote" });
  await statsPromise;

  // 3) openBranchDiffDetail blocks remoteOnly / isRemoteGit / missing baseRef immediately without RPC
  for (const badGraph of [
    { ok: true, remoteOnly: true, branchDiff: { baseRef: "origin/main", diffStats: sampleStats } },
    { ok: true, isRemoteGit: true, branchDiff: { baseRef: "origin/main", diffStats: sampleStats } },
    { ok: true, branchDiff: { baseRef: "", diffStats: sampleStats } },
    { ok: false, remoteOnly: true, branchDiff: { baseRef: "origin/main", diffStats: sampleStats } },
  ]) {
    ctx.latestGraph = badGraph;
    ctx.renderBranchDiffBar();
    assert.equal(ctx.branchDiffBarEl.classList.contains("hidden"), true);
    await ctx.openBranchDiffDetail();
  }
  assert.equal(
    rpcCalls.filter((c) => c[2] === "git:branchDiffDetail").length,
    0,
    "remoteOnly / isRemoteGit / empty baseRef must never call git:branchDiffDetail"
  );

  // 4) Explicit fallbackCwd & environmentId passed, and stale async response discarded after route/env switch
  routeHint = "/local-thread-2";
  ctx.lastRemotePayload = { gitCwd: "/repo/local", environmentId: "env-local-1", threadId: "local-thread-2" };
  ctx.latestGraph = {
    ok: true,
    branchDiff: { baseRef: "origin/main", kind: "branch", diffStats: sampleStats },
  };
  const detailPromise = ctx.openBranchDiffDetail();
  const branchCalls = rpcCalls.filter((c) => c[2] === "git:branchDiffDetail");
  assert.equal(branchCalls.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(branchCalls[0][3])), {
    threadHint: "/local-thread-2",
    baseRef: "origin/main",
    fallbackCwd: { cwd: "/repo/local", environmentId: "env-local-1" },
    environmentId: "env-local-1",
  });

  // Switch environment/route while RPC is in flight
  routeHint = "/_t3_env_/remote-env-2/remote-thread-9";
  ctx.lastRemotePayload = { gitCwd: "/srv/remote", environmentId: "remote-env-2", threadId: "remote-thread-9" };
  pendingBranchResolve({
    ok: true,
    message: "STALE_BRANCH_DETAIL",
    files: [{ path: "src/stale.js", added: 1, deleted: 0 }],
    insights: [],
    patch: "",
  });
  await detailPromise;
  assert.equal(ctx.selectedCommitDetail, null, "stale branchDiffDetail response must be discarded");
  assert.ok(!ctx.commitBodyEl.innerHTML.includes("STALE_BRANCH_DETAIL"));
});

test("P1 #2: diffUnavailable or insightsUnavailable preserves Code/Tests/Total summary and never renders clean checkmark", () => {
  const diffStats = {
    code: { added: 30, deleted: 5, files: 2 },
    test: { added: 12, deleted: 2, files: 1 },
    total: { added: 42, deleted: 7, files: 3 },
  };
  const files = [
    { path: "src/core.js", added: 30, deleted: 5 },
    { path: "tests/core.test.js", added: 12, deleted: 2 },
  ];

  for (const [hudLang, expectedNotice] of [
    ["zh", "补丁未加载或已截断，代码体检不可用"],
    ["en", "Patch unavailable or truncated — code health check skipped"],
  ]) {
    const ctx = createGitUiSandbox({ hudLang });
    ctx.renderCommitDetail({
      ok: true,
      diffUnavailable: true,
      insightsUnavailable: true,
      diffStats,
      files,
      insights: [],
      patch: "",
    });
    const html = ctx.commitBodyEl.innerHTML;
    assert.match(html, /t3-commit-summary-card/, "Code/Tests/Total breakdown card must still render");
    assert.match(html, /\+30[\s\S]*-5/);
    assert.match(html, /\+12[\s\S]*-2/);
    assert.match(html, /\+42[\s\S]*-7/);
    assert.match(html, /t3-insight-unavailable/, "must render explicit unavailable style");
    assert.ok(html.includes(expectedNotice), `must show unavailable notice (${hudLang})`);
    assert.doesNotMatch(html, /t3-insights-clean|未检出明显过度防御|No obvious over-defensive/, "must never show clean checkmark when unavailable");

    // Truncated patch case: insightsUnavailable=true even when diffUnavailable=false
    ctx.renderCommitDetail({
      ok: true,
      diffUnavailable: false,
      insightsUnavailable: true,
      diffStats,
      files,
      insights: [],
      patch: "",
    });
    const truncHtml = ctx.commitBodyEl.innerHTML;
    assert.match(truncHtml, /t3-commit-summary-card/);
    assert.match(truncHtml, /t3-insight-unavailable/);
    assert.ok(truncHtml.includes(expectedNotice));
    assert.doesNotMatch(truncHtml, /t3-insights-clean|未检出明显过度防御|No obvious over-defensive/);
  }
});

test("P2 #1: formatColoredPatch hunk state machine handles +++ notes inside hunk without splitting file or miscounting line numbers", () => {
  const ctx = createGitUiSandbox();
  const patch = [
    "diff --git a/src/notes.js b/src/notes.js",
    "--- a/src/notes.js",
    "+++ b/src/notes.js",
    "@@ -1,1 +1,4 @@",
    " const line1 = 1;",
    "+const line2 = 2;",
    "+++ notes",
    "+const line4 = 4;",
  ].join("\n");

  const html = ctx.formatColoredPatch(patch);
  const fileSections = html.match(/class="t3-patch-file"[^>]*>/g) || [];
  assert.equal(fileSections.length, 1, "must keep single file section and not split on +++ notes");
  assert.match(fileSections[0], /data-diff-file="src\/notes\.js"/);
  assert.doesNotMatch(html, /data-diff-file="notes"/);
  assert.match(
    html,
    /<div class="t3-patch-line t3-diff-add" data-patch-line="3">\+\+\+ notes<\/div>/,
    "+++ notes inside hunk must render as added line #3"
  );
  assert.match(
    html,
    /<div class="t3-patch-line t3-diff-add" data-patch-line="4">\+const line4 = 4;<\/div>/,
    "line following +++ notes must have exact data-patch-line=\"4\""
  );

  // Also verify --- inside hunk, \ No newline at end of file (no count decrement), omitted count (=1), and next file header after hunk completes
  const multiPatch = [
    "--- a/src/first.js",
    "+++ b/src/first.js",
    "@@ -1 +1,2 @@",
    "--- old heading",
    "\\ No newline at end of file",
    "+new heading",
    "+++ added heading",
    "--- a/src/second.js",
    "+++ b/src/second.js",
    "@@ -1,0 +1,1 @@",
    "+const second = true;",
  ].join("\n");
  const multiHtml = ctx.formatColoredPatch(multiPatch);
  const multiSections = multiHtml.match(/class="t3-patch-file"[^>]*>/g) || [];
  assert.equal(multiSections.length, 2, "must recognize next file header once hunk remaining counts reach 0");
  assert.match(multiSections[0], /data-diff-file="src\/first\.js"/);
  assert.match(multiSections[1], /data-diff-file="src\/second\.js"/);
  assert.match(multiHtml, /<div class="t3-patch-line t3-diff-del">--- old heading<\/div>/);
  assert.match(multiHtml, /<div class="t3-patch-line t3-diff-add" data-patch-line="2">\+\+\+ added heading<\/div>/);
  assert.match(multiHtml, /<div class="t3-patch-line t3-diff-add" data-patch-line="1">\+const second = true;<\/div>/);
});

test("P2 #2: frontend isTestFilePath matches unified backend 5-rule test classification for test.js, spec.ts, and core.e2e.ts", () => {
  const ctx = createGitUiSandbox();
  for (const p of ["test.js", "src/test.js", "spec.ts", "core.e2e.ts", "src/core.e2e.ts"]) {
    assert.equal(ctx.isTestFilePath(p), true, `${p} must be classified as test`);
  }

  const stats = ctx.resolveDiffStats(null, [
    { path: "test.js", added: 5, deleted: 1 },
    { path: "core.e2e.ts", added: 10, deleted: 2 },
    { path: "src/core.ts", added: 20, deleted: 3 },
  ]);
  assert.deepEqual(JSON.parse(JSON.stringify(stats)), {
    code: { added: 20, deleted: 3, files: 1 },
    test: { added: 15, deleted: 3, files: 2 },
    total: { added: 35, deleted: 6, files: 3 },
  });

  // Also verify renderCommitDetail standalone fallback classifies test.js and core.e2e.ts as test
  const standaloneCtx = {
    hudLang: "zh",
    commitMsgEl: makeNode(),
    commitMetaEl: makeNode(),
    commitBodyEl: makeNode(),
    t: (k) => I18N_ZH[k] || k,
    escapeHtml: (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c])),
    formatColoredPatch: () => "",
  };
  vm.createContext(standaloneCtx);
  vm.runInContext(extractFnSource("renderCommitDetail") + "\nthis.renderCommitDetail = renderCommitDetail;", standaloneCtx);
  standaloneCtx.renderCommitDetail({
    ok: true,
    hash: "1234567890",
    authorName: "Dev",
    message: "test",
    files: [
      { path: "test.js", added: 2, deleted: 0 },
      { path: "core.e2e.ts", added: 3, deleted: 0 },
      { path: "src/app.ts", added: 4, deleted: 0 },
    ],
    insights: [],
    patch: "",
  });
  assert.match(standaloneCtx.commitBodyEl.innerHTML, /data-file-path="test\.js"[\s\S]*?t3-file-cat-badge test/);
  assert.match(standaloneCtx.commitBodyEl.innerHTML, /data-file-path="core\.e2e\.ts"[\s\S]*?t3-file-cat-badge test/);
  assert.match(standaloneCtx.commitBodyEl.innerHTML, /data-file-path="src\/app\.ts"[\s\S]*?t3-file-cat-badge code/);
});

test("compact context popover preserves internal HUD z-index order, emits mode on popover-change, and focuses only on context ratio and cache", () => {
  const popMatch = rendererSource.match(/#t3-hud-popover\s*\{[\s\S]*?z-index:\s*(\d+)\s*;/);
  assert.ok(popMatch, "#t3-hud-popover must define z-index");
  assert.equal(Number(popMatch[1]), 60, "#t3-hud-popover stays below Git drawer and #t3-git-stat-popover inside #t3-hud-root");
  assert.match(rendererSource, /#t3-hud-popover\.is-context-compact\s*\{/);
  assert.match(rendererSource, /if \(mode === "context"\) popover\.classList\.add\("is-context-compact"\);\s*else popover\.classList\.remove\("is-context-compact"\);/);
  assert.match(rendererSource, /if \(popover\.dataset\) popover\.dataset\.mode = mode;/);
  assert.match(rendererSource, /new CustomEvent\("t3-hud-popover-change",\s*\{\s*detail:\s*\{\s*visible:\s*true,\s*mode\s*\}\s*\}\)/);
  assert.match(rendererSource, /new CustomEvent\("t3-hud-popover-change",\s*\{\s*detail:\s*\{\s*visible:\s*false\s*\}\s*\}\)/);

  const fnStart = rendererSource.indexOf("function renderContextRingPopover()");
  const fnEnd = rendererSource.indexOf("function resolveModelAvgSpeed(");
  assert.ok(fnStart > 0 && fnEnd > fnStart);
  const fnBody = rendererSource.slice(fnStart, fnEnd);
  assert.match(fnBody, /popover\.style\.width = "232px"/);
  assert.doesNotMatch(fnBody, /t3-lang-switch/, "compact context popover omits language switch clutter");
  assert.doesNotMatch(fnBody, /agyNote/, "compact context popover omits unknown compaction footer text");
  assert.doesNotMatch(fnBody, /t3-cache-bar-track/, "compact context popover uses single progress bar for context only");
  assert.match(fnBody, /contextCapacity/);
  assert.match(fnBody, /平均缓存命中率/);
});

test("HUD capsule prefers last-turn cache (including prevTurnRate during running) and last-turn speed with provider-switch reset", () => {
  const start = rendererSource.indexOf("  function isValidHudCacheRate(");
  const end = rendererSource.indexOf("  function cacheColor(", start);
  const ctx = vm.createContext({});
  vm.runInContext(`${rendererSource.slice(start, end)}; this.resolve = resolveHudCacheDisplay;`, ctx);
  const resolve = (s) => JSON.parse(JSON.stringify(ctx.resolve(s)));

  assert.deepEqual(
    resolve({ ok: true, isRunning: true, cache: { turnRate: null, prevTurnRate: 0.96, withSubagentsSessionRate: 0.88 } }),
    { kind: "prevTurn", rate: 0.96 }
  );
  assert.deepEqual(
    resolve({ ok: true, isRunning: false, cache: { turnRate: 0.91, prevTurnRate: 0.96, sessionRate: 0.88 } }),
    { kind: "prevTurn", rate: 0.96 }
  );
  assert.deepEqual(
    resolve({ ok: true, isRunning: false, cache: { turnRate: 0.91, prevTurnRate: null, sessionRate: 0.88 } }),
    { kind: "turn", rate: 0.91 }
  );
  const topbar = rendererSource.match(/  function renderTopbarStats\([\s\S]*?\n  \}/)?.[0] || "";
  assert.match(topbar, /stats\.speed\?\.prevDecodeTps[\s\S]*stats\.speed\?\.lastDecodeTps/);
  assert.match(topbar, /sessionSpeed\.kind === "last" \? "" :/);
  assert.match(rendererSource, /cache:\s*"缓存"/);
  assert.match(rendererSource, /prevDecodeTps:\s*null[\s\S]*prevTurnRate:\s*null/);
});
