"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");
const { spawnSync } = require("node:child_process");

const REPO = path.resolve(__dirname, "..");

const {
  FALLBACK_MODEL_RATE_RULES,
  DEFAULT_HUD_FALLBACK_RATE,
  DEFAULT_DREAM_FALLBACK_RATE,
  resolveFallbackModelRate,
} = require(path.join(REPO, "src", "hub-model-rates.cjs"));
const { createHostSettingsManager } = require(path.join(REPO, "src", "hub-host-settings.cjs"));
const { createBundle } = require(path.join(REPO, "src", "hub-update.cjs"));
const memoryVault = require(path.join(REPO, "src", "memory-vault.cjs"));

function extractRendererFallbackRate(sandbox = {}) {
  const source = fs.readFileSync(path.join(REPO, "src", "renderer-ui.js"), "utf8");
  const start = source.indexOf("  function fallbackModelRate(model) {");
  const end = source.indexOf("\n  function buildLocalProjectionFallback", start);
  assert.ok(start >= 0 && end > start, "fallbackModelRate slice found in src/renderer-ui.js");
  return vm.runInNewContext(`(${source.slice(start, end).trim()})`, sandbox);
}

function assertFiniteRate(rate, label) {
  assert.ok(rate && typeof rate === "object", `${label}: rate must be object`);
  for (const key of ["input", "output", "cacheRead", "cacheWrite"]) {
    assert.equal(typeof rate[key], "number", `${label}.${key} must be number`);
    assert.ok(Number.isFinite(rate[key]) && rate[key] >= 0, `${label}.${key} must be finite non-negative, got ${rate[key]}`);
  }
}

function assertRateClose(actual, expectedPer1M, label) {
  assertFiniteRate(actual, label);
  const keys = ["input", "output", "cacheRead", "cacheWrite"];
  for (let i = 0; i < keys.length; i += 1) {
    const exp = expectedPer1M[i] / 1e6;
    assert.ok(
      Math.abs(actual[keys[i]] - exp) < 1e-12,
      `${label}.${keys[i]}: expected ${exp}, got ${actual[keys[i]]}`
    );
  }
}

