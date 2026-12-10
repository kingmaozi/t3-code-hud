const assert = require("node:assert/strict");
const { execFileSync, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const REPO_ROOT = path.resolve(__dirname, "..");
const HUD_UI_DIR = path.join(REPO_ROOT, "hud-ui");
const BUILD_MJS = path.join(HUD_UI_DIR, "build.mjs");
const RUST_BIN = path.join(REPO_ROOT, "rust", "target", "release", "t3-hub");
const GENERATED_TS = path.join(HUD_UI_DIR, "src", "generated", "protocol.ts");
const GENERATED_SCHEMA = path.join(HUD_UI_DIR, "src", "generated", "protocol.schema.json");
const TSC_BIN = path.join(HUD_UI_DIR, "node_modules", ".bin", "tsc");
const OXLINT_BIN = path.join(HUD_UI_DIR, "node_modules", ".bin", "oxlint");

function collectTsFiles(dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectTsFiles(full));
    } else if (entry.isFile() && entry.name.endsWith(".ts")) {
      out.push(full);
    }
  }
  return out.sort();
}

function countLines(filePath) {
  const text = fs.readFileSync(filePath, "utf8");
  return text.split("\n").length;
}

test("Rust t3-hub protocol export-ts --check passes with zero drift", () => {
  assert.ok(fs.existsSync(RUST_BIN), `Missing compiled Rust binary: ${RUST_BIN}`);
  const res = spawnSync(RUST_BIN, ["protocol", "export-ts", "--check", GENERATED_TS], {
    cwd: REPO_ROOT,
    encoding: "utf8",
  });
  assert.equal(
    res.status,
    0,
    `protocol export-ts --check failed (exit ${res.status}):\n${res.stdout}\n${res.stderr}`,
  );
});

test("Rust t3-hub protocol export-schema --check passes with zero drift", () => {
  assert.ok(fs.existsSync(RUST_BIN), `Missing compiled Rust binary: ${RUST_BIN}`);
  const res = spawnSync(RUST_BIN, ["protocol", "export-schema", "--check", GENERATED_SCHEMA], {
    cwd: REPO_ROOT,
    encoding: "utf8",
  });
  assert.equal(
    res.status,
    0,
    `protocol export-schema --check failed (exit ${res.status}):\n${res.stdout}\n${res.stderr}`,
  );
});

test("all hand-written hud-ui/src/{drawer,renderer}/**/*.ts modules are strictly <= 800 lines", () => {
  const drawerDir = path.join(HUD_UI_DIR, "src", "drawer");
  const rendererDir = path.join(HUD_UI_DIR, "src", "renderer");
  const files = [...collectTsFiles(drawerDir), ...collectTsFiles(rendererDir)];
  assert.ok(files.length >= 10, `Expected modularized drawer+renderer TS files, found ${files.length}`);

  const offenders = [];
  for (const file of files) {
    const lines = countLines(file);
    if (lines > 800) {
      offenders.push(`${path.relative(REPO_ROOT, file)}: ${lines} lines`);
    }
  }
  assert.deepEqual(offenders, [], `Found TS files exceeding 800 lines:\n${offenders.join("\n")}`);
});

