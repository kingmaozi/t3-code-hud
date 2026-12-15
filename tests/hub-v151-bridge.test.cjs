"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");
const { createRustHostBackend, extractHintThreadId, normalizeThreadStats } = require("../src/rust-daemon-bridge.cjs");

const uuid = "11111111-1111-4111-8111-111111111111";
const tid = "thread:delegated-task:command%3A7";

function fixture(t) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "t3-v151-")));
  const old = { HOME: process.env.HOME, T3CODE_HOME: process.env.T3CODE_HOME };
  process.env.HOME = process.env.T3CODE_HOME = root;
  const binaryPath = path.join(root, "stub");
  const envFile = path.join(root, "environment-id");
  fs.writeFileSync(binaryPath, `#!${process.execPath}
    const fs = require("node:fs");
    const server = require("node:http").createServer(async (req, res) => {
      let data = "";
      for await (const chunk of req) data += chunk;
      const { action, payload } = JSON.parse(data);
      fs.appendFileSync(process.env.HOME + "/calls", action + "\\n");
      res.end(JSON.stringify({
        ok: true, action, payload, fallbackModelRateRules: [], repoPath: process.env.HOME,
        threadId: payload.threadId === "stale" ? "other" : payload.threadId,
        contextUsed: 0, contextUpdatedMs: 1234, contextCleared: false,
        subagents: [{childThreadId:"child"}, {childThreadId:"child"}, {childThreadId:payload.threadId}, {childThreadId:null}]
      }));
    });
    server.listen(0, "127.0.0.1", () => console.log(JSON.stringify({
      ok: true, url:"http://127.0.0.1:" + server.address().port, token:"fixture", socketPath:"unused"
    })));
  `, { mode: 0o700 });
  const host = createRustHostBackend({ binaryPath, pluginDir: root, hubDir: root, daemonRunDir: root });
  t.after(async () => {
    await host.dispose();
    for (const [k, v] of Object.entries(old)) if (v == null) delete process.env[k]; else process.env[k] = v;
    fs.rmSync(root, { recursive: true, force: true });
  });
  return { host, root, envFile, calls: () => fs.existsSync(path.join(root, "calls")) };
}

test("routes decode once, scoped telemetry follows the DB environment, and raw child ids remain opaque", async t => {
  const { host, envFile } = fixture(t);
  for (const env of [uuid, "remote:west", "legacy"]) {
    fs.writeFileSync(envFile, env + "\n");
    assert.equal((await host.getConfig()).t3EnvironmentId, env);
    for (const prefix of ["/", "t3code://app/#/_t3_env_/"]) {
      const hint = prefix + encodeURIComponent(env) + "/" + encodeURIComponent(tid) + "?tab=chat";
      const stats = await host.getThreadStats(hint);
      assert.equal(stats.threadId, tid);
      assert.equal(stats.environmentId, env);
      assert.equal(stats.isRemote, false);
      assert.deepEqual(stats.descendantChildThreadIds, ["child"]);
      assert.equal(stats.tokens.contextUsed, 0);
      assert.equal(stats.tokens.contextUpdatedMs, 1234);
      assert.equal(stats.tokens.contextCleared, false);
    }
  }
  assert.equal((await host.getThreadStats(tid)).threadId, tid);
  assert.equal((await host.getThreadStats({ id: tid })).threadId, tid);
  assert.equal((await host.getThreadStats("stale")).ok, false);
  assert.equal(extractHintThreadId("/_t3_env_/threads/thread%3Atask%2F7"), "thread:task/7");
  assert.equal(extractHintThreadId("/threads/thread%3Alocal"), "thread:local");
});

