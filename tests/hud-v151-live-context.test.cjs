"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

// Exercise the shipped renderer without mounting the HUD or invoking any host RPC.
const source = fs.readFileSync(path.join(__dirname, "../src/renderer-ui.js"), "utf8");
const functions = [
  "getHudReactRoot", "extractEnvironmentIdFromRouteHint", "extractLastThreadIdFromHint", "toEpochMs",
  "buildProjectionPayload", "readFiberThreadProjection", "getHudRemoteProject", "fallbackModelRate",
  "buildLocalProjectionFallback", "readLiveT3State", "computeQuotaAndContext",
].map(name => {
  const match = source.match(new RegExp("  function " + name + "\\([^]*?\\n  \\}"));
  assert.ok(match, name);
  return match[0];
}).join("\n") + "\n" + (source.match(/  function sanitizeProviderCatalog\([^]*?\n  \}/)?.[0] || "");

const env = "remote:west";
const tid = "legacy-thread";
const route = "/remote%3Awest/" + tid;
const stamp = minute => new Date(Date.UTC(2026, 11, 12, 10, minute)).toISOString();
const report = (usedTokens, minute) => ({ usedTokens, updatedAt: stamp(minute), maxTokens: 200000 });

function renderer(current = {}, pathname = route) {
  const entry = { stateNode: { current } };
  const ctx = vm.createContext({
    window: { location: { pathname } },
    document: { getElementById: () => ({ __reactContainer$fixture: entry }) },
    getRouteHint: () => pathname,
    providerCatalogCache: new WeakMap(),
  });
  vm.runInContext(functions, ctx);
  ctx.price = projection => ctx.buildLocalProjectionFallback(ctx.buildProjectionPayload(projection, env));
  return ctx;
}

function fixture() {
  const runs = [{ id: "r0", status: "completed" }, { id: "r1", status: "rolled_back" }];
  return {
    thread: { id: tid, activeProviderThreadId: "active", modelSelection: { provider: "opencode", model: "fixture" } },
    runs, attempts: runs.map((r, i) => ({ id: "a" + i, runId: r.id })),
    providerThreads: [{ id: "active", driver: "opencode", contextUsage: report(99999, 4) }],
    providerTurns: [12100, 78200].map((used, i) => ({
      id: "t" + i, status: "completed", providerThreadId: "active", driver: "opencode", runAttemptId: "a" + i,
      tokenUsage: report(used, i + 1),
      turnTokenUsage: { inputTokens: used - 100, outputTokens: 100, cachedInputTokens: 0 },
    })),
    turnItems: [],
  };
}

test("fallback keeps the human task clock through wakeups and waits for earlier children", () => {
  const ctx = renderer();
  const child = { run_id: "ordinal:127", started_at: "17000", completed_at: null };
  const payload = {
    taskRunId: "ordinal:126", taskStartedAtMs: 10000, sampledAtMs: 25000, isRunning: false,
    subagents: [
      { runId: "ordinal:126", startedAt: 11000, completedAt: 15000, status: "completed" },
      child,
    ],
  };
  const runtime = () => ctx.buildLocalProjectionFallback(payload).taskRuntime;
  for (const status of ["running", "starting", "pending", "waiting", "queued", " IN_PROGRESS "]) {
    child.status = status;
    assert.deepEqual({ ...runtime() }, {
      isRunning: true, mainRunning: false, activeSubagentCount: 1,
      startedAtMs: 10000, completedAtMs: null, elapsedMs: 15000,
    });
  }
  child.completed_at = "23000";
  assert.equal(runtime().isRunning, false);
  assert.equal(runtime().completedAtMs, 23000);
  assert.equal(runtime().elapsedMs, 13000);
  child.started_at = null;
  assert.equal(runtime().completedAtMs, 15000);
  child.run_id = "ordinal:126";
  assert.equal(runtime().completedAtMs, 23000);
  child.started_at = 7999;
  assert.equal(runtime().completedAtMs, 15000);
  child.completed_at = null;
  assert.equal(runtime().isRunning, true);
  assert.equal(runtime().completedAtMs, null);
});

test("remote projections retain child thread identities without treating run IDs as threads", () => {
  const p = fixture();
  p.subagents = [{childThreadId: "thread:a"}, {child_thread_id: "thread:b"}, {runId: "unrelated"}];
  const payload = renderer().buildProjectionPayload(p, env);
  assert.deepEqual(Array.from(payload.subagents, s => s.childThreadId), ["thread:a", "thread:b", null]);
});

