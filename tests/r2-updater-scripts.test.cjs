"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const crypto = require("node:crypto");
const { spawnSync } = require("node:child_process");
const { canonicalJson, publish } = require("../scripts/r2-publish-release.cjs");
const { createBundle, sha256 } = require("../scripts/build-hud-update.cjs");
const root = path.resolve(__dirname, "..");
const { version } = require("../package.json");

function sandbox(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "r2-updater-"));
  t.after(() => fs.rmSync(dir, { force: true, recursive: true }));
  const env = { PATH: process.env.PATH, HOME: dir };
  const run = (script, args) => spawnSync(process.execPath, [path.join(root, "scripts", script), ...args],
    { cwd: dir, encoding: "utf8", env });
  const keygen = (...args) => run("r2-keygen.cjs", ["--out-dir", dir, ...args]);
  const cli = (...args) => run("r2-publish-release.cjs", ["--config", path.join(dir, "config.json"), ...args]);
  const generated = keygen();
  assert.equal(generated.status, 0, generated.stderr);
  const keys = JSON.parse(generated.stdout);
  const config = { bucket: "test-updates", publicBaseUrl: "https://updates.example.com/hud/",
    minNativeVersion: "1.0.0", privateKeyPath: keys.privateKeyPath, uploadMode: "wrangler" };
  fs.writeFileSync(path.join(dir, "config.json"), JSON.stringify(config));
  return { dir, env, run, keygen, cli, config, keys };
}

test("keygen writes a private Ed25519 pair and refuses accidental rotation", t => {
  const { dir, keys, keygen } = sandbox(t);
  const { privateKeyPath, publicKeyBase64 } = keys;
  assert.equal(fs.statSync(dir).mode & 0o777, 0o700);
  assert.equal(fs.statSync(privateKeyPath).mode & 0o777, 0o600);
  assert.equal(fs.readFileSync(path.join(dir, "r2-release-signing.pub.b64"), "utf8").trim(), publicKeyBase64);
  assert.equal(Buffer.from(publicKeyBase64, "base64").length, 32);
  const original = fs.readFileSync(privateKeyPath);
  assert.equal(crypto.createPrivateKey(original).asymmetricKeyType, "ed25519");
  assert.notEqual(keygen().status, 0);
  assert.deepEqual(fs.readFileSync(privateKeyPath), original);
  assert.notEqual(JSON.parse(keygen("--force").stdout).publicKeyBase64, publicKeyBase64);
  assert.equal(fs.statSync(privateKeyPath).mode & 0o777, 0o600);
});

test("relative signing keys use the config directory or the CLI working directory", t => {
  const { dir, run, config, keys } = sandbox(t);
  const key = path.basename(keys.privateKeyPath);
  fs.mkdirSync(path.join(dir, "settings"));
  const file = path.join(dir, "settings", "config.json");
  fs.writeFileSync(file, JSON.stringify({ ...config, privateKeyPath: "../" + key }));
  const args = ["--dry-run", "--config", file, "--out-dir"];
  const fromConfig = run("r2-publish-release.cjs", [...args, "from-config"]);
  assert.equal(fromConfig.status, 0, fromConfig.stderr);
  fs.writeFileSync(file, JSON.stringify({ ...config, privateKeyPath: "missing.pem" }));
  const fromCli = run("r2-publish-release.cjs", [...args, "from-cli", "--private-key-path", key]);
  assert.equal(fromCli.status, 0, fromCli.stderr);
});