test("Git uses the bound project, rejects stale fallback identities and preserves remote Git RPCs", async t => {
  const { host, root, envFile } = fixture(t);
  fs.writeFileSync(envFile, uuid);
  const hint = "/" + uuid + "/" + encodeURIComponent(tid);
  const graph = await host.getGitGraph(hint, 12, { cwd: "/wrong", environmentId: uuid });
  assert.deepEqual(graph.payload, { repoPath: root, maxCommits: 12, threadId: tid, environmentId: uuid });
  assert.equal((await host.getGitGraph(hint, 12, { cwd: root, threadId: "other" })).ok, false);
  const diff = await host.hubCall("git:branchDiffDetail", { threadHint: hint, fallbackCwd: { environmentId: "foreign", cwd: root } });
  assert.equal(diff.remoteOnly, true);
  const remote = await host.getRemoteGitGraph({ environmentId: "foreign", cwd: root });
  assert.equal(remote.action, "git:remoteGraph");
});

test("foreign, missing, unsafe and conflicting bindings never dispatch local data RPCs", async t => {
  const { host, envFile, root, calls } = fixture(t);
  const route = "/_t3_env_/remote%3Awest/" + encodeURIComponent(tid);
  for (const env of [null, uuid, "x".repeat(129), "remote:west\nother"]) {
    if (env != null) fs.writeFileSync(envFile, env);
    for (const hint of [route, "/remote%3Awest/" + encodeURIComponent(tid), { environmentId: "remote:west", threadId: tid }]) {
      assert.equal((await host.getThreadStats(hint)).remoteOnly, true);
      assert.equal((await host.getGitGraph(hint, 20, root)).remoteOnly, true);
      assert.equal((await host.getCommitDetail(hint, "abc1234", root)).remoteOnly, true);
    }
    assert.equal((await host.getGitGraph(tid, 20, { cwd: root, environmentId: "remote:west" })).remoteOnly, true);
    for (const action of ["hub:getContext", "board:get", "memory:search", "memory:save", "git:branchDiffDetail", "telemetry:thread"]) {
      const result = await host.getGitGraph("__HUB_RPC__", action, { threadId: tid, routeHint: route, projectRoot: root });
      assert.equal(result.ok, false, action);
    }
  }
  fs.unlinkSync(envFile);
  fs.writeFileSync(path.join(root, "target"), "remote:west");
  fs.symlinkSync(path.join(root, "target"), envFile);
  assert.equal((await host.getThreadStats(route)).remoteOnly, true);
  for (const bad of ["", "/", "/settings", "/_t3_env_", "/_t3_env_/x//t", "/x/t/extra", "/x/%broken", "/%2e%2e/t", "/draft/d", "/threads/a/extra", "/%74hreads/t", { routeHint: "/threads/t", threadId: "other" }]) {
    assert.equal((await host.getThreadStats(bad)).ok, false, JSON.stringify(bad));
    assert.equal((await host.getGitGraph(bad, 20, root)).ok, false);
  }
  assert.equal(calls(), false);
});

test("remote pricing separates cumulative spend from retained, zero and cleared context", async t => {
  const { host } = fixture(t);
  const payload = {
    threadId: tid, environmentId: "remote:west", provider: "codex",
    turns: [12000, 78100].map(inputTokens => ({ driver: "codex", usage: { inputTokens, outputTokens: 100 } })),
    contextUpdatedMs: 1234,
  };
  for (const [patch, used] of [
    [{ contextUsage: { usedTokens: 12100 } }, 12100],
    [{ contextUsage: { usedTokens: 0 } }, 0],
    [{ contextCleared: true }, null],
    [{ provider: "muse" }, null],
    [{}, 78200],
  ]) {
    const stats = await host.priceRemoteProjection({ ...payload, ...patch });
    assert.equal(stats.isRemote, true);
    assert.equal(stats.tokens.mainTotal, 90300);
    assert.equal(stats.tokens.contextUsed, used);
    assert.equal(stats.context.used, used);
    assert.equal(stats.tokens.contextCleared, !!patch.contextCleared);
    assert.equal(stats.tokens.contextUpdatedMs, 1234);
  }
  const nested = normalizeThreadStats({ ok: true, context: { used: 100 }, tokens: { contextUsed: 0 }, cost: {}, contextUpdatedMs: 0, contextCleared: false });
  assert.equal(nested.context.used, 0);
  assert.equal(nested.tokens.contextUpdatedMs, 0);
  assert.equal(nested.tokens.contextCleared, false);
  const cleared = normalizeThreadStats({ ok: true, context: { used: 100 }, tokens: { contextUsed: null }, cost: {}, contextCleared: true });
  assert.equal(cleared.context.used, null);
});

