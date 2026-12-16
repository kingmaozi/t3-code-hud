"use strict";

const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");
const { test } = require("node:test");

const REPO = path.resolve(__dirname, "..");
const RENDERER = fs.readFileSync(path.join(REPO, "src", "renderer-ui.js"), "utf8");
const DAEMON_TOKEN = "daemon-token-xyz";

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function waitFor(predicate, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    try {
      const value = await predicate();
      if (value) return value;
    } catch (err) {
      lastError = err;
    }
    await sleep(25);
  }
  throw new Error(`Timed out waiting for ${label}${lastError ? `: ${lastError.message}` : ""}`);
}

function stubDaemonScript() {
  return [
    `#!${process.execPath}`,
    'const fs = require("node:fs");',
    "const server = require(\"node:http\").createServer((req, res) => {",
    '  if (req.url === "/events") {',
    '    fs.appendFileSync(process.env.STUB_CALLS, JSON.stringify({ method: req.method, url: req.url, tokenOk: req.headers["x-t3-hud-token"] === "daemon-token-xyz", lastEventId: req.headers["last-event-id"] || null }) + "\\n");',
    '    if (req.headers["last-event-id"] === "partial-502") {',
    '      res.writeHead(502, { "Content-Type": "application/json", "Transfer-Encoding": "chunked" });',
    '      res.write("{\\"partial\\":");',
    '      setTimeout(() => req.socket.destroy(), 30);',
    '      return;',
    '    }',
    '    res.writeHead(200, { "Content-Type": "text/event-stream", "Cache-Control": "no-cache" });',
    '    res.write("event: ready\\ndata: {\\"ok\\":true}\\n\\n");',
    '    res.write("id: 41\\nevent: telemetry:changed\\ndata: {}\\n\\n");',
    '    res.on("close", () => fs.appendFileSync(process.env.STUB_CLOSED, "closed\\n"));',
    "    return;",
    "  }",
    '  let body = "";',
    '  req.on("data", (c) => { body += c; });',
    '  req.on("end", () => { res.writeHead(200, { "Content-Type": "application/json" }); res.end(JSON.stringify({ ok: true })); });',
    "});",
    'server.listen(0, "127.0.0.1", () => console.log(JSON.stringify({ ok: true, pid: process.pid, url: "http://127.0.0.1:" + server.address().port, token: "daemon-token-xyz", socketPath: "unused" })));',
    "",
  ].join("\n");
}

function httpRequest({ method = "GET", url, headers = {} }) {
  return new Promise((resolve, reject) => {
    const req = http.request(url, { method, headers }, (res) => {
      const chunks = [];
      res.on("data", (c) => chunks.push(c));
      res.on("end", () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks).toString("utf8") }));
    });
    req.on("error", reject);
    req.end();
  });
}

function readUntil(req, needle, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    let text = "";
    const timer = setTimeout(() => reject(new Error(`Timed out waiting for "${needle}" in SSE body: ${text}`)), timeoutMs);
    req.on("response", (res) => {
      res.on("data", (c) => {
        text += c.toString("utf8");
        if (text.includes(needle)) {
          clearTimeout(timer);
          resolve({ res, text });
        }
      });
    });
    req.on("error", (err) => { clearTimeout(timer); reject(err); });
  });
}

