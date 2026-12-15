#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const path = require("node:path");
const os = require("node:os");
const { parseArgs } = require("node:util");
const { createHmac, createPrivateKey, createPublicKey, sign, verify } = require("node:crypto");
const { execFileSync } = require("node:child_process");
const { createBundle, sha256 } = require("./build-hud-update.cjs");

const PRIVATE = path.join(os.homedir(), ".t3/private");
const RELEASE_CACHE = "public, max-age=31536000, immutable";
const MANIFEST_CACHE = "no-cache, no-store, must-revalidate";
const VERSION = /^(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})\.(0|[1-9]\d{0,6})$/;

function canonicalJson(value) {
  if (Array.isArray(value)) return "[" + value.map(canonicalJson).join(",") + "]";
  if (value && typeof value === "object") {
    const keys = Object.keys(value).sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
    return "{" + keys.map(k => JSON.stringify(k) + ":" + canonicalJson(value[k])).join(",") + "}";
  }
  if (typeof value === "number" && !Number.isSafeInteger(value)) throw new Error("Unsafe manifest number");
  return JSON.stringify(value);
}

function options(args, env) {
  const strings = ["config", "bucket", "public-base-url", "account-id", "channel", "min-native-version",
    "private-key-path", "upload-mode", "out-dir", "source-dir", "archive", "full-archive", "notes"];
  const { values } = parseArgs({ args, options: {
    ...Object.fromEntries(strings.map(k => [k, { type: "string" }])),
    "dry-run": { type: "boolean" }, "no-hot": { type: "boolean" },
  } });
  const explicit = values.config ?? env.R2_RELEASE_CONFIG;
  const file = explicit ?? path.join(PRIVATE, "r2-release.json");
  const cfg = explicit || fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, "utf8")) : {};
  const get = name => {
    const flag = name.replace(/[A-Z]/g, c => "-" + c.toLowerCase());
    return values[flag] ?? env["R2_" + flag.replaceAll("-", "_").toUpperCase()] ?? cfg[name];
  };
  const base = get("publicBaseUrl");
  if (typeof base !== "string" || !/^https:\/\/[^/?#@\s\\]+(?:\/[\w.\/-]*)?$/.test(base)
      || base.split("/").some(s => s === "." || s === "..")) throw new Error("Expected a public HTTPS feed base URL");
  const url = new URL(base);
  if (url.port === "0" || url.username || url.password) throw new Error("Invalid public URL");
  const channel = get("channel") ?? "stable";
  const uploadMode = get("uploadMode") ?? "none";
  if (!["stable", "beta"].includes(channel)) throw new Error("Invalid release channel");
  if (!["wrangler", "s3", "none"].includes(uploadMode)) throw new Error("Invalid upload mode");
  const upload = !values["dry-run"] && uploadMode !== "none";
  const bucket = get("bucket");
  if (upload && !/^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$/.test(bucket ?? "")) throw new Error("Invalid R2 bucket");
  const key = get("privateKeyPath") ?? path.join(PRIVATE, "r2-release-signing.key.pem");
  const keyBase = values["private-key-path"] != null ? process.cwd() : path.dirname(file);
  return {
    bucket, upload, uploadMode, channel, accountId: get("accountId"),
    origin: url.origin, prefix: url.pathname.replace(/\/+$/, "").slice(1),
    key: key.startsWith("~/") ? path.join(os.homedir(), key.slice(2)) : path.resolve(keyBase, key),
    out: get("outDir"), source: get("sourceDir") ?? path.join(__dirname, ".."),
    archive: get("archive") ?? get("fullArchive"), hot: !values["no-hot"],
    minimum: get("minNativeVersion"), notes: get("notes") ?? "",
  };
}

function signManifest(manifest, keyPath) {
  const stat = fs.lstatSync(keyPath);
  if (!stat.isFile() || (stat.mode & 0o077)) throw new Error("Use a private signing key with mode 0600");
  const key = createPrivateKey(fs.readFileSync(keyPath));
  if (key.asymmetricKeyType !== "ed25519") throw new Error("Expected Ed25519 signing key");
  const payload = Buffer.from(canonicalJson(manifest));
  const signature = sign(null, payload, key);
  if (!verify(null, payload, createPublicKey(key), signature)) throw new Error("Signature self-check failed");
  return { ...manifest, signature: signature.toString("base64") };
}

