#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

function resolveHubBinary() {
  const override = typeof process.env.T3_HUB_BIN === 'string' ? process.env.T3_HUB_BIN.trim() : '';
  if (override) return override;

  const exe = process.platform === 'win32' ? 't3-hub.exe' : 't3-hub';
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const candidates = [
    path.resolve(scriptDir, '..', 'rust', 'target', 'release', exe),
    path.join(os.homedir(), '.t3', 'bin', exe),
  ];
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate;
  }
  return exe;
}

const bin = resolveHubBinary();
const res = spawnSync(bin, ['gate', ...process.argv.slice(2)], { stdio: 'inherit' });

if (res.error) {
  console.error(`t3-gate: failed to execute ${bin}: ${res.error.message}`);
  process.exit(1);
}
if (res.signal) {
  process.kill(process.pid, res.signal);
}
process.exit(res.status ?? 1);