async function spawnBridge(t, { rustBin }) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "t3-sse-bridge-")));
  const stub = path.join(root, "stub-daemon");
  fs.writeFileSync(stub, stubDaemonScript(), { mode: 0o700 });
  const callsFile = path.join(root, "daemon-calls.ndjson");
  const closedFile = path.join(root, "daemon-closed.log");
  const hudDir = path.join(root, "hud-plugin");
  const child = spawn(process.execPath, [path.join(REPO, "src", "hub-bridge.cjs")], {
    env: {
      ...process.env,
      HOME: root,
      T3_HUD_DIR: hudDir,
      T3_HUB_DIR: path.join(root, "hub"),
      T3_HUB_RUST_BIN: rustBin === null ? stub : rustBin,
      T3_HUB_RUST_RUN_DIR: path.join(root, "daemon-run"),
      T3_ALLOWED_LOOPBACK_ORIGIN: "http://127.0.0.1:9999",
      STUB_CALLS: callsFile,
      STUB_CLOSED: closedFile,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stderr = "";
  child.stderr.on("data", (c) => { stderr += c; });
  child.stdout.on("data", () => {});
  const bridgeFile = path.join(hudDir, "run", "hub-bridge.json");
  const record = await waitFor(() => {
    if (!fs.existsSync(bridgeFile)) return null;
    return JSON.parse(fs.readFileSync(bridgeFile, "utf8"));
  }, 8000, `bridge record (stderr: ${stderr})`).catch((err) => {
    throw new Error(`${err.message}; bridge stderr: ${stderr}`);
  });
  t.after(async () => {
    if (child.exitCode === null) {
      child.kill("SIGTERM");
      await Promise.race([
        new Promise((resolve) => child.once("exit", resolve)),
        sleep(3000).then(() => { try { child.kill("SIGKILL"); } catch {} }),
      ]);
    }
    fs.rmSync(root, { recursive: true, force: true });
  });
  return { root, record, callsFile, closedFile, bridgeFile };
}

function readLines(file) {
  if (!fs.existsSync(file)) return [];
  return fs.readFileSync(file, "utf8").trim().split("\n").filter(Boolean);
}

test("bridge GET /events proxies SSE with auth, Last-Event-ID, CORS and disconnect cleanup", async (t) => {
  const { record, callsFile, closedFile, bridgeFile } = await spawnBridge(t, { rustBin: null });
  assert.deepEqual(Object.keys(record).sort(), ["desktopOrigin", "loopbackOrigin", "pid", "token", "url", "watchPid"]);

  const preflight = await httpRequest({
    method: "OPTIONS",
    url: record.url + "/events",
    headers: { Origin: "http://127.0.0.1:9999", "Access-Control-Request-Method": "GET" },
  });
  assert.equal(preflight.status, 204);
  assert.match(preflight.headers["access-control-allow-methods"] || "", /\bGET\b/);
  assert.match(preflight.headers["access-control-allow-headers"] || "", /Last-Event-ID/);

  const forbidden = await httpRequest({ url: record.url + "/events" });
  assert.equal(forbidden.status, 403);

  const req = http.get(record.url + "/events", {
    headers: { "X-T3-Hud-Token": record.token, "Last-Event-ID": "7", Origin: "http://127.0.0.1:9999" },
  });
  const { res, text } = await readUntil(req, "telemetry:changed");
  assert.equal(res.statusCode, 200);
  assert.match(res.headers["content-type"] || "", /text\/event-stream/);
  assert.match(text, /event: ready/);
  assert.match(text, /id: 41/);
  assert.ok(!text.includes(DAEMON_TOKEN), "daemon token must never reach the renderer");
  assert.ok(!fs.readFileSync(bridgeFile, "utf8").includes(DAEMON_TOKEN), "daemon token must not be written to hub-bridge.json");

  await waitFor(() => {
    const lines = readLines(callsFile).map((l) => JSON.parse(l));
    return lines.find((l) => l.lastEventId === "7") || null;
  }, 3000, "daemon /events call record");
  const call = readLines(callsFile).map((l) => JSON.parse(l)).find((l) => l.lastEventId === "7");
  assert.equal(call.tokenOk, true, "bridge must inject the daemon token upstream");
  assert.equal(call.method, "GET");

  req.destroy();
  await waitFor(() => readLines(closedFile).length > 0, 3000, "upstream SSE socket destroyed on client disconnect");
});

test("bridge GET /events /reload dispose terminates downstream res and cleans up upstream", async (t) => {
  const { record } = await spawnBridge(t, { rustBin: null });
  const req = http.get(record.url + "/events", {
    headers: { "X-T3-Hud-Token": record.token, Origin: "http://127.0.0.1:9999" },
  });
  const { res } = await readUntil(req, "telemetry:changed");
  let downstreamClosed = false;
  res.on("end", () => { downstreamClosed = true; });
  res.on("close", () => { downstreamClosed = true; });
  res.on("error", () => { downstreamClosed = true; });
  req.on("error", () => { downstreamClosed = true; });

  const reload = await httpRequest({
    method: "POST",
    url: record.url + "/reload",
    headers: { "X-T3-Hud-Token": record.token, "Content-Type": "application/json" },
  });
  assert.equal(reload.status, 200);
  await waitFor(() => downstreamClosed, 3000, "downstream SSE response terminated on /reload");
  // Proxy registry drained: a fresh /events after /reload respawns the daemon and streams again.
  const req2 = http.get(record.url + "/events", {
    headers: { "X-T3-Hud-Token": record.token, Origin: "http://127.0.0.1:9999" },
  });
  const second = await readUntil(req2, "telemetry:changed");
  assert.equal(second.res.statusCode, 200);
  req2.destroy();
});

test("bridge GET /events non-200 upstream error after partial body terminates downstream res", async (t) => {
  const { record } = await spawnBridge(t, { rustBin: null });
  let statusCode = 0;
  let body = "";
  let terminated = false;
  const req = http.get(record.url + "/events", {
    headers: { "X-T3-Hud-Token": record.token, "Last-Event-ID": "partial-502" },
  });
  req.on("response", (res) => {
    statusCode = res.statusCode;
    res.on("data", (c) => { body += c.toString("utf8"); });
    res.on("end", () => { terminated = true; });
    res.on("close", () => { terminated = true; });
    res.on("error", () => { terminated = true; });
  });
  req.on("error", () => { terminated = true; });
  await waitFor(() => terminated, 3000, "downstream response terminated after partial non-200 upstream error");
  assert.equal(statusCode, 502);
  assert.equal(body, '{"partial":');
});

test("bridge GET /events returns 503 JSON when the Rust daemon binary is unavailable", async (t) => {
  const { record } = await spawnBridge(t, { rustBin: "/nonexistent/t3-hub" });
  const res = await httpRequest({
    url: record.url + "/events",
    headers: { "X-T3-Hud-Token": record.token },
  });
  assert.equal(res.status, 503);
  const body = JSON.parse(res.body);
  assert.equal(body.ok, false);
  assert.equal(body.code, "RUST_DAEMON_UNAVAILABLE");
  assert.ok(!res.body.includes(DAEMON_TOKEN));
});

test("rust-daemon-bridge openEvents injects the daemon token and sanitizes Last-Event-ID", async (t) => {
  const { createRustDaemonBridge } = require("../src/rust-daemon-bridge.cjs");
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "t3-sse-open-")));
  const stub = path.join(root, "stub-daemon");
  fs.writeFileSync(stub, stubDaemonScript(), { mode: 0o700 });
  const callsFile = path.join(root, "calls.ndjson");
  const closedFile = path.join(root, "closed.log");
  process.env.STUB_CALLS = callsFile;
  process.env.STUB_CLOSED = closedFile;
  const bridge = createRustDaemonBridge({
    binaryPath: stub,
    hubDir: root,
    runDir: path.join(root, "run"),
    socketPath: path.join(root, "run", "hubd.sock"),
  });
  t.after(async () => {
    await bridge.dispose();
    delete process.env.STUB_CALLS;
    delete process.env.STUB_CLOSED;
    fs.rmSync(root, { recursive: true, force: true });
  });
  const { req, res } = await bridge.openEvents({ lastEventId: "9\r\nInjected: x" });
  assert.equal(res.statusCode, 200);
  const text = await new Promise((resolve, reject) => {
    let buf = "";
    res.on("data", (c) => {
      buf += c.toString("utf8");
      if (buf.includes("telemetry:changed")) resolve(buf);
    });
    res.on("error", reject);
  });
  assert.match(text, /id: 41/);
  const call = readLines(callsFile).map((l) => JSON.parse(l))[0];
  assert.equal(call.tokenOk, true);
  assert.equal(call.lastEventId, "9Injected: x", "CR/LF must be stripped from Last-Event-ID");
  req.destroy();
});

