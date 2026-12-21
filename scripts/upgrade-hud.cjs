#!/usr/bin/env node
"use strict";

// Offline upgrade from a trusted, unpacked release. Never invoke the installer,
// installed JavaScript, a daemon or a reload command.
const fs = require("node:fs");
const path = require("node:path");
const { randomBytes, createHash } = require("node:crypto");
const { execFileSync } = require("node:child_process");

const pkg = path.resolve(__dirname, "..");
const release = "hud-plugin/hud-release.json";
const binaries = ["bin/t3-hud", "bin/t3-mcp-router", "bin/t3-hub"];
const extraFiles = [["hud-plugin/embed-server.py", "src/embed-server.py", 0o700]];
const STABLE_VERSION = /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/;
const MIN_SUPPORTED_FROM = "1.4.1";
const usage = "Close T3 Code first. Usage: node scripts/upgrade-hud.cjs --check | --apply | --rollback [backup-dir] [--save-renderer]";

function compareVersions(a, b) {
  const partsA = a.split(".").map(Number);
  const partsB = b.split(".").map(Number);
  for (let i = 0; i < 3; i++) {
    if (partsA[i] !== partsB[i]) return partsA[i] - partsB[i];
  }
  return 0;
}

function isSupportedUpgrade(from, target) {
  return typeof from === "string" && typeof target === "string" &&
    STABLE_VERSION.test(from) && STABLE_VERSION.test(target) &&
    compareVersions(from, MIN_SUPPORTED_FROM) >= 0 && compareVersions(from, target) < 0;
}

function backupPrefix(targetVersion) {
  return "hud-upgrade-" + targetVersion + "-";
}
const stat = (file) => fs.lstatSync(file, { throwIfNoEntry: false });

function ensure(ok, message) {
  if (!ok) throw new Error(message);
}

// Check every existing component before reading, creating or replacing a file.
function directory(dir, create = false) {
  const parent = path.dirname(dir);
  if (parent !== dir && !directory(parent, create)) return false;
  const st = stat(dir);
  if (st) ensure(st.isDirectory(), `Refusing symlink or non-directory: ${dir}`);
  else if (create) fs.mkdirSync(dir, { mode: 0o700 });
  else return false;
  return true;
}

function image(data, mode) {
  return { data, mode, hash: createHash("sha256").update(data).digest("hex") };
}

function read(file, optional = false) {
  const st = directory(path.dirname(file)) && stat(file);
  if (!st && optional) return null;
  ensure(st && st.isFile(), `Missing file, symlink or non-regular file: ${file}`);
  const fd = fs.openSync(file, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK);
  try {
    const actual = fs.fstatSync(fd);
    ensure(actual.isFile() && actual.ino === st.ino && actual.dev === st.dev, `Changed file: ${file}`);
    return image(fs.readFileSync(fd), actual.mode & 0o777);
  } finally { fs.closeSync(fd); }
}

function writeNew(file, data, mode = 0o600) {
  directory(path.dirname(file), true);
  const fd = fs.openSync(file, "wx", mode);
  try {
    fs.writeFileSync(fd, data);
    fs.fchmodSync(fd, mode);
    fs.fsyncSync(fd);
  } catch (error) {
    fs.unlinkSync(file);
    throw error;
  } finally { fs.closeSync(fd); }
}

function verify(file, expected) {
  const current = read(file, true);
  ensure(current?.hash === expected?.hash && current?.mode === expected?.mode,
    `File changed, refusing to overwrite: ${file}`);
}

// Stage both directions before replacing anything, so running out of space
// cannot strand a mixed installation halfway through writing a large binary.
function commit(changes, backupDir, allowLive = false) {
  const stage = fs.mkdtempSync(path.join(backupDir, "stage-"));
  const pending = new Set();
  function prepare(image) {
    if (!image) return null;
    const tmp = path.join(stage, randomBytes(10).toString("hex"));
    writeNew(tmp, image.data, image.mode);
    pending.add(tmp);
    return tmp;
  }
  function replace(file, expected, tmp) {
    verify(file, expected);
    if (tmp) {
      if (!expected) directory(path.dirname(file), true);
      fs.renameSync(tmp, file);
      pending.delete(tmp);
    } else fs.unlinkSync(file);
  }
  const done = [];
  try {
    const prepared = changes.map((c) => ({ ...c, next: prepare(c.after), undo: prepare(c.before) }));
    checkIdle(path.dirname(backupDir), allowLive);
    // The release stamp is last. Undo only completed replacements, in reverse order.
    for (const change of prepared) {
      replace(change.file, change.before, change.next);
      done.push(change);
    }
    for (const { file, after } of changes) verify(file, after);
  } catch (error) {
    const failed = [];
    for (const { file, undo, after } of done.reverse()) {
      try { replace(file, after, undo); } catch (e) { failed.push(e.message); }
    }
    const result = failed.length ? "Recovery incomplete: " + failed.join(", ") : "Changes reverted";
    throw new Error(`${error.message}. ${result}. Backup: ${backupDir}`);
  } finally {
    for (const tmp of pending) fs.unlinkSync(tmp);
    fs.rmdirSync(stage);
  }
}

