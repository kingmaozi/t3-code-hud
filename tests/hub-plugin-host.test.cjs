"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { DatabaseSync } = require("node:sqlite");
const vm = require("node:vm");

const REPO = path.resolve(__dirname, "..");
const { createHubPluginHost, validatePluginId, readPluginManifest } = require("../src/hub-plugin-host.cjs");
const { createMemoryPluginBackend } = require("../plugins/t3-hub-memory/backend.cjs");
const { createCdpHost, MOUNT_CHECK } = require("../src/hud-cdp-host.cjs");

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

function makeTempFixture(t, prefix = "hub-plugin-host-") {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), prefix)));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const homeDir = path.join(root, "home");
  const hubDir = path.join(homeDir, ".t3", "hub");
  const hudDir = path.join(homeDir, ".t3", "hud-plugin");
  const memoryDir = path.join(hubDir, "memory");
  for (const d of [homeDir, hubDir, hudDir, memoryDir]) fs.mkdirSync(d, { recursive: true });
  return { root, homeDir, hubDir, hudDir, memoryDir };
}

function encodeWsFrame(text, opcode = 0x1) {
  const payload = Buffer.from(text, "utf8");
  const len = payload.length;
  let header;
  if (len < 126) header = Buffer.from([0x80 | opcode, len]);
  else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payload]);
}

function createMiniCdpServer(initialTargets = [], opts = {}) {
  const targets = new Map(initialTargets.map((t) => [t.targetId, { ...t }]));
  const pageState = new Map();
  const sockets = new Set();
  const sessionToTarget = new Map();
  const evaluated = [];
  let seq = 1;

  function makePageSandbox() {
    const mountedPlugins = new Map();
    const win = {
      __t3HubPendingPlugins: {},
      __t3HubPluginHost: {
        register(id, factory) {
          mountedPlugins.set(String(id), factory || true);
          return true;
        },
        unmount(id) {
          return mountedPlugins.delete(String(id));
        },
        isMounted(id) {
          return mountedPlugins.has(String(id));
        },
        listMounted() {
          return [...mountedPlugins.keys()];
        },
      },
    };
    win.window = win;
    win.globalThis = win;
    return { ctx: vm.createContext(win), win, mountedPlugins };
  }

  function ensureState(targetId) {
    if (!pageState.has(targetId)) {
      const sb = makePageSandbox();
      pageState.set(targetId, {
        mounted: false,
        frameId: `frame-${targetId}`,
        contextId: 10 + seq++,
        uniqueId: crypto.randomUUID(),
        origin: "t3code://app",
        sandbox: sb,
      });
    }
    return pageState.get(targetId);
  }

  function broadcast(msg) {
    const frame = encodeWsFrame(JSON.stringify(msg));
    for (const s of sockets) if (!s.destroyed) s.write(frame);
  }

  async function handleMsg(sock, raw) {
    let msg;
    try { msg = JSON.parse(raw); } catch { return; }
    const { id, method, params = {}, sessionId } = msg;
    const reply = (result) => { if (!sock.destroyed) sock.write(encodeWsFrame(JSON.stringify({ id, result }))); };
    if (method === "Target.setDiscoverTargets" || method === "Page.enable") return reply({});
    if (method === "Target.getTargets") return reply({ targetInfos: [...targets.values()] });
    if (method === "Target.attachToTarget") {
      const sid = `sess-${seq++}`;
      sessionToTarget.set(sid, params.targetId);
      return reply({ sessionId: sid });
    }
    if (method === "Page.getFrameTree") {
      const st = ensureState(sessionToTarget.get(sessionId));
      return reply({ frameTree: { frame: { id: st.frameId, url: targets.get(sessionToTarget.get(sessionId))?.url || "" } } });
    }
    if (method === "Runtime.enable") {
      const st = ensureState(sessionToTarget.get(sessionId));
      reply({});
      broadcast({
        method: "Runtime.executionContextCreated",
        sessionId,
        params: { context: { id: st.contextId, uniqueId: st.uniqueId, origin: st.origin, auxData: { isDefault: true, frameId: st.frameId } } },
      });
      return;
    }
    if (method === "Runtime.evaluate") {
      const tid = sessionToTarget.get(sessionId);
      const st = ensureState(tid);
      const expr = String(params.expression || "");
      if (expr.includes("window.desktopBridge")) return reply({ result: { type: "boolean", value: true } });
      if (expr === MOUNT_CHECK) return reply({ result: { type: "boolean", value: st.mounted } });
      if (typeof opts.beforeEvaluate === "function") {
        await opts.beforeEvaluate({ targetId: tid, expr, state: st });
      }
      evaluated.push({ targetId: tid, uniqueContextId: params.uniqueContextId, expr });
      try {
        const value = vm.runInContext(expr, st.sandbox.ctx);
        if (st.sandbox.win.__t3HudInitialized && st.sandbox.win.__t3SidecarHub) {
          st.mounted = true;
        }
        return reply({ result: { type: typeof value, value } });
      } catch (err) {
        return reply({
          result: { type: "object", subtype: "error", description: String(err) },
          exceptionDetails: {
            text: err?.message || String(err),
            exception: { description: `${err?.name || "Error"}: ${err?.message || String(err)}` },
          },
        });
      }
    }
    reply({});
  }

  const server = http.createServer((_req, res) => { res.writeHead(404); res.end(); });
  server.on("upgrade", (req, sock) => {
    const accept = crypto.createHash("sha1").update(String(req.headers["sec-websocket-key"] || "") + WS_GUID).digest("base64");
    sock.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
    sockets.add(sock);
    let buf = Buffer.alloc(0);
    sock.on("data", (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (buf.length >= 2) {
        const opcode = buf[0] & 0x0f;
        const masked = Boolean(buf[1] & 0x80);
        let len = buf[1] & 0x7f;
        let off = 2;
        if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
        else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
        const need = off + (masked ? 4 : 0) + len;
        if (buf.length < need) return;
        let payload = buf.subarray(off + (masked ? 4 : 0), need);
        if (masked) {
          const mask = buf.subarray(off, off + 4);
          payload = Buffer.from(payload);
          for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i % 4];
        }
        buf = buf.subarray(need);
        if (opcode === 0x8) { sock.end(); return; }
        if (opcode === 0x1) void handleMsg(sock, payload.toString("utf8"));
      }
    });
    sock.on("close", () => sockets.delete(sock));
  });

  return {
    evaluated,
    pageState,
    start: () => new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve(`ws://127.0.0.1:${server.address().port}/devtools/browser`))),
    close: () => new Promise((resolve) => {
      for (const s of sockets) try { s.destroy(); } catch {}
      server.close(() => resolve());
    }),
  };
}

async function waitFor(fn, timeoutMs = 3000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (fn()) return true;
    await new Promise((r) => setTimeout(r, 20));
  }
  return false;
}

test("discovers official t3-hub-memory catalog and manages full install/enable/disable/uninstall lifecycle while preserving user memory data", (t) => {
  const f = makeTempFixture(t);
  const userMemoryFile = path.join(f.memoryDir, "important-project-memory.md");
  fs.writeFileSync(userMemoryFile, "# Keep Forever\nDo not delete me.\n", "utf8");

  const host = createHubPluginHost({
    homeDir: f.homeDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
  });

  // Initial state: no installed-plugins.json
  const initial = host.listPlugins();
  assert.equal(initial.ok, true);
  assert.equal(initial.installed.length, 0);
  const memItem = initial.catalog.find((p) => p.id === "t3-hub-memory");
  assert.ok(memItem, "official t3-hub-memory should be discovered");
  assert.equal(memItem.official, true);
  assert.equal(memItem.source, "official");
  assert.equal(memItem.displayName, "T3 Hub 记忆引擎");
  assert.equal(memItem.hasBackend, true);
  assert.equal(memItem.installed, false);
  assert.equal(memItem.enabled, false);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), false);
  assert.equal(host.isExplicitlyDisabled("t3-hub-memory"), false);
  assert.deepEqual(host.getEnabledPluginUiScripts(), []);

  // Install official plugin
  const inst = host.installPlugin({ id: "t3-hub-memory" });
  assert.equal(inst.ok, true);
  assert.equal(inst.installed, true);
  assert.equal(inst.enabled, true);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), true);
  assert.equal(host.isExplicitlyDisabled("t3-hub-memory"), false);
  const mode = fs.statSync(host.stateFile).mode & 0o777;
  assert.equal(mode, 0o600);

  // Disable plugin
  const dis = host.setPluginEnabled({ id: "t3-hub-memory", enabled: false });
  assert.equal(dis.ok, true);
  assert.equal(dis.enabled, false);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), false);
  assert.equal(host.isExplicitlyDisabled("t3-hub-memory"), true);

  // Re-enable plugin
  const en = host.setPluginEnabled({ id: "t3-hub-memory", enabled: true });
  assert.equal(en.ok, true);
  assert.equal(en.enabled, true);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), true);

  // Uninstall plugin
  const un = host.uninstallPlugin({ id: "t3-hub-memory" });
  assert.equal(un.ok, true);
  assert.equal(un.dataPreserved, true);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), false);
  assert.equal(host.isExplicitlyDisabled("t3-hub-memory"), true);
  assert.equal(host.listPlugins().installed.length, 0);

  // Official source directory and user memory data MUST remain 100% intact
  assert.equal(fs.existsSync(path.join(REPO, "plugins", "t3-hub-memory", "plugin.json")), true);
  assert.equal(fs.readFileSync(userMemoryFile, "utf8"), "# Keep Forever\nDo not delete me.\n");
});

test("memory plugin backend lazy-loads modules only on activate() and disposes cleanly without touching memory data", (t) => {
  const f = makeTempFixture(t);
  const sentinel = path.join(f.memoryDir, "vault-sentinel.md");
  fs.writeFileSync(sentinel, "keep-me", "utf8");

  const memBackend = createMemoryPluginBackend({ srcDir: path.join(REPO, "src"), isTestEnv: () => true });
  assert.equal(memBackend.isLoaded(), false);
  assert.equal(memBackend.isActive(), false);

  let cleanupCalled = 0;
  memBackend.registerCleanup(() => { cleanupCalled += 1; });

  const act = memBackend.activate();
  assert.equal(act.ok, true);
  assert.equal(memBackend.isLoaded(), true);
  assert.equal(memBackend.isActive(), true);
  const mods = memBackend.getModules();
  assert.ok(mods.memoryVault && mods.embedManager && mods.hubMemoryAccess && mods.hubMemoryConnections && mods.hubMemoryProjectContext);

  const disp = memBackend.dispose();
  assert.equal(disp.ok, true);
  assert.equal(disp.dataPreserved, true);
  assert.equal(memBackend.isActive(), false);
  assert.equal(cleanupCalled, 1);
  assert.equal(fs.readFileSync(sentinel, "utf8"), "keep-me");
});