// ---------- renderer SSE client (bundled slices) ----------

function sliceBetween(start, end) {
  const first = RENDERER.indexOf(start);
  assert.ok(first >= 0, `missing slice start ${start}`);
  const last = RENDERER.indexOf(end, first);
  assert.ok(last > first, `missing slice end ${end}`);
  return RENDERER.slice(first, last);
}

function makeSseContext(extra = {}) {
  const dispatched = [];
  const sandbox = {
    console,
    setTimeout,
    clearTimeout,
    CustomEvent,
    TextDecoder,
    AbortController,
    document: { hidden: false },
    window: {
      dispatchEvent(ev) { dispatched.push(ev); return true; },
    },
    ...extra,
  };
  sandbox.window.__t3HubSidecarBridge = { url: "http://127.0.0.1:1234", token: "bridge-token" };
  const ctx = vm.createContext(sandbox);
  const code = sliceBetween("function createSseFrameParser(", "// src/renderer/lifecycle.ts") +
    "\nthis.createSseFrameParser = createSseFrameParser; this.startHudSseClient = startHudSseClient;";
  vm.runInContext(code, ctx);
  return { ctx, dispatched };
}

test("SSE frame parser handles split chunks, CRLF, comments, multi-line data and id tracking", () => {
  const { ctx } = makeSseContext();
  const events = [];
  const parser = ctx.createSseFrameParser((ev) => events.push(ev));
  parser.feed("id: 1\nev");
  parser.feed("ent: telemetry:changed\nda");
  parser.feed('ta: {"a":1}\n\n');
  parser.feed(": keepalive\n\nid: 2\r\nevent: quota:updated\r\ndata: first\r\ndata: second\r\n\r\n");
  parser.feed("event: plan:changed\ndata: not-json\n\n");
  assert.equal(events.length, 3);
  assert.deepEqual(JSON.parse(JSON.stringify({ id: events[0].id, event: events[0].event, data: events[0].data })), { id: "1", event: "telemetry:changed", data: { a: 1 } });
  assert.equal(events[1].id, "2");
  assert.equal(events[1].event, "quota:updated");
  assert.equal(events[1].rawData, "first\nsecond");
  assert.equal(events[2].id, "2", "frames without id retain the last event id");
  assert.equal(events[2].data, "not-json");
  assert.equal(parser.getLastEventId(), "2");
});