test("rewinding one or all attempts leaves cumulative tokens and cost intact, including a later zero report", () => {
  const ctx = renderer(), p = fixture();
  const cost = ctx.price(p).cost.sessionUsd;
  assert.ok(cost > 0);
  function check(used) {
    const { tokens, cost: current, turnCount } = ctx.price(p);
    assert.equal(tokens.contextUsed, used);
    assert.equal(tokens.contextCleared, used == null);
    assert.equal(tokens.contextUpdatedMs, Date.parse(stamp(2)));
    assert.equal(turnCount, 2);
    assert.equal(tokens.mainTotal, 90300);
    assert.equal(current.sessionUsd, cost);
  }
  check(12100);
  p.runs[0].status = "rolled_back";
  check(null);
  p.runs[1].status = "running";
  check(78200);
  p.providerTurns[1].tokenUsage.usedTokens = 0;
  check(0);
});

test("latest valid in-progress report wins independently of iteration order, provider siblings and driver changes", () => {
  const ctx = renderer(), p = fixture();
  p.runs[1].status = "running";
  Object.assign(p.providerTurns[1], { status: "running", turnTokenUsage: null });
  p.providerTurns.reverse();
  p.providerThreads.push({ id: "old", driver: "opencode", contextUsage: report(199999, 8) });
  const turn = p.providerTurns[0];
  p.providerTurns.push(
    { ...turn, providerThreadId: "old", tokenUsage: report(122222, 9) },
    { ...turn, driver: "codex", tokenUsage: report(133333, 10) },
    { ...turn, tokenUsage: { usedTokens: 444, updatedAt: "invalid" } },
    ...[-1, 1.5, Number.MAX_SAFE_INTEGER + 1, "5"].map(n => ({ ...turn, tokenUsage: report(n, 6) })),
  );
  const { tokens } = ctx.price(p);
  assert.equal(tokens.contextUsed, 78200);
  assert.equal(tokens.contextUpdatedMs, Date.parse(stamp(2)));
  p.providerTurns = [];
  assert.equal(ctx.price(p).tokens.contextUsed, 99999);
  p.providerThreads[0].contextUsage = null;
  p.providerTurns = [{ ...turn, providerThreadId: "old", turnTokenUsage: { inputTokens: 4200 } }];
  const sibling = ctx.price(p).tokens;
  assert.equal(sibling.contextCleared, true);
  assert.equal(sibling.contextUsed, null);
  assert.equal(sibling.mainTotal, 4200);
});

test("only a later completed compaction of a retained attempt can replace the active context", () => {
  const ctx = renderer(), p = fixture();
  const compact = { type: "compaction", status: "completed", completedAt: stamp(3), afterTokenCount: 5300 };
  const newer = { ...compact, completedAt: stamp(5), afterTokenCount: 9000 };
  p.turnItems.push(compact, { ...compact, completedAt: stamp(1), afterTokenCount: 2 },
    { ...newer, runId: "r1" }, { ...newer, runAttemptId: "a1" }, { ...newer, threadId: "other" },
    { ...newer, providerThreadId: "old" }, { ...newer, driver: "codex" }, { ...newer, status: "running" });
  const { tokens } = ctx.price(p);
  assert.equal(tokens.contextUsed, 5300);
  assert.equal(tokens.contextMax, 200000);
  assert.equal(tokens.contextUpdatedMs, Date.parse(stamp(3)));
  compact.afterTokenCount = 0;
  assert.equal(ctx.price(p).tokens.contextUsed, 0);
  delete compact.afterTokenCount;
  assert.equal(ctx.price(p).tokens.contextCleared, true);
  assert.equal(ctx.price(p).tokens.contextUsed, null);
});

