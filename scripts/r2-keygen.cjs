#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { generateKeyPairSync, randomUUID } = require("node:crypto");
const { parseArgs } = require("node:util");

function generate(outDir, force) {
  const dir = path.resolve(outDir);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  if (!fs.lstatSync(dir).isDirectory()) throw new Error("Expected a private directory");
  if (fs.statSync(dir).mode & 0o077) throw new Error("Use a dedicated directory with mode 0700");
  const privateKeyPath = path.join(dir, "r2-release-signing.key.pem");
  const publicKeyPath = path.join(dir, "r2-release-signing.pub.b64");
  for (const file of [privateKeyPath, publicKeyPath]) {
    const stat = fs.lstatSync(file, { throwIfNoEntry: false });
    if (stat && (!force || !stat.isFile())) throw new Error("Key already exists. Use --force only for intentional rotation.");
  }
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const publicKeyBase64 = Buffer.from(publicKey.export({ format: "jwk" }).x, "base64url").toString("base64");
  const tmp = fs.mkdtempSync(path.join(dir, ".keypair-"));
  try {
    for (const [file, data] of [
      [privateKeyPath, privateKey.export({ format: "pem", type: "pkcs8" })],
      [publicKeyPath, publicKeyBase64 + "\n"],
    ]) {
      const staged = path.join(tmp, randomUUID());
      fs.writeFileSync(staged, data, { flag: "wx", mode: 0o600, flush: true });
      if (force) fs.renameSync(staged, file);
      else fs.linkSync(staged, file); // O_EXCL semantics even with concurrent keygen.
    }
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
  return { ok: true, privateKeyPath, publicKeyBase64 };
}

try {
  const { values } = parseArgs({ options: { "out-dir": { type: "string" }, force: { type: "boolean" } } });
  console.log(JSON.stringify(generate(values["out-dir"] || path.join(os.homedir(), ".t3/private"), values.force)));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
