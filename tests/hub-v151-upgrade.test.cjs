"use strict";

const assert = require("node:assert/strict");
const { test } = require("node:test");
const { spawnSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { HOT_SOURCES, OPTIONAL_HOT_SOURCES } = require("../scripts/build-hud-update.cjs");
const { assembleRenderer } = require("../src/hud-release.cjs");

const sources = { ...HOT_SOURCES, ...OPTIONAL_HOT_SOURCES };
const repo = path.join(__dirname, "..");
const targetVersion = JSON.parse(fs.readFileSync(path.join(repo, "package.json"), "utf8")).version;
const sha = (data) => createHash("sha256").update(data).digest("hex");
const mode = (file) => fs.statSync(file).mode & 0o777;
function write(file, data, permissions = 0o600) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, data, { mode: permissions });
}

function snapshot(dir, includeBackups = false) {
  const result = {};
  function walk(rel) {
    const file = path.join(dir, rel);
    const st = fs.lstatSync(file);
    if (st.isDirectory()) {
      for (const name of fs.readdirSync(file)) {
        if (!rel && !includeBackups && name.startsWith("hud-upgrade-")) continue;
        walk(path.join(rel, name));
      }
      result[rel] = mode(file);
    } else if (st.isSymbolicLink()) result[rel] = fs.readlinkSync(file);
    else result[rel] = [mode(file), sha(fs.readFileSync(file))];
  }
  walk("");
  return result;
}

function fixture(t, version = "1.4.1") {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "hud-upgrade-")));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const home = path.join(tmp, "home");
  const root = path.join(home, ".t3");
  const pkg = path.join(tmp, "release");
  const hud = path.join(root, "hud-plugin");
  const entry = path.join(pkg, "scripts/upgrade-hud.cjs");
  for (const rel of ["package.json", "scripts/upgrade-hud.cjs", "scripts/build-hud-update.cjs",
    ...Object.values(sources), "src/embed-server.py", "bin/t3-hud", "bin/t3-mcp-router"]) {
    write(path.join(pkg, rel), fs.readFileSync(path.join(repo, rel)));
  }
  const assets = ["renderer-base.js", "hub-drawer-ui.js", "plugins/t3-hub-memory/ui.js",
    "plugins/t3-hub-memory/plugin.json", "plugins/t3-hub-companion/ui.js",
    "plugins/t3-hub-companion/plugin.json"].map((name) => {
    const data = fs.readFileSync(path.join(pkg, sources[name]));
    return { name, sourcePath: sources[name], bytes: data.length, sha256: sha(data) };
  });
  const info = { ok: true, binary: "t3-hub", version: targetVersion, assets,
    capabilities: { rustDaemon: true, rustMemory: true, embeddedAssets: true, mcpMemoryOnly: true } };
  const binary = path.join(pkg, "bin/t3-hub");
  function updateProbe() {
    write(binary, `#!${process.execPath}
if (process.argv.slice(2).join(" ") !== "version") process.exit(42);
const fs = require("node:fs");
const lock = process.env.HOME + "/.t3/hud-install.lock";
if (process.env.EXPECT_LOCK === "yes") {
  const [owner] = fs.readdirSync(lock);
  if (!owner.startsWith("owner-" + process.ppid + ".") || !/[.][a-zA-Z0-9]{6}$/.test(owner)) process.exit(43);
} else if (fs.existsSync(lock)) process.exit(44);
console.log(JSON.stringify(${JSON.stringify(info)}));
`, 0o700);
  }
  updateProbe();
  write(path.join(hud, "hud-release.json"), JSON.stringify({ version }));
  write(path.join(hud, "renderer-ui.js"), "old assembled renderer");
  for (const name of Object.keys(sources)) {
    if (name !== "rust-daemon-bridge.cjs" || version !== "1.4.1") write(path.join(hud, name), "old " + name, 0o644);
  }
  write(path.join(root, "bin/t3-hud"), "old launcher", 0o755);
  write(path.join(root, "bin/t3-mcp-router"), "old router", 0o751);
  if (version !== "1.4.1") {
    write(path.join(root, "bin/t3-hub"), "old native", 0o755);
    write(path.join(hud, "embed-server.py"), "# old embed server\n", 0o755);
  }
  for (const name of ["hud-plugin/config.json", "hud-plugin/hub-update.cjs", "hud-plugin/plugins/custom/ui.js",
    "hud-plugin/run/user-note", "userdata/settings.json", "hub/memory/old.md", "bin/user-hook"]) {
    write(path.join(root, name), "keep " + name);
  }
  const preload = path.join(tmp, "fail-once.cjs");
  write(preload, `const fs = require("node:fs");
const rename = fs.renameSync;
fs.renameSync = function (src, dest) {
  if (dest === process.env.FAIL_DEST) {
    fs.renameSync = rename;
    throw new Error("injected rename failure");
  }
  return rename(src, dest);
};`);
  function run(args, failure, inject = "") {
    const result = spawnSync(process.execPath, [...(inject ? ["--require", preload] : []), entry, ...args], {
      cwd: pkg, encoding: "utf8", timeout: 8000,
      env: { PATH: "/usr/bin:/bin", HOME: home, FAIL_DEST: inject, EXPECT_LOCK: args[0] === "--apply" ? "yes" : "no" },
    });
    assert.equal(result.status, failure ? 1 : 0, result.stderr || result.stdout);
    if (failure) return assert.match(result.stderr, failure);
    assert.match(result.stderr, /Close T3 Code/);
    return JSON.parse(result.stdout);
  }
  return { home, root, pkg, hud, run, info, updateProbe };
}

