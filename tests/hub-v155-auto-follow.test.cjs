"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { execFile, spawnSync } = require("node:child_process");
const { createServer } = require("node:http");
const { promisify } = require("node:util");

const cli = path.resolve(__dirname, "../bin/t3-hud");
const writeJson = (file, obj) => fs.writeFileSync(file, JSON.stringify(obj));
const readJson = file => JSON.parse(fs.readFileSync(file, "utf8"));

function fixture(t) {
  const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "hud follow ")));
  t.after(() => fs.rmSync(home, { recursive: true, force: true }));
  const bin = path.join(home, ".t3/bin");
  const plugin = path.join(home, ".t3/hud-plugin");
  const app = path.join(home, "Fixture.app");
  const executable = path.join(app, "Contents/MacOS/Fixture");
  const stage = path.join(home, ".t3/hub/staged");
  const version = "1.10.0";
  const extractedDir = path.join(stage, "v" + version);
  const script = path.join(extractedDir, "scripts/upgrade-hud.cjs");
  const ready = path.join(stage, "staged-ready.json");
  const attempted = path.join(stage, "attempted.json");
  const installed = path.join(plugin, "hud-release.json");
  const events = path.join(home, "events");
  for (const dir of [bin, plugin, path.dirname(executable), path.dirname(script)]) {
    fs.mkdirSync(dir, { recursive: true });
  }
  const stub = (file, code) => fs.writeFileSync(file, "#!/bin/sh\n" + code + "\n", { mode: 0o700 });
  stub(executable, "exit 1");
  for (const command of ["ps", "sleep", "osascript"]) stub(path.join(bin, command), "exit 0");
  stub(path.join(bin, "find"), 'echo "$T3_APP_PATH/Contents/MacOS/Fixture"');
  stub(path.join(bin, "t3-hub"), 'printf "%s\\n" "$@"');
  writeJson(installed, { version: "1.9.9" });
  writeJson(ready, { version, extractedDir, applyCommand: "never execute this field" });
  writeJson(path.join(extractedDir, "hud-release.json"), { version });
  fs.writeFileSync(path.join(plugin, "bootstrap.cjs"), `
    const fs = require("node:fs");
    const current = JSON.parse(fs.readFileSync(__dirname + "/hud-release.json"));
    fs.appendFileSync(process.env.EVENTS, "bootstrap " + current.version + "\\n");
  `);
  fs.writeFileSync(script, `
    const fs = require("node:fs");
    if (process.argv[2] === "--check") {
      fs.appendFileSync(process.env.EVENTS, "--check\\n");
      if (process.env.OFFLINE_ONLY === "1") {
        console.error("Close T3 Code first (active HUD process)");
        process.exit(1);
      }
      process.exit(0);
    }
    const attempt = JSON.parse(fs.readFileSync(process.env.HOME + "/.t3/hub/staged/attempted.json"));
    if (process.env.LATE_LOCK === "1") {
      fs.appendFileSync(process.env.EVENTS, "locked\\n");
      console.error("Close T3 Code first (active HUD process)");
      process.exit(1);
    }
    fs.appendFileSync(process.env.EVENTS, process.argv[2] + " " + attempt.version + "\\n");
    if (process.env.FAIL === "1") process.exit(42);
    fs.writeFileSync(process.env.HOME + "/.t3/hud-plugin/hud-release.json", JSON.stringify({version:attempt.version}));
  `);
  function options(extra) {
    return {
      env: {
        HOME: home, PATH: "/usr/bin:/bin", T3_APP_PATH: app,
        T3_HUD_NODE_BIN: process.execPath, EVENTS: events, ...extra,
      },
      encoding: "utf8", timeout: 10000,
    };
  }
  function run(args = ["start"], extra = {}, status = 0) {
    const result = spawnSync("/bin/bash", [cli, ...args], options(extra));
    assert.equal(result.status, status, result.stderr || result.error?.message);
    return result;
  }
  return { home, bin, plugin, version, extractedDir, script, ready, attempted, installed, run,
    runAsync: (args, extra) => promisify(execFile)("/bin/bash", [cli, ...args], options(extra)),
    events: () => fs.existsSync(events) ? fs.readFileSync(events, "utf8") : "" };
}