test("SSE frame parser discards incomplete frames on flush without dispatching or committing id", () => {
  const { ctx } = makeSseContext();
  const events = [];
  const parser = ctx.createSseFrameParser((ev) => events.push(ev));
  parser.feed("id: 2\nevent: telemetry:changed\ndata: {}\n\n");
  parser.feed("id: 99\nevent: quota:updated\ndata: {\"partial\":true}");
  parser.flush();
  assert.equal(events.length, 1);
  assert.equal(parser.getLastEventId(), "2", "uncommitted id from half frame must never be written to lastEventId");
});

test("SSE client permanently stops on 404 and falls back without reconnect storm", async () => {
  let calls = 0;
  const { ctx } = makeSseContext();
  const client = ctx.startHudSseClient({
    fetchFn: async () => { calls++; return { status: 404, ok: false }; },
    getConfig: () => ({ url: "http://127.0.0.1:9999", token: "tok" }),
    isHidden: () => false,
    onTelemetryChanged: () => {},
    onQuotaUpdated: () => {},
    retryBaseMs: 1,
    retryMaxMs: 5,
  });
  await sleep(120);
  assert.equal(calls, 1);
  assert.equal(client.isConnected(), false);
  client.dispose();
});

test("SSE client sends token header only, resumes with Last-Event-ID, throttles and aborts on dispose", async () => {
  const seen = [];
  let telemetry = 0;
  let secondSignal = null;
  let cancelled = false;
  const encoder = new TextEncoder();
  const fetchFn = async (url, init) => {
    seen.push({ url, headers: init.headers, signal: init.signal });
    if (seen.length === 1) {
      const chunks = [encoder.encode("id: 5\nevent: telemetry:changed\ndata: {}\n\nid: 6\nevent: telemetry:changed\ndata: {}\n\n")];
      return {
        status: 200,
        ok: true,
        body: {
          getReader: () => ({
            read: async () => (chunks.length ? { done: false, value: chunks.shift() } : { done: true, value: undefined }),
            releaseLock() {},
            cancel: async () => {},
          }),
        },
      };
    }
    secondSignal = init.signal;
    return {
      status: 200,
      ok: true,
      body: {
        getReader: () => ({
          read: () => new Promise(() => {}),
          releaseLock() {},
          cancel: async () => { cancelled = true; },
        }),
      },
    };
  };
  const { ctx, dispatched } = makeSseContext();
  const client = ctx.startHudSseClient({
    fetchFn,
    getConfig: () => ({ url: "http://127.0.0.1:9999/", token: "sekret" }),
    isHidden: () => false,
    onTelemetryChanged: () => { telemetry++; },
    onQuotaUpdated: () => {},
    throttleMs: 1,
    retryBaseMs: 1,
    retryMaxMs: 5,
  });
  await waitFor(() => seen.length >= 2 && telemetry >= 1, 3000, "SSE reconnect after EOF");
  assert.equal(seen[0].url, "http://127.0.0.1:9999/events", "token must never be in the URL");
  assert.equal(seen[0].headers["X-T3-Hud-Token"], "sekret");
  assert.equal(seen[0].headers["Last-Event-ID"], undefined);
  assert.equal(seen[1].headers["Last-Event-ID"], "6");
  assert.ok(dispatched.some((ev) => ev.type === "t3-hub-sse-event" && ev.detail.event === "telemetry:changed"));
  assert.equal(client.isConnected(), true);
  client.dispose();
  assert.equal(secondSignal?.aborted, true, "dispose must abort the in-flight fetch");
  assert.equal(client.isConnected(), false);
  await sleep(30);
  assert.ok(cancelled || secondSignal?.aborted);
});