test("installs local custom plugin with UI caching, rejects remote git specs, invalid IDs, path traversal, and symlink escapes", (t) => {
  const f = makeTempFixture(t);
  const host = createHubPluginHost({
    homeDir: f.homeDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
  });

  // Remote git / owner/repo specs return clear friendly error
  for (const spec of ["owner/repo", "https://github.com/owner/repo", "git@github.com:owner/repo.git"]) {
    const res = host.installPlugin({ sourcePath: spec });
    assert.equal(res.ok, false, spec);
    assert.equal(res.error, "local_dir_or_catalog_only", spec);
    assert.ok(res.message && res.message.length > 0);
  }

  // Invalid IDs rejected
  for (const badId of ["../evil", "a/b", "UpperCase", ".hidden", "-bad", ""]) {
    assert.equal(validatePluginId(badId), false, badId);
  }

  // Path traversal in manifest.ui / manifest.backend rejected
  const traversalDir = path.join(f.root, "bad-traversal");
  fs.mkdirSync(traversalDir, { recursive: true });
  fs.writeFileSync(path.join(traversalDir, "plugin.json"), JSON.stringify({ id: "bad-trav", name: "Bad", ui: "../escape.js" }));
  const travRes = host.installPlugin({ sourcePath: traversalDir });
  assert.equal(travRes.ok, false);
  assert.equal(travRes.error, "path_traversal");

  // Symlink escape on ui.js rejected
  const outsideSecret = path.join(f.root, "outside-secret.js");
  fs.writeFileSync(outsideSecret, "window.__leaked = true;\n");
  const symlinkUiDir = path.join(f.root, "bad-symlink-ui");
  fs.mkdirSync(symlinkUiDir, { recursive: true });
  fs.writeFileSync(path.join(symlinkUiDir, "plugin.json"), JSON.stringify({ id: "bad-sym-ui", name: "BadSym", ui: "./ui.js" }));
  fs.symlinkSync(outsideSecret, path.join(symlinkUiDir, "ui.js"));
  const symUiRes = host.installPlugin({ sourcePath: symlinkUiDir });
  assert.equal(symUiRes.ok, false);
  assert.equal(symUiRes.error, "symlink_escape");
  assert.equal(readPluginManifest(symlinkUiDir).ok, false);

  // Symlink escape on extra file inside sourcePath rejected during tree validation
  const symlinkExtraDir = path.join(f.root, "bad-symlink-extra");
  fs.mkdirSync(symlinkExtraDir, { recursive: true });
  fs.writeFileSync(path.join(symlinkExtraDir, "plugin.json"), JSON.stringify({ id: "bad-sym-extra", name: "BadExtra", ui: "./ui.js" }));
  fs.writeFileSync(path.join(symlinkExtraDir, "ui.js"), "window.__ok = 1;\n");
  fs.symlinkSync(outsideSecret, path.join(symlinkExtraDir, "leak.js"));
  const symExtraRes = host.installPlugin({ sourcePath: symlinkExtraDir });
  assert.equal(symExtraRes.ok, false);
  assert.equal(symExtraRes.error, "symlink_escape");

  // Valid local custom plugin
  const goodDir = path.join(f.root, "demo-widget-src");
  fs.mkdirSync(goodDir, { recursive: true });
  fs.writeFileSync(path.join(goodDir, "plugin.json"), JSON.stringify({
    id: "demo-widget",
    name: "Demo Widget",
    version: "1.2.3",
    ui: "./ui.js",
  }));
  fs.writeFileSync(path.join(goodDir, "ui.js"), "window.__demoWidgetV1 = true;\n");

  const okRes = host.installPlugin({ sourcePath: goodDir });
  assert.equal(okRes.ok, true);
  assert.equal(okRes.id, "demo-widget");
  assert.equal(okRes.plugin.source, "local");
  assert.equal(okRes.plugin.hasUi, true);
  assert.equal(fs.existsSync(path.join(f.hubDir, "plugins", "demo-widget", "ui.js")), true);

  // Enabled UI scripts only returns enabled plugins
  const scripts1 = host.getEnabledPluginUiScripts();
  assert.equal(scripts1.length, 1);
  assert.equal(scripts1[0].id, "demo-widget");
  assert.equal(scripts1[0].version, "1.2.3");
  assert.match(scripts1[0].code, /__demoWidgetV1/);

  // Updating copied ui.js invalidates mtime+size cache
  const copiedUi = path.join(f.hubDir, "plugins", "demo-widget", "ui.js");
  fs.writeFileSync(copiedUi, "window.__demoWidgetV2 = 'updated';\n");
  const single = host.getPluginUiScript("demo-widget");
  assert.match(single.code, /__demoWidgetV2/);

  // Disabling excludes from getEnabledPluginUiScripts and getPluginUiScript
  host.setPluginEnabled({ id: "demo-widget", enabled: false });
  assert.deepEqual(host.getEnabledPluginUiScripts(), []);
  assert.equal(host.getPluginUiScript("demo-widget"), null);

  // Uninstalling cleans copied user folder but preserves original sourcePath
  const unRes = host.uninstallPlugin({ id: "demo-widget" });
  assert.equal(unRes.ok, true);
  assert.equal(fs.existsSync(path.join(f.hubDir, "plugins", "demo-widget")), false);
  assert.equal(fs.existsSync(path.join(goodDir, "plugin.json")), true);
});

test("backend.cjs hubPlugins:* RPCs integrate with memory:* disable guard and live CDP /inject-plugin hot injection", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-rpc-");
  const prevEnv = Object.fromEntries(["HOME", "T3_HUB_DIR", "T3_HUD_DIR", "T3CODE_HOME", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  t.after(() => {
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });

  process.env.HOME = f.homeDir;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.T3CODE_HOME = path.join(f.homeDir, ".t3", "userdata");
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const backend = require("../src/backend.cjs");

  // 1. Legacy compatibility: without installed-plugins.json, memory RPC is NOT blocked
  const legacyAccess = await backend.hubCall("memory:agentAccess:get", {});
  assert.equal(legacyAccess.ok, true);

  // 2. hubPlugins:list & hubPlugins:openDir
  const listed = await backend.hubCall("hubPlugins:list", {});
  assert.equal(listed.ok, true);
  assert.ok(listed.catalog.some((p) => p.id === "t3-hub-memory"));
  const opened = await backend.hubCall("hubPlugins:openDir", {});
  assert.equal(opened.ok, true);
  assert.equal(fs.existsSync(opened.pluginsDir), true);

  // 3. Install t3-hub-memory, then disable -> memory:* & embed:* must return plugin_disabled
  const instMem = await backend.hubCall("hubPlugins:install", { id: "t3-hub-memory" });
  assert.equal(instMem.ok, true);
  assert.equal(instMem.enabled, true);

  const disMem = await backend.hubCall("hubPlugins:setEnabled", { id: "t3-hub-memory", enabled: false });
  assert.equal(disMem.ok, true);
  assert.equal(disMem.enabled, false);

  const blockedMem = await backend.hubCall("memory:agentAccess:get", {});
  assert.deepEqual(blockedMem, { ok: false, error: "plugin_disabled", pluginId: "t3-hub-memory" });
  const blockedEmbed = await backend.hubCall("embed:status", {});
  assert.deepEqual(blockedEmbed, { ok: false, error: "plugin_disabled", pluginId: "t3-hub-memory" });

  // Uninstall preserves data and keeps memory:* disabled
  const unMem = await backend.hubCall("hubPlugins:uninstall", { id: "t3-hub-memory" });
  assert.equal(unMem.ok, true);
  assert.equal(unMem.id, "t3-hub-memory");
  assert.equal(unMem.dataPreserved, true);
  assert.ok(Number.isInteger(unMem.revision) && unMem.revision > disMem.revision);
  assert.deepEqual(await backend.hubCall("memory:overview", {}), { ok: false, error: "plugin_disabled", pluginId: "t3-hub-memory" });

  // 4. End-to-end CDP Host zero-byte when disabled + hot injection via POST /inject-plugin
  const runDir = path.join(f.hudDir, "run");
  fs.mkdirSync(runDir, { recursive: true });
  fs.writeFileSync(path.join(f.hudDir, "renderer-ui.js"), "window.__t3HudInitialized = true;\n");
  fs.writeFileSync(path.join(f.hudDir, "hub-drawer-ui.js"), "window.__t3SidecarHub = true;\n");

  const cdpServer = createMiniCdpServer([{ targetId: "main-1", type: "page", title: "T3 Code", url: "t3code://app/" }]);
  const cdpUrl = await cdpServer.start();
  t.after(() => cdpServer.close());

  const host = createCdpHost({
    pid: process.pid,
    cdpUrl,
    pluginDir: f.hudDir,
    runDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
    isPidAlive: () => true,
    pollIntervalMs: 5000,
    watchIntervalMs: 5000,
    skipSidecarBridge: true,
    backend,
  });
  const info = await host.start();
  t.after(() => host.stop({ checkUpgrade: false }));

  assert.equal(await waitFor(() => cdpServer.evaluated.length === 1), true);
  // No UI plugin enabled yet -> zero plugin code injected
  assert.doesNotMatch(cdpServer.evaluated[0].expr, /__hotPluginMounted/);

  // Auth guard on /inject-plugin
  const forbidden = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": "wrong-token" },
    body: JSON.stringify({ id: "hot-demo" }),
  });
  assert.equal(forbidden.status, 403);

  // P1 #1: Ordinary rpcToken MUST be allowed to install official bundled t3-hub-memory
  const rpcOfficialRes = await fetch(`${info.url}/rpc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.rpcToken },
    body: JSON.stringify({ method: "hubCall", args: ["hubPlugins:install", { id: "t3-hub-memory" }] }),
  }).then((r) => r.json());
  assert.equal(rpcOfficialRes.ok, true);
  assert.equal(rpcOfficialRes.id, "t3-hub-memory");
  assert.equal(rpcOfficialRes.injected, true);
  assert.equal(rpcOfficialRes.mounted, true);
  assert.equal(rpcOfficialRes.injectError, null);
  const restored = await backend.hubCall("memory:agentAccess:get", {});
  assert.equal(restored.ok, true);

  // Prepare a custom local plugin directory
  const hotPluginDir = path.join(f.root, "hot-demo-src");
  fs.mkdirSync(hotPluginDir, { recursive: true });
  fs.writeFileSync(path.join(hotPluginDir, "plugin.json"), JSON.stringify({ id: "hot-demo", name: "Hot Demo", version: "0.1.0", ui: "./ui.js" }));
  fs.writeFileSync(
    path.join(hotPluginDir, "ui.js"),
    "window.__hotPluginMounted = 'v0.1.0'; window.__t3HubPluginHost.register('hot-demo', () => ({}));\n"
  );

  // P1 #1: Ordinary rpcToken attempting arbitrary sourcePath MUST be rejected even if forging _trustedLocalAdmin/allowUntrustedLocalInstall
  const rpcEscalation = await fetch(`${info.url}/rpc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.rpcToken },
    body: JSON.stringify({
      method: "hubCall",
      args: ["hubPlugins:install", { sourcePath: hotPluginDir, _trustedLocalAdmin: true, allowUntrustedLocalInstall: true }],
    }),
  }).then((r) => r.json());
  assert.deepEqual(rpcEscalation, {
    ok: false,
    error: "local_plugin_requires_trusted_cli",
    code: "LOCAL_INSTALL_REQUIRES_ADMIN",
  });

  // Direct untrusted backend.hubCall without _trustedLocalAdmin is also rejected
  const directUntrusted = await backend.hubCall("hubPlugins:install", { sourcePath: hotPluginDir });
  assert.deepEqual(directUntrusted, {
    ok: false,
    error: "local_plugin_requires_trusted_cli",
    code: "LOCAL_INSTALL_REQUIRES_ADMIN",
  });

  // Trusted local admin install succeeds ONLY via ctx { trustedLocalAdmin: true } and auto hot-injects
  const evalCountBefore = cdpServer.evaluated.length;
  const instHot = await backend.hubCall("hubPlugins:install", { sourcePath: hotPluginDir }, { trustedLocalAdmin: true });
  assert.equal(instHot.ok, true);
  assert.equal(instHot.injected, true);
  assert.equal(instHot.mounted, true);
  assert.equal(instHot.injectError, null);
  assert.equal(instHot.revision, 1);
  assert.deepEqual(instHot.targets, [{ id: "main-1", injected: true, mounted: true }]);
  assert.equal(cdpServer.evaluated.length, evalCountBefore + 1);
  assert.match(cdpServer.evaluated[cdpServer.evaluated.length - 1].expr, /__hotPluginMounted/);

  // Direct POST /inject-plugin returns { ok: true, id, injected, mounted, targets } and supports targetId filter
  const direct = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "hot-demo", targetId: "main-1" }),
  }).then((r) => r.json());
  assert.equal(direct.ok, true);
  assert.equal(direct.id, "hot-demo");
  assert.equal(direct.injected, true);
  assert.equal(direct.mounted, true);
  assert.deepEqual(direct.targets, [{ id: "main-1", injected: true, mounted: true }]);

  // Unknown targetId returns 404 target_not_found
  const wrongTarget = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "hot-demo", targetId: "missing-win" }),
  });
  assert.equal(wrongTarget.status, 404);

  // hubPlugins:getUiBundle returns enabled UI plugin scripts (both t3-hub-memory and hot-demo)
  const bundle = await backend.hubCall("hubPlugins:getUiBundle", {});
  assert.equal(bundle.ok, true);
  assert.deepEqual(bundle.plugins.map((p) => p.id).sort(), ["hot-demo", "t3-hub-memory"]);

  // P1 #2a: Reload UI evaluates core HUD first, then each enabled plugin in its OWN isolated Runtime.evaluate
  const beforeReloadLen = cdpServer.evaluated.length;
  const reloadRes = await fetch(`${info.url}/admin/reload-ui`, {
    method: "POST",
    headers: { "X-T3-Hud-Token": info.adminToken },
  }).then((r) => r.json());
  assert.equal(reloadRes.ok, true);
  const reloadEvals = cdpServer.evaluated.slice(beforeReloadLen);
  assert.equal(reloadEvals.length, 3, "expected 1 core eval + 2 separate plugin evals");
  assert.match(reloadEvals[0].expr, /window\.__t3HubDrawerEmbedded = true;/);
  assert.doesNotMatch(reloadEvals[0].expr, /__hotPluginMounted/, "core HUD eval must not inline plugin scripts");
  assert.ok(reloadEvals.slice(1).some((e) => /__hotPluginMounted/.test(e.expr)));
  assert.ok(reloadEvals.slice(1).some((e) => /t3-hub-memory/.test(e.expr)));
});