for (const command of ["start", "restart", "apply-staged-if-ready", "apply-staged"]) {
  test(command + " applies a newer staged version before bootstrap and cleans only that release", t => {
    const f = fixture(t);
    writeJson(f.attempted, { version: "1.9.8" });
    f.run([command]);
    assert.equal(f.events(), "--apply 1.10.0\n" + (command.startsWith("apply-staged") ? "" : "bootstrap 1.10.0\n"));
    assert.equal(readJson(f.installed).version, f.version);
    assert.equal(fs.existsSync(f.ready), false);
    assert.equal(fs.existsSync(f.extractedDir), false);
    assert.equal(fs.existsSync(f.installed), true);
  });
}

test("no automatic downgrade, equal-version reinstall or malformed version", t => {
  const f = fixture(t);
  for (const version of ["1.10.0", "2.0.0", "1.0", "0.1.1-beta"]) {
    writeJson(f.installed, { version });
    f.run();
    assert.equal(readJson(f.installed).version, version);
    assert.equal(fs.existsSync(f.attempted), false);
  }
  assert.doesNotMatch(f.events(), /--apply/);
});

for (const target of ["ready", "attempted", "installed", "extractedDir", "scripts", "script", "stage"]) {
  test("rejects symlink at " + target + " and continues launching the installed HUD", t => {
    const f = fixture(t);
    const file = target === "scripts" ? path.dirname(f.script) : target === "stage" ? path.dirname(f.ready) : f[target];
    const moved = path.join(f.home, "real");
    if (target === "attempted") writeJson(file, { version: "1.9.8" });
    fs.renameSync(file, moved);
    fs.symlinkSync(moved, file);
    f.run();
    assert.equal(f.events(), "bootstrap 1.9.9\n");
    assert.ok(fs.lstatSync(file).isSymbolicLink());
    assert.ok(fs.existsSync(moved));
  });
}

test("rejects traversal even when the path resolves back to the expected release", t => {
  const f = fixture(t);
  for (const extractedDir of [f.extractedDir + "/../v1.10.0", f.home, path.dirname(f.ready)]) {
    writeJson(f.ready, { version: f.version, extractedDir });
    f.run();
    assert.equal(fs.existsSync(f.attempted), false);
    assert.ok(fs.existsSync(f.script));
  }
  assert.equal(f.events(), "bootstrap 1.9.9\n".repeat(3));
});

test("failed apply keeps evidence and cannot loop on the next start", t => {
  const f = fixture(t);
  const failed = f.run(["start"], { FAIL: "1" });
  assert.match(failed.stderr, /升级失败/);
  assert.equal(readJson(f.attempted).version, f.version);
  assert.equal(fs.statSync(f.attempted).mode & 0o777, 0o600);
  assert.ok(fs.existsSync(f.ready) && fs.existsSync(f.script));
  assert.match(f.run().stderr, /跳过自动重试/);
  assert.equal(f.events(), "--apply 1.10.0\nbootstrap 1.9.9\nbootstrap 1.9.9\n");
});

test("guardian dispatch supports auto-follow and the legacy mode without starting T3", t => {
  const f = fixture(t);
  for (const args of [["auto-follow"], ["--mode=auto-follow"], ["--mode", "auto-follow"], ["plist-changed"]]) {
    const result = f.run(["guardian", ...args]);
    assert.deepEqual(result.stdout.split("\n").slice(0, 2),
      ["guardian", "--mode=" + (args[0] === "plist-changed" ? "plist-changed" : "auto-follow")]);
  }
  assert.equal(f.events(), "");
});

test("standalone apply-staged claims one attempt across failures and concurrent launchers", async t => {
  const f = fixture(t);
  const results = await Promise.allSettled(Array.from({ length: 3 },
    () => f.runAsync(["apply-staged"], { FAIL: "1" })));
  assert.ok(results.some(r => r.status === "rejected" && r.reason.code === 1));
  assert.equal(readJson(f.attempted).version, f.version);
  assert.match(f.run(["apply-staged"]).stderr, /跳过自动重试/);
  assert.equal(f.events(), "--apply 1.10.0\n");
  assert.ok(fs.existsSync(f.ready) && fs.existsSync(f.script));
  assert.equal(readJson(f.installed).version, "1.9.9");
});