test("SSE client dispose during backoff clears the pending reconnect", async () => {
  let calls = 0;
  const { ctx } = makeSseContext();
  const client = ctx.startHudSseClient({
    fetchFn: async () => { calls++; return { status: 503, ok: false }; },
    getConfig: () => ({ url: "http://127.0.0.1:9999", token: "tok" }),
    isHidden: () => false,
    onTelemetryChanged: () => {},
    onQuotaUpdated: () => {},
    retryBaseMs: 60000,
    retryMaxMs: 60000,
  });
  await sleep(40);
  client.dispose();
  await sleep(80);
  assert.equal(calls, 1);
});

test("SSE client discards half-frame on EOF, resets parse buffer on reconnect, and blocks post-dispose dispatch", async () => {
  const seenHeaders = [];
  const events = [];
  let telemetryCalls = 0;
  let quotaCalls = 0;
  let resolvePendingRead = null;
  const encoder = new TextEncoder();
  const fetchFn = async (_url, init) => {
    seenHeaders.push({ ...init.headers });
    const attempt = seenHeaders.length;
    if (attempt === 1) {
      const chunk = encoder.encode("id: 5\nevent: telemetry:changed\ndata: {}\n\nid: 99\nevent: quota:updated\ndata: half");
      return {
        status: 200,
        ok: true,
        body: {
          getReader: () => {
            let sent = false;
            return {
              read: async () => {
                if (sent) return { done: true, value: undefined };
                sent = true;
                return { done: false, value: chunk };
              },
              releaseLock() {},
              cancel: async () => {},
            };
          },
        },
      };
    }
    let sentSecond = false;
    return {
      status: 200,
      ok: true,
      body: {
        getReader: () => ({
          read: () => {
            if (!sentSecond) {
              sentSecond = true;
              return Promise.resolve({ done: false, value: encoder.encode("id: 6\nevent: quota:updated\ndata: {\"ok\":true}\n\n") });
            }
            return new Promise((resolve) => { resolvePendingRead = resolve; });
          },
          releaseLock() {},
          cancel: async () => {},
        }),
      },
    };
  };
  const { ctx, dispatched } = makeSseContext();
  const client = ctx.startHudSseClient({
    fetchFn,
    getConfig: () => ({ url: "http://127.0.0.1:9999", token: "tok" }),
    isHidden: () => false,
    onEvent: (ev) => events.push(ev),
    onTelemetryChanged: () => { telemetryCalls++; },
    onQuotaUpdated: () => { quotaCalls++; },
    throttleMs: 1,
    retryBaseMs: 1,
    retryMaxMs: 5,
  });
  await waitFor(() => seenHeaders.length >= 2 && events.length >= 2 && resolvePendingRead !== null, 3000, "second SSE connection");
  assert.equal(seenHeaders[1]["Last-Event-ID"], "5", "reconnect must not send uncommitted id from half-frame");
  assert.equal(events.length, 2);
  assert.equal(events[1].id, "6");
  assert.equal(events[1].event, "quota:updated");
  assert.deepEqual(JSON.parse(JSON.stringify(events[1].data)), { ok: true });

  const eventsBeforeDispose = events.length;
  const dispatchedBeforeDispose = dispatched.length;
  const telemetryBeforeDispose = telemetryCalls;
  const quotaBeforeDispose = quotaCalls;
  client.dispose();
  resolvePendingRead({ done: false, value: encoder.encode("id: 77\nevent: telemetry:changed\ndata: {}\n\n") });
  await sleep(30);
  assert.equal(events.length, eventsBeforeDispose, "no onEvent callback after dispose");
  assert.equal(dispatched.length, dispatchedBeforeDispose, "no CustomEvent dispatch after dispose");
  assert.equal(telemetryCalls, telemetryBeforeDispose, "no throttled telemetry callback after dispose");
  assert.equal(quotaCalls, quotaBeforeDispose, "no throttled quota callback after dispose");
});