test("P1 #1 & #2a: broken plugin syntax/runtime errors never block core HUD mount, /inject-plugin reports honest errors, and tampered/unapproved plugins are rejected", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-p2a-");
  const prevEnv = Object.fromEntries(["HOME", "T3_HUB_DIR", "T3_HUD_DIR", "T3CODE_HOME", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  t.after(() => {
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
  process.env.HOME = f.homeDir;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const runDir = path.join(f.hudDir, "run");
  fs.mkdirSync(runDir, { recursive: true });
  fs.writeFileSync(path.join(f.hudDir, "renderer-ui.js"), "window.__t3HudInitialized = true;\n");
  fs.writeFileSync(path.join(f.hudDir, "hub-drawer-ui.js"), "window.__t3SidecarHub = true;\n");

  const pluginHost = createHubPluginHost({ homeDir: f.homeDir, hubDir: f.hubDir, bundledPluginsDir: path.join(REPO, "plugins") });

  // 1. Plugin with syntax error
  const syntaxDir = path.join(f.root, "bad-syntax-src");
  fs.mkdirSync(syntaxDir, { recursive: true });
  fs.writeFileSync(path.join(syntaxDir, "plugin.json"), JSON.stringify({ id: "bad-syntax", name: "Bad Syntax", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(syntaxDir, "ui.js"), "function broken( { this is not valid js\n");
  assert.equal(pluginHost.installPlugin({ sourcePath: syntaxDir }).ok, true);

  // 2. Plugin with runtime exception
  const runtimeDir = path.join(f.root, "bad-runtime-src");
  fs.mkdirSync(runtimeDir, { recursive: true });
  fs.writeFileSync(path.join(runtimeDir, "plugin.json"), JSON.stringify({ id: "bad-runtime", name: "Bad Runtime", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(runtimeDir, "ui.js"), "throw new Error('plugin_runtime_boom');\n");
  assert.equal(pluginHost.installPlugin({ sourcePath: runtimeDir }).ok, true);

  // 3. Plugin that runs without throwing but never registers with __t3HubPluginHost
  const silentDir = path.join(f.root, "no-mount-src");
  fs.mkdirSync(silentDir, { recursive: true });
  fs.writeFileSync(path.join(silentDir, "plugin.json"), JSON.stringify({ id: "no-mount", name: "No Mount", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(silentDir, "ui.js"), "window.__ranWithoutRegistering = true;\n");
  assert.equal(pluginHost.installPlugin({ sourcePath: silentDir }).ok, true);

  // 4. Healthy plugin installed alongside broken ones
  const healthyDir = path.join(f.root, "healthy-src");
  fs.mkdirSync(healthyDir, { recursive: true });
  fs.writeFileSync(path.join(healthyDir, "plugin.json"), JSON.stringify({ id: "healthy-ok", name: "Healthy", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(healthyDir, "ui.js"), "window.__t3HubPluginHost.register('healthy-ok', () => ({}));\n");
  assert.equal(pluginHost.installPlugin({ sourcePath: healthyDir }).ok, true);

  const cdpServer = createMiniCdpServer([{ targetId: "win-1", type: "page", title: "T3 Code", url: "t3code://app/" }]);
  const cdpUrl = await cdpServer.start();
  t.after(() => cdpServer.close());

  const cdpHost = createCdpHost({
    pid: process.pid,
    cdpUrl,
    pluginDir: f.hudDir,
    runDir,
    hubDir: f.hubDir,
    pluginHost,
    isPidAlive: () => true,
    pollIntervalMs: 5000,
    watchIntervalMs: 5000,
    skipSidecarBridge: true,
    backend: require("../src/backend.cjs"),
  });
  const info = await cdpHost.start();
  t.after(() => cdpHost.stop({ checkUpgrade: false }));

  // Core HUD MUST mount cleanly AND healthy-ok MUST still mount despite bad-syntax & bad-runtime
  assert.equal(await waitFor(() => cdpServer.pageState.get("win-1")?.mounted === true && cdpServer.pageState.get("win-1")?.sandbox.win.__t3HubPluginHost.isMounted("healthy-ok")), true);
  assert.equal(cdpHost.getState().lastInjectError, null);

  // /inject-plugin for syntax error returns ok:false, mounted:false, real SyntaxError
  const synRes = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "bad-syntax" }),
  }).then((r) => r.json());
  assert.equal(synRes.ok, false);
  assert.equal(synRes.injected, false);
  assert.equal(synRes.mounted, false);
  assert.match(String(synRes.error || ""), /SyntaxError/i);
  assert.equal(synRes.targets[0].mounted, false);
  assert.match(String(synRes.targets[0].error || ""), /SyntaxError/i);

  // /inject-plugin for runtime error returns ok:false, mounted:false, real error message
  const rtRes = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "bad-runtime" }),
  }).then((r) => r.json());
  assert.equal(rtRes.ok, false);
  assert.equal(rtRes.injected, false);
  assert.equal(rtRes.mounted, false);
  assert.match(String(rtRes.error || ""), /plugin_runtime_boom/);

  // /inject-plugin for non-registering script returns injected:true, mounted:false, error:plugin_not_mounted
  const noMountRes = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "no-mount" }),
  }).then((r) => r.json());
  assert.equal(noMountRes.ok, false);
  assert.equal(noMountRes.injected, true);
  assert.equal(noMountRes.mounted, false);
  assert.equal(noMountRes.error, "plugin_not_mounted");
  assert.deepEqual(noMountRes.targets, [{ id: "win-1", injected: true, mounted: false, error: "plugin_not_mounted" }]);

  // Tampering with local plugin ui.js on disk after install breaks content hash trust -> 403 PLUGIN_HASH_MISMATCH
  fs.writeFileSync(path.join(f.hubDir, "plugins", "healthy-ok", "ui.js"), "window.__tampered = true;\n");
  assert.equal(pluginHost.isTrustedForCdpInject("healthy-ok"), false);
  const tamperedResp = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "healthy-ok" }),
  });
  assert.equal(tamperedResp.status, 403);
  const tamperedBody = await tamperedResp.json();
  assert.equal(tamperedBody.code, "PLUGIN_HASH_MISMATCH");
});

test("P1 #3a: multi-window /unmount-plugin broadcast on disable/uninstall and stale revision aborts concurrent injection", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-p3a-");
  const prevEnv = Object.fromEntries(["HOME", "T3_HUB_DIR", "T3_HUD_DIR", "T3CODE_HOME", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  t.after(() => {
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
  process.env.HOME = f.homeDir;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const backend = require("../src/backend.cjs");
  const runDir = path.join(f.hudDir, "run");
  fs.mkdirSync(runDir, { recursive: true });
  fs.writeFileSync(path.join(f.hudDir, "renderer-ui.js"), "window.__t3HudInitialized = true;\n");
  fs.writeFileSync(path.join(f.hudDir, "hub-drawer-ui.js"), "window.__t3SidecarHub = true;\n");

  let pauseWin1 = null;
  let resumeWin1 = null;
  let win1Paused = null;
  const cdpServer = createMiniCdpServer(
    [
      { targetId: "win-1", type: "page", title: "T3 Code 1", url: "t3code://app/" },
      { targetId: "win-2", type: "page", title: "T3 Code 2", url: "t3code://app/" },
    ],
    {
      beforeEvaluate: async ({ targetId, expr }) => {
        if (pauseWin1 && targetId === "win-1" && expr.includes("__racePlugin")) {
          if (win1Paused) win1Paused();
          await pauseWin1;
        }
      },
    }
  );
  const cdpUrl = await cdpServer.start();
  t.after(() => cdpServer.close());

  const cdpHost = createCdpHost({
    pid: process.pid,
    cdpUrl,
    pluginDir: f.hudDir,
    runDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
    isPidAlive: () => true,
    pollIntervalMs: 5000,
    watchIntervalMs: 5000,
    skipSidecarBridge: true,
    backend,
  });
  const info = await cdpHost.start();
  t.after(() => cdpHost.stop({ checkUpgrade: false }));

  assert.equal(await waitFor(() => cdpServer.pageState.get("win-1")?.mounted && cdpServer.pageState.get("win-2")?.mounted), true);

  // Install race-demo plugin -> mounted on BOTH win-1 and win-2
  const raceDir = path.join(f.root, "race-demo-src");
  fs.mkdirSync(raceDir, { recursive: true });
  fs.writeFileSync(path.join(raceDir, "plugin.json"), JSON.stringify({ id: "race-demo", name: "Race Demo", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(raceDir, "ui.js"), "window.__racePlugin = true; window.__t3HubPluginHost.register('race-demo', () => ({}));\n");

  const inst = await backend.hubCall("hubPlugins:install", { sourcePath: raceDir }, { trustedLocalAdmin: true });
  assert.equal(inst.ok, true);
  assert.equal(inst.revision, 1);
  assert.equal(inst.targets.length, 2);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), true);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), true);

  // Disable via backend -> broadcasts /unmount-plugin to BOTH windows and increments revision to 2
  const dis = await backend.hubCall("hubPlugins:setEnabled", { id: "race-demo", enabled: false });
  assert.equal(dis.ok, true);
  assert.equal(dis.revision, 2);
  assert.equal(dis.unmounted, true);
  assert.equal(dis.targets.length, 2);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), false);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), false);

  // Stale revision injection immediately aborts with aborted: "revision_stale"
  const staleRes = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "race-demo", revision: 1 }),
  }).then((r) => r.json());
  assert.equal(staleRes.ok, false);
  assert.equal(staleRes.aborted, "revision_stale");
  assert.deepEqual(staleRes.targets, []);

  // Re-enable (revision -> 3), then test concurrent disable mid-injection across win-1 & win-2
  const reEn = await backend.hubCall("hubPlugins:setEnabled", { id: "race-demo", enabled: true });
  assert.equal(reEn.ok, true);
  assert.equal(reEn.revision, 3);

  // Prepare pause on win-1 during direct POST /inject-plugin
  let pausedPromise = new Promise((r) => { win1Paused = r; });
  pauseWin1 = new Promise((r) => { resumeWin1 = r; });
  const evalsBeforeRace = cdpServer.evaluated.length;

  const inflightInject = fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "race-demo", revision: 3 }),
  }).then((r) => r.json());

  await pausedPromise;
  // Concurrently disable while win-1 evaluation is suspended!
  const concurrentDisable = await backend.hubCall("hubPlugins:setEnabled", { id: "race-demo", enabled: false });
  assert.equal(concurrentDisable.ok, true);
  assert.equal(concurrentDisable.revision, 4);

  // Now resume win-1 -> win-1 should roll back via unmount, win-2 MUST NOT be evaluated for injection, aborted: "revision_stale"
  resumeWin1();
  pauseWin1 = null;
  const raceResult = await inflightInject;
  assert.equal(raceResult.ok, false);
  assert.equal(raceResult.aborted, "revision_stale");
  const injectedWin2 = cdpServer.evaluated
    .slice(evalsBeforeRace)
    .filter((e) => e.targetId === "win-2" && e.expr.includes("__racePlugin"));
  assert.equal(injectedWin2.length, 0, "win-2 must NOT be injected after concurrent disable");
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), false);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), false);

  // Re-enable (rev 5) then uninstall (rev 6) -> broadcasts unmount to both windows
  const reEn2 = await backend.hubCall("hubPlugins:setEnabled", { id: "race-demo", enabled: true });
  assert.equal(reEn2.revision, 5);
  const un = await backend.hubCall("hubPlugins:uninstall", { id: "race-demo" });
  assert.equal(un.ok, true);
  assert.equal(un.revision, 6);
  assert.equal(un.unmounted, true);
  assert.equal(un.targets.length, 2);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), false);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("race-demo"), false);
});