async function mountedFixture(t) {
  const f = fixture(t);
  const pid = process.pid;
  const run = path.join(f.plugin, "run");
  fs.mkdirSync(run);
  fs.writeFileSync(path.join(f.bin, "ps"), '#!/bin/sh\nif [ -n "$LIVE" ]; then echo "$LIVE $T3_APP_PATH/Contents/MacOS/Fixture"; fi\n');
  for (const file of ["hud-health.cjs", "hud-runtime.cjs", "hud-release.cjs"]) {
    fs.copyFileSync(path.resolve(__dirname, "../src", file), path.join(f.plugin, file));
  }
  fs.writeFileSync(path.join(f.plugin, "renderer-base.js"), "window.fixture = true;");
  const calls = [];
  const server = createServer((req, res) => {
    calls.push([req.url, req.headers["x-t3-hud-token"]]);
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ ok: true, pid, mounted: true, lastInjectError: null,
      results: [{ injected: true }], plugins: [] }));
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const url = "http://127.0.0.1:" + server.address().port;
  fs.writeFileSync(path.join(run, "active.pid"), String(pid));
  writeJson(path.join(run, "rpc-" + pid + ".json"), { pid, url, adminToken: "admin" });
  writeJson(path.join(run, "hub-bridge-" + pid + ".json"), { watchPid: pid, pid, url, token: "bridge" });
  const hot = extra => f.runAsync(["apply-staged", "--hot-reload"],
    { LIVE: String(pid), T3_HUD_IDLE_PID: String(pid), ...extra });
  return { ...f, hot, calls };
}

test("hot apply verifies the idle PID and reloads the bridge and UI only after install", async t => {
  const f = await mountedFixture(t);
  await f.hot({ T3_HUD_IDLE_PID: "1" });
  assert.deepEqual(f.calls, []);
  assert.equal(fs.existsSync(f.attempted), false);
  const result = await f.hot();
  assert.match(result.stdout, /热重载完成/);
  await f.hot();
  assert.equal(f.events(), "--check\n--apply 1.10.0\n");
  assert.deepEqual(f.calls, [["/admin/status", "admin"], ["/reload", "bridge"],
    ["/hub-rpc", "bridge"], ["/admin/reload-ui", "admin"]]);
  assert.match(fs.readFileSync(path.join(f.plugin, "renderer-ui.js"), "utf8"), /1\.10\.0/);
  assert.equal(fs.readFileSync(path.join(f.plugin, "run/active.pid"), "utf8"), String(process.pid));
});

for (const lock of ["OFFLINE_ONLY", "LATE_LOCK"]) {
  test(lock + " refusal preserves one offline attempt without repeating preflight", async t => {
    const f = await mountedFixture(t);
    await f.hot({ [lock]: "1" });
    await f.hot({ [lock]: "1" });
    const prefix = lock === "OFFLINE_ONLY" ? "--check\n" : "--check\nlocked\n";
    assert.equal(f.events(), prefix);
    assert.ok(f.calls.every(([route]) => route === "/admin/status"));
    assert.ok(fs.existsSync(f.ready) && fs.existsSync(f.script));
    assert.equal(readJson(f.attempted).deferredUntilOffline, true);
    fs.unlinkSync(path.join(f.plugin, "run/active.pid"));
    f.run(["apply-staged"]);
    f.run(["apply-staged"]);
    assert.equal(f.events(), prefix + "--apply 1.10.0\n");
    assert.equal(readJson(f.attempted).deferredUntilOffline, undefined);
    assert.equal(readJson(f.installed).version, f.version);
  });
}

test("failed hot installation never reloads and cannot retry after exit", async t => {
  const f = await mountedFixture(t);
  await assert.rejects(f.hot({ FAIL: "1" }), { code: 1 });
  await f.hot();
  fs.unlinkSync(path.join(f.plugin, "run/active.pid"));
  f.run(["apply-staged"]);
  assert.equal(f.events(), "--check\n--apply 1.10.0\n");
  assert.ok(f.calls.every(([route]) => route === "/admin/status"));
  assert.equal(readJson(f.installed).version, "1.9.9");
});