test("live data must postdate both discarded turns and unknown compactions and match the active provider", () => {
  const ctx = renderer(), p = fixture();
  const usage = { providerInstanceId: "opencode", contextWindow: report(78200, 2) };
  ctx.readLiveT3State = () => ({ usage, selectedProvider: "opencode" });
  const compute = () => ctx.computeQuotaAndContext(ctx.price(p));
  assert.equal(compute().ctxUsed, 12100);
  p.runs[0].status = "rolled_back";
  assert.equal(compute().ctxUsed, null);
  usage.contextWindow = { ...report(400, 3), maxTokens: 80000 };
  assert.equal(compute().ctxUsed, 400);
  assert.equal(compute().ctxMax, 80000);
  assert.equal(compute().ctxMaxSource, "reported");
  p.turnItems.push({ type: "compaction", status: "completed", completedAt: stamp(4) });
  assert.equal(compute().ctxUsed, null);
  usage.contextWindow = report(0, 5);
  assert.equal(compute().ctxUsed, 0);
  assert.equal(compute().ctxPct, 0);
  usage.providerInstanceId = "codex";
  assert.equal(compute().ctxUsed, null);
  usage.providerInstanceId = "opencode";
  for (const invalid of [-1, 2.5, "4", Number.MAX_SAFE_INTEGER + 1]) {
    usage.contextWindow = report(invalid, 5);
    assert.equal(compute().ctxUsed, null);
  }
  usage.contextWindow = report(42, 8);
  p.turnItems = [];
  for (const turn of p.providerTurns) delete turn.tokenUsage.updatedAt;
  assert.equal(compute().ctxUsed, null);
});

function owner(label, environmentId = env, threadId = tid) {
  return {
    memoizedProps: {
      environmentId, threadId, gitCwd: "/" + label, isServerThread: true,
      selectedModel: label, selectedProvider: "opencode", usage: { providers: [], model: label },
    },
    memoizedState: { memoizedState: { environmentId, projection: {
      thread: { id: threadId, title: label }, providerTurns: [],
    } } },
  };
}

test("native aliases and explicit routes use only the committed owner, skipping portals, side panes and foreign selections", () => {
  const main = owner("main"), popup = owner("popup");
  const candidates = [
    { memoizedProps: { popout: { threadRef: { environmentId: env, threadId: tid } } }, child: popup },
    { memoizedProps: { "data-side-chat-pane": "side" }, child: owner("side") },
    { memoizedProps: { embedded: true, threadId: "side" }, child: owner("embedded") },
    { ...owner("foreign", "other"), child: { memoizedProps: { selectedModel: "foreign-child", contextWindow: report(3000, 3) } } },
    owner("other-thread", env, "different"),
    { memoizedProps: { environmentId: "other", selectedModel: "foreign", contextWindow: report(4000, 4) } },
    { memoizedProps: { threadId: "different", selectedModel: "wrong", contextWindow: report(5000, 5) } },
    main,
  ];
  candidates.forEach((fiber, i) => { fiber.sibling = candidates[i + 1]; });
  for (const hint of [route, "/_t3_env_" + route]) {
    const ctx = renderer(candidates[0], hint);
    const proj = ctx.readFiberThreadProjection(hint);
    assert.equal(proj.title, "main");
    assert.equal(proj.environmentId, env);
    assert.equal(proj.gitCwd, "/main");
    assert.equal(ctx.getHudRemoteProject({ environmentId: env, threadId: tid }).projectRoot, "/main");
    const live = ctx.readLiveT3State();
    assert.equal(live.environmentId, env);
    assert.equal(live.usage.model, "main");
    assert.equal(live.selectedModel, "main");
    assert.equal(live.contextWindow, null);
    ctx.popoutScope = { root: { __reactContainer$portal: { child: popup } } };
    assert.equal(ctx.readFiberThreadProjection(hint).title, "popup");
    assert.equal(ctx.readLiveT3State().selectedModel, "popup");
  }
});

test("a missing or conflicting owner cannot supply a different environment's projection or selection", () => {
  const wrong = owner("wrong", "other");
  const ctx = renderer(wrong);
  assert.equal(ctx.readFiberThreadProjection(route), null);
  assert.equal(ctx.readLiveT3State().usage, null);
  assert.equal(ctx.readLiveT3State().selectedModel, null);
  assert.equal(ctx.getHudRemoteProject({ environmentId: env, threadId: tid }), null);
  wrong.memoizedState.memoizedState.environmentId = env;
  assert.equal(ctx.readFiberThreadProjection(route), null);
  assert.equal(ctx.readFiberThreadProjection("/_t3_env_/%broken/" + tid), null);
});

