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
    subagents: [{ status: "running", runId: "old", startedAt: 10000 }, { status: "running", startedAt: 5000 },
      { status: "running", runId: "current", startedAt: 12000 }],
  };
  const active = await host.priceRemoteProjection(payload);
  assert.deepEqual(active.taskRuntime, { isRunning: true, mainRunning: false, activeSubagentCount: 1,
    startedAtMs: 10000, completedAtMs: null, elapsedMs: 9000 });
  assert.equal(active.context.used, 550);
  payload.subagents[2].completedAt = new Date(16000).toISOString();
  const done = await host.priceRemoteProjection({ ...payload, provider: "acpRegistry_B" });
  assert.equal(done.context.used, null);
  assert.deepEqual(done.taskRuntime, { isRunning: false, mainRunning: false, activeSubagentCount: 0,
    startedAtMs: 10000, completedAtMs: 16000, elapsedMs: 6000 });
  const main = await host.priceRemoteProjection({ ...payload, isRunning: true, taskStartedAtMs: null });
  assert.equal(main.taskRuntime.elapsedMs, 8000);
  assert.equal(main.taskRuntime.mainRunning, true);
});