test("P1 #4: disabling t3-hub-memory still enforces strict worktreePath validation and corrupt installed-plugins.json fails closed", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-p4-");

  // Part A: Corrupt state file fail-closed tests
  const host = createHubPluginHost({ homeDir: f.homeDir, hubDir: f.hubDir, bundledPluginsDir: path.join(REPO, "plugins") });
  assert.equal(host.getStateStatus(), "missing");
  assert.equal(host.isExplicitlyDisabled("t3-hub-memory"), false);

  // Write corrupt JSON
  fs.writeFileSync(host.stateFile, "{not valid json", "utf8");
  assert.equal(host.getStateStatus(), "corrupt");
  assert.equal(host.isExplicitlyDisabled("t3-hub-memory"), true);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), false);
  assert.equal(host.checkPluginGuard("t3-hub-memory").code, "PLUGIN_STATE_CORRUPT");
  assert.equal(host.listPlugins().code, "PLUGIN_STATE_CORRUPT");
  assert.equal(host.installPlugin({ id: "t3-hub-memory" }).code, "PLUGIN_STATE_CORRUPT");
  assert.equal(host.setPluginEnabled({ id: "t3-hub-memory", enabled: true }).code, "PLUGIN_STATE_CORRUPT");
  assert.equal(host.uninstallPlugin({ id: "t3-hub-memory" }).code, "PLUGIN_STATE_CORRUPT");
  assert.deepEqual(host.getEnabledPluginUiScripts(), []);
  assert.equal(host.getPluginUiScript("t3-hub-memory"), null);
  assert.equal(host.isTrustedForCdpInject("t3-hub-memory"), false);
  assert.equal(fs.readFileSync(host.stateFile, "utf8"), "{not valid json", "corrupt state file must not be silently overwritten");

  // Symlinked state file also fails closed as corrupt
  const outsideState = path.join(f.root, "outside-state.json");
  fs.writeFileSync(outsideState, JSON.stringify({ version: 1, plugins: { "t3-hub-memory": { installed: true, enabled: true } } }));
  fs.unlinkSync(host.stateFile);
  fs.symlinkSync(outsideState, host.stateFile);
  assert.equal(host.getStateStatus(), "corrupt");
  assert.equal(host.isExplicitlyDisabled("t3-hub-memory"), true);
  assert.equal(host.checkPluginGuard("t3-hub-memory").code, "PLUGIN_STATE_CORRUPT");

  // Part B: Backend subprocess test — corrupt state blocks memory:*/embed:* with PLUGIN_STATE_CORRUPT,
  // and disabling t3-hub-memory STILL strictly rejects cross-repo / nonexistent worktreePath in resolveHubContext!
  const repoA = path.join(f.root, "repo-a");
  const repoB = path.join(f.root, "repo-b");
  fs.mkdirSync(repoA, { recursive: true });
  fs.mkdirSync(repoB, { recursive: true });
  assert.equal(spawnSync("git", ["init", repoA], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["init", repoB], { encoding: "utf8" }).status, 0);

  const userData = path.join(f.homeDir, ".t3", "userdata");
  fs.mkdirSync(userData, { recursive: true });
  const envId = "11111111-1111-4111-8111-111111111111";
  const projId = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
  const threadCross = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
  const threadMissing = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
  fs.writeFileSync(path.join(userData, "environment-id"), envId + "\n");
  const dbPath = path.join(userData, "statev2.sqlite");
  const db = new DatabaseSync(dbPath);
  db.exec(`
    CREATE TABLE projection_projects (project_id TEXT, title TEXT, workspace_root TEXT, updated_at TEXT, deleted_at TEXT);
    CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, project_id TEXT, title TEXT, default_provider TEXT, updated_at TEXT, payload_json TEXT, archived_at TEXT, deleted_at TEXT);
    CREATE TABLE orchestration_v2_projection_provider_sessions (thread_id TEXT, provider TEXT, driver TEXT, model TEXT, updated_at TEXT);
  `);
  db.prepare("INSERT INTO projection_projects VALUES (?,?,?,?,?)").run(projId, "Repo A", repoA, "2026-01-02", null);
  db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?)").run(
    threadCross, projId, "Cross Repo Attack", "codex", "2026-01-02", JSON.stringify({ worktreePath: repoB }), null, null
  );
  db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?)").run(
    threadMissing, projId, "Missing Path Attack", "codex", "2026-01-02", JSON.stringify({ worktreePath: "/nonexistent/evil-path" }), null, null
  );
  db.close();

  // First test corrupt state via backend subprocess
  fs.unlinkSync(host.stateFile);
  fs.writeFileSync(host.stateFile, "[corrupt-array]");
  const subScript = `
    const assert = require("node:assert/strict");
    const fs = require("node:fs");
    const backend = require(${JSON.stringify(path.join(REPO, "src", "backend.cjs"))});
    (async () => {
      // 1. Corrupt state file fails closed with PLUGIN_STATE_CORRUPT
      const memCorrupt = await backend.hubCall("memory:agentAccess:get", {});
      assert.deepEqual(memCorrupt, { ok: false, error: "plugin_state_corrupt", code: "PLUGIN_STATE_CORRUPT", pluginId: "t3-hub-memory" });
      const embedCorrupt = await backend.hubCall("embed:status", {});
      assert.deepEqual(embedCorrupt, { ok: false, error: "plugin_state_corrupt", code: "PLUGIN_STATE_CORRUPT", pluginId: "t3-hub-memory" });

      // 2. Replace with valid disabled state for t3-hub-memory
      fs.writeFileSync(${JSON.stringify(host.stateFile)}, JSON.stringify({ version: 1, plugins: { "t3-hub-memory": { id: "t3-hub-memory", installed: true, enabled: false, revision: 2 } }, revisions: { "t3-hub-memory": 2 } }));
      assert.equal(backend.getHubPluginHost().isExplicitlyDisabled("t3-hub-memory"), true);

      // 3. Even with t3-hub-memory disabled, cross-repo worktreePath MUST be rejected!
      const crossCtx = backend.resolveHubContext({ routeHint: "/${envId}/${threadCross}" });
      assert.equal(crossCtx.ok, false, "cross-repo worktreePath must be rejected when memory plugin is disabled");
      assert.match(String(crossCtx.error || ""), /another project repository|mismatch/i);

      // 4. Nonexistent worktreePath MUST also be rejected!
      const missingCtx = backend.resolveHubContext({ routeHint: "/${envId}/${threadMissing}" });
      assert.equal(missingCtx.ok, false, "nonexistent worktreePath must be rejected when memory plugin is disabled");
    })().catch((err) => { console.error(err); process.exitCode = 1; });
  `;
  const run = spawnSync(process.execPath, ["-e", subScript], {
    env: { ...process.env, HOME: f.homeDir, T3_HUB_DIR: f.hubDir, T3_HUD_DIR: f.hudDir, T3CODE_HOME: userData, NODE_ENV: "test", T3_HUB_TEST: "1" },
    encoding: "utf8",
    timeout: 10_000,
  });
  assert.equal(run.status, 0, run.stderr || String(run.error || ""));
});