for (const version of ["1.4.1", "1.5.0", "1.5.8", "1.5.9", "1.6.0", "1.6.3", "1.6.4", "1.6.5"]) {
  test(`offline HUD ${version} upgrade and rollback preserve private files, modes and old-only files`, (t) => {
    const { root, pkg, hud, run } = fixture(t, version);
    const original = snapshot(root);
    assert.deepEqual(run(["--check"]), { ok: true, from: version, to: targetVersion });
    assert.deepEqual(snapshot(root, true), original);
    const { backupDir } = run(["--apply"]);
    assert.match(path.basename(backupDir), new RegExp(`^hud-upgrade-${targetVersion.replace(/\./g, "\\.")}-`));
    assert.equal(mode(backupDir), 0o700);
    assert.equal(mode(path.join(backupDir, "manifest.json")), 0o600);
    const installed = snapshot(root);
    const expected = { ...original };
    for (const [name, rel] of Object.entries(sources)) {
      expected["hud-plugin/" + name] = [0o600, sha(fs.readFileSync(path.join(pkg, rel)))];
    }
    expected["hud-plugin/embed-server.py"] = [0o700, sha(fs.readFileSync(path.join(pkg, "src/embed-server.py")))];
    for (const rel of ["bin/t3-hud", "bin/t3-mcp-router", "bin/t3-hub"]) {
      expected[rel] = [0o700, sha(fs.readFileSync(path.join(pkg, rel)))];
    }
    const renderer = assembleRenderer(fs.readFileSync(path.join(pkg, "src/renderer-ui.js"), "utf8"),
      fs.readFileSync(path.join(pkg, "src/hub-drawer-ui.js"), "utf8"), { version: targetVersion });
    expected["hud-plugin/renderer-ui.js"] = [0o600, sha(renderer)];
    expected["hud-plugin/hud-release.json"] = [0o600, sha(JSON.stringify({ version: targetVersion }) + "\n")];
    assert.deepEqual(installed, expected);
    write(path.join(hud, "config.json"), "user changed setting");
    original["hud-plugin/config.json"] = [0o600, sha("user changed setting")];
    assert.equal(run(version === "1.4.1" ? ["--rollback"] : ["--rollback", backupDir]).to, version);
    assert.deepEqual(snapshot(root), original);
  });
}

test("rejects stale native version, missing capabilities, mismatched or duplicated embedded assets before backup", (t) => {
  const { root, info, run, updateProbe, pkg } = fixture(t);
  const original = snapshot(root);
  info.version = "1.5.8";
  updateProbe();
  run(["--apply"], /version does not match/);
  info.version = targetVersion;
  info.capabilities.embeddedAssets = false;
  updateProbe();
  run(["--check"], /capability/);
  info.capabilities.embeddedAssets = true;
  info.assets[0].sha256 = "0".repeat(64);
  updateProbe();
  run(["--apply"], /asset mismatch/);
  info.assets[0] = info.assets[1];
  updateProbe();
  run(["--apply"], /asset mismatch/);
  fs.unlinkSync(path.join(pkg, "src/main-hook.cjs"));
  run(["--apply"], /main-hook/);
  assert.deepEqual(snapshot(root, true), original);
});

for (const version of ["1.4.0", targetVersion, "9.9.9", "1.6.0-beta.1"]) {
  test(`rejects unsupported installed HUD ${version} without changing any files`, (t) => {
    const { root, run } = fixture(t, version);
    const original = snapshot(root, true);
    run(["--apply"], /Expected installed HUD/);
    assert.deepEqual(snapshot(root, true), original);
  });
}

test("refuses absent installs, unexpected options and incomplete packages", (t) => {
  const { root, run, pkg, hud } = fixture(t, targetVersion);
  const original = snapshot(root);
  run(["--apply", "--save-renderer"], /Usage/);
  run([], /Usage/);
  assert.deepEqual(snapshot(root, true), original);
  write(path.join(hud, "hud-release.json"), '{"version":"1.5.0"}');
  fs.unlinkSync(path.join(pkg, "bin/t3-hub"));
  const partial = snapshot(root);
  run(["--apply"], /bin\/t3-hub/);
  assert.deepEqual(snapshot(root, true), partial);
  fs.renameSync(root, root + ".old");
  run(["--apply"], /Existing HUD required/);
  assert.equal(fs.existsSync(root), false);
});