test("onQuotaUpdated uses non-force cache-pull mode that skips 115s throttle and sends force:false", async () => {
  const lifecycleSrc = fs.readFileSync(path.join(REPO, "hud-ui", "src", "renderer", "lifecycle.ts"), "utf8");
  assert.doesNotMatch(lifecycleSrc, /onQuotaUpdated:\s*\(\)\s*=>\s*refreshExternalQuotas\(true\)/);
  assert.match(lifecycleSrc, /onQuotaUpdated:\s*\(\)\s*=>\s*refreshExternalQuotas\(false,\s*false,\s*false,\s*true\)/);
  assert.doesNotMatch(RENDERER, /onQuotaUpdated:\s*\(\)\s*=>\s*refreshExternalQuotas\(true\)/);

  const rpcCalls = [];
  const sandbox = {
    console,
    Date,
    setTimeout,
    clearTimeout,
    document: { hidden: false },
    window: {
      __t3HubRpc: async (action, payload) => {
        rpcCalls.push({ action, payload: JSON.parse(JSON.stringify(payload)) });
        return { ok: true, providers: [] };
      },
    },
    disposed: false,
    hudLocalQuotaEnvironmentId: "env-local",
    lastExternalQuotaEnvId: "env-local",
    lastLocalHasNativeAgy: false,
    externalQuotaSkippedLocalAgy: false,
    externalQuotaInFlight: null,
    externalQuotaNeedsRecheck: false,
    externalQuotaFetchedAt: Date.now(),
    externalQuotaPendingRetries: 0,
    externalQuotaPendingTimer: null,
    externalQuotaProviders: [],
    latestStats: null,
    EXTERNAL_QUOTA_PENDING_MAX_RETRIES: 3,
    EXTERNAL_QUOTA_PENDING_DELAY_MS: 50,
    readExternalQuotaObservation: () => ({ environmentId: "env-local", hasNativeAgy: false }),
    isConfirmedLocalQuotaEnv: (id) => id === "env-local",
    quotaObservationChanged: (a, b) => a.environmentId !== b.environmentId || a.hasNativeAgy !== b.hasNativeAgy,
    clearExternalQuotaPendingTimer: () => {},
    invalidateAgyManualProbe: () => {},
    refreshRemoteExternalQuotas: () => {},
    syncAgyManualStateFromResponse: () => {},
    renderTopbarStats: () => {},
    computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null }),
    renderQuotaRing: () => {},
    scheduleLayoutSync: () => {},
    renderQuotaRingPopover: () => {},
  };
  const ctx = vm.createContext(sandbox);
  const code = sliceBetween("function refreshExternalQuotas(", "function scheduleAgyManualPendingPoll(") +
    "\nthis.refreshExternalQuotas = refreshExternalQuotas;";
  vm.runInContext(code, ctx);

  ctx.refreshExternalQuotas(false);
  await sleep(10);
  assert.equal(rpcCalls.length, 0, "regular non-force call must respect 115s local throttle");

  ctx.refreshExternalQuotas(false, false, false, true);
  await waitFor(() => rpcCalls.length === 1, 1000, "non-force quota push cache pull");
  assert.equal(rpcCalls[0].action, "quota:external");
  assert.equal(rpcCalls[0].payload.force, false, "quota push pull must explicitly send force:false");
});

// ---------- speed-streamer frame budget ----------

function makeStreamContext() {
  let computedCalls = 0;
  const getComputedStyle = (el) => {
    computedCalls++;
    return (el && el._computed) || { display: "block", visibility: "visible", position: "static" };
  };
  const ctx = vm.createContext({ getComputedStyle, WeakMap, console });
  const code = sliceBetween("function isHiddenStreamNode(", "function canSampleHudStream(") +
    "\nthis.isHiddenStreamNode = isHiddenStreamNode; this.visibleStreamText = visibleStreamText; this.getAssistantStreamSnapshot = getAssistantStreamSnapshot;";
  vm.runInContext(code, ctx);
  return { ctx, calls: () => computedCalls, reset: () => { computedCalls = 0; } };
}

function streamNode(opts = {}) {
  const node = {
    nodeType: opts.nodeType ?? 1,
    tagName: (opts.tag || "DIV").toUpperCase(),
    localName: (opts.tag || "DIV").toLowerCase(),
    nodeName: (opts.tag || "DIV").toUpperCase(),
    hidden: opts.hidden,
    open: opts.open,
    offsetParent: "offsetParent" in opts ? opts.offsetParent : {},
    isConnected: opts.isConnected ?? true,
    style: opts.style || {},
    dataset: {},
    attrs: opts.attrs || {},
    _computed: opts.computed,
    ...(typeof opts.checkVisibility === "function" ? { checkVisibility: opts.checkVisibility } : {}),
    childNodes: [],
    children: [],
    parentElement: opts.parent || null,
    parentNode: opts.parent || null,
    parent: opts.parent || null,
    textContent: opts.text || "",
    innerText: opts.text || "",
    ownerDocument: opts.ownerDocument || null,
    getAttribute(name) { return name in this.attrs ? this.attrs[name] : null; },
    hasAttribute(name) { return name in this.attrs; },
    querySelectorAll() { return opts.queryAll ? opts.queryAll(this) : []; },
  };
  for (const kid of opts.children || []) {
    kid.parentElement = node;
    kid.parentNode = node;
    kid.parent = node;
    node.childNodes.push(kid);
    node.children.push(kid);
  }
  return node;
}