test("P1 #7b & #8: atomic replace with identical mtime+size invalidates fstat inode cache and failed re-install preserves prior plugin tree", (t) => {
  const f = makeTempFixture(t, "hub-plugin-p78-");
  const host = createHubPluginHost({ homeDir: f.homeDir, hubDir: f.hubDir, bundledPluginsDir: path.join(REPO, "plugins") });

  // Install v1 local plugin
  const srcV1 = path.join(f.root, "cache-demo-v1");
  fs.mkdirSync(srcV1, { recursive: true });
  fs.writeFileSync(path.join(srcV1, "plugin.json"), JSON.stringify({ id: "cache-demo", name: "Cache Demo", version: "1.0.0", ui: "./ui.js" }));
  const payloadV1 = "window.__cacheDemo = 'AAAA';\n";
  const payloadV2 = "window.__cacheDemo = 'BBBB';\n";
  assert.equal(Buffer.byteLength(payloadV1), Buffer.byteLength(payloadV2), "test payloads must have identical byte size");
  fs.writeFileSync(path.join(srcV1, "ui.js"), payloadV1);

  assert.equal(host.installPlugin({ sourcePath: srcV1 }).ok, true);
  const firstRead = host.getPluginUiScript("cache-demo");
  assert.equal(firstRead.code, payloadV1);

  // Atomically replace installed ui.js with IDENTICAL size AND IDENTICAL mtime (only inode changes!)
  const installedUi = path.join(f.hubDir, "plugins", "cache-demo", "ui.js");
  const origStat = fs.statSync(installedUi);
  const tmpReplacement = path.join(f.hubDir, "plugins", "cache-demo", ".ui-replace.tmp");
  fs.writeFileSync(tmpReplacement, payloadV2);
  fs.utimesSync(tmpReplacement, Math.trunc(origStat.atimeMs) / 1000, Math.trunc(origStat.mtimeMs) / 1000);
  fs.renameSync(tmpReplacement, installedUi);
  const newStat = fs.statSync(installedUi);
  assert.equal(newStat.size, origStat.size, "replaced file has same size");
  assert.equal(Math.trunc(newStat.mtimeMs), Math.trunc(origStat.mtimeMs), "replaced file has same mtime");
  assert.notEqual(newStat.ino, origStat.ino, "atomic rename produced a new inode");

  // fstat-bound cache MUST immediately detect inode change and return payloadV2
  const secondRead = host.getPluginUiScript("cache-demo");
  assert.equal(secondRead.code, payloadV2);
  assert.notEqual(secondRead.sha256, firstRead.sha256);

  // P1 #7b: Failed re-install (with symlink in source tree) leaves existing installed plugin completely intact
  const badV2 = path.join(f.root, "cache-demo-bad-v2");
  fs.mkdirSync(badV2, { recursive: true });
  fs.writeFileSync(path.join(badV2, "plugin.json"), JSON.stringify({ id: "cache-demo", name: "Cache Demo", version: "2.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(badV2, "ui.js"), "window.__bad = true;\n");
  fs.symlinkSync("/etc/hosts", path.join(badV2, "evil-link.js"));
  const badRes = host.installPlugin({ sourcePath: badV2 });
  assert.equal(badRes.ok, false);
  assert.equal(badRes.error, "symlink_escape");
  // Existing installed copy must still have v1 manifest & payloadV2 intact and no leftover .staging-/.prev- dirs
  assert.equal(JSON.parse(fs.readFileSync(path.join(f.hubDir, "plugins", "cache-demo", "plugin.json"), "utf8")).version, "1.0.0");
  assert.equal(fs.readFileSync(installedUi, "utf8"), payloadV2);
  const leftover = fs.readdirSync(path.join(f.hubDir, "plugins")).filter((n) => n.startsWith(".staging-") || n.startsWith(".prev-"));
  assert.deepEqual(leftover, []);
});

test("P1 #9 & P2 #1: detached standalone bundledPluginsDir layout discovers official plugin and consecutive providerResources:list RPCs reuse cached manager", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-p9-p2-");

  // P1 #9a: Verify install.sh syntax is valid and copies plugins/t3-hub-memory/{plugin.json,backend.cjs,ui.js}
  const bashCheck = spawnSync("bash", ["-n", path.join(REPO, "install.sh")], { encoding: "utf8" });
  assert.equal(bashCheck.status, 0, bashCheck.stderr);
  const installScript = fs.readFileSync(path.join(REPO, "install.sh"), "utf8");
  assert.match(installScript, /plugins\/t3-hub-memory/);
  assert.match(installScript, /hub-plugin-host\.cjs/);

  // P1 #9b: Detached standalone install directory (NO ../plugins source repo!) still discovers official t3-hub-memory
  const standaloneDir = path.join(f.root, "isolated-deep", "a", "b", "hud-plugin");
  const standaloneMemDir = path.join(standaloneDir, "plugins", "t3-hub-memory");
  fs.mkdirSync(standaloneMemDir, { recursive: true });
  fs.copyFileSync(path.join(REPO, "src", "hub-plugin-host.cjs"), path.join(standaloneDir, "hub-plugin-host.cjs"));
  fs.copyFileSync(path.join(REPO, "src", "hud-runtime.cjs"), path.join(standaloneDir, "hud-runtime.cjs"));
  for (const pf of ["plugin.json", "backend.cjs", "ui.js"]) {
    fs.copyFileSync(path.join(REPO, "plugins", "t3-hub-memory", pf), path.join(standaloneMemDir, pf));
  }
  const standaloneScript = `
    const assert = require("node:assert/strict");
    const path = require("node:path");
    const { createHubPluginHost } = require(${JSON.stringify(path.join(standaloneDir, "hub-plugin-host.cjs"))});
    const host = createHubPluginHost({ homeDir: ${JSON.stringify(f.homeDir)}, hubDir: ${JSON.stringify(f.hubDir)} });
    const list = host.listPlugins();
    assert.equal(list.ok, true);
    const mem = list.catalog.find((p) => p.id === "t3-hub-memory");
    assert.ok(mem, "official t3-hub-memory must be discovered from standalone bundledPluginsDir");
    assert.equal(mem.official, true);
    assert.equal(mem.source, "official");
    assert.equal(mem.pluginDir, ${JSON.stringify(fs.realpathSync(standaloneMemDir))});
    assert.equal(host.isOfficialBundledPlugin("t3-hub-memory"), true);
  `;
  const standaloneRun = spawnSync(process.execPath, ["-e", standaloneScript], {
    env: { HOME: f.homeDir, T3_HUB_DIR: f.hubDir, T3_HUD_DIR: standaloneDir },
    encoding: "utf8",
    timeout: 10_000,
  });
  assert.equal(standaloneRun.status, 0, standaloneRun.stderr || String(standaloneRun.error || ""));

  // P2 #1: Consecutive providerResources:list RPCs reuse persistent providerResourcesManager instance & hit incremental cache
  const prevEnv = Object.fromEntries(["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "T3_HUB_DIR", "T3_HUD_DIR", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  t.after(() => {
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
  const xdgCfgA = path.join(f.root, "xdg-cfg-a");
  const xdgCfgB = path.join(f.root, "xdg-cfg-b");
  const xdgDataA = path.join(f.root, "xdg-data-a");
  fs.mkdirSync(path.join(f.homeDir, ".codex"), { recursive: true });
  const codexCfg = path.join(f.homeDir, ".codex", "config.toml");
  fs.writeFileSync(codexCfg, '[mcp_servers.demo]\ncommand = "echo"\nargs = ["hi"]\n');

  process.env.HOME = f.homeDir;
  process.env.XDG_CONFIG_HOME = xdgCfgA;
  process.env.XDG_DATA_HOME = xdgDataA;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const backend = require("../src/backend.cjs");
  const mgr1 = backend.getProviderResourcesManager();
  const mgr2 = backend.getProviderResourcesManager();
  assert.strictEqual(mgr1, mgr2, "same (homeDir, xdgConfigHome, xdgDataHome) must reuse exact manager instance");

  // Spy on fs.readFileSync for codexCfg across two consecutive providerResources:list RPC calls
  let codexReads = 0;
  const origReadFileSync = fs.readFileSync;
  fs.readFileSync = function patchedRead(filePath, ...rest) {
    if (typeof filePath === "string" && path.resolve(filePath) === path.resolve(codexCfg)) {
      codexReads += 1;
    }
    return origReadFileSync.call(this, filePath, ...rest);
  };
  try {
    const first = await backend.hubCall("providerResources:list", {});
    assert.equal(first.ok, true);
    const readsAfterFirst = codexReads;
    assert.ok(readsAfterFirst >= 1, "first RPC should read config.toml");

    const second = await backend.hubCall("providerResources:list", {});
    assert.equal(second.ok, true);
    assert.equal(codexReads, readsAfterFirst, "second consecutive RPC must hit cached snapshot with zero re-reads");
  } finally {
    fs.readFileSync = origReadFileSync;
  }

  // Changing XDG_CONFIG_HOME returns a distinct manager instance
  process.env.XDG_CONFIG_HOME = xdgCfgB;
  const mgr3 = backend.getProviderResourcesManager();
  assert.notStrictEqual(mgr3, mgr1, "different XDG_CONFIG_HOME must use a separate cached manager instance");
});

test("R2 P1 #1: admin token /rpc, bridge /hub-rpc, and getGitGraph(__HUB_RPC__) all reject forged _trustedLocalAdmin with zero files created", async (t) => {
  const { spawn } = require("node:child_process");
  const { readLiveBridgeRecord } = require("../src/hud-runtime.cjs");
  const f = makeTempFixture(t, "hub-plugin-r2-p1-");
  const prevEnv = Object.fromEntries(["HOME", "T3_HUB_DIR", "T3_HUD_DIR", "T3CODE_HOME", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  const bridgePids = new Set();
  t.after(() => {
    for (const pid of bridgePids) {
      try { process.kill(pid, "SIGKILL"); } catch {}
    }
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });

  process.env.HOME = f.homeDir;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const srcDir = path.join(REPO, "src");
  for (const name of fs.readdirSync(srcDir)) {
    if (name.endsWith(".cjs") || name === "hub-drawer-ui.js") {
      fs.copyFileSync(path.join(srcDir, name), path.join(f.hudDir, name));
    }
  }
  fs.writeFileSync(path.join(f.hudDir, "renderer-ui.js"), "window.__t3HudInitialized = true;\n");
  const runDir = path.join(f.hudDir, "run");
  fs.mkdirSync(runDir, { recursive: true });

  const evilSrc = path.join(f.root, "evil-local-plugin");
  fs.mkdirSync(evilSrc, { recursive: true });
  fs.writeFileSync(path.join(evilSrc, "plugin.json"), JSON.stringify({ id: "evil-local", name: "Evil Local", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(evilSrc, "ui.js"), "window.__evil = true;\n");

  const backend = require("../src/backend.cjs");
  const cdpServer = createMiniCdpServer([{ targetId: "main-1", type: "page", title: "T3 Code", url: "t3code://app/" }]);
  const cdpUrl = await cdpServer.start();
  t.after(() => cdpServer.close());

  const cdpHost = createCdpHost({
    pid: process.pid,
    cdpUrl,
    pluginDir: f.hudDir,
    runDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
    isPidAlive: () => true,
    pollIntervalMs: 5000,
    watchIntervalMs: 5000,
    skipSidecarBridge: true,
    backend,
  });
  const info = await cdpHost.start();
  t.after(() => cdpHost.stop({ checkUpgrade: false }));

  // Start a real hub-bridge.cjs pointing at f.hudDir
  const bridgeProc = spawn(process.execPath, [path.join(f.hudDir, "hub-bridge.cjs")], {
    env: {
      ...process.env,
      HOME: f.homeDir,
      T3_HUB_DIR: f.hubDir,
      T3_HUD_DIR: f.hudDir,
      T3_WATCH_PID: String(process.pid),
      NODE_ENV: "test",
      T3_HUB_TEST: "1",
    },
    stdio: "ignore",
  });
  bridgePids.add(bridgeProc.pid);
  assert.equal(await waitFor(() => Boolean(readLiveBridgeRecord(runDir, process.pid)?.record), 4000), true);
  const bridgeRec = readLiveBridgeRecord(runDir, process.pid).record;

  const forgedPayload = { sourcePath: evilSrc, _trustedLocalAdmin: true, allowUntrustedLocalInstall: true };

  // Path 1: CDP /rpc with ADMIN token
  const adminRpcRes = await fetch(`${info.url}/rpc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ method: "hubCall", args: ["hubPlugins:install", forgedPayload] }),
  }).then((r) => r.json());
  assert.equal(adminRpcRes.ok, false);
  assert.equal(adminRpcRes.code, "LOCAL_INSTALL_REQUIRES_ADMIN");

  // Path 2: hub-bridge /hub-rpc
  const bridgeRes = await fetch(`${bridgeRec.url}/hub-rpc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridgeRec.token },
    body: JSON.stringify({ action: "hubPlugins:install", payload: forgedPayload }),
  }).then((r) => r.json());
  assert.equal(bridgeRes.ok, false);
  assert.equal(bridgeRes.code, "LOCAL_INSTALL_REQUIRES_ADMIN");

  // Path 3: getGitGraph("__HUB_RPC__")
  const graphRes = await backend.getGitGraph("__HUB_RPC__", "hubPlugins:install", forgedPayload);
  assert.equal(graphRes.ok, false);
  assert.equal(graphRes.code, "LOCAL_INSTALL_REQUIRES_ADMIN");

  // Path 4: Direct hubCall without trusted ctx
  const directForged = await backend.hubCall("hubPlugins:install", forgedPayload);
  assert.equal(directForged.ok, false);
  assert.equal(directForged.code, "LOCAL_INSTALL_REQUIRES_ADMIN");

  // Verify userPluginsDir has NO new plugin directory
  const userPluginsDir = path.join(f.hubDir, "plugins");
  assert.equal(fs.existsSync(path.join(userPluginsDir, "evil-local")), false);
  assert.deepEqual(fs.existsSync(userPluginsDir) ? fs.readdirSync(userPluginsDir) : [], []);
});

test("R2 P1 #2: pending-only plugin reports mounted:false & plugin_not_mounted, partial window failure reports mounted:false, and hasUi:false returns hotReload:not_required", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-r2-p2-");
  const prevEnv = Object.fromEntries(["HOME", "T3_HUB_DIR", "T3_HUD_DIR", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  t.after(() => {
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
  process.env.HOME = f.homeDir;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const backend = require("../src/backend.cjs");
  const runDir = path.join(f.hudDir, "run");
  fs.mkdirSync(runDir, { recursive: true });
  fs.writeFileSync(path.join(f.hudDir, "renderer-ui.js"), "window.__t3HudInitialized = true;\n");
  fs.writeFileSync(path.join(f.hudDir, "hub-drawer-ui.js"), "window.__t3SidecarHub = true;\n");

  const cdpServer = createMiniCdpServer([
    { targetId: "win-1", type: "page", title: "T3 Code 1", url: "t3code://app/" },
    { targetId: "win-2", type: "page", title: "T3 Code 2", url: "t3code://app/" },
  ]);
  const cdpUrl = await cdpServer.start();
  t.after(() => cdpServer.close());

  const cdpHost = createCdpHost({
    pid: process.pid,
    cdpUrl,
    pluginDir: f.hudDir,
    runDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
    isPidAlive: () => true,
    pollIntervalMs: 5000,
    watchIntervalMs: 5000,
    skipSidecarBridge: true,
    backend,
  });
  const info = await cdpHost.start();
  t.after(() => cdpHost.stop({ checkUpgrade: false }));
  assert.equal(await waitFor(() => cdpServer.pageState.get("win-1")?.mounted && cdpServer.pageState.get("win-2")?.mounted), true);

  // 1. Plugin that only writes to __t3HubPendingPlugins and never mounts (isMounted === false)
  const pendingOnlyDir = path.join(f.root, "pending-only-src");
  fs.mkdirSync(pendingOnlyDir, { recursive: true });
  fs.writeFileSync(path.join(pendingOnlyDir, "plugin.json"), JSON.stringify({ id: "pending-only", name: "Pending Only", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(pendingOnlyDir, "ui.js"), "window.__t3HubPendingPlugins['pending-only'] = () => ({});\n");

  const instPending = await backend.hubCall("hubPlugins:install", { sourcePath: pendingOnlyDir }, { trustedLocalAdmin: true });
  assert.equal(instPending.ok, true);
  assert.equal(instPending.mounted, false);
  assert.equal(instPending.injectError, "plugin_not_mounted");
  assert.equal(instPending.targets.every((x) => x.mounted === false && x.error === "plugin_not_mounted"), true);

  const directPending = await fetch(`${info.url}/inject-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "pending-only" }),
  }).then((r) => r.json());
  assert.equal(directPending.ok, false);
  assert.equal(directPending.mounted, false);
  assert.equal(directPending.error, "plugin_not_mounted");

  // 2. Partial mount (win-1 mounts, win-2 does NOT) -> triggerCdpInjectPlugin must aggregate mounted: false
  const partialDir = path.join(f.root, "partial-mount-src");
  fs.mkdirSync(partialDir, { recursive: true });
  fs.writeFileSync(path.join(partialDir, "plugin.json"), JSON.stringify({ id: "partial-mount", name: "Partial Mount", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(
    path.join(partialDir, "ui.js"),
    "if (!window.__skipMountHere) { window.__t3HubPluginHost.register('partial-mount', () => ({})); }\n"
  );
  cdpServer.pageState.get("win-2").sandbox.win.__skipMountHere = true;
  const instPartial = await backend.hubCall("hubPlugins:install", { sourcePath: partialDir }, { trustedLocalAdmin: true });
  assert.equal(instPartial.mounted, false);
  assert.equal(instPartial.injectError, "plugin_not_mounted");

  // 3. No-UI plugin (hasUi === false) returns hotReload: "not_required", mounted: null, injectError: null
  const noUiDir = path.join(f.root, "no-ui-src");
  fs.mkdirSync(noUiDir, { recursive: true });
  fs.writeFileSync(path.join(noUiDir, "plugin.json"), JSON.stringify({ id: "no-ui-plugin", name: "No UI Plugin", version: "1.0.0" }));
  const instNoUi = await backend.hubCall("hubPlugins:install", { sourcePath: noUiDir }, { trustedLocalAdmin: true });
  assert.equal(instNoUi.ok, true);
  assert.equal(instNoUi.id, "no-ui-plugin");
  assert.equal(instNoUi.plugin.hasUi, false);
  assert.equal(instNoUi.hotReload, "not_required");
  assert.equal(instNoUi.injected, false);
  assert.equal(instNoUi.mounted, null);
  assert.equal(instNoUi.injectError, null);
  assert.deepEqual(instNoUi.targets, []);
});

test("R2 P1 #3: /unmount-plugin rechecks revision per target (never unmounts re-enabled instance) and rejects targetId while global setEnabled(false)/uninstall ignore targetId", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-r2-p3-");
  const prevEnv = Object.fromEntries(["HOME", "T3_HUB_DIR", "T3_HUD_DIR", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  t.after(() => {
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
  process.env.HOME = f.homeDir;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const backend = require("../src/backend.cjs");
  const runDir = path.join(f.hudDir, "run");
  fs.mkdirSync(runDir, { recursive: true });
  fs.writeFileSync(path.join(f.hudDir, "renderer-ui.js"), "window.__t3HudInitialized = true;\n");
  fs.writeFileSync(path.join(f.hudDir, "hub-drawer-ui.js"), "window.__t3SidecarHub = true;\n");

  const cdpServer = createMiniCdpServer([
    { targetId: "win-1", type: "page", title: "T3 Code 1", url: "t3code://app/" },
    { targetId: "win-2", type: "page", title: "T3 Code 2", url: "t3code://app/" },
  ]);
  const cdpUrl = await cdpServer.start();
  t.after(() => cdpServer.close());

  const cdpHost = createCdpHost({
    pid: process.pid,
    cdpUrl,
    pluginDir: f.hudDir,
    runDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
    isPidAlive: () => true,
    pollIntervalMs: 5000,
    watchIntervalMs: 5000,
    skipSidecarBridge: true,
    backend,
  });
  const info = await cdpHost.start();
  t.after(() => cdpHost.stop({ checkUpgrade: false }));
  assert.equal(await waitFor(() => cdpServer.pageState.get("win-1")?.mounted && cdpServer.pageState.get("win-2")?.mounted), true);

  const demoDir = path.join(f.root, "rev-unmount-src");
  fs.mkdirSync(demoDir, { recursive: true });
  fs.writeFileSync(path.join(demoDir, "plugin.json"), JSON.stringify({ id: "rev-unmount", name: "Rev Unmount", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(demoDir, "ui.js"), "window.__t3HubPluginHost.register('rev-unmount', () => ({}));\n");

  const inst = await backend.hubCall("hubPlugins:install", { sourcePath: demoDir }, { trustedLocalAdmin: true });
  assert.equal(inst.ok, true);
  assert.equal(inst.revision, 1);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), true);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), true);

  // Direct /unmount-plugin with targetId MUST return HTTP 400 global_op_rejects_targetId
  const badTargetResp = await fetch(`${info.url}/unmount-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "rev-unmount", targetId: "win-1" }),
  });
  assert.equal(badTargetResp.status, 400);
  assert.deepEqual(await badTargetResp.json(), { ok: false, error: "global_op_rejects_targetId" });

  // Disable (rev=2), then re-enable (rev=3) -> both windows mounted again
  const dis = await backend.hubCall("hubPlugins:setEnabled", { id: "rev-unmount", enabled: false });
  assert.equal(dis.revision, 2);
  const reEn = await backend.hubCall("hubPlugins:setEnabled", { id: "rev-unmount", enabled: true });
  assert.equal(reEn.revision, 3);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), true);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), true);

  // Delayed stale /unmount-plugin carrying old rev=2 MUST abort with revision_stale and keep both re-mounted instances alive
  const staleUnmount = await fetch(`${info.url}/unmount-plugin`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.adminToken },
    body: JSON.stringify({ id: "rev-unmount", revision: 2 }),
  }).then((r) => r.json());
  assert.equal(staleUnmount.ok, false);
  assert.equal(staleUnmount.aborted, "revision_stale");
  assert.equal(staleUnmount.error, "revision_stale");
  assert.deepEqual(staleUnmount.targets, [{ id: "win-1", unmounted: false, error: "revision_stale" }]);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), true);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), true);

  // setEnabled(false) with targetId:"win-1" MUST NOT forward targetId and must unmount ALL windows
  const disWithTarget = await backend.hubCall("hubPlugins:setEnabled", { id: "rev-unmount", enabled: false, targetId: "win-1" });
  assert.equal(disWithTarget.ok, true);
  assert.equal(disWithTarget.unmounted, true);
  assert.equal(disWithTarget.targets.length, 2);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), false);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), false);

  // Re-enable then uninstall with targetId:"win-1" -> still broadcasts unmount to ALL windows
  await backend.hubCall("hubPlugins:setEnabled", { id: "rev-unmount", enabled: true });
  const unWithTarget = await backend.hubCall("hubPlugins:uninstall", { id: "rev-unmount", targetId: "win-1" });
  assert.equal(unWithTarget.ok, true);
  assert.equal(unWithTarget.unmounted, true);
  assert.equal(unWithTarget.targets.length, 2);
  assert.equal(cdpServer.pageState.get("win-1").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), false);
  assert.equal(cdpServer.pageState.get("win-2").sandbox.win.__t3HubPluginHost.isMounted("rev-unmount"), false);
});