test("hub-model-rates: resolves mainstream new and legacy models with exact rates", () => {
  assert.ok(Array.isArray(FALLBACK_MODEL_RATE_RULES) && FALLBACK_MODEL_RATE_RULES.length >= 10);
  // Pure JSON-serializable data contract
  const roundTrip = JSON.parse(JSON.stringify(FALLBACK_MODEL_RATE_RULES));
  assert.equal(roundTrip.length, FALLBACK_MODEL_RATE_RULES.length);

  assertRateClose(resolveFallbackModelRate("mlx-vector-only", "local"), [0, 0, 0, 0], "local/mlx-vector-only");
  assertRateClose(resolveFallbackModelRate("local/mlx-vector-only", null), [0, 0, 0, 0], "local prefix");
  assertRateClose(resolveFallbackModelRate("local", null), [0, 0, 0, 0], "exact local");
  assertRateClose(resolveFallbackModelRate("muse-ember-1.0", "muse"), [0.1, 0.5, 0.004, 0.1], "muse-ember");
  assertRateClose(resolveFallbackModelRate("muse-wonder-1.0", "muse"), [5.4, 27, 0.54, 5.4], "muse-wonder");
  assert.notEqual(resolveFallbackModelRate("muse-wonder-1.0", "muse").isWonderFallback, true);
  assertRateClose(resolveFallbackModelRate("opencode-go/deepseek-v4.1-flash[1m]", "claudeAgent"), [0.15, 0.6, 0.015, 0.15], "deepseek-v4.1-flash");
  assertRateClose(resolveFallbackModelRate("deepseek-flash", null), [0.15, 0.6, 0.015, 0.15], "deepseek-flash");
  assertRateClose(resolveFallbackModelRate("gemini-4-neon", "antigravity"), [2.0, 10.0, 0.1, 2.0], "gemini-4-neon");
  assertRateClose(resolveFallbackModelRate("gpt-6.2-sol", "codex"), [2.0, 10.0, 0.1, 2.0], "gpt-6.2-sol");
  assertRateClose(resolveFallbackModelRate("gpt-6.1-sol", "codex"), [2.0, 10.0, 0.1, 2.0], "gpt-6.1-sol");
  assertRateClose(resolveFallbackModelRate("gpt-6", "codex"), [2.0, 10.0, 0.1, 2.0], "gpt-6");
  assertRateClose(resolveFallbackModelRate("gemini-4-carbon", "antigravity"), [2.0, 10.0, 0.1, 2.0], "carbon");
  assertRateClose(resolveFallbackModelRate("argon-pro", "antigravity"), [2.0, 10.0, 0.1, 2.0], "argon");
  // gpt-6.1-terra must precede generic gpt-6 rule
  assertRateClose(resolveFallbackModelRate("gpt-6.1-terra", "codex"), [1.0, 5.0, 0.05, 1.0], "gpt-6.1-terra");
  assertRateClose(resolveFallbackModelRate("hydrogen-1", null), [1.5, 7.5, 0.075, 1.5], "hydrogen");
  assertRateClose(resolveFallbackModelRate("claude-opus-5-5", "antigravity"), [5.0, 25.0, 0.5, 6.25], "opus");
  assertRateClose(resolveFallbackModelRate("claude-sonnet-4-5", "claude"), [3.0, 15.0, 0.3, 3.75], "sonnet");
  assertRateClose(resolveFallbackModelRate("claude-haiku-4-5", "claude"), [0.8, 4.0, 0.08, 1.0], "haiku");
  assertRateClose(resolveFallbackModelRate("magpie/group/code", "pi"), [0.8, 4.0, 0.08, 0.8], "magpie");
  assertRateClose(resolveFallbackModelRate("pi", null), [0.8, 4.0, 0.08, 0.8], "pi");

  // Default fallbacks per mode
  const hudUnknown = resolveFallbackModelRate("totally-unknown-xyz", "unknown", { mode: "hud" });
  assertRateClose(hudUnknown, [5.4, 27, 0.54, 5.4], "hud unknown fallback");
  assert.equal(hudUnknown.isWonderFallback, true);
  assert.equal(DEFAULT_HUD_FALLBACK_RATE.input, 5.4 / 1e6);

  const dreamUnknown = resolveFallbackModelRate("totally-unknown-xyz", "unknown", { mode: "dream" });
  assertRateClose(dreamUnknown, [0.1, 0.5, 0.004, 0.1], "dream unknown fallback");
  assert.equal(dreamUnknown.isWonderFallback, undefined);
  assert.equal(DEFAULT_DREAM_FALLBACK_RATE.input, 0.1 / 1e6);
});

test("hub-model-rates: anti-NaN and false-positive boundary counterexamples", () => {
  // Invalid / non-string model inputs must never throw or yield NaN
  for (const bad of [null, undefined, "", "   ", NaN, Infinity, 12345, {}, []]) {
    assertFiniteRate(resolveFallbackModelRate(bad, bad, { mode: "hud" }), `hud bad=${String(bad)}`);
    assertFiniteRate(resolveFallbackModelRate(bad, bad, { mode: "dream" }), `dream bad=${String(bad)}`);
  }

  // False-positive guard: "pi" must not match "copilot"/"rapid-api", "sol" must not match "console",
  // "local" must not override "opus" in "my-local-opus"
  const copilot = resolveFallbackModelRate("copilot-unknown-1", null, { mode: "hud" });
  assert.equal(copilot.isWonderFallback, true, "copilot must not falsely match pi");
  const consoleModel = resolveFallbackModelRate("console-helper-1", null, { mode: "hud" });
  assert.equal(consoleModel.isWonderFallback, true, "console must not falsely match sol");
  assertRateClose(resolveFallbackModelRate("my-local-opus", null, { mode: "hud" }), [5.0, 25.0, 0.5, 6.25], "my-local-opus");

  // Corrupted rules with NaN/negative/Infinity must sanitize back to finite defaults
  const corruptedRules = [
    { id: "bad", patterns: ["poison-model"], input: NaN, output: -1, cacheRead: Infinity, cacheWrite: undefined },
  ];
  const safeHud = resolveFallbackModelRate("poison-model", null, { mode: "hud", rules: corruptedRules });
  assertRateClose(safeHud, [5.4, 27, 0.54, 5.4], "corrupted hud rule sanitized");
  const safeDream = resolveFallbackModelRate("poison-model", null, { mode: "dream", rules: corruptedRules });
  assertRateClose(safeDream, [0.1, 0.5, 0.004, 0.1], "corrupted dream rule sanitized");
});