test("built bundles pass node --check, size constraints, and contain zero eval/new Function", () => {
  const rendererBundle = path.join(REPO_ROOT, "src", "renderer-ui.js");
  const drawerBundle = path.join(REPO_ROOT, "src", "hub-drawer-ui.js");

  for (const bundlePath of [rendererBundle, drawerBundle]) {
    assert.ok(fs.existsSync(bundlePath), `Missing built bundle: ${bundlePath}`);
    const check = spawnSync(process.execPath, ["--check", bundlePath], { encoding: "utf8" });
    assert.equal(check.status, 0, `node --check failed for ${bundlePath}:\n${check.stderr}`);
    const code = fs.readFileSync(bundlePath, "utf8");
    assert.doesNotMatch(code, /\beval\s*\(/, `${path.basename(bundlePath)} must not use eval()`);
    assert.doesNotMatch(code, /\bnew\s+Function\s*\(/, `${path.basename(bundlePath)} must not use new Function()`);
  }

  const drawerLines = countLines(drawerBundle);
  assert.ok(drawerLines <= 1500, `src/hub-drawer-ui.js must be <= 1500 lines, got ${drawerLines}`);
});

test("hud-ui tsc --noEmit and oxlint src pass with 0 errors and 0 warnings", () => {
  const tsc = spawnSync(TSC_BIN, ["--noEmit"], { cwd: HUD_UI_DIR, encoding: "utf8" });
  assert.equal(tsc.status, 0, `tsc --noEmit failed:\n${tsc.stdout}\n${tsc.stderr}`);

  const lint = spawnSync(OXLINT_BIN, ["src"], { cwd: HUD_UI_DIR, encoding: "utf8" });
  assert.equal(lint.status, 0, `oxlint src failed:\n${lint.stdout}\n${lint.stderr}`);
  const lintOutput = `${lint.stdout}\n${lint.stderr}`;
  assert.match(lintOutput, /Found 0 warnings and 0 errors\./, `Unexpected oxlint output:\n${lintOutput}`);
});

test("mutating Rust-exported protocol fields breaks tsc --noEmit across drawer and renderer", () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-phase3-protocol-drift-"));
  try {
    fs.copyFileSync(path.join(HUD_UI_DIR, "tsconfig.json"), path.join(tmpDir, "tsconfig.json"));
    fs.cpSync(path.join(HUD_UI_DIR, "src"), path.join(tmpDir, "src"), { recursive: true });
    fs.symlinkSync(path.join(HUD_UI_DIR, "node_modules"), path.join(tmpDir, "node_modules"), "dir");

    const tmpProtocol = path.join(tmpDir, "src", "generated", "protocol.ts");
    const original = fs.readFileSync(tmpProtocol, "utf8");

    assert.ok(original.includes("sessionUsd: number;"), "Expected sessionUsd in generated protocol.ts");
    assert.ok(original.includes("currentBranch?: string;"), "Expected currentBranch in generated protocol.ts");
    assert.ok(original.includes("installed: HudPluginInfo[];"), "Expected installed in generated protocol.ts");

    const mutated = original
      .replace("sessionUsd: number;", "sessionUsdRenamed: number;")
      .replace("currentBranch?: string;", "currentBranchRenamed?: string;")
      .replace("installed: HudPluginInfo[];", "installedRenamed: HudPluginInfo[];");
    fs.writeFileSync(tmpProtocol, mutated, "utf8");

    const res = spawnSync(TSC_BIN, ["-p", path.join(tmpDir, "tsconfig.json"), "--noEmit"], {
      cwd: tmpDir,
      encoding: "utf8",
    });
    assert.notEqual(res.status, 0, "Expected tsc --noEmit to fail after renaming Rust protocol fields");

    const diag = `${res.stdout}\n${res.stderr}`;
    assert.match(diag, /src\/renderer\/.*TS2339/, `Expected renderer TS2339 error in diagnostics:\n${diag}`);
    assert.match(diag, /src\/drawer\/.*TS2339/, `Expected drawer TS2339 error in diagnostics:\n${diag}`);
    assert.match(diag, /sessionUsd|currentBranch/, `Expected mutated renderer field in diagnostics:\n${diag}`);
    assert.match(diag, /installed/, `Expected mutated drawer field in diagnostics:\n${diag}`);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("hud-ui/package.json check script chains typecheck, lint, and build", () => {
  const pkg = JSON.parse(fs.readFileSync(path.join(HUD_UI_DIR, "package.json"), "utf8"));
  assert.equal(typeof pkg.scripts?.check, "string");
  assert.match(pkg.scripts.check, /typecheck/);
  assert.match(pkg.scripts.check, /lint/);
  assert.match(pkg.scripts.check, /build/);
  // Also confirm generated protocol.ts is imported by both drawer and renderer
  const drawerImports = execFileSync("grep", ["-rn", "generated/protocol", path.join(HUD_UI_DIR, "src", "drawer")], {
    encoding: "utf8",
  });
  const rendererImports = execFileSync(
    "grep",
    ["-rn", "generated/protocol", path.join(HUD_UI_DIR, "src", "renderer")],
    { encoding: "utf8" },
  );
  assert.ok(drawerImports.trim().length > 0, "Expected drawer modules to import generated/protocol");
  assert.ok(rendererImports.trim().length > 0, "Expected renderer modules to import generated/protocol");
});

function extractRendererBootBlock(rendererSource) {
  const marker = "// Boot: load language config, resolve language, then start polling";
  const start = rendererSource.indexOf(marker);
  assert.ok(start >= 0, "Expected boot marker in src/renderer-ui.js");
  const end = rendererSource.lastIndexOf("})();");
  assert.ok(end > start, "Expected outer IIFE closing in src/renderer-ui.js");
  return rendererSource.slice(start, end);
}

test("P1-1: delayed hub:getDrawerScript never destroys mounted drawer or clears registered plugins, warns on CSP block, and host marks __t3HubDrawerEmbedded before renderer-ui", async () => {
  const rendererSource = fs.readFileSync(path.join(REPO_ROOT, "src", "renderer-ui.js"), "utf8");
  const bootBlock = extractRendererBootBlock(rendererSource);

  // 1. Delayed hub:getDrawerScript resolves after host has already mounted drawer + registered ["test-plugin"]
  const runDelayedRace = async ({ setEmbeddedFlag }) => {
    const rpcDeferred = Promise.withResolvers();
    const appendedScripts = [];
    const warnings = [];
    let destroyCalls = 0;
    let remountCalls = 0;
    const mountedPlugins = new Map();

    const pluginHost = {
      register(id, factory) {
        const inst = factory ? factory({}) : {};
        mountedPlugins.set(id, inst || {});
        return inst || {};
      },
      listMounted: () => Array.from(mountedPlugins.keys()),
      unmount: (id) => mountedPlugins.delete(id),
    };

    const existingDrawer = {
      options: {},
      pluginHost,
      snapshot: () => ({ width: 420, open: false, tab: "memory", drafts: {} }),
      destroy() {
        destroyCalls += 1;
        mountedPlugins.clear();
        delete sandbox.window.__t3SidecarHub;
      },
    };

    const head = {
      appendChild(el) {
        appendedScripts.push(el);
        // Simulate CSP blocking inline <script> execution: do NOT evaluate el.textContent
        return el;
      },
    };

    const sandbox = {
      disposed: false,
      hudLang: "zh",
      pollTimer: null,
      window: {
        __t3HubRpc: (action) => {
          assert.equal(action, "hub:getDrawerScript");
          return rpcDeferred.promise;
        },
        __t3MountSidecarHub: () => {
          remountCalls += 1;
          existingDrawer.destroy();
          return existingDrawer;
        },
      },
      document: {
        head,
        documentElement: head,
        body: head,
        createElement(tag) {
          return {
            tagName: String(tag).toUpperCase(),
            textContent: "",
            removed: false,
            remove() {
              this.removed = true;
            },
          };
        },
      },
      console: {
        warn: (...args) => warnings.push(args.map(String).join(" ")),
      },
      syncConfigLang: async () => {},
      resolveLang: () => "zh",
      applyLangToDom: () => {},
      ensureRouterSubscription: () => {},
      refreshStats: async () => {},
      pollLoop: async () => {},
      setTimeout: () => 1,
    };

    // Boot fires hub:getDrawerScript while drawer is not mounted yet
    vm.runInNewContext(bootBlock, sandbox, { filename: "renderer-boot.js" });

    // Host mounts drawer and registers plugin BEFORE the delayed RPC resolves
    if (setEmbeddedFlag) sandbox.window.__t3HubDrawerEmbedded = true;
    sandbox.window.__t3SidecarHub = existingDrawer;
    sandbox.window.__t3HubPluginHost = pluginHost;
    pluginHost.register("test-plugin", () => ({ ok: true }));
    assert.deepEqual(pluginHost.listMounted(), ["test-plugin"]);

    // Delayed RPC returns inline drawer script (which CSP would also block)
    rpcDeferred.resolve({ ok: true, code: "window.__inlineScriptExecuted = true;" });
    await new Promise((resolve) => setImmediate(resolve));
    await new Promise((resolve) => setImmediate(resolve));

    assert.equal(appendedScripts.length, 0, "delayed response must not inject <script> when drawer is already mounted");
    assert.equal(destroyCalls, 0, "existing drawer must not be destroyed by delayed hub:getDrawerScript");
    assert.equal(remountCalls, 0, "window.__t3MountSidecarHub must not be invoked again");
    assert.equal(sandbox.window.__t3SidecarHub, existingDrawer);
    assert.deepEqual(pluginHost.listMounted(), ["test-plugin"], "registered plugins must remain intact");
    assert.deepEqual(warnings, [], "already-mounted guard should return silently without false CSP warning");
  };

  await runDelayedRace({ setEmbeddedFlag: true });
  await runDelayedRace({ setEmbeddedFlag: false });

  // 2. When drawer is NOT mounted yet and CSP blocks inline <script>, warn explicitly and do not invoke stale mount
  {
    const rpcDeferred = Promise.withResolvers();
    const appendedScripts = [];
    const warnings = [];
    let staleMountCalls = 0;

    const head = {
      appendChild(el) {
        appendedScripts.push(el);
        // Simulate CSP silently blocking inline script execution
        return el;
      },
    };

    const sandbox = {
      disposed: false,
      hudLang: "zh",
      pollTimer: null,
      window: {
        __t3HubRpc: () => rpcDeferred.promise,
        __t3MountSidecarHub: () => {
          staleMountCalls += 1;
        },
      },
      document: {
        head,
        documentElement: head,
        body: head,
        createElement(tag) {
          return {
            tagName: String(tag).toUpperCase(),
            textContent: "",
            removed: false,
            remove() {
              this.removed = true;
            },
          };
        },
      },
      console: {
        warn: (...args) => warnings.push(args.map(String).join(" ")),
      },
      syncConfigLang: async () => {},
      resolveLang: () => "zh",
      applyLangToDom: () => {},
      ensureRouterSubscription: () => {},
      refreshStats: async () => {},
      pollLoop: async () => {},
      setTimeout: () => 1,
    };

    vm.runInNewContext(bootBlock, sandbox, { filename: "renderer-boot-csp.js" });
    rpcDeferred.resolve({ ok: true, code: "window.__t3MountSidecarHub = () => ({});" });
    await new Promise((resolve) => setImmediate(resolve));
    await new Promise((resolve) => setImmediate(resolve));

    assert.equal(appendedScripts.length, 1, "unmounted fallback attempts inline <script> injection");
    assert.equal(appendedScripts[0].removed, true, "injected <script> node is cleaned up");
    assert.equal(staleMountCalls, 0, "CSP-blocked script must not silently invoke stale mount function");
    assert.ok(
      warnings.some((msg) => /CSP|did not execute/i.test(msg)),
      `Expected explicit CSP warning, got: ${JSON.stringify(warnings)}`,
    );
  }

  // 3. Both host injectors pre-set window.__t3HubDrawerEmbedded = true in bootstrapCfg BEFORE renderer-ui.js executes
  for (const relPath of ["src/hud-cdp-host.cjs", "src/main-hook.cjs"]) {
    const hostSrc = fs.readFileSync(path.join(REPO_ROOT, relPath), "utf8");
    const preFlagRe = /bootstrapCfg \+= "window\.__t3HubDrawerEmbedded = true;\\n";/g;
    const matches = hostSrc.match(preFlagRe) || [];
    assert.ok(
      matches.length >= 2,
      `${relPath} must pre-set window.__t3HubDrawerEmbedded = true in bootstrapCfg on both embedded and appended drawer paths`,
    );
    const flagIdx = hostSrc.indexOf('bootstrapCfg += "window.__t3HubDrawerEmbedded = true;\\n";');
    const evalIdx = hostSrc.indexOf("bootstrapCfg + uiCode");
    assert.ok(flagIdx >= 0 && evalIdx > flagIdx, `${relPath} must set __t3HubDrawerEmbedded before evaluating bootstrapCfg + uiCode`);
  }
});

test("P1-3: build.mjs uses esbuild native whitespace compression and preserves nested template literals with blank lines and // src/keep", () => {
  const buildSrc = fs.readFileSync(BUILD_MJS, "utf8");
  assert.doesNotMatch(buildSrc, /\b(?:scanLineState|packBundleLines)\b/, "hand-written line packer must be removed");
  assert.match(buildSrc, /minifyWhitespace:\s*packDrawer/, "drawer build must use esbuild native minifyWhitespace");

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-phase3-p13-"));
  try {
    const entryTs = path.join(tmpDir, "nested-template.ts");
    const outJs = path.join(tmpDir, "nested-template.bundle.js");
    const tsSource = [
      'const innerVal: string = "inner";',
      "const resultA: string = `outer ${`inner`}",
      "",
      "// src/keep",
      "end`;",
      "const resultB: string = `outer ${`${innerVal}`}",
      "",
      "// src/keep",
      "end`;",
      "(globalThis as Record<string, unknown>).__p13ResultA = resultA;",
      "(globalThis as Record<string, unknown>).__p13ResultB = resultB;",
      "",
    ].join("\n");
    fs.writeFileSync(entryTs, tsSource, "utf8");

    const buildRes = spawnSync(process.execPath, [BUILD_MJS, "--entry", entryTs, "--out", outJs, "--drawer"], {
      cwd: HUD_UI_DIR,
      encoding: "utf8",
    });
    assert.equal(
      buildRes.status,
      0,
      `build.mjs failed on nested template TS fixture:\n${buildRes.stdout}\n${buildRes.stderr}`,
    );
    assert.ok(fs.existsSync(outJs), "Expected built bundle output file");

    const bundled = fs.readFileSync(outJs, "utf8");
    const ctx = {};
    vm.runInNewContext(bundled, ctx, { filename: "nested-template.bundle.js" });
    assert.equal(ctx.__p13ResultA, "outer inner\n\n// src/keep\nend");
    assert.equal(ctx.__p13ResultB, "outer inner\n\n// src/keep\nend");
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("P2-2: build.mjs exits non-zero when an explicit build entry is missing", () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "t3-phase3-p22-"));
  try {
    const missingEntry = path.join(tmpDir, "does-not-exist.ts");
    const outJs = path.join(tmpDir, "should-not-exist.js");
    const res = spawnSync(process.execPath, [BUILD_MJS, "--entry", missingEntry, "--out", outJs, "--drawer"], {
      cwd: HUD_UI_DIR,
      encoding: "utf8",
    });
    assert.notEqual(res.status, 0, "Expected non-zero exit code when build entry is missing");
    assert.match(`${res.stdout}\n${res.stderr}`, /not found|does-not-exist\.ts/i);
    assert.equal(fs.existsSync(outJs), false, "Missing entry must not emit a bundle");
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("P2-1: drawer request() exposes strong HubRpcActionMap overload alongside plugin extension overload", () => {
  const drawerIndexSrc = fs.readFileSync(path.join(HUD_UI_DIR, "src", "drawer", "index.ts"), "utf8");
  assert.match(
    drawerIndexSrc,
    /function request<K extends HubRpcAction>\(\s*action: K,\s*payload\?: HubRpcRequest<K>,\s*\): Promise<HubRpcResponse<K>>;/,
    "drawer request() must declare strong HubRpcActionMap overload",
  );
  assert.match(
    drawerIndexSrc,
    /function request<T = Record<string, unknown>>\(\s*action: string,\s*payload\?: Record<string, unknown>,\s*\): Promise<T>;/,
    "drawer request() must preserve permissive plugin action overload",
  );
});