test("failure at release stamp undoes JS and native changes in both directions, including newly added files", (t) => {
  const { root, hud, run } = fixture(t);
  const stamp = path.join(hud, "hud-release.json");
  const original = snapshot(root);
  run(["--apply"], /injected rename failure.*Changes reverted/, stamp);
  assert.deepEqual(snapshot(root), original);
  run(["--apply"]);
  const installed = snapshot(root);
  run(["--rollback"], /injected rename failure.*Changes reverted/, stamp);
  assert.deepEqual(snapshot(root), installed);
  run(["--rollback"]);
  assert.deepEqual(snapshot(root), original);
});

test("rollback refuses drift or corrupt backups before changing any managed file", (t) => {
  const { root, hud, run } = fixture(t);
  const { backupDir } = run(["--apply"]);
  const hook = path.join(hud, "main-hook.cjs");
  const pristine = fs.readFileSync(hook);
  write(hook, "custom edit");
  const edited = snapshot(root, true);
  run(["--rollback", "--save-renderer"], /File changed since upgrade/);
  assert.deepEqual(snapshot(root, true), edited);
  write(hook, pristine);
  write(path.join(backupDir, "bin/t3-hud"), "bad backup");
  const corrupted = snapshot(root, true);
  run(["--rollback"], /Invalid backup/);
  assert.deepEqual(snapshot(root, true), corrupted);
});

test("reload can rewrite renderer-ui.js, require explicit preservation in a private copy before rollback", (t) => {
  const { root, hud, run } = fixture(t);
  const old = snapshot(root);
  const { backupDir } = run(["--apply"]);
  const renderer = path.join(hud, "renderer-ui.js");
  write(renderer, "window.__t3HubSidecarBridge = {};\n" + fs.readFileSync(renderer, "utf8"));
  const changed = fs.readFileSync(renderer);
  run(["--rollback"], /t3-hud reload.*--save-renderer/);
  assert.deepEqual(fs.readFileSync(renderer), changed);
  const { savedRenderer } = run(["--rollback", backupDir, "--save-renderer"]);
  assert.equal(path.dirname(savedRenderer), backupDir);
  assert.equal(mode(savedRenderer), 0o600);
  assert.deepEqual(fs.readFileSync(savedRenderer), changed);
  assert.deepEqual(snapshot(root), old);
});

test("installer lock, updater lock, journal and running HUD marker are respected without disturbing their owners", (t) => {
  const { root, hud, run } = fixture(t);
  for (const [name, data, pattern] of [
    [path.join(root, "hud-install.lock", `owner-${process.pid}.ABC123`), "", /install lock/],
    [path.join(hud, "run/hud-update.lock", `owner-${process.pid}-4af73cfa-7841-465b-9b6f-39b02a2667a0`), "", /update busy/],
    [path.join(hud, "run/hud-update-pending.json"), "{}", /pending/],
    [path.join(hud, "run/active.pid"), String(process.pid), /active HUD/],
  ]) {
    write(name, data);
    const before = snapshot(root, true);
    run(["--apply"], pattern);
    assert.deepEqual(snapshot(root, true), before);
    fs.unlinkSync(name);
    if (path.basename(name).startsWith("owner-")) fs.rmdirSync(path.dirname(name));
  }
});

test("refuses symlinks in package, destination, parents and backup without following them", (t) => {
  const { root, pkg, hud, run } = fixture(t);
  for (const file of [path.join(pkg, "src/main-hook.cjs"), path.join(hud, "plugins"), path.join(root, "bin/t3-hud")]) {
    fs.renameSync(file, file + ".real");
    fs.symlinkSync(file + ".real", file);
    const original = snapshot(root, true);
    run(["--apply"], /symlink/);
    assert.deepEqual(snapshot(root, true), original);
    fs.unlinkSync(file);
    fs.renameSync(file + ".real", file);
  }
  const { backupDir } = run(["--apply"]);
  const backup = path.join(backupDir, "bin/t3-hud");
  fs.renameSync(backup, backup + ".real");
  fs.symlinkSync(backup + ".real", backup);
  const installed = snapshot(root, true);
  run(["--rollback"], /symlink/);
  assert.deepEqual(snapshot(root, true), installed);
});

test("allow-live-hud skips only active.pid during --check/--apply while still enforcing updater locks", (t) => {
  const { root, hud, run } = fixture(t, "1.5.6");
  const activePid = path.join(hud, "run/active.pid");
  write(activePid, String(process.pid));
  run(["--check"], /active HUD/);
  assert.deepEqual(run(["--check", "--allow-live-hud"]), { ok: true, from: "1.5.6", to: targetVersion });
  const updLock = path.join(hud, "run/hud-update-pending.json");
  write(updLock, "{}");
  run(["--apply", "--allow-live-hud"], /pending/);
  fs.unlinkSync(updLock);
  const applied = run(["--apply", "--allow-live-hud"]);
  assert.equal(applied.from, "1.5.6");
  assert.equal(applied.to, targetVersion);
  assert.equal(JSON.parse(fs.readFileSync(path.join(hud, "hud-release.json"), "utf8")).version, targetVersion);
  run(["--rollback", "--allow-live-hud"], /Usage:/);
});