test("single-source consistency: backend, memory-vault, and renderer-ui consume identical fallbackModelRateRules", async (t) => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "t3-pr3b-rates-"));
  t.after(() => fs.rmSync(tmpRoot, { recursive: true, force: true }));

  const prevHome = process.env.HOME;
  const prevT3 = process.env.T3CODE_HOME;
  const prevHud = process.env.T3_HUD_DIR;
  const prevTest = process.env.T3_HUB_TEST;
  process.env.HOME = tmpRoot;
  process.env.T3CODE_HOME = path.join(tmpRoot, "userdata");
  process.env.T3_HUD_DIR = path.join(tmpRoot, "hud-plugin");
  process.env.T3_HUB_TEST = "1";
  t.after(() => {
    if (prevHome === undefined) delete process.env.HOME; else process.env.HOME = prevHome;
    if (prevT3 === undefined) delete process.env.T3CODE_HOME; else process.env.T3CODE_HOME = prevT3;
    if (prevHud === undefined) delete process.env.T3_HUD_DIR; else process.env.T3_HUD_DIR = prevHud;
    if (prevTest === undefined) delete process.env.T3_HUB_TEST; else process.env.T3_HUB_TEST = prevTest;
  });

  const backend = require(path.join(REPO, "src", "backend.cjs"));
  const cfg = backend.getConfig();
  assert.equal(cfg.ok, true);
  assert.ok(Array.isArray(cfg.fallbackModelRateRules) && cfg.fallbackModelRateRules.length === FALLBACK_MODEL_RATE_RULES.length);

  const rpcRates = await backend.hubCall("hud:modelRates", {});
  assert.equal(rpcRates.ok, true);
  assert.deepEqual(rpcRates.fallbackModelRateRules, cfg.fallbackModelRateRules);

  // 1. memory-vault dreamAgentRate matches hub-model-rates (mode: "dream")
  assert.equal(typeof memoryVault.dreamAgentRate, "function");
  const dreamPairs = [
    ["local", "mlx-vector-only"],
    ["muse", "muse-ember-1.0"],
    ["codex", "gpt-6.1-terra"],
    ["codex", "gpt-6.2-sol"],
    ["antigravity", "gemini-4-neon"],
    ["antigravity", ""],
    ["claudeAgent", "opencode-go/deepseek-v4.1-flash[1m]"],
    ["claude", "claude-sonnet-5-5"],
    ["claude", ""],
    ["claude", "claude-opus-5-5"],
    ["claude", "claude-haiku-4-5"],
    ["pi", "magpie/group/code"],
    ["pi", ""],
    ["unknown-prov", "unknown-model"],
  ];
  for (const [prov, model] of dreamPairs) {
    const mvRate = memoryVault.dreamAgentRate(prov, model);
    const ssoRate = resolveFallbackModelRate(model, prov, { mode: "dream" });
    assert.equal(mvRate.input, ssoRate.input, `memory-vault input mismatch for ${prov}/${model}`);
    assert.equal(mvRate.output, ssoRate.output, `memory-vault output mismatch for ${prov}/${model}`);
  }

  // 2. renderer-ui fallbackModelRate consumes backend-pushed rules identically
  const rendererWithRules = extractRendererFallbackRate({
    window: { __t3HudFallbackModelRateRules: cfg.fallbackModelRateRules },
  });
  const hudModels = [
    "mlx-vector-only",
    "muse-ember-1.0",
    "muse-wonder-1.0",
    "opencode-go/deepseek-v4.1-flash[1m]",
    "gemini-4-neon",
    "gpt-6.2-sol",
    "gpt-6.1-terra",
    "hydrogen-2",
    "claude-opus-5-5",
    "claude-sonnet-4-5",
    "claude-haiku-4-5",
    "magpie/group/code",
    "totally-unknown-model",
  ];
  for (const model of hudModels) {
    const rRate = rendererWithRules(model);
    const ssoRate = resolveFallbackModelRate(model, null, { mode: "hud" });
    assertFiniteRate(rRate, `renderer(${model})`);
    assert.equal(rRate.input, ssoRate.input, `renderer input mismatch for ${model}`);
    assert.equal(rRate.output, ssoRate.output, `renderer output mismatch for ${model}`);
    assert.equal(rRate.cacheRead, ssoRate.cacheRead, `renderer cacheRead mismatch for ${model}`);
    assert.equal(rRate.cacheWrite, ssoRate.cacheWrite, `renderer cacheWrite mismatch for ${model}`);
  }

  // 3. renderer-ui offline / remote / corrupted rules safety
  const rendererOffline = extractRendererFallbackRate({});
  for (const m of ["gemini-4-neon", "unknown-remote-model", "", null, undefined, NaN, {}]) {
    assertFiniteRate(rendererOffline(m), `offline renderer(${String(m)})`);
  }
  assert.equal(rendererOffline("muse-ember-1.0").input, 0.1 / 1e6);
  assert.equal(rendererOffline("unknown-remote-model").input, 5.4 / 1e6);

  const rendererCorruptedRules = extractRendererFallbackRate({
    window: {
      __t3HudFallbackModelRateRules: [
        { id: "broken", patterns: ["gemini-4-neon"], input: NaN, output: -5, cacheRead: Infinity, cacheWrite: 0 },
      ],
    },
  });
  assertRateClose(rendererCorruptedRules("gemini-4-neon"), [5.4, 27, 0.54, 5.4], "renderer corrupted rule sanitized");
});