test("unbound Git validates local paths before routing missing workspaces to Connect", async t => {
  const { host, root, calls } = fixture(t);
  const missing = path.join(root, "remote-only");
  for (const environmentId of [" ", "..", null, "bad\nname"]) {
    assert.equal((await host.getGitGraph(tid, 10, { cwd: root, environmentId })).nonThreadRoute, "__ROUTE_invalid__");
  }
  assert.equal(calls(), false);
  const direct = await host.getGitGraph("stale", 10, { cwd: root, environmentId: "" });
  assert.equal(direct.payload.repoPath, root);
  const fallback = await host.getGitGraph(tid, 10, { cwd: missing, environmentId: "" });
  assert.equal(fallback.payload.repoPath, root);
  assert.deepEqual(await host.getGitGraph("stale", 10, { cwd: missing, environmentId: "" }), {
    ok: false, remoteOnly: true, isRemote: true, remoteCwd: missing, error: "Remote workspace",
  });
  assert.equal((await host.getGitGraph("/_t3_env_/foreign/thread", 10, { cwd: root, environmentId: "" })).remoteOnly, true);
  assert.deepEqual(fs.readFileSync(path.join(root, "calls"), "utf8").trim().split("\n"),
    ["git:graph", "telemetry:thread", "git:graph", "telemetry:thread"]);
});

test("remote runtime follows the current task and retains compatible ACP driver context", async t => {
  const { host } = fixture(t);
  const payload = {
    threadId: tid, provider: "ACPRegistry", taskStartedAtMs: 10000, sampledAtMs: 19000, taskRunId: "current",
    turns: [{ driver: "acpRegistry_A", startedMs: 11000, completedMs: 13000, usage: { inputTokens: 500, outputTokens: 50 } }],
    subagents: [
      { status: "completed", runId: "old", startedAt: "5000", completedAt: 18000 },
      { status: "running", runId: "wakeup-2", startedAt: "12000" },
      { status: "completed", startedAt: null, completedAt: 17000 },
    ],
  };
  const active = await host.priceRemoteProjection(payload);
  assert.deepEqual(active.taskRuntime, { isRunning: true, mainRunning: false, activeSubagentCount: 1,
    startedAtMs: 10000, completedAtMs: null, elapsedMs: 9000 });
  assert.equal(active.context.used, 550);
  payload.subagents[1].completedAt = new Date(15000).toISOString();
  const wakeupDone = await host.priceRemoteProjection(payload);
  assert.equal(wakeupDone.taskRuntime.completedAtMs, 15000);
  payload.subagents.push({ status: "completed", runId: "current", startedAt: null, completedAt: "16000" });
  const done = await host.priceRemoteProjection({ ...payload, provider: "acpRegistry_B" });
  assert.equal(done.context.used, null);
  assert.deepEqual(done.taskRuntime, { isRunning: false, mainRunning: false, activeSubagentCount: 0,
    startedAtMs: 10000, completedAtMs: 16000, elapsedMs: 6000 });
  const busy = await host.priceRemoteProjection({ ...payload, subagents: [...payload.subagents,
    { status: "running", runId: "old", startedAt: 5000 },
    { status: " Waiting ", run_id: "other", completed_at: " " },
  ] });
  assert.deepEqual(busy.taskRuntime, { isRunning: true, mainRunning: false, activeSubagentCount: 2,
    startedAtMs: 10000, completedAtMs: null, elapsedMs: 9000 });
  const main = await host.priceRemoteProjection({ ...payload, isRunning: true, taskStartedAtMs: null });
  assert.equal(main.taskRuntime.elapsedMs, 8000);
  assert.equal(main.taskRuntime.mainRunning, true);
});