function validateNative(version, sources, files, native) {
  const binary = path.join(pkg, "bin/t3-hub");
  ensure(native.mode & 0o111, "Packaged bin/t3-hub is not executable");
  const info = JSON.parse(execFileSync(binary, ["version"], {
    encoding: "utf8", timeout: 5000, stdio: ["ignore", "pipe", "pipe"],
  }));
  verify(binary, native);
  ensure(info.ok === true && info.binary === "t3-hub" && info.version === version,
    "Native t3-hub version does not match package.json");
  for (const key of ["rustMemory", "rustDaemon", "embeddedAssets", "mcpMemoryOnly"]) {
    ensure(info.capabilities?.[key] === true, `Missing native capability: ${key}`);
  }
  const assets = ["renderer-base.js", "hub-drawer-ui.js",
    "plugins/t3-hub-memory/ui.js", "plugins/t3-hub-memory/plugin.json",
    "plugins/t3-hub-companion/ui.js", "plugins/t3-hub-companion/plugin.json"];
  ensure(Array.isArray(info.assets) && info.assets.length === assets.length, "Expected six native assets");
  for (const name of assets) {
    const asset = info.assets.find((item) => item.name === name);
    const file = files["hud-plugin/" + name];
    ensure(asset?.sourcePath === sources[name] && asset.bytes === file.data.length && asset.sha256 === file.hash,
      `Native asset mismatch: ${name}`);
  }
}

function loadPackage(sources, createBundle, targetVersion) {
  for (const rel of ["package.json", ...Object.values(sources), ...extraFiles.map(([, src]) => src)]) {
    read(path.join(pkg, rel));
  }
  const { assembleRenderer } = require("../src/hud-release.cjs");
  const { version, files } = createBundle(pkg);
  ensure(version === targetVersion, `Expected the ${targetVersion} release package`);
  const output = {};
  for (const name of Object.keys(sources)) {
    output["hud-plugin/" + name] = image(Buffer.from(files[name]), 0o600);
  }
  for (const [dest, src, mode] of extraFiles) {
    const file = read(path.join(pkg, src));
    ensure(file.data.length, `Empty package file: ${src}`);
    output[dest] = image(file.data, mode);
  }
  const renderer = assembleRenderer(files["renderer-base.js"], files["hub-drawer-ui.js"], { version });
  output["hud-plugin/renderer-ui.js"] = image(Buffer.from(renderer), 0o600);
  for (const rel of binaries) {
    const file = read(path.join(pkg, rel));
    ensure(file.data.length, `Empty binary: ${rel}`);
    output[rel] = image(file.data, 0o700);
    if (rel === "bin/t3-hub") validateNative(version, sources, output, file);
  }
  output[release] = image(Buffer.from(JSON.stringify({ version }) + "\n"), 0o600);
  return { version, output };
}

function checkIdle(root, allowLive = false) {
  const run = path.join(root, "hud-plugin/run");
  if (!directory(run)) return;
  for (const name of ["hud-update.lock", "hud-update-pending.json"]) {
    ensure(!stat(path.join(run, name)), `HUD update busy or pending: ${name}`);
  }
  if (allowLive) return;
  const pid = Number(read(path.join(run, "active.pid"), true)?.data.toString().trim());
  if (Number.isSafeInteger(pid) && pid > 0) {
    try { process.kill(pid, 0); } catch (error) { if (error.code === "ESRCH") return; throw error; }
    throw new Error("Close T3 Code first (active HUD process)");
  }
}

function withInstallerLock(root, checkOnly, action, allowLive = false) {
  const lock = path.join(root, "hud-install.lock");
  ensure(!stat(lock), "HUD install lock already exists");
  if (checkOnly) {
    checkIdle(root, allowLive);
    return action();
  }
  fs.mkdirSync(lock, { mode: 0o700 });
  const owner = path.join(lock, `owner-${process.pid}.${randomBytes(3).toString("hex")}`);
  try {
    writeNew(owner, "");
    try {
      checkIdle(root, allowLive);
      return action();
    } finally { fs.unlinkSync(owner); }
  } finally { fs.rmdirSync(lock); }
}

const metadata = (file) => file && { hash: file.hash, mode: file.mode };
function apply(root, changes, from, to, allowLive = false) {
  const backupDir = fs.mkdtempSync(path.join(root, backupPrefix(to) + Date.now() + "-"));
  const files = {};
  for (const { rel, before, after } of changes) {
    files[rel] = { before: metadata(before), after: metadata(after) };
    if (before) writeNew(path.join(backupDir, rel), before.data);
  }
  writeNew(path.join(backupDir, "manifest.json"), JSON.stringify({ root, from, to, files }) + "\n");
  commit(changes, backupDir, allowLive);
  if (process.platform === "darwin") {
    try {
      execFileSync("xattr", ["-d", "com.apple.quarantine", path.join(root, "bin/t3-hub")], { stdio: "ignore", timeout: 3000 });
    } catch {}
  }
  return { from, to, backupDir };
}