test("deep committed hooks and fallback pricing preserve unique descendant identities", () => {
  const current = owner("deep");
  const projection = fixture();
  projection.subagents = [{threadId: "third"}, {childThreadId: "third"}, {threadId: tid}, {threadId: "bad\nid"}, {threadId: "fourth"}];
  current.memoizedState.memoizedState.projection = projection;
  for (let i = 0; i < 35; i++) current.memoizedState = { memoizedState: {}, next: current.memoizedState };
  const ctx = renderer(current);
  const payload = ctx.readFiberThreadProjection(route);
  assert.equal(payload.turns.length, 2);
  const stats = ctx.buildLocalProjectionFallback(payload);
  assert.equal(stats.environmentId, env);
  assert.equal(stats.subagents.length, 5);
  assert.deepEqual(Array.from(stats.descendantChildThreadIds), ["third", "fourth"]);
});

test("refreshStats fills missing and shell-only Connect projections, rejecting foreign and late replies", async () => {
  for (const mode of ["missing", "shell", "full", "foreign", "wrongEnv", "late"]) {
    const current = mode === "missing" ? {} : owner("worktree");
    if (mode === "full") current.memoizedState.memoizedState.projection = fixture();
    const ctx = renderer(current);
    const methods = [], rendered = [], rpc = [];
    Object.assign(ctx, {
      isActiveHudInstance: () => true, onRouteMaybeChanged: () => false, hudLocalQuotaEnvironmentId: "local",
      isConfirmedLocalQuotaEnv: () => false, lastLoadedGraphThreadId: null, lastRemotePayload: null,
      pendingFastRefresh: false, readLiveT3State: () => null, renderTopbarStats: stats => rendered.push(stats),
      callBackend: async (method, payload) => { methods.push(method); return ctx.buildLocalProjectionFallback(payload); },
    });
    ctx.window.__t3HudRemoteRpc = async (id, tag, input, timeout) => {
      rpc.push([id, tag, input.threadId, timeout]);
      const value = fixture();
      if (mode === "foreign") value.thread.id = "other";
      if (mode === "wrongEnv") value.thread.environmentId = "elsewhere";
      if (mode === "late") ctx.getRouteHint = () => "/other/thread";
      return { ok: true, value };
    };
    const extract = name => source.match(new RegExp("  (?:async )?function " + name + "\\([^]*?\\n  \\}"))[0];
    vm.runInContext("let statsInFlight = false, statsRequestSeq = 0;\n" +
      ["fetchRemoteThreadProjection", "isCurrentStatsSnapshot", "refreshStats"].map(extract).join("\n"), ctx);
    await ctx.refreshStats();
    assert.deepEqual(rpc, mode === "full" ? [] : [[env, "orchestration.getThreadProjection", tid, 4500]], mode);
    if (["foreign", "wrongEnv", "late"].includes(mode)) {
      assert.deepEqual(methods, [], mode);
      assert.equal(rendered.some(s => s.ok), false);
      if (mode === "late") assert.equal(rendered.length, 0);
    } else {
      assert.deepEqual(methods, ["priceRemoteProjection"], mode);
      assert.equal(rendered[0].tokens.mainTotal, 90300);
      if (mode === "shell") {
        assert.equal(ctx.lastRemotePayload.gitCwd, "/worktree");
        assert.equal(ctx.lastRemotePayload.repoPath, "/worktree");
      }
    }
  }
});

// ---------- T3 Code 0.1.17: provider catalog moved out of usage into Fiber providersValueAtom(environmentId) ----------

const catalogRoute = "/" + encodeURIComponent(env) + "/" + tid;

