#!/usr/bin/env node
/**
 * Thin wrapper forwarding to native `t3-hub council` after verifying
 * `capabilities.council === true` on the candidate binary.
 * Supports `T3_HUB_BIN` environment override.
 */
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

function isExecutableFile(filePath) {
  try {
    fs.accessSync(filePath, fs.constants.X_OK);
    return fs.statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function supportsCouncilCapability(binPath) {
  try {
    const probe = spawnSync(binPath, ['version'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
      timeout: 5000,
      env: process.env,
    });
    if (probe.error || probe.status !== 0 || typeof probe.stdout !== 'string') {
      return false;
    }
    const meta = JSON.parse(probe.stdout);
    return Boolean(meta && meta.ok === true && meta.capabilities && meta.capabilities.council === true);
  } catch {
    return false;
  }
}

function resolveCouncilBinary() {
  const override = typeof process.env.T3_HUB_BIN === 'string' ? process.env.T3_HUB_BIN.trim() : '';
  const exe = process.platform === 'win32' ? 't3-hub.exe' : 't3-hub';
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const homeDir = process.env.HOME || os.homedir();

  const candidates = override
    ? [override]
    : [
        path.resolve(scriptDir, '..', 'rust', 'target', 'release', exe),
        path.join(scriptDir, exe),
        path.join(homeDir, '.t3', 'bin', exe),
        path.resolve(scriptDir, '..', 'rust', 'target', 'debug', exe),
        exe,
      ];

  for (const candidate of candidates) {
    const isBareCommand = !path.isAbsolute(candidate) && !candidate.includes(path.sep);
    if (!isBareCommand && !isExecutableFile(candidate)) {
      continue;
    }
    if (supportsCouncilCapability(candidate)) {
      return candidate;
    }
  }
  return null;
}

const bin = resolveCouncilBinary();
if (!bin) {
  const override = typeof process.env.T3_HUB_BIN === 'string' ? process.env.T3_HUB_BIN.trim() : '';
  const message = override
    ? `T3_HUB_BIN "${override}" is not executable or does not advertise capabilities.council === true`
    : 'No t3-hub binary with capabilities.council === true was found';
  process.stdout.write(
    `${JSON.stringify({ ok: false, error: 'COUNCIL_BINARY_UNAVAILABLE', message }, null, 2)}\n`,
  );
  process.exit(2);
}

const res = spawnSync(bin, ['council', ...process.argv.slice(2)], {
  stdio: 'inherit',
  env: process.env,
});

if (res.error) {
  process.stdout.write(
    `${JSON.stringify({
      ok: false,
      error: 'COUNCIL_EXEC_FAILED',
      message: `Failed to execute ${bin}: ${res.error.message}`,
    }, null, 2)}\n`,
  );
  process.exit(2);
}
if (res.signal) {
  process.kill(process.pid, res.signal);
}
process.exit(res.status ?? 1);