test("hub-host-settings: preserves opts.*AgentsPath overrides and detects AGY duplicate rule loading read-only", (t) => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "t3-pr3b-host-settings-"));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));

  // 0. opts.*AgentsPath overrides stay intact
  const overrideHome = path.join(base, "override-home");
  const customCodex = path.join(base, "custom-codex-AGENTS.md");
  const customMuse = path.join(base, "custom-muse-AGENTS.md");
  const customPi = path.join(base, "custom-pi-AGENTS.md");
  const customAgy = path.join(base, "custom-agy-AGENTS.md");
  fs.mkdirSync(overrideHome, { recursive: true });
  fs.writeFileSync(customCodex, "# custom codex\n");
  fs.writeFileSync(customMuse, "# custom muse\n");
  fs.writeFileSync(customPi, "# custom pi\n");
  fs.writeFileSync(customAgy, "# custom agy\n");
  const overrideMgr = createHostSettingsManager({
    homeDir: overrideHome,
    codexAgentsPath: customCodex,
    museAgentsPath: customMuse,
    piAgentsPath: customPi,
    agyAgentsPath: customAgy,
  });
  const overrideSnap = overrideMgr.getSettingsSnapshot();
  assert.equal(overrideSnap.globalRules.codex.path, customCodex);
  assert.equal(overrideSnap.globalRules.muse.path, customMuse);
  assert.equal(overrideSnap.globalRules.pi.path, customPi);
  assert.equal(overrideSnap.globalRules.antigravity.path, customAgy);

  // 1. Symlink case: ~/.gemini/GEMINI.md -> AGY config/rules/AGENTS.md
  const homeSym = path.join(base, "home-symlink");
  const agyRuleSym = path.join(homeSym, ".t3", "userdata", "providers", "antigravity", "inst-a", "config", "rules", "AGENTS.md");
  const geminiSym = path.join(homeSym, ".gemini", "GEMINI.md");
  fs.mkdirSync(path.dirname(agyRuleSym), { recursive: true });
  fs.mkdirSync(path.dirname(geminiSym), { recursive: true });
  fs.writeFileSync(agyRuleSym, "# AGY rules\n");
  fs.symlinkSync(agyRuleSym, geminiSym);

  const beforeSymStat = fs.lstatSync(agyRuleSym);
  const symSnap = createHostSettingsManager({ homeDir: homeSym }).getAntigravitySnapshot();
  const afterSymStat = fs.lstatSync(agyRuleSym);

  assert.equal(symSnap.duplicateRuleWarning.duplicated, true);
  assert.equal(symSnap.duplicateRuleWarning.reason, "symlink-same-target");
  assert.equal(symSnap.duplicateRuleWarning.matchedRulePath, path.resolve(agyRuleSym));
  assert.equal(fs.lstatSync(geminiSym).isSymbolicLink(), true, "must remain read-only and never unlink symlink");
  assert.equal(afterSymStat.mtimeMs, beforeSymStat.mtimeMs, "must not mutate AGY rule file");

  // 2. Duplicate managed block case: regular ~/.gemini/GEMINI.md & AGY AGENTS.md both contain managed block
  const homeDup = path.join(base, "home-dup-block");
  const agyRuleDup = path.join(homeDup, ".t3", "userdata", "providers", "antigravity", "inst-b", "config", "rules", "AGENTS.md");
  const geminiDup = path.join(homeDup, ".gemini", "GEMINI.md");
  fs.mkdirSync(path.dirname(agyRuleDup), { recursive: true });
  fs.mkdirSync(path.dirname(geminiDup), { recursive: true });
  const managedDoc = "# Rules\n<!-- T3_HUB_ORCHESTRATOR_START -->\ndirective\n<!-- T3_HUB_ORCHESTRATOR_END -->\n";
  fs.writeFileSync(agyRuleDup, managedDoc);
  fs.writeFileSync(geminiDup, managedDoc);

  const dupSnap = createHostSettingsManager({ homeDir: homeDup }).getAntigravitySnapshot();
  assert.equal(dupSnap.duplicateRuleWarning.duplicated, true);
  assert.equal(dupSnap.duplicateRuleWarning.reason, "duplicate-managed-block");
  assert.equal(dupSnap.duplicateRuleWarning.matchedRulePath, path.resolve(agyRuleDup));
  assert.equal(fs.readFileSync(geminiDup, "utf8"), managedDoc, "must remain strictly read-only");
  assert.equal(fs.readFileSync(agyRuleDup, "utf8"), managedDoc, "must remain strictly read-only");

  // 3. Normal environment: no duplicate warning, zero writes
  const homeClean = path.join(base, "home-clean");
  const agyRuleClean = path.join(homeClean, ".t3", "userdata", "providers", "antigravity", "inst-c", "config", "rules", "AGENTS.md");
  const geminiClean = path.join(homeClean, ".gemini", "GEMINI.md");
  fs.mkdirSync(path.dirname(agyRuleClean), { recursive: true });
  fs.mkdirSync(path.dirname(geminiClean), { recursive: true });
  fs.writeFileSync(agyRuleClean, managedDoc);
  fs.writeFileSync(geminiClean, "# Personal Gemini note without hub managed block\n");

  const cleanSnap = createHostSettingsManager({ homeDir: homeClean }).getAntigravitySnapshot();
  assert.equal(cleanSnap.duplicateRuleWarning.duplicated, false);
  assert.equal(cleanSnap.duplicateRuleWarning.reason, null);
  assert.equal(cleanSnap.duplicateRuleWarning.matchedRulePath, null);
  assert.equal(fs.readFileSync(geminiClean, "utf8"), "# Personal Gemini note without hub managed block\n");

  // 4. Counterexample: ~/.gemini is a symlinked directory -> must fail safe with duplicated === false
  const homeUnsafeDir = path.join(base, "home-unsafe-dir");
  const outsideDir = path.join(base, "outside-dir");
  const agyRuleUnsafe = path.join(homeUnsafeDir, ".t3", "userdata", "providers", "antigravity", "inst-d", "config", "rules", "AGENTS.md");
  fs.mkdirSync(path.dirname(agyRuleUnsafe), { recursive: true });
  fs.mkdirSync(outsideDir, { recursive: true });
  fs.writeFileSync(agyRuleUnsafe, managedDoc);
  fs.writeFileSync(path.join(outsideDir, "GEMINI.md"), managedDoc);
  fs.symlinkSync(outsideDir, path.join(homeUnsafeDir, ".gemini"));

  const unsafeSnap = createHostSettingsManager({ homeDir: homeUnsafeDir }).getAntigravitySnapshot();
  assert.equal(unsafeSnap.duplicateRuleWarning.duplicated, false);
});

