#!/usr/bin/env node
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const sourceDir = path.dirname(fileURLToPath(import.meta.url));

function resolveHubBin(explicitBin) {
  const homeDir = process.env.HOME || os.homedir();
  const override =
    (typeof explicitBin === "string" && explicitBin.trim()) ||
    (typeof process.env.T3_HUB_BIN === "string" && process.env.T3_HUB_BIN.trim()) ||
    (typeof process.env.T3_HUB_RUST_BIN === "string" && process.env.T3_HUB_RUST_BIN.trim()) ||
    "";
  const candidates = override
    ? [override]
    : [
        path.resolve(sourceDir, "..", "rust", "target", "release", "t3-hub"),
        path.join(sourceDir, "t3-hub"),
        path.join(homeDir, ".t3", "bin", "t3-hub"),
      ];
  for (const cand of candidates) {
    try {
      if (fs.statSync(cand).isFile()) {
        fs.accessSync(cand, fs.constants.X_OK);
        return cand;
      }
    } catch {}
  }
  return null;
}

function runNativeMemoryCommand(command, options = {}) {
  const bin = resolveHubBin(options.hubBin);
  if (!bin) {
    return {
      status: 1,
      result: {
        ok: false,
        state: "unknown",
        code: "RUST_BIN_UNAVAILABLE",
        error: "t3-hub native binary not found; set T3_HUB_BIN or run install.sh",
      },
    };
  }
  const homeDir = options.homeDir || process.env.HOME || os.homedir();
  const hubDir = options.hubDir || process.env.T3_HUB_DIR || "";
  const userdataDir = options.t3UserdataDir || process.env.T3CODE_HOME || "";
  const commonFlags = ["--home", String(homeDir), "--json"];
  if (hubDir) commonFlags.push("--hub-dir", String(hubDir));
  if (userdataDir) commonFlags.push("--t3-userdata-dir", String(userdataDir));

  let subArgs;
  if (command === "setup") {
    subArgs = ["memory", "setup", ...commonFlags];
  } else if (command === "status") {
    subArgs = ["memory", "access", "get", ...commonFlags];
  } else {
    subArgs = [
      "memory",
      "access",
      "set",
      "--enabled",
      command === "enable" ? "true" : "false",
      ...commonFlags,
    ];
  }

  const res = spawnSync(bin, subArgs, {
    encoding: "utf8",
    env: process.env,
    timeout: 15_000,
  });
  if (res.error) {
    return {
      status: 1,
      result: { ok: false, state: "unknown", error: res.error.message || String(res.error) },
    };
  }
  const text = (res.stdout || "").trim();
  if (!text) {
    return {
      status: res.status || 1,
      result: {
        ok: false,
        state: "unknown",
        error: (res.stderr || "").trim() || `t3-hub exited ${res.status}`,
      },
    };
  }
  try {
    const parsed = JSON.parse(text);
    const ok = parsed?.ok !== false && res.status === 0;
    return { status: ok ? 0 : res.status || 1, result: parsed };
  } catch {
    return {
      status: res.status || 1,
      result: {
        ok: false,
        state: "unknown",
        error: (res.stderr || "").trim() || "invalid JSON from t3-hub",
      },
    };
  }
}

function printJson(stdout, value) {
  stdout(JSON.stringify(value) + "\n");
}

export async function main(options = {}) {
  const argv = options.argv ?? process.argv.slice(2);
  const stdout = options.stdout ?? ((text) => process.stdout.write(text));
  const stderr = options.stderr ?? ((text) => process.stderr.write(text));
  if (argv.length === 1 && (argv[0] === "--help" || argv[0] === "-h")) {
    stdout("用法：t3-memory-setup <status | setup | enable | disable>\n");
    return 0;
  }
  if (argv.length !== 1 || !["status", "setup", "enable", "disable"].includes(argv[0])) {
    stderr("用法：t3-memory-setup <status | setup | enable | disable>\n");
    return 2;
  }
  try {
    const command = argv[0];
    if (options.manager) {
      const result =
        command === "status"
          ? options.manager.getAgentAccess()
          : command === "setup"
            ? options.manager.setup()
            : options.manager.setAgentAccess({ enabled: command === "enable" });
      printJson(stdout, result);
      return result?.ok === false ? 1 : 0;
    }
    const { status, result } = runNativeMemoryCommand(command, options);
    printJson(stdout, result);
    return status;
  } catch (err) {
    printJson(stdout, {
      ok: false,
      state: "unknown",
      error: err?.message || "memory_access_unavailable",
    });
    return 1;
  }
}

if (process.argv[1]) {
  try {
    if (fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url))) {
      main().then((code) => process.exit(code));
    }
  } catch {}
}