function rawProviderCatalog() {
  return [
    {
      instanceId: "codex",
      driver: "codex",
      displayName: "Codex",
      auth: { email: "private@example.com", workspaceId: "workspace-secret", token: "secret-token" },
      models: [{ id: "gpt-5-codex" }],
      skills: [{ name: "secret-skill" }],
      slashCommands: [{ name: "/secret-command" }],
      checkedAt: "2026-12-19T00:00:00.000Z",
      usageLimits: {
        checkedAt: "2026-12-19T00:00:00.000Z",
        windows: [
          { id: "weekly", kind: "weekly", label: "Weekly", windowDurationMins: 10080, usedPercent: 21, resetsAt: "3d", checkedAt: "2026-12-19T00:00:00.000Z" },
        ],
      },
    },
    {
      instanceId: "antigravity",
      driver: "antigravity",
      displayName: "AGY",
      auth: { email: "agy@example.com", workspaceId: "agy-workspace" },
      usageLimits: {
        windows: [
          { id: "3p-5h", kind: "fiveHour", label: "Claude & GPT · 5-hour", windowDurationMins: 300, usedPercent: 49, resetsAt: "2h" },
          { id: "gem-5h", kind: "fiveHour", label: "Gemini · 5-hour", windowDurationMins: 300, usedPercent: 19, resetsAt: "57m" },
          { id: "3p-wk", kind: "weekly", label: "Claude & GPT · Weekly", windowDurationMins: 10080, usedPercent: 53, resetsAt: "4.1d" },
          { id: "gem-wk", kind: "weekly", label: "Gemini · Weekly", windowDurationMins: 10080, usedPercent: 5, resetsAt: "6.8d" },
        ],
      },
    },
  ];
}

function usage017() {
  return Object.freeze({
    providerInstanceId: "codex",
    model: "gpt-5-codex",
    sources: Object.freeze([]),
    contextWindow: Object.freeze({ usedTokens: 12000, maxTokens: 200000, updatedAt: "2026-12-19T00:00:00.000Z" }),
  });
}

function owner017(usage = usage017(), { environmentId = env, threadId = tid, label = "main" } = {}) {
  return {
    memoizedProps: {
      environmentId,
      threadId,
      gitCwd: "/" + label,
      isServerThread: true,
      selectedModel: "gpt-5-codex",
      selectedProvider: "codex",
      usage,
    },
  };
}

function chainSiblings(...nodes) {
  for (let i = 0; i < nodes.length - 1; i++) nodes[i].sibling = nodes[i + 1];
  return nodes[0];
}

function assertSanitizedCatalog(providers, label) {
  const list = Array.from(providers || []);
  assert.equal(list.length, 2, `${label}: codex + antigravity restored`);
  const byId = Object.fromEntries(list.map((p) => [p.instanceId, p]));
  assert.deepEqual(Object.keys(byId).sort(), ["antigravity", "codex"], label);
  assert.equal(byId.codex.driver, "codex", label);
  assert.equal(byId.codex.usageLimits.windows.length, 1, label);
  assert.equal(byId.codex.usageLimits.windows[0].usedPercent, 21, label);
  assert.equal(byId.antigravity.driver, "antigravity", label);
  assert.equal(byId.antigravity.usageLimits.windows.length, 4, label);
  const allowedProvider = new Set(["instanceId", "driver", "displayName", "checkedAt", "usageLimits"]);
  const allowedLimits = new Set(["checkedAt", "windows"]);
  const allowedWindow = new Set(["id", "kind", "label", "usedPercent", "resetsAt", "windowDurationMins", "checkedAt"]);
  for (const provider of list) {
    for (const key of Object.keys(provider)) {
      assert.ok(allowedProvider.has(key), `${label}: unexpected provider key ${key}`);
    }
    for (const key of Object.keys(provider.usageLimits)) {
      assert.ok(allowedLimits.has(key), `${label}: unexpected usageLimits key ${key}`);
    }
    for (const win of Array.from(provider.usageLimits.windows)) {
      for (const key of Object.keys(win)) {
        assert.ok(allowedWindow.has(key), `${label}: unexpected window key ${key}`);
      }
    }
  }
  const serialized = JSON.stringify(list);
  assert.doesNotMatch(serialized, /private@example\.com|workspace-secret|secret-token|agy@example\.com|secret-skill|secret-command|nested-secret/);
  assert.doesNotMatch(serialized, /"auth"|"models"|"skills"|"slashCommands"/);
}