test("isHiddenStreamNode checkVisibility fast path never calls getComputedStyle on normal visible trees", () => {
  const { ctx, calls } = makeStreamContext();
  const vis = () => true;
  const root = streamNode({ tag: "DIV", checkVisibility: vis });
  const mid = streamNode({ parent: root, checkVisibility: vis });
  const leaf = streamNode({ parent: mid, checkVisibility: vis });
  assert.equal(ctx.isHiddenStreamNode(leaf, root), false);
  assert.equal(calls(), 0);

  const hiddenMid = streamNode({ parent: root, style: { display: "none" }, checkVisibility: vis });
  const leaf2 = streamNode({ parent: hiddenMid, checkVisibility: vis });
  assert.equal(ctx.isHiddenStreamNode(leaf2, root), true);
  assert.equal(calls(), 0, "inline display:none must short-circuit before computed style");

  const ariaMid = streamNode({ parent: root, attrs: { "aria-hidden": "true" } });
  assert.equal(ctx.isHiddenStreamNode(streamNode({ parent: ariaMid, checkVisibility: vis }), root), true);

  const details = streamNode({ tag: "DETAILS", open: false, parent: root });
  assert.equal(ctx.isHiddenStreamNode(details, root), true);
  assert.equal(ctx.isHiddenStreamNode(streamNode({ tag: "DETAILS", open: true, parent: root, checkVisibility: vis }), root), false);
  assert.equal(calls(), 0);
});

test("isHiddenStreamNode detects stylesheet visibility:hidden, SVG, fixed, and display:contents accurately", () => {
  const { ctx, calls, reset } = makeStreamContext();
  // Counterexample 1: normal in-flow element with non-null offsetParent hidden via stylesheet visibility:hidden
  const cssVisHidden = streamNode({ offsetParent: {}, computed: { display: "block", visibility: "hidden", position: "static" } });
  assert.equal(ctx.isHiddenStreamNode(cssVisHidden, cssVisHidden), true);

  // Counterexample 2: SVG element (offsetParent === undefined) hidden via stylesheet display:none or visibility:hidden
  const hiddenSvg = streamNode({ tag: "SVG", offsetParent: undefined, computed: { display: "none", visibility: "visible", position: "static" } });
  assert.equal(ctx.isHiddenStreamNode(hiddenSvg, hiddenSvg), true);
  const visHiddenSvg = streamNode({ tag: "SVG", offsetParent: undefined, computed: { display: "inline", visibility: "hidden", position: "static" } });
  assert.equal(ctx.isHiddenStreamNode(visHiddenSvg, visHiddenSvg), true);

  // Counterexample 3: inline fixed or display:contents hidden via stylesheet visibility:hidden
  const fixedHidden = streamNode({ offsetParent: null, style: { position: "fixed" }, computed: { display: "block", visibility: "hidden", position: "fixed" } });
  assert.equal(ctx.isHiddenStreamNode(fixedHidden, fixedHidden), true);
  const contentsHidden = streamNode({ offsetParent: null, style: { display: "contents" }, computed: { display: "contents", visibility: "hidden", position: "static" } });
  assert.equal(ctx.isHiddenStreamNode(contentsHidden, contentsHidden), true);

  // Visible fixed is visible (one computed check per unique node without checkVisibility)
  const fixed = streamNode({ offsetParent: null, style: { position: "fixed" }, computed: { display: "block", visibility: "visible", position: "fixed" } });
  reset();
  assert.equal(ctx.isHiddenStreamNode(fixed, fixed), false);
  assert.equal(calls(), 1, "visible inline fixed needs exactly one computed check to exclude stylesheet visibility:hidden");

  const fixedComputed = streamNode({ offsetParent: null, computed: { display: "block", visibility: "visible", position: "fixed" } });
  reset();
  assert.equal(ctx.isHiddenStreamNode(fixedComputed, fixedComputed), false);
  assert.equal(calls(), 1, "computed position:fixed must be treated as visible after one boundary check");

  const contents = streamNode({ offsetParent: null, checkVisibility: () => false, computed: { display: "contents", visibility: "visible", position: "static" } });
  assert.equal(ctx.isHiddenStreamNode(contents, contents), false);

  const none = streamNode({ offsetParent: null, computed: { display: "none", visibility: "visible", position: "static" } });
  assert.equal(ctx.isHiddenStreamNode(none, none), true);

  reset();
  const html = streamNode({ tag: "HTML", offsetParent: null, computed: { display: "block", visibility: "visible", position: "static" } });
  assert.equal(ctx.isHiddenStreamNode(html, html), false);
  assert.equal(calls(), 1);
});