test("local runtime preserves daemon timing and counts only unfinished running children on legacy snapshots", () => {
  const raw = { ok: true, threadId: tid, isRunning: false, subagents: [
    { status: " Running ", completedAt: " " }, { status: "running", completedAt: "123" },
    { status: "running", completed_at: 100 }, { status: "completed" },
  ] };
  const taskRuntime = { isRunning: true, mainRunning: false, activeSubagentCount: 1,
    startedAtMs: 10000, completedAtMs: null, elapsedMs: 9000 };
  for (const shape of [raw, { ...raw, tokens: {}, cost: {} }]) {
    const active = normalizeThreadStats({ ...shape, taskRuntime });
    assert.equal(active.taskRuntime, taskRuntime);
    assert.equal(active.isRunning, false);
    assert.deepEqual(normalizeThreadStats(shape).taskRuntime, { ...taskRuntime, startedAtMs: null, elapsedMs: null });
    const main = normalizeThreadStats({ ...shape, isRunning: true, subagents: [] });
    assert.equal(main.taskRuntime.mainRunning, true);
    assert.equal(main.taskRuntime.isRunning, true);
    assert.equal(main.taskRuntime.activeSubagentCount, 0);
  }
});

test("local snapshots expose active identities, previous metrics and suppress stale live values", () => {
  assert.equal(normalizeThreadStats({ ok: true, isRunning: true }).activeTurnIds, undefined);
  assert.deepEqual(normalizeThreadStats({ ok: true, activeTurnId: "legacy" }).activeTurnIds, ["legacy"]);
  const raw = { ok: true, isRunning: true, activeTurnIds: ["provider", "alias"], turnCacheRate: 0.3,
    lastCallCacheRate: 0.4, lastDecodeTps: 44, prevTurnRate: 0.2, prevDecodeTps: 35.56, currentTurnEstimateTps: 32.45 };
  const live = normalizeThreadStats(raw);
  assert.deepEqual(live.activeTurnIds, raw.activeTurnIds);
  assert.equal(live.activeTurnId, "provider");
  assert.equal(live.speed.currentTurnEstimateTps, 32.5);
  assert.equal(live.cache.lastCallRate, 0.4);
  for (const source of [raw, live]) {
    const waiting = normalizeThreadStats({ ...source, runningWithoutActiveTurn: true });
    assert.deepEqual(waiting.activeTurnIds, []);
    assert.equal(waiting.activeTurnId, null);
    assert.equal(waiting.lastDecodeTps, null);
    assert.equal(waiting.currentTurnEstimateTps, null);
    assert.equal(waiting.cache.prevTurnRate, 0.2);
    assert.equal(waiting.speed.prevDecodeTps, 35.6);
    for (const k of ["turnRate", "lastTurnRate", "lastCallRate"]) assert.equal(waiting.cache[k], null);
    for (const k of ["lastDecodeTps", "currentTurnEstimateTps"]) assert.equal(waiting.speed[k], null);
  }
});