test("T3 0.1.17 restores the sanitized provider catalog from same-env providers, instanceEntries, owner providerEntries and usage hooks", () => {
  const modes = ["providers", "instanceEntries", "ownerProviderEntries", "usageHooks"];
  for (const mode of modes) {
    const raw = rawProviderCatalog();
    if (mode === "providers" || mode === "usageHooks") {
      raw.push(
        { instanceId: "empty", driver: "empty", auth: { email: "drop@example.com" }, usageLimits: { windows: [] } },
        { instanceId: "invalid", driver: "invalid", usageLimits: { windows: [{ id: "x", kind: "weekly", label: "X", usedPercent: 101 }] } },
      );
    }
    const pUsage = usage017();
    const owner = owner017(pUsage);
    let root;
    if (mode === "providers") {
      const catalogNode = { memoizedProps: { environmentId: env, providers: raw } };
      root = { child: chainSiblings(catalogNode, owner) };
    } else if (mode === "instanceEntries") {
      const wrapped = raw.map((snapshot, index) => ({
        instanceId: snapshot.instanceId,
        driverKind: snapshot.driver,
        displayName: snapshot.displayName,
        snapshot: index === 0
          ? { auth: { email: "nested-secret@example.com" }, usageLimits: snapshot.usageLimits }
          : snapshot,
      }));
      const catalogNode = { memoizedProps: { environmentId: env, instanceEntries: wrapped } };
      root = { child: chainSiblings(catalogNode, owner) };
    } else if (mode === "ownerProviderEntries") {
      const wrapped = raw.map((snapshot, index) => ({
        instanceId: snapshot.instanceId,
        driverKind: snapshot.driver,
        displayName: snapshot.displayName,
        snapshot: index === 0 ? { usageLimits: snapshot.usageLimits } : snapshot,
      }));
      owner.child = { memoizedProps: { providerEntries: wrapped } };
      root = owner;
    } else {
      const mfNode = {
        memoizedProps: { environmentId: env, providerInstanceId: "codex", model: "gpt-5-codex", sources: [], cwd: "/tmp" },
        memoizedState: {
          memoizedState: "hook-0",
          next: {
            memoizedState: { unrelated: true },
            next: { memoizedState: raw, next: { memoizedState: raw, next: null } },
          },
        },
      };
      root = { child: chainSiblings(mfNode, owner) };
    }
    const live = renderer(root, catalogRoute).readLiveT3State();
    assert.ok(live.usage, `${mode}: usage present`);
    assert.notEqual(live.usage, pUsage, `${mode}: usage is shallow-copied, never mutated in place`);
    assert.equal(live.usage.providerInstanceId, "codex", mode);
    assert.equal(live.usage.model, "gpt-5-codex", mode);
    assert.deepEqual(Array.from(live.usage.sources), [], mode);
    assert.equal(pUsage.providers, undefined, `${mode}: frozen React usage object untouched`);
    assert.equal(live.usage.contextWindow.usedTokens, 12000, mode);
    assertSanitizedCatalog(live.usage.providers, mode);
    if (mode === "instanceEntries" || mode === "ownerProviderEntries") {
      const wrappedProviders = Array.from(live.usage.providers);
      assert.equal(wrappedProviders.find((p) => p.instanceId === "codex").driver, "codex", `${mode}: outer driverKind fallback`);
      assert.equal(wrappedProviders.find((p) => p.instanceId === "antigravity").displayName, "AGY", `${mode}: snapshot displayName`);
    }
  }
});

test("T3 0.1.17 provider catalog keeps referential stability until providers or usageLimits changes", () => {
  const raw = rawProviderCatalog();
  const catalogNode = { memoizedProps: { environmentId: env, providers: raw } };
  const owner = owner017();
  const ctx = renderer({ child: chainSiblings(catalogNode, owner) }, catalogRoute);
  const first = ctx.readLiveT3State();
  const second = ctx.readLiveT3State();
  assert.ok(first.usage?.providers, "catalog attached");
  assert.equal(first.usage.providers, second.usage.providers, "identical catalog array reference across ticks");

  const baseProviders = first.usage.providers;
  raw[0].usageLimits = {
    ...raw[0].usageLimits,
    windows: [{ ...raw[0].usageLimits.windows[0], usedPercent: 30 }],
  };
  const third = ctx.readLiveT3State();
  assert.notEqual(third.usage.providers, baseProviders, "updated usageLimits reference yields a new providers array");
  assert.equal(third.usage.providers.find((p) => p.instanceId === "codex").usageLimits.windows[0].usedPercent, 30);

  const updatedRef = third.usage.providers;
  catalogNode.memoizedProps.providers = raw.map((provider) => ({ ...provider }));
  const fourth = ctx.readLiveT3State();
  assert.notEqual(fourth.usage.providers, updatedRef, "replaced providers array yields a new providers array");
  assert.equal(fourth.usage.providers.find((p) => p.instanceId === "codex").usageLimits.windows[0].usedPercent, 30);
});