test("isHiddenStreamNode WeakMap memoizes shared ancestors to O(unique nodes)", () => {
  const { ctx, calls } = makeStreamContext();
  const shared = streamNode({ offsetParent: null, computed: { display: "block", visibility: "visible", position: "fixed" } });
  const childA = streamNode({ parent: shared });
  const childB = streamNode({ parent: shared });
  const cache = new WeakMap();
  assert.equal(ctx.isHiddenStreamNode(childA, shared, cache), false);
  assert.equal(ctx.isHiddenStreamNode(childB, shared, cache), false);
  assert.equal(calls(), 3, "each unique node/ancestor is computed at most once across siblings");
  assert.equal(cache.get(shared), false);
  assert.equal(cache.get(childA), false);
  assert.equal(cache.get(childB), false);
});

test("getAssistantStreamSnapshot uses checkVisibility fast path with zero computed-style calls", () => {
  const { ctx, calls } = makeStreamContext();
  const vis = () => true;
  const user = streamNode({ attrs: { "data-message-role": "user", "data-message-id": "u1" }, text: "question", checkVisibility: vis });
  const assistant = streamNode({ attrs: { "data-message-role": "assistant", "data-message-id": "a1" }, text: "hello stream", checkVisibility: vis });
  const chatCol = streamNode({ checkVisibility: vis });
  const all = [user, assistant];
  chatCol.querySelectorAll = (sel) => (String(sel).includes("data-message-role") ? all : []);
  const snapshot = ctx.getAssistantStreamSnapshot(chatCol);
  assert.ok(snapshot, "snapshot expected");
  assert.equal(snapshot.messageId, "a1");
  assert.match(snapshot.text, /hello stream/);
  assert.equal(calls(), 0);
});

// ---------- static frame-budget contracts ----------

test("renderer bundle merges timers, gates idle streamWatch, caches chat column and cleans up SSE/rAF", () => {
  assert.ok(!RENDERER.includes("routeWatchTimer"), "routeWatchTimer must be merged away");
  assert.ok(!RENDERER.includes("streamWatchTimer"), "streamWatchTimer must be merged away");
  assert.match(RENDERER, /var unifiedTicker = setInterval\(/);

  const streamWatch = sliceBetween("function runStreamWatch(", "var unifiedTicker");
  assert.match(streamWatch, /streamDomDirty/);
  assert.match(streamWatch, /baselineCaptured/);
  assert.match(streamWatch, /getChatColumn\(\)/);
  assert.ok(!streamWatch.includes('querySelector("[data-chat-column]")'), "streamWatch must reuse the cached column");

  const getCol = sliceBetween("function getChatColumn(", "function removeStalePromptGhost(");
  assert.match(getCol, /isConnected/);

  const cleanup = sliceBetween("window.__t3HudCleanup = () => {", "// Boot: load language config");
  assert.match(cleanup, /clearInterval\(unifiedTicker\)/);
  assert.match(cleanup, /sseClient\?\.dispose\(\)/);
  assert.match(cleanup, /cancelAnimationFrame\(domMutationRafId\)/);
  assert.match(cleanup, /cachedChatCol = null/);

  const observerFlush = sliceBetween("function flushDomMutationFrame(", "var domObserver");
  assert.match(observerFlush, /domMutationRafId = 0/);
  assert.match(RENDERER, /requestAnimationFrame\(flushDomMutationFrame\)/);

  assert.ok(RENDERER.indexOf("function isCurrentStatsSnapshot(") < RENDERER.indexOf("function isHiddenStreamNode("));
  assert.ok(RENDERER.indexOf("function isHiddenStreamNode(") < RENDERER.indexOf("function visibleStreamText("));
  assert.ok(RENDERER.indexOf("function visibleStreamText(") < RENDERER.indexOf("function getAssistantStreamSnapshot("));
});

test("drawer bundle subscribes to t3-hub-sse-event with rAF coalescing and destroy cancel", () => {
  const drawer = fs.readFileSync(path.join(REPO, "src", "hub-drawer-ui.js"), "utf8");
  assert.ok(drawer.includes("t3-hub-sse-event"));
  assert.ok(drawer.includes("plan:changed"));
  const drawerSrc = fs.readFileSync(path.join(REPO, "hud-ui", "src", "drawer", "index.ts"), "utf8");
  assert.match(drawerSrc, /cancelAnimationFrame\(sseBoardFrame\)/);
  assert.match(drawerSrc, /requestAnimationFrame/);
});
