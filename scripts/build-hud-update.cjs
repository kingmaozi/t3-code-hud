#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const path = require("node:path");
const { createHash } = require("node:crypto");
const { wrap } = require("node:module");
const { Script } = require("node:vm");

// Aligned 1-to-1 with `rust/crates/t3-control/src/updater.rs`.
const HOT_SOURCES = Object.freeze({
  "hud-release.cjs": "src/hud-release.cjs",
  "hub-bridge.cjs": "src/hub-bridge.cjs",
  "rust-daemon-bridge.cjs": "src/rust-daemon-bridge.cjs",
  "renderer-base.js": "src/renderer-ui.js",
});

const OPTIONAL_HOT_SOURCES = Object.freeze({
  "bootstrap.cjs": "src/bootstrap.cjs",
  "main-hook.cjs": "src/main-hook.cjs",
  "preload-bridge.cjs": "src/preload-bridge.cjs",
  "hud-cdp-host.cjs": "src/hud-cdp-host.cjs",
  "hud-runtime.cjs": "src/hud-runtime.cjs",
  "hud-config.cjs": "src/hud-config.cjs",
  "hud-health.cjs": "src/hud-health.cjs",
  "rust-memory-bridge.cjs": "src/rust-memory-bridge.cjs",
  "hub-drawer-ui.js": "src/hub-drawer-ui.js",
  "plugins/t3-hub-memory/plugin.json": "plugins/t3-hub-memory/plugin.json",
  "plugins/t3-hub-memory/backend.cjs": "plugins/t3-hub-memory/backend.cjs",
  "plugins/t3-hub-memory/ui.js": "plugins/t3-hub-memory/ui.js",
  "plugins/t3-hub-companion/plugin.json": "plugins/t3-hub-companion/plugin.json",
  "plugins/t3-hub-companion/ui.js": "plugins/t3-hub-companion/ui.js",
});

const TRANSITIONAL_HOT_SOURCES = Object.freeze(
  Object.fromEntries(
    ["hub-update.cjs", "backend.cjs"].map((name) => [name, path.posix.join("src", name)])
  )
);

const STABLE_VERSION = /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/;

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function isAllowedHotSource(name) {
  return (
    Object.prototype.hasOwnProperty.call(HOT_SOURCES, name) ||
    Object.prototype.hasOwnProperty.call(OPTIONAL_HOT_SOURCES, name) ||
    Object.prototype.hasOwnProperty.call(TRANSITIONAL_HOT_SOURCES, name)
  );
}

function validateBundle(bundle, expectedVersion) {
  if (
    !bundle ||
    bundle.schema !== 1 ||
    !STABLE_VERSION.test(String(expectedVersion || "")) ||
    bundle.version !== expectedVersion ||
    !bundle.files ||
    typeof bundle.files !== "object" ||
    Array.isArray(bundle.files)
  ) {
    throw new Error("HUD update bundle metadata failed validation");
  }
  const names = Object.keys(bundle.files);
  if (!names.every((name) => isAllowedHotSource(name))) {
    throw new Error("HUD update bundle contains non-whitelisted file");
  }
  for (const requiredName of Object.keys(HOT_SOURCES)) {
    if (!Object.prototype.hasOwnProperty.call(bundle.files, requiredName)) {
      throw new Error(`HUD update bundle missing required file: ${requiredName}`);
    }
  }
  for (const name of names) {
    const code = bundle.files[name];
    if (typeof code !== "string" || !code.trim()) {
      throw new Error(`HUD update bundle contains empty file: ${name}`);
    }
    if (name.endsWith(".json")) {
      const parsed = JSON.parse(code);
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        throw new Error(`HUD update bundle contains invalid JSON: ${name}`);
      }
    } else {
      new Script(name.endsWith(".cjs") ? wrap(code) : code, { filename: name });
    }
  }
  return bundle;
}

function createBundle(
  sourceDir,
  { includeOptional = true, includeTransitional = false, transition = false } = {}
) {
  const { version } = JSON.parse(fs.readFileSync(path.join(sourceDir, "package.json"), "utf8"));
  const files = Object.fromEntries(
    Object.entries(HOT_SOURCES).map(([name, rel]) => [
      name,
      fs.readFileSync(path.join(sourceDir, rel), "utf8"),
    ])
  );
  if (transition) {
    for (const [name, rel] of Object.entries(TRANSITIONAL_HOT_SOURCES)) {
      const full = path.join(sourceDir, rel);
      if (fs.existsSync(full)) {
        files[name] = fs.readFileSync(full, "utf8");
      }
    }
    return validateBundle({ schema: 1, version, files }, version);
  }
  if (includeOptional) {
    for (const [name, rel] of Object.entries(OPTIONAL_HOT_SOURCES)) {
      const full = path.join(sourceDir, rel);
      if (fs.existsSync(full)) {
        files[name] = fs.readFileSync(full, "utf8");
      }
    }
  }
  if (includeTransitional) {
    for (const [name, rel] of Object.entries(TRANSITIONAL_HOT_SOURCES)) {
      const full = path.join(sourceDir, rel);
      if (fs.existsSync(full)) {
        files[name] = fs.readFileSync(full, "utf8");
      }
    }
  }
  return validateBundle({ schema: 1, version, files }, version);
}

const USAGE = [
  "Usage:",
  "  node scripts/build-hud-update.cjs <output-file>",
  "  node scripts/build-hud-update.cjs --transition <output-file>",
  "  node scripts/build-hud-update.cjs --core-only <output-file>",
].join("\n");

if (require.main === module) {
  const args = process.argv.slice(2);
  let transition = false;
  let coreOnly = false;
  const positional = [];
  let invalidFlag = null;
  for (const arg of args) {
    if (arg === "--transition") {
      transition = true;
    } else if (arg === "--core-only") {
      coreOnly = true;
    } else if (arg.startsWith("-")) {
      invalidFlag = arg;
      break;
    } else {
      positional.push(arg);
    }
  }

  const output = positional.length === 1 ? positional[0] : null;
  if (invalidFlag || !output) {
    if (invalidFlag) console.error(`Unknown option: ${invalidFlag}`);
    console.error(USAGE);
    process.exitCode = 1;
  } else {
    const bundle = createBundle(path.join(__dirname, ".."), {
      includeOptional: !coreOnly && !transition,
      transition,
    });
    const bytes = Buffer.from(JSON.stringify(bundle) + "\n");
    fs.writeFileSync(output, bytes, { flag: "wx" });
    const count = Object.keys(bundle.files).length;
    const mode = transition ? `transition-${count}` : coreOnly ? `core-${count}` : `full-${count}`;
    console.log(`v${bundle.version} ${bytes.length} bytes (${mode}) sha256:${sha256(bytes)}`);
  }
}

module.exports = {
  HOT_SOURCES,
  OPTIONAL_HOT_SOURCES,
  TRANSITIONAL_HOT_SOURCES,
  isAllowedHotSource,
  sha256,
  validateBundle,
  createBundle,
};