function s3Request(config, item, env, now) {
  const { R2_ACCESS_KEY_ID: id, R2_SECRET_ACCESS_KEY: secret } = env;
  if (!id || !secret || !/^[a-f0-9]{32}$/i.test(config.accountId ?? "")) throw new Error("Missing R2 credentials or invalid account ID");
  const host = config.accountId + ".r2.cloudflarestorage.com";
  const uri = "/" + config.bucket + "/" + item.key;
  const date = now.toISOString().replace(/[:-]|\.\d{3}/g, "");
  const day = date.slice(0, 8);
  const scope = day + "/auto/s3/aws4_request";
  const headers = {
    "cache-control": item.cache, "content-type": item.type, host,
    "x-amz-content-sha256": item.digest, "x-amz-date": date,
  };
  const names = Object.keys(headers).sort();
  const signed = names.join(";");
  const canonical = ["PUT", uri, "", names.map(k => k + ":" + headers[k] + "\n").join(""), signed, item.digest].join("\n");
  const message = ["AWS4-HMAC-SHA256", date, scope, sha256(canonical)].join("\n");
  const hmac = (key, text) => createHmac("sha256", key).update(text).digest();
  const signingKey = [day, "auto", "s3", "aws4_request"].reduce(hmac, "AWS4" + secret);
  headers.authorization = "AWS4-HMAC-SHA256 Credential=" + id + "/" + scope +
    ", SignedHeaders=" + signed + ", Signature=" + hmac(signingKey, message).toString("hex");
  return { url: "https://" + host + uri, headers };
}

async function upload(config, item, env) {
  if (config.uploadMode === "wrangler") {
    execFileSync("wrangler", ["r2", "object", "put", config.bucket + "/" + item.key,
      "--file", item.file, "--content-type", item.type, "--cache-control", item.cache, "--remote"],
      { stdio: "ignore", timeout: 180000 });
  } else {
    const { url, headers } = s3Request(config, item, env, new Date());
    const response = await fetch(url, { method: "PUT", headers, body: item.bytes,
      redirect: "error", signal: AbortSignal.timeout(180000) });
    await response.body?.cancel();
    if (!response.ok) throw new Error("R2 upload failed (HTTP " + response.status + ")");
  }
}

async function publish(args, env = process.env) {
  const config = options(args, env);
  const { version } = JSON.parse(fs.readFileSync(path.join(config.source, "package.json"), "utf8"));
  const minNativeVersion = config.minimum ?? version;
  if (![version, minNativeVersion].every(v => typeof v === "string" && VERSION.test(v))
      || typeof config.notes !== "string") throw new Error("Invalid release metadata");
  const manifest = { schema: 2, channel: config.channel, version, publishedAt: new Date().toISOString(),
    minNativeVersion, notes: config.notes };
  const objects = [];
  function add(relative, bytes, limit, cache = RELEASE_CACHE) {
    if (!bytes.length || bytes.length > limit) throw new Error("Invalid object size for " + relative);
    const key = config.prefix ? config.prefix + "/" + relative : relative;
    const digest = sha256(bytes);
    const type = relative.endsWith(".json") ? "application/json" : "application/gzip";
    objects.push({ key, bytes, digest, type, cache });
    return { url: config.origin + "/" + key, bytes: bytes.length, sha256: digest };
  }
  const dir = "releases/v" + version + "/";
  if (config.hot) {
    const bundle = createBundle(config.source);
    if (bundle.version !== version) throw new Error("Source version changed during packaging");
    manifest.hotBundle = add(dir + "t3-hub-update.json", Buffer.from(JSON.stringify(bundle) + "\n"), 4 * 1024 * 1024);
  }
  if (config.archive) {
    const name = "t3-hub-v" + version + "-darwin-arm64.tar.gz";
    const stat = fs.lstatSync(config.archive);
    if (path.basename(config.archive) !== name || !stat.isFile() || stat.size > 64 * 1024 * 1024) {
      throw new Error("Expected " + name + " (max 64 MiB)");
    }
    manifest.fullArchive = { "darwin-arm64": add(dir + name, fs.readFileSync(config.archive), 64 * 1024 * 1024) };
  }
  if (!objects.length) throw new Error("No assets to publish");
  const signed = signManifest(manifest, config.key);
  add("channels/" + config.channel + "/latest.json", Buffer.from(JSON.stringify(signed, null, 2) + "\n"),
    256 * 1024, MANIFEST_CACHE);
  const outDir = config.out ? path.resolve(config.out) : fs.mkdtempSync(path.join(os.tmpdir(), "t3-r2-release-"));
  fs.mkdirSync(outDir, { recursive: true, mode: 0o700 });
  for (const item of objects) {
    item.file = path.join(outDir, path.basename(item.key));
    fs.writeFileSync(item.file, item.bytes, { flag: "wx", mode: 0o600 });
  }
  // The channel pointer is published last, only after every asset PUT succeeded.
  if (config.upload) for (const item of objects) await upload(config, item, env);
  return { ok: true, outDir, version, channel: config.channel, uploaded: config.upload,
    objects: objects.map(item => ({ key: item.key, bytes: item.bytes.length, sha256: item.digest })) };
}

module.exports = { canonicalJson, publish, s3Request };
if (require.main === module) {
  publish(process.argv.slice(2)).then(result => console.log(JSON.stringify(result))).catch(error => {
    // Never echo a raw HTTP response, key material, or a config parse excerpt.
    console.error(error instanceof SyntaxError ? "Invalid JSON or source syntax" : error.message);
    process.exitCode = 1;
  });
}