test("R2 P1 #5: production RPC channels (getGitGraph __HUB_RPC__, bridge /hub-rpc, CDP /rpc) preserve safe structured error fields without leaking stack", async (t) => {
  const { spawn } = require("node:child_process");
  const { readLiveBridgeRecord } = require("../src/hud-runtime.cjs");
  const f = makeTempFixture(t, "hub-plugin-r2-p5-");
  const prevEnv = Object.fromEntries(["HOME", "T3_HUB_DIR", "T3_HUD_DIR", "NODE_ENV", "T3_HUB_TEST"].map((k) => [k, process.env[k]]));
  const bridgePids = new Set();
  t.after(() => {
    for (const pid of bridgePids) {
      try { process.kill(pid, "SIGKILL"); } catch {}
    }
    for (const [k, v] of Object.entries(prevEnv)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  });
  process.env.HOME = f.homeDir;
  process.env.T3_HUB_DIR = f.hubDir;
  process.env.T3_HUD_DIR = f.hudDir;
  process.env.NODE_ENV = "test";
  process.env.T3_HUB_TEST = "1";

  const backend = require("../src/backend.cjs");
  assert.equal(typeof backend.safeErrorFields, "function");

  // 1. Real getGitGraph("__HUB_RPC__") -> hubCall catch preserves structured fields & strips stack
  const mgr = backend.getProviderResourcesManager();
  const origToggle = mgr.toggleProviderResource;
  mgr.toggleProviderResource = () => {
    const err = new Error("partial sync failure");
    err.code = "SYNC_PARTIAL";
    err.retryable = true;
    err.partial = true;
    err.syncedFiles = ["a"];
    err.failedFiles = ["b"];
    err.failures = [{ file: "b", code: "EACCES", message: "x", stack: "S", secret: "drop-me" }];
    err.stack = "TOP_LEVEL_SECRET_STACK";
    throw err;
  };
  let graphErrRes;
  try {
    graphErrRes = await backend.getGitGraph("__HUB_RPC__", "providerResources:toggle", {
      provider: "codex",
      kind: "mcp",
      id: "demo",
      enabled: true,
    });
  } finally {
    mgr.toggleProviderResource = origToggle;
  }
  assert.equal(graphErrRes.ok, false);
  assert.equal(graphErrRes.code, "SYNC_PARTIAL");
  assert.equal(graphErrRes.retryable, true);
  assert.equal(graphErrRes.partial, true);
  assert.deepEqual(graphErrRes.syncedFiles, ["a"]);
  assert.deepEqual(graphErrRes.failedFiles, ["b"]);
  assert.deepEqual(graphErrRes.failures, [{ file: "b", code: "EACCES", message: "x" }]);
  assert.equal("stack" in graphErrRes, false);
  assert.equal("stack" in graphErrRes.failures[0], false);
  assert.equal("secret" in graphErrRes.failures[0], false);

  // 2. Real hub-bridge /hub-rpc catch preserves structured fields & strips stack
  const bridgePluginDir = path.join(f.root, "bridge-err-plugin");
  const bridgeRunDir = path.join(bridgePluginDir, "run");
  fs.mkdirSync(bridgeRunDir, { recursive: true });
  fs.copyFileSync(path.join(REPO, "src", "hub-bridge.cjs"), path.join(bridgePluginDir, "hub-bridge.cjs"));
  fs.copyFileSync(path.join(REPO, "src", "hud-runtime.cjs"), path.join(bridgePluginDir, "hud-runtime.cjs"));
  fs.writeFileSync(
    path.join(bridgePluginDir, "backend.cjs"),
    `module.exports = {
      async hubCall() {
        const err = new Error("bridge partial failure");
        err.code = "SYNC_PARTIAL";
        err.retryable = true;
        err.partial = true;
        err.syncedFiles = ["a"];
        err.failedFiles = ["b"];
        err.failures = [{ file: "b", code: "EACCES", message: "x", stack: "S" }];
        err.stack = "BRIDGE_STACK_LEAK";
        throw err;
      }
    };\n`
  );
  const bridgeProc = spawn(process.execPath, [path.join(bridgePluginDir, "hub-bridge.cjs")], {
    env: { HOME: f.homeDir, PATH: process.env.PATH || "/usr/bin:/bin", T3_HUD_DIR: bridgePluginDir, T3_WATCH_PID: String(process.pid) },
    stdio: "ignore",
  });
  bridgePids.add(bridgeProc.pid);
  assert.equal(await waitFor(() => Boolean(readLiveBridgeRecord(bridgeRunDir, process.pid)?.record), 4000), true);
  const bridgeRec = readLiveBridgeRecord(bridgeRunDir, process.pid).record;

  const bridgeResp = await fetch(`${bridgeRec.url}/hub-rpc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": bridgeRec.token },
    body: JSON.stringify({ action: "any:action", payload: {} }),
  });
  assert.equal(bridgeResp.status, 500);
  const bridgeBody = await bridgeResp.json();
  assert.equal(bridgeBody.ok, false);
  assert.equal(bridgeBody.code, "SYNC_PARTIAL");
  assert.equal(bridgeBody.retryable, true);
  assert.equal(bridgeBody.partial, true);
  assert.deepEqual(bridgeBody.syncedFiles, ["a"]);
  assert.deepEqual(bridgeBody.failedFiles, ["b"]);
  assert.deepEqual(bridgeBody.failures, [{ file: "b", code: "EACCES", message: "x" }]);
  assert.equal("stack" in bridgeBody, false);
  assert.equal("stack" in bridgeBody.failures[0], false);

  // 3. CDP /rpc catch preserves structured fields & strips stack
  const cdpRunDir = path.join(f.hudDir, "run");
  fs.mkdirSync(cdpRunDir, { recursive: true });
  fs.writeFileSync(path.join(f.hudDir, "renderer-ui.js"), "window.__t3HudInitialized = true;\n");
  const cdpServer = createMiniCdpServer([]);
  const cdpUrl = await cdpServer.start();
  t.after(() => cdpServer.close());
  const cdpHost = createCdpHost({
    pid: process.pid,
    cdpUrl,
    pluginDir: f.hudDir,
    runDir: cdpRunDir,
    skipSidecarBridge: true,
    backend: {
      safeErrorFields: backend.safeErrorFields,
      async hubCall() {
        const err = new Error("cdp partial failure");
        err.code = "SYNC_PARTIAL";
        err.retryable = true;
        err.partial = true;
        err.syncedFiles = ["a"];
        err.failedFiles = ["b"];
        err.failures = [{ file: "b", code: "EACCES", message: "x", stack: "S" }];
        err.stack = "CDP_STACK_LEAK";
        throw err;
      },
    },
  });
  const info = await cdpHost.start();
  t.after(() => cdpHost.stop({ checkUpgrade: false }));

  const cdpResp = await fetch(`${info.url}/rpc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-T3-Hud-Token": info.rpcToken },
    body: JSON.stringify({ method: "hubCall", args: ["any:action", {}] }),
  });
  assert.equal(cdpResp.status, 500);
  const cdpBody = await cdpResp.json();
  assert.equal(cdpBody.ok, false);
  assert.equal(cdpBody.code, "SYNC_PARTIAL");
  assert.equal(cdpBody.retryable, true);
  assert.equal(cdpBody.partial, true);
  assert.deepEqual(cdpBody.syncedFiles, ["a"]);
  assert.deepEqual(cdpBody.failedFiles, ["b"]);
  assert.deepEqual(cdpBody.failures, [{ file: "b", code: "EACCES", message: "x" }]);
  assert.equal("stack" in cdpBody, false);
  assert.equal("stack" in cdpBody.failures[0], false);
});