test("hub-update: createBundle(repoRoot, { includeOptional: true }) includes hub-model-rates.cjs and hub-host-rules.cjs while transition stays 4 files", () => {
  const full = createBundle(REPO, { includeOptional: true });
  assert.ok(Object.hasOwn(full.files, "hub-model-rates.cjs"), "full bundle must include hub-model-rates.cjs");
  assert.ok(Object.hasOwn(full.files, "hub-host-rules.cjs"), "full bundle must include hub-host-rules.cjs");
  assert.equal(full.files["hub-model-rates.cjs"], fs.readFileSync(path.join(REPO, "src", "hub-model-rates.cjs"), "utf8"));
  assert.equal(full.files["hub-host-rules.cjs"], fs.readFileSync(path.join(REPO, "src", "hub-host-rules.cjs"), "utf8"));

  const transition = createBundle(REPO, { includeOptional: false });
  assert.equal(Object.keys(transition.files).length, 4, "transition bundle must stay 4-file compatible");
  assert.equal(Object.hasOwn(transition.files, "hub-model-rates.cjs"), false);
  assert.equal(Object.hasOwn(transition.files, "hub-host-rules.cjs"), false);
});

test("isolated partial hot-update without hub-model-rates.cjs keeps exact known model rates (gpt-6.1-terra = $1/$5, never jumps to $5.4/$27)", (t) => {
  const isoRoot = fs.mkdtempSync(path.join(os.tmpdir(), "t3-pr3b-iso-"));
  t.after(() => fs.rmSync(isoRoot, { recursive: true, force: true }));

  const isoSrc = path.join(isoRoot, "plugin");
  const isoHome = path.join(isoRoot, "home");
  fs.mkdirSync(isoSrc, { recursive: true });
  fs.mkdirSync(isoHome, { recursive: true });

  // Copy all src/*.cjs EXCEPT hub-model-rates.cjs (simulating a partial/transition hot-update install)
  const srcDir = path.join(REPO, "src");
  for (const name of fs.readdirSync(srcDir)) {
    if (name === "hub-model-rates.cjs") continue;
    if (name.endsWith(".cjs") || name === "renderer-ui.js") {
      fs.copyFileSync(path.join(srcDir, name), path.join(isoSrc, name));
    }
  }
  assert.equal(fs.existsSync(path.join(isoSrc, "hub-model-rates.cjs")), false);

  const probeScript = [
    `const backend = require(${JSON.stringify(path.join(isoSrc, "backend.cjs"))});`,
    `const cfg = backend.getConfig();`,
    `const models = [`,
    `  ["gpt-6.1-terra", "codex"],`,
    `  ["gemini-4-neon", "antigravity"],`,
    `  ["gpt-6.2-sol", "codex"],`,
    `  ["opencode-go/deepseek-v4.1-flash[1m]", "claudeAgent"],`,
    `  ["hydrogen-1", null],`,
    `  ["claude-opus-5-5", "antigravity"],`,
    `  ["claude-sonnet-4-5", "claude"],`,
    `  ["claude-haiku-4-5", "claude"],`,
    `  ["muse-ember-1.0", "muse"],`,
    `  ["muse-wonder-1.0", "muse"],`,
    `  ["mlx-vector-only", "local"],`,
    `  ["totally-unknown-iso-model", "unknown"],`,
    `];`,
    `const resolved = Object.fromEntries(models.map(([m, p]) => [m, backend.resolveModelRate(m, p, 0)]));`,
    `process.stdout.write(JSON.stringify({ rulesLen: cfg.fallbackModelRateRules.length, resolved }));`,
  ].join("\n");

  const run = spawnSync(process.execPath, ["-e", probeScript], {
    encoding: "utf8",
    timeout: 10_000,
    env: {
      ...process.env,
      HOME: isoHome,
      T3CODE_HOME: path.join(isoHome, ".t3", "userdata"),
      T3_HUD_DIR: isoSrc,
      T3_HUB_TEST: "1",
      NODE_ENV: "test",
    },
  });
  assert.equal(run.status, 0, run.stderr || String(run.error || ""));
  const out = JSON.parse(run.stdout);
  assert.equal(out.rulesLen, 0, "missing hub-model-rates.cjs degrades fallbackModelRateRules cleanly to []");

  // Backend fallback assertions when hub-model-rates.cjs is absent
  assertRateClose(out.resolved["gpt-6.1-terra"], [1.0, 5.0, 0.05, 1.0], "iso backend gpt-6.1-terra");
  assert.notEqual(out.resolved["gpt-6.1-terra"].isWonderFallback, true);
  assertRateClose(out.resolved["gemini-4-neon"], [2.0, 10.0, 0.1, 2.0], "iso backend gemini-4-neon");
  assertRateClose(out.resolved["gpt-6.2-sol"], [2.0, 10.0, 0.1, 2.0], "iso backend gpt-6.2-sol");
  assertRateClose(out.resolved["opencode-go/deepseek-v4.1-flash[1m]"], [0.15, 0.6, 0.015, 0.15], "iso backend deepseek-v4.1-flash");
  assertRateClose(out.resolved["hydrogen-1"], [1.5, 7.5, 0.075, 1.5], "iso backend hydrogen");
  assertRateClose(out.resolved["claude-opus-5-5"], [5.0, 25.0, 0.5, 6.25], "iso backend opus");
  assertRateClose(out.resolved["claude-sonnet-4-5"], [3.0, 15.0, 0.3, 3.75], "iso backend sonnet");
  assertRateClose(out.resolved["claude-haiku-4-5"], [0.8, 4.0, 0.08, 1.0], "iso backend haiku");
  assertRateClose(out.resolved["muse-ember-1.0"], [0.1, 0.5, 0.004, 0.1], "iso backend muse-ember");
  assertRateClose(out.resolved["muse-wonder-1.0"], [5.4, 27.0, 0.54, 5.4], "iso backend muse-wonder");
  assertRateClose(out.resolved["mlx-vector-only"], [0, 0, 0, 0], "iso backend local");
  assertRateClose(out.resolved["totally-unknown-iso-model"], [5.4, 27.0, 0.54, 5.4], "iso backend unknown");
  assert.equal(out.resolved["totally-unknown-iso-model"].isWonderFallback, true);

  // Renderer fallback assertions from isolated copy when fallbackModelRateRules is empty/absent
  const isoRendererSource = fs.readFileSync(path.join(isoSrc, "renderer-ui.js"), "utf8");
  const rStart = isoRendererSource.indexOf("  function fallbackModelRate(model) {");
  const rEnd = isoRendererSource.indexOf("\n  function buildLocalProjectionFallback", rStart);
  for (const sandbox of [{}, { window: { __t3HudFallbackModelRateRules: [] } }]) {
    const isoFallback = vm.runInNewContext(`(${isoRendererSource.slice(rStart, rEnd).trim()})`, sandbox);
    assertRateClose(isoFallback("gpt-6.1-terra"), [1.0, 5.0, 0.05, 1.0], "iso renderer gpt-6.1-terra");
    assertRateClose(isoFallback("gemini-4-neon"), [2.0, 10.0, 0.1, 2.0], "iso renderer gemini-4-neon");
    assertRateClose(isoFallback("gpt-6.2-sol"), [2.0, 10.0, 0.1, 2.0], "iso renderer gpt-6.2-sol");
    assertRateClose(isoFallback("opencode-go/deepseek-v4.1-flash[1m]"), [0.15, 0.6, 0.015, 0.15], "iso renderer deepseek-v4.1-flash");
    assertRateClose(isoFallback("hydrogen-1"), [1.5, 7.5, 0.075, 1.5], "iso renderer hydrogen");
    assertRateClose(isoFallback("claude-opus-5-5"), [5.0, 25.0, 0.5, 6.25], "iso renderer opus");
    assertRateClose(isoFallback("claude-sonnet-4-5"), [3.0, 15.0, 0.3, 3.75], "iso renderer sonnet");
    assertRateClose(isoFallback("claude-haiku-4-5"), [0.8, 4.0, 0.08, 1.0], "iso renderer haiku");
    assertRateClose(isoFallback("muse-ember-1.0"), [0.1, 0.5, 0.004, 0.1], "iso renderer muse-ember");
    assertRateClose(isoFallback("muse-wonder-1.0"), [5.4, 27.0, 0.54, 5.4], "iso renderer muse-wonder");
    assertRateClose(isoFallback("totally-unknown-iso-model"), [5.4, 27.0, 0.54, 5.4], "iso renderer unknown");
  }
});