test("legacy non-empty usage.providers is never overwritten by a Fiber provider catalog", () => {
  const inlineProviders = [{
    instanceId: "codex",
    driver: "codex",
    usageLimits: { windows: [{ id: "weekly", kind: "weekly", label: "Weekly", usedPercent: 60 }] },
  }];
  const legacyUsage = Object.freeze({ providers: inlineProviders, providerInstanceId: "codex", model: "gpt-5-codex", sources: [] });
  const owner = owner017(legacyUsage);
  const catalogNode = { memoizedProps: { environmentId: env, providers: rawProviderCatalog() } };
  const live = renderer({ child: chainSiblings(catalogNode, owner) }, catalogRoute).readLiveT3State();
  assert.equal(live.usage, legacyUsage);
  assert.equal(live.usage.providers, inlineProviders);
  assert.equal(live.usage.providers.length, 1);
  assert.equal(live.usage.providers[0].usageLimits.windows[0].usedPercent, 60);
});

test("T3 0.1.17 catalog rejects foreign-env nodes, providerEntriesByEnvironment, popouts, side panes and non-MF hooks", () => {
  const catalog = rawProviderCatalog();
  const pUsage = usage017();
  const owner = owner017(pUsage);
  const foreignProviders = { memoizedProps: { environmentId: "other-env", providers: catalog } };
  const foreignEntries = {
    memoizedProps: {
      environmentId: "other-env",
      instanceEntries: catalog.map((snapshot) => ({ instanceId: snapshot.instanceId, driverKind: snapshot.driver, snapshot })),
    },
  };
  const sidebarMap = { memoizedProps: { providerEntriesByEnvironment: { [env]: catalog, "other-env": catalog } } };
  const hookWithoutMfProps = {
    memoizedProps: { environmentId: env, providerInstanceId: "codex" },
    memoizedState: { memoizedState: catalog },
  };
  const popout = {
    memoizedProps: { popout: { threadRef: { environmentId: env, threadId: tid } }, environmentId: env, providers: catalog },
    child: { memoizedProps: { environmentId: env, providers: catalog } },
  };
  const sidePane = {
    memoizedProps: { "data-side-chat-pane": "side", environmentId: env, providers: catalog },
    child: { memoizedProps: { environmentId: env, providers: catalog } },
  };
  const root = { child: chainSiblings(foreignProviders, foreignEntries, sidebarMap, hookWithoutMfProps, popout, sidePane, owner) };
  const live = renderer(root, catalogRoute).readLiveT3State();
  assert.equal(live.usage, pUsage, "no rejected source overrides usage");
  assert.equal(live.usage.providers, undefined);
});

test("T3 0.1.17 catalog stays fail-closed when the route owner is missing or conflicts", () => {
  for (const mode of ["missing", "foreignEnv", "foreignThread"]) {
    const catalogNode = { memoizedProps: { environmentId: env, providers: rawProviderCatalog() } };
    let wrongOwner = null;
    if (mode === "foreignEnv") wrongOwner = owner017(usage017(), { environmentId: "other-env" });
    if (mode === "foreignThread") wrongOwner = owner017(usage017(), { threadId: "other-thread" });
    const root = wrongOwner ? { child: chainSiblings(catalogNode, wrongOwner) } : { child: catalogNode };
    const live = renderer(root, catalogRoute).readLiveT3State();
    assert.equal(live.usage, null, mode);
    assert.equal(live.selectedModel, null, mode);
    assert.equal(live.contextWindow, null, mode);
  }
});

test("T3 0.1.17 providers with only empty windows never attach an empty catalog override", () => {
  const emptyCatalog = rawProviderCatalog().map((provider) => ({
    ...provider,
    usageLimits: { ...provider.usageLimits, windows: [] },
  }));
  const pUsage = usage017();
  const owner = owner017(pUsage);
  const catalogNode = { memoizedProps: { environmentId: env, providers: emptyCatalog } };
  const live = renderer({ child: chainSiblings(catalogNode, owner) }, catalogRoute).readLiveT3State();
  assert.equal(live.usage, pUsage);
  assert.equal("providers" in live.usage, false);
  assert.equal(live.usage.providers, undefined);
});