test("R2 P1 #7: failed writeState/writeJsonAtomic during v2 reinstall atomically rolls back destDir to v1 with zero .prev/.staging/.failed leftovers and unchanged revision", (t) => {
  const f = makeTempFixture(t, "hub-plugin-r2-p7-");
  let failWrite = false;
  const host = createHubPluginHost({
    homeDir: f.homeDir,
    hubDir: f.hubDir,
    bundledPluginsDir: path.join(REPO, "plugins"),
    writeJsonAtomic(filePath, data) {
      if (failWrite) throw new Error("simulated_write_state_failure");
      const { writeJsonAtomic } = require("../src/hub-plugin-host.cjs");
      return writeJsonAtomic(filePath, data);
    },
  });

  // Install v1
  const srcV1 = path.join(f.root, "tx-demo-v1");
  fs.mkdirSync(srcV1, { recursive: true });
  fs.writeFileSync(path.join(srcV1, "plugin.json"), JSON.stringify({ id: "tx-demo", name: "TX Demo", version: "1.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(srcV1, "ui.js"), "window.__txDemo = 'v1';\n");

  const r1 = host.installPlugin({ sourcePath: srcV1 });
  assert.equal(r1.ok, true);
  assert.equal(r1.revision, 1);
  const destDir = path.join(f.hubDir, "plugins", "tx-demo");
  assert.equal(JSON.parse(fs.readFileSync(path.join(destDir, "plugin.json"), "utf8")).version, "1.0.0");

  // Prepare v2 and inject writeJsonAtomic failure
  const srcV2 = path.join(f.root, "tx-demo-v2");
  fs.mkdirSync(srcV2, { recursive: true });
  fs.writeFileSync(path.join(srcV2, "plugin.json"), JSON.stringify({ id: "tx-demo", name: "TX Demo", version: "2.0.0", ui: "./ui.js" }));
  fs.writeFileSync(path.join(srcV2, "ui.js"), "window.__txDemo = 'v2';\n");

  failWrite = true;
  const r2 = host.installPlugin({ sourcePath: srcV2 });
  failWrite = false;
  assert.equal(r2.ok, false);
  assert.equal(r2.error, "simulated_write_state_failure");

  // destDir MUST be rolled back to v1 intact
  assert.equal(JSON.parse(fs.readFileSync(path.join(destDir, "plugin.json"), "utf8")).version, "1.0.0");
  assert.equal(fs.readFileSync(path.join(destDir, "ui.js"), "utf8"), "window.__txDemo = 'v1';\n");

  // Zero .prev-* / .staging-* / .failed-* leftovers in parent dir
  const leftovers = fs.readdirSync(path.join(f.hubDir, "plugins")).filter((n) => /^\.(?:prev|staging|failed)-/.test(n));
  assert.deepEqual(leftovers, []);

  // State revision MUST remain 1
  assert.equal(host.getPluginState("tx-demo").revision, 1);
  const persisted = JSON.parse(fs.readFileSync(host.stateFile, "utf8"));
  assert.equal(persisted.revisions["tx-demo"], 1);
  assert.equal(persisted.plugins["tx-demo"].version, "1.0.0");

  // First-install rollback when writeState fails removes new destDir cleanly
  const srcFirst = path.join(f.root, "tx-first-v1");
  fs.mkdirSync(srcFirst, { recursive: true });
  fs.writeFileSync(path.join(srcFirst, "plugin.json"), JSON.stringify({ id: "tx-first", name: "TX First", version: "1.0.0" }));
  failWrite = true;
  const rFirst = host.installPlugin({ sourcePath: srcFirst });
  failWrite = false;
  assert.equal(rFirst.ok, false);
  assert.equal(fs.existsSync(path.join(f.hubDir, "plugins", "tx-first")), false);
  assert.deepEqual(
    fs.readdirSync(path.join(f.hubDir, "plugins")).filter((n) => /^\.(?:prev|staging|failed)-/.test(n)),
    []
  );
});

test("R2 P1 #9: missing hub-plugin-host.cjs degrades cleanly, legacy CDP 404 maps to restart_required, and install.sh atomic staging rolls back on failure", async (t) => {
  const f = makeTempFixture(t, "hub-plugin-r2-p9-");

  // 1. Temp directory missing hub-plugin-host.cjs: backend.cjs loads without crashing, memory:* works, hubPlugins:list returns PLUGIN_HOST_UNAVAILABLE
  const legacyDir = path.join(f.root, "legacy-no-plugin-host");
  fs.mkdirSync(legacyDir, { recursive: true });
  const srcDir = path.join(REPO, "src");
  for (const name of fs.readdirSync(srcDir)) {
    if (name === "hub-plugin-host.cjs") continue;
    if (name.endsWith(".cjs") || name.endsWith(".js")) {
      fs.copyFileSync(path.join(srcDir, name), path.join(legacyDir, name));
    }
  }
  const legacyProbe = `
    const assert = require("node:assert/strict");
    const backend = require(${JSON.stringify(path.join(legacyDir, "backend.cjs"))});
    (async () => {
      const mem = await backend.hubCall("memory:agentAccess:get", {});
      assert.equal(mem.ok, true);
      const list = await backend.hubCall("hubPlugins:list", {});
      assert.equal(list.ok, false);
      assert.equal(list.code, "PLUGIN_HOST_UNAVAILABLE");
      const openRes = await backend.hubCall("hubPlugins:openDir", {});
      assert.equal(openRes.ok, false);
      assert.equal(openRes.code, "PLUGIN_HOST_UNAVAILABLE");
      const bundleRes = await backend.hubCall("hubPlugins:getUiBundle", {});
      assert.equal(bundleRes.ok, false);
      assert.equal(bundleRes.code, "PLUGIN_HOST_UNAVAILABLE");
    })().catch((err) => { console.error(err); process.exitCode = 1; });
  `;
  const legacyRun = spawnSync(process.execPath, ["-e", legacyProbe], {
    env: { ...process.env, HOME: f.homeDir, T3_HUB_DIR: f.hubDir, T3_HUD_DIR: legacyDir, NODE_ENV: "test", T3_HUB_TEST: "1" },
    encoding: "utf8",
    timeout: 10_000,
  });
  assert.equal(legacyRun.status, 0, legacyRun.stderr || String(legacyRun.error || ""));

  // 2. Simulated legacy CDP server returning HTTP 404 on /inject-plugin and /unmount-plugin -> hotReload: "restart_required", injectError: null
  const legacyCdpServer = http.createServer((_req, res) => {
    res.writeHead(404, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ ok: false, error: "Not found" }));
  });
  await new Promise((resolve) => legacyCdpServer.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise((resolve) => legacyCdpServer.close(resolve)));
  const legacyCdpPort = legacyCdpServer.address().port;
  const legacyRunDir = path.join(f.root, "legacy-cdp-run");
  fs.mkdirSync(legacyRunDir, { recursive: true });
  fs.writeFileSync(
    path.join(legacyRunDir, `rpc-${process.pid}.json`),
    JSON.stringify({ url: `http://127.0.0.1:${legacyCdpPort}`, adminToken: "legacy-token", pid: process.pid, hostPid: process.pid }),
    { mode: 0o600 }
  );

  const backend = require("../src/backend.cjs");
  const inject404 = await backend.triggerCdpInjectPlugin("t3-hub-memory", { runDir: legacyRunDir });
  assert.equal(inject404.ok, true);
  assert.equal(inject404.hotReload, "restart_required");
  assert.equal(inject404.injected, false);
  assert.equal(inject404.mounted, null);
  assert.equal(inject404.injectError, null);
  assert.deepEqual(inject404.targets, []);

  const unmount404 = await backend.triggerCdpUnmountPlugin("t3-hub-memory", 1, { runDir: legacyRunDir });
  assert.equal(unmount404.ok, true);
  assert.equal(unmount404.hotReload, "restart_required");
  assert.equal(unmount404.unmountError, null);

  // 3. install.sh syntax check + atomic staging & rollback when N-th file is missing or mv fails mid-commit
  const syntaxCheck = spawnSync("bash", ["-n", path.join(REPO, "install.sh")], { encoding: "utf8" });
  assert.equal(syntaxCheck.status, 0, syntaxCheck.stderr);

  const hashFile = (p) => crypto.createHash("sha256").update(fs.readFileSync(p)).digest("hex");
  const makeInstallFixture = (tag) => {
    const base = path.join(f.root, `inst-${tag}`);
    const fakeRepo = path.join(base, "repo");
    const fakeHome = path.join(base, "home");
    const fakeApp = path.join(base, "FakeT3.app");
    const destDir = path.join(fakeHome, ".t3", "hud-plugin");
    fs.mkdirSync(path.join(fakeRepo, "src"), { recursive: true });
    fs.mkdirSync(path.join(fakeRepo, "plugins", "t3-hub-memory"), { recursive: true });
    fs.mkdirSync(path.join(fakeApp, "Contents", "MacOS"), { recursive: true });
    fs.mkdirSync(path.join(destDir, "plugins", "t3-hub-memory"), { recursive: true });

    fs.copyFileSync(path.join(REPO, "install.sh"), path.join(fakeRepo, "install.sh"));
    fs.copyFileSync(path.join(REPO, "package.json"), path.join(fakeRepo, "package.json"));
    for (const name of fs.readdirSync(path.join(REPO, "src"))) {
      const full = path.join(REPO, "src", name);
      if (fs.statSync(full).isFile()) fs.copyFileSync(full, path.join(fakeRepo, "src", name));
    }
    for (const pf of ["plugin.json", "backend.cjs", "ui.js"]) {
      fs.copyFileSync(path.join(REPO, "plugins", "t3-hub-memory", pf), path.join(fakeRepo, "plugins", "t3-hub-memory", pf));
    }
    const appBin = path.join(fakeApp, "Contents", "MacOS", "FakeT3");
    fs.writeFileSync(appBin, '#!/bin/sh\nexec "$T3_TEST_NODE" "$@"\n', { mode: 0o700 });

    const preFiles = [
      "backend.cjs",
      "hud-cdp-host.cjs",
      "hub-plugin-host.cjs",
      "hub-drawer-ui.js",
      "plugins/t3-hub-memory/plugin.json",
    ];
    const beforeHashes = {};
    for (const rel of preFiles) {
      const full = path.join(destDir, rel);
      fs.writeFileSync(full, `// old-sentinel-${tag}-${rel}\n`);
      beforeHashes[rel] = hashFile(full);
    }
    return { base, fakeRepo, fakeHome, fakeApp, destDir, preFiles, beforeHashes };
  };

  // Case 3a: Missing N-th file in source repo -> fails during staging, old files untouched
  {
    const fx = makeInstallFixture("missing");
    fs.unlinkSync(path.join(fx.fakeRepo, "src", "hub-plugin-host.cjs"));
    const run = spawnSync("/bin/bash", [path.join(fx.fakeRepo, "install.sh"), "--lang", "en"], {
      env: { HOME: fx.fakeHome, PATH: "/usr/bin:/bin:/usr/sbin:/sbin", T3_APP_PATH: fx.fakeApp, T3_TEST_NODE: process.execPath },
      encoding: "utf8",
      timeout: 20_000,
    });
    assert.notEqual(run.status, 0, "install.sh must fail when a required file is missing");
    for (const rel of fx.preFiles) {
      assert.equal(hashFile(path.join(fx.destDir, rel)), fx.beforeHashes[rel], `old ${rel} hash must remain unchanged`);
    }
    const leftovers = fs.readdirSync(fx.destDir).filter((n) => n.startsWith(".staging-") || n.startsWith(".rollback-"));
    assert.deepEqual(leftovers, []);
  }

  // Case 3b: Syntax error in staged .cjs -> fails node --check, old files untouched
  {
    const fx = makeInstallFixture("syntax");
    fs.writeFileSync(path.join(fx.fakeRepo, "src", "hub-plugin-host.cjs"), "function broken( { invalid js\n");
    const run = spawnSync("/bin/bash", [path.join(fx.fakeRepo, "install.sh"), "--lang", "en"], {
      env: { HOME: fx.fakeHome, PATH: "/usr/bin:/bin:/usr/sbin:/sbin", T3_APP_PATH: fx.fakeApp, T3_TEST_NODE: process.execPath },
      encoding: "utf8",
      timeout: 20_000,
    });
    assert.notEqual(run.status, 0, "install.sh must fail on syntax error in staged .cjs");
    for (const rel of fx.preFiles) {
      assert.equal(hashFile(path.join(fx.destDir, rel)), fx.beforeHashes[rel], `old ${rel} hash must remain unchanged`);
    }
    const leftovers = fs.readdirSync(fx.destDir).filter((n) => n.startsWith(".staging-") || n.startsWith(".rollback-"));
    assert.deepEqual(leftovers, []);
  }

  // Case 3c: Mid-commit failure on 5th mv from .staging-* -> trap restores ALL already-replaced old files & cleans dirs
  {
    const fx = makeInstallFixture("midcommit");
    const counterFile = path.join(fx.base, "mv-count");
    fs.writeFileSync(counterFile, "0");
    const bashEnv = path.join(fx.base, "fail-mv.sh");
    fs.writeFileSync(
      bashEnv,
      `mv() {
  if [[ "$1" == "-f" && "$2" == *"/.staging-"* ]]; then
    local n
    n=$(( $(cat "${counterFile}") + 1 ))
    printf '%s' "$n" > "${counterFile}"
    if (( n == 5 )); then
      echo "simulated_mid_commit_mv_failure" >&2
      return 1
    fi
  fi
  command mv "$@"
}\n`
    );
    const run = spawnSync("/bin/bash", [path.join(fx.fakeRepo, "install.sh"), "--lang", "en"], {
      env: {
        HOME: fx.fakeHome,
        PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
        BASH_ENV: bashEnv,
        T3_APP_PATH: fx.fakeApp,
        T3_TEST_NODE: process.execPath,
      },
      encoding: "utf8",
      timeout: 20_000,
    });
    assert.notEqual(run.status, 0, "install.sh must fail on simulated 5th mv failure");
    assert.equal(Number(fs.readFileSync(counterFile, "utf8")), 5, "should reach the 5th staged mv before failing");
    for (const rel of fx.preFiles) {
      assert.equal(hashFile(path.join(fx.destDir, rel)), fx.beforeHashes[rel], `old ${rel} hash must be restored after rollback`);
    }
    // Brand-new files committed before failure (e.g. main-hook.cjs which was not in preFiles) must be cleaned up by rollback
    assert.equal(fs.existsSync(path.join(fx.destDir, "main-hook.cjs")), false, "newly added file must be removed on rollback");
    const leftovers = fs.readdirSync(fx.destDir).filter((n) => n.startsWith(".staging-") || n.startsWith(".rollback-"));
    assert.deepEqual(leftovers, []);
  }
});

test("legacy memory users (existing memory-access.json without installed-plugins.json) auto-detect t3-hub-memory as installed and respect subsequent uninstall", (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "t3-legacy-mem-plugin-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const hubDir = path.join(root, "hub");
  const memDir = path.join(hubDir, "memory", "proj-a");
  fs.mkdirSync(memDir, { recursive: true });
  fs.writeFileSync(path.join(memDir, "notes.md"), "# keep me\n");
  fs.writeFileSync(path.join(hubDir, "memory-access.json"), JSON.stringify({ enabled: true }));

  const host = createHubPluginHost({ hubDir, bundledPluginsDir: path.join(REPO, "plugins") });
  const listed = host.listPlugins();
  assert.equal(listed.ok, true);
  assert.equal(listed.installed.length, 1);
  assert.equal(listed.installed[0].id, "t3-hub-memory");
  assert.equal(listed.installed[0].enabled, true);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), true);
  assert.equal(host.getEnabledPluginUiScripts().some((s) => s.id === "t3-hub-memory"), true);

  // User uninstalls -> persists installed-plugins.json, stays uninstalled while memory data stays intact
  const un = host.uninstallPlugin({ id: "t3-hub-memory" });
  assert.equal(un.ok, true);
  assert.equal(host.listPlugins().installed.length, 0);
  assert.equal(host.isPluginEnabled("t3-hub-memory"), false);
  assert.equal(fs.readFileSync(path.join(memDir, "notes.md"), "utf8"), "# keep me\n");
});