test("remote decode uses attributed merged waits, visible streams, per-model buckets and wall time", async t => {
  const { host } = fixture(t);
  const one = { id: "one", driver: "codex", model: "a", status: "completed", startedMs: 0, completedMs: 10000,
    usage: { inputTokens: 100, cachedInputTokens: 30, outputTokens: 300, reasoningTokens: 60 } };
  const two = { ...one, id: "two", model: "b", startedMs: 11000, completedMs: 16000 };
  const payload = { provider: "codex", turns: [one, two],
    toolIntervals: [[3000, 5000, "one"], [-200, 4000, "one", "codex"], [5000, 10000, "one", "muse"], [0, 20000, "foreign"], [11000, 12000, "two"]] };
  const result = await host.priceRemoteProjection(payload);
  assert.equal(result.speed.tokPerSec, 66.7);
  assert.equal(result.speed.e2eTokPerSec, 40);
  assert.equal(result.speed.lastDecodeTps, 75);
  assert.equal(result.speed.durationSec, 4);
  assert.deepEqual(result.speed.byModel, { a: 60, b: 75 });
  assert.equal(result.cache.lastCallRate, null);
  two.streamDecode = { streamSec: 2, visFraction: 0.5 };
  const pure = await host.priceRemoteProjection(payload);
  assert.deepEqual(pure.speed.byModel, { b: 60 });
  assert.equal(pure.speed.durationSec, 2);
  assert.equal(pure.speed.tokPerSec, 60);
  assert.equal(pure.speed.prevDecodeTps, 60);
  assert.equal(pure.speed.e2eTokPerSec, 40);
  const waiting = await host.priceRemoteProjection({ ...payload, isRunning: true });
  assert.equal(waiting.runningWithoutActiveTurn, true);
  assert.equal(waiting.cache.turnRate, null);
  assert.equal(waiting.speed.lastDecodeTps, null);
  assert.equal(waiting.speed.prevDecodeTps, 60);
  assert.equal(waiting.cache.prevTurnRate, 0.3);
  const live = { id: "turn", providerTurnId: "provider", nativeTurnId: "native", driver: "codex", startedMs: 20000,
    lastItemMs: 24000, itemOutputTokens: 90, status: "starting", usage: { usageStatus: "unavailable" } };
  payload.turns.push(live);
  payload.toolIntervals.push([21000, 22000, "provider", "codex"]);
  const active = await host.priceRemoteProjection({ ...payload, isRunning: true });
  assert.deepEqual(active.activeTurnIds, ["turn", "provider", "native"]);
  assert.equal(active.activeTurnId, "turn");
  assert.equal(active.runningWithoutActiveTurn, false);
  assert.equal(active.speed.currentTurnEstimateTps, 30);
  assert.equal(active.speed.lastDecodeTps, null);
  assert.equal(active.speed.prevDecodeTps, 60);
  assert.equal(active.cache.turnRate, null);
  assert.equal(active.cache.prevTurnRate, 0.3);
  live.itemEstimateTps = 123;
  assert.equal((await host.priceRemoteProjection({ ...payload, isRunning: true })).speed.currentTurnEstimateTps, 123);
  const switched = await host.priceRemoteProjection({ ...payload, isRunning: true, provider: "muse" });
  assert.equal(switched.speed.prevDecodeTps, null);
  assert.equal(switched.speed.currentTurnEstimateTps, null);
  assert.equal(switched.cache.prevTurnRate, null);
  assert.deepEqual(switched.activeTurnIds, []);
});

test("remote AGY context removes cached overlap and uses reported, catalog, then estimated limits", async t => {
  const { host, root } = fixture(t);
  const projection = { provider: "antigravity", model: "neon-high", contextUsage: { usedTokens: 1400 },
    turns: [{ driver: "antigravity", usage: { inputTokens: 1400, cachedInputTokens: 400, outputTokens: 30 } }] };
  const base = await host.priceRemoteProjection(projection);
  assert.equal(base.cache.turnRate, 0.4);
  assert.deepEqual(base.context, { used: 1000, max: 1048576, maxSource: "estimated" });
  fs.writeFileSync(path.join(root, "usage-model-rates.json"), JSON.stringify({ document: { "gemini/neon": { context_window: 55555 } } }));
  assert.deepEqual((await host.priceRemoteProjection(projection)).context, { used: 1000, max: 55555, maxSource: "local-catalog" });
  projection.contextUsage = { usedTokens: 10000, maxTokens: 88888 };
  assert.deepEqual((await host.priceRemoteProjection(projection)).context, { used: 1030, max: 88888, maxSource: "reported" });
});