function rollback(root, names, arg, saveRenderer, targetVersion) {
  const prefix = backupPrefix(targetVersion);
  if (!arg) {
    const last = fs.readdirSync(root).filter((name) => name.startsWith(prefix)).sort().at(-1);
    ensure(last, "No HUD upgrade backup found");
    arg = path.join(root, last);
  }
  const backupDir = path.resolve(arg);
  ensure(path.dirname(backupDir) === root && path.basename(backupDir).startsWith(prefix) &&
    directory(backupDir) && !(stat(backupDir).mode & 0o077), "Invalid or non-private backup directory");
  const manifest = JSON.parse(read(path.join(backupDir, "manifest.json")).data);
  ensure(manifest.root === root && isSupportedUpgrade(manifest.from, targetVersion) && manifest.to === targetVersion &&
    Object.keys(manifest.files).length === names.length, "Invalid backup manifest");
  let renderer;
  // Only use paths from the package allowlist, never paths supplied by a manifest.
  const changes = names.map((rel) => {
    const { before, after } = manifest.files[rel];
    const file = path.join(root, rel);
    const current = read(file);
    if (rel === "hud-plugin/renderer-ui.js" && current.hash !== after.hash) {
      ensure(saveRenderer, "renderer-ui.js changed since upgrade (possibly t3-hud reload). " +
        "Review it first. To keep a private copy and restore the old file, retry --rollback with --save-renderer.");
      renderer = current.data;
    } else {
      ensure(current.hash === after.hash, `File changed since upgrade: ${rel}`);
    }
    ensure(current.mode === after.mode, `File mode changed since upgrade: ${rel}`);
    const saved = read(path.join(backupDir, rel), true);
    ensure((before === null) === (saved === null), `Invalid backup: ${rel}`);
    if (saved) {
      ensure(saved.hash === before.hash && Number.isInteger(before.mode) && before.mode >= 0 && before.mode <= 0o777,
        `Invalid backup: ${rel}`);
      saved.mode = before.mode;
    }
    return { file, before: current, after: saved };
  });
  ensure(JSON.parse(changes.at(-1).after.data).version === manifest.from, "Invalid backup version");
  let savedRenderer;
  if (renderer) {
    savedRenderer = path.join(backupDir, "renderer-ui.saved-" + randomBytes(6).toString("hex") + ".js");
    writeNew(savedRenderer, renderer);
  }
  commit(changes, backupDir);
  return { from: manifest.to, to: manifest.from, backupDir, savedRenderer };
}

function main(args) {
  const saveRenderer = args[0] === "--rollback" && args.at(-1) === "--save-renderer";
  if (saveRenderer) args.pop();
  const allowLive = (args[0] === "--check" || args[0] === "--apply") && args.at(-1) === "--allow-live-hud";
  if (allowLive) args.pop();
  const [action, backup] = args;
  ensure(["--check", "--apply", "--rollback"].includes(action) &&
    (args.length === 1 || (action === "--rollback" && args.length === 2 && backup && !backup.startsWith("-"))), usage);
  ensure(process.env.HOME && path.isAbsolute(process.env.HOME), "An absolute HOME is required");
  const root = path.join(process.env.HOME, ".t3");
  ensure(directory(path.join(root, "hud-plugin")) && directory(path.join(root, "bin")), "Existing HUD required");
  read(path.join(pkg, "scripts/build-hud-update.cjs"));
  const targetVersion = JSON.parse(read(path.join(pkg, "package.json")).data).version;
  ensure(typeof targetVersion === "string" && STABLE_VERSION.test(targetVersion) &&
    compareVersions(targetVersion, MIN_SUPPORTED_FROM) > 0,
    `Expected release package version > ${MIN_SUPPORTED_FROM}`);
  const { HOT_SOURCES, OPTIONAL_HOT_SOURCES, createBundle } = require("./build-hud-update.cjs");
  const sources = { ...HOT_SOURCES, ...OPTIONAL_HOT_SOURCES };
  const names = [...Object.keys(sources).map((name) => "hud-plugin/" + name),
    ...extraFiles.map(([dest]) => dest), "hud-plugin/renderer-ui.js", ...binaries, release];
  return withInstallerLock(root, action === "--check", () => {
    if (action === "--rollback") return rollback(root, names, backup, saveRenderer, targetVersion);
    const before = Object.fromEntries(names.map((rel) => [rel, read(path.join(root, rel), true)]));
    ensure(before[release] && before["hud-plugin/renderer-ui.js"] && before["bin/t3-hud"], "Existing HUD required");
    const from = JSON.parse(before[release].data).version;
    ensure(isSupportedUpgrade(from, targetVersion), `Expected installed HUD >= ${MIN_SUPPORTED_FROM} and < ${targetVersion}`);
    const { version, output } = loadPackage(sources, createBundle, targetVersion);
    if (action === "--check") return { from, to: version };
    const changes = names.map((rel) => ({ rel, file: path.join(root, rel), before: before[rel], after: output[rel] }));
    return apply(root, changes, from, version, allowLive);
  }, allowLive);
}

try {
  console.error("Close T3 Code before applying or rolling back. No services will be restarted or reloaded.");
  console.log(JSON.stringify({ ok: true, ...main(process.argv.slice(2)) }));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