test("dry-run signs exact v1 and archive bytes and rejects every mutation", t => {
  const { dir, cli, keys, env } = sandbox(t);
  env.PATH = dir; // A real wrangler invocation would fail.
  const archive = path.join(dir, "t3-hub-v" + version + "-darwin-arm64.tar.gz");
  fs.writeFileSync(archive, "opaque archive test bytes");
  const out = path.join(dir, "out");
  const result = cli("--archive", archive, "--dry-run", "--channel", "beta", "--out-dir", out, "--notes", "升级 🦀\n");
  assert.equal(result.status, 0, result.stderr);
  const summary = JSON.parse(result.stdout);
  assert.equal(summary.uploaded, false);
  assert.equal(summary.objects.at(-1).key, "hud/channels/beta/latest.json");
  const { signature, ...manifest } = JSON.parse(fs.readFileSync(path.join(out, "latest.json")));
  assert.equal(manifest.schema, 2);
  assert.equal(manifest.version, version);
  assert.equal(manifest.channel, "beta");
  const bundle = fs.readFileSync(path.join(out, "t3-hub-update.json"));
  assert.deepEqual(JSON.parse(bundle), createBundle(root));
  assert.deepEqual(manifest.hotBundle, { url: "https://updates.example.com/hud/releases/v" + version + "/t3-hub-update.json",
    bytes: bundle.length, sha256: sha256(bundle) });
  const full = manifest.fullArchive["darwin-arm64"];
  assert.equal(full.sha256, sha256(fs.readFileSync(archive)));
  assert.equal(full.bytes, fs.statSync(archive).size);
  const key = crypto.createPublicKey({ format: "jwk", key: { kty: "OKP", crv: "Ed25519",
    x: Buffer.from(keys.publicKeyBase64, "base64").toString("base64url") } });
  const verify = data => crypto.verify(null, Buffer.from(canonicalJson(data)), key, Buffer.from(signature, "base64"));
  assert.equal(verify(manifest), true);
  for (const mutate of [
    m => m.version += ".1", m => m.hotBundle.sha256 = "0".repeat(64),
    m => m.hotBundle.url += "/other", m => m.channel = "stable", m => m.notes = "different",
    m => m.fullArchive["darwin-arm64"].bytes++, m => m.extra = true,
  ]) {
    const data = structuredClone(manifest);
    mutate(data);
    assert.equal(verify(data), false);
  }
  assert.equal(canonicalJson({ z: [1, { b: 2, a: 1 }], 2: "b", 10: "a" }),
    '{"10":"a","2":"b","z":[1,{"a":1,"b":2}]}');
});

test("Wrangler uploads immutable assets before the uncached channel pointer", t => {
  const { dir, env, cli } = sandbox(t);
  env.PATH = dir + path.delimiter + env.PATH;
  const log = path.join(dir, "calls");
  fs.writeFileSync(path.join(dir, "wrangler"), '#!/bin/sh\necho "$@" >> "$HOME/calls"\n', { mode: 0o700 });
  const result = cli("--out-dir", path.join(dir, "out"));
  assert.equal(result.status, 0, result.stderr);
  const calls = fs.readFileSync(log, "utf8").trim().split("\n");
  assert.equal(calls.length, 2);
  assert.match(calls[0], /^r2 object put test-updates\/hud\/releases\/v.*--cache-control public, max-age=31536000, immutable --remote$/);
  assert.match(calls[1], /channels\/stable\/latest.json .*--cache-control no-cache, no-store, must-revalidate --remote$/);
});

test("S3 PUT signs payload and cache policy, blocks redirects and stops before latest on failure", async t => {
  const { dir, env } = sandbox(t);
  env.R2_ACCOUNT_ID = "0".repeat(32);
  env.R2_ACCESS_KEY_ID = crypto.randomUUID();
  env.R2_SECRET_ACCESS_KEY = crypto.randomUUID();
  const args = ["--config", path.join(dir, "config.json"), "--upload-mode", "s3"];
  const calls = [];
  const mock = t.mock.method(globalThis, "fetch", async (url, req) => {
    calls.push({ url, req });
    return new Response(null, { status: 503 });
  });
  await assert.rejects(publish([...args, "--out-dir", path.join(dir, "failed")], env), /503/);
  assert.equal(calls.length, 1);
  mock.mock.mockImplementation(async (url, req) => {
    calls.push({ url, req });
    return new Response(null, { status: 200 });
  });
  const result = await publish([...args, "--out-dir", path.join(dir, "ok")], env);
  assert.equal(result.uploaded, true);
  assert.equal(calls.length, 3);
  assert.match(calls.at(-1).url, /\/test-updates\/hud\/channels\/stable\/latest.json$/);
  for (const { req } of calls) {
    assert.equal(req.redirect, "error");
    assert.equal(req.method, "PUT");
    assert.equal(req.headers["x-amz-content-sha256"], sha256(req.body));
    assert.match(req.headers.authorization, /\/auto\/s3\/aws4_request, SignedHeaders=cache-control;content-type;host;x-amz-content-sha256;x-amz-date, Signature=[a-f0-9]{64}$/);
  }
  assert.ok(!JSON.stringify(result).includes(env.R2_SECRET_ACCESS_KEY));
});

test("invalid channel, userinfo, cleartext URL and asset-free publication fail locally", t => {
  const { cli } = sandbox(t);
  for (const args of [["--channel", "nightly"], ["--public-base-url", "https://user@example.com"],
    ["--public-base-url", "http://example.com"], ["--no-hot"]]) {
    assert.notEqual(cli("--dry-run", ...args).status, 0);
  }
});
