"use strict";

const { describe, it, after } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");
const { DatabaseSync } = require("node:sqlite");

const REPO = path.resolve(__dirname, "..");
const RENDERER_PATH = path.join(REPO, "src", "renderer-ui.js");

const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "t3-hud-task-runtime-"));
const tmpHome = path.join(tmpRoot, "home");
const tmpUserdata = path.join(tmpRoot, "userdata");
const tmpMuse = path.join(tmpRoot, "muse");
const tmpCodex = path.join(tmpRoot, "codex");
for (const d of [tmpHome, tmpUserdata, tmpMuse, tmpCodex]) fs.mkdirSync(d, { recursive: true });

process.env.HOME = tmpHome;
process.env.T3CODE_HOME = tmpUserdata;
process.env.MUSE_DATA_DIR = tmpMuse;
process.env.CODEX_HOME = tmpCodex;
delete process.env.XDG_DATA_HOME;
delete process.env.T3_HUD_DIR;

const backend = require(path.join(REPO, "src", "backend.cjs"));
const dbPath = path.join(tmpUserdata, "statev2.sqlite");

after(() => {
  try {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  } catch {}
});

function createBaseSchema(db, { includeSubagentRuntimeCols = true, includeMessagesTable = true } = {}) {
  db.exec(`
    CREATE TABLE projection_projects (
      project_id TEXT PRIMARY KEY,
      title TEXT,
      workspace_root TEXT
    );
    CREATE TABLE orchestration_v2_projection_threads (
      thread_id TEXT PRIMARY KEY,
      project_id TEXT,
      title TEXT,
      default_provider TEXT,
      archived_at TEXT,
      deleted_at TEXT,
      updated_at TEXT,
      payload_json TEXT
    );
    CREATE TABLE orchestration_v2_projection_provider_sessions (
      thread_id TEXT,
      provider TEXT,
      driver TEXT,
      model TEXT,
      status TEXT,
      updated_at TEXT
    );
    CREATE TABLE orchestration_v2_projection_provider_turns (
      provider_turn_id TEXT,
      thread_id TEXT,
      ordinal INTEGER,
      status TEXT,
      started_at TEXT,
      completed_at TEXT,
      payload_json TEXT
    );
    CREATE TABLE orchestration_v2_projection_provider_threads (
      provider_thread_id TEXT,
      thread_id TEXT,
      driver TEXT,
      updated_at TEXT,
      payload_json TEXT
    );
    CREATE TABLE orchestration_v2_projection_turn_items (
      thread_id TEXT,
      payload_json TEXT
    );
    CREATE TABLE orchestration_v2_projection_subagents (
      subagent_id TEXT,
      thread_id TEXT,
      driver TEXT,
      child_thread_id TEXT
      ${includeSubagentRuntimeCols ? ", status TEXT, started_at TEXT, completed_at TEXT" : ""}
    );
  `);
  if (includeMessagesTable) {
    db.exec(`
      CREATE TABLE orchestration_v2_projection_messages (
        message_id TEXT PRIMARY KEY,
        thread_id TEXT,
        run_id TEXT,
        role TEXT,
        created_at TEXT,
        payload_json TEXT
      );
    `);
  }
}

function iso(ms) {
  return new Date(ms).toISOString();
}

describe("Backend computeTaskRuntime & getThreadStats taskRuntime", () => {
  it("tracks main running, subagents running after main stops, wakeup preservation, freeze on completion, and reset on new human message", () => {
    const db = new DatabaseSync(":memory:");
    createBaseSchema(db);

    const T0 = Date.parse("2026-12-08T10:00:00.000Z");
    const T_FOLLOWUP = T0 + 2_000;
    const T_TURN1_START = T0 + 300;
    const T_TURN1_DONE = T0 + 12_000;
    const T_SUB1_START = T0 + 5_000;
    const T_SUB2_START = T0 + 6_000;
    const T_SUB1_DONE = T0 + 25_000;
    const T_WAKEUP = T0 + 25_200;
    const T_TURN2_START = T0 + 25_500;
    const T_TURN2_DONE = T0 + 35_000;
    const T_SUB2_DONE = T0 + 42_000;
    const T_NEW_HUMAN = T0 + 120_000;

    const insMsg = db.prepare(
      "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, run_id, role, created_at, payload_json) VALUES (?, ?, ?, ?, ?, ?)"
    );
    const insTurn = db.prepare(
      "INSERT INTO orchestration_v2_projection_provider_turns (provider_turn_id, thread_id, ordinal, status, started_at, completed_at, payload_json) VALUES (?, ?, ?, ?, ?, ?, ?)"
    );

    // 1. User sends two rapid messages in the same runId -> earliest created_at wins
    insMsg.run("m1", "thread-1", "run-1", "user", iso(T0), JSON.stringify({ createdBy: "user", runId: "run-1", text: "Implement task runtime" }));
    insMsg.run("m2", "thread-1", "run-1", "user", iso(T_FOLLOWUP), JSON.stringify({ createdBy: "user", runId: "run-1", text: "Also update HUD" }));
    insTurn.run("turn-1", "thread-1", 1, "running", iso(T_TURN1_START), null, JSON.stringify({ startedAt: iso(T_TURN1_START) }));

    // Phase 1: Main session running, no subagents yet
    const p1 = backend.computeTaskRuntime(db, "thread-1", true, [], T0 + 8_000);
    assert.deepEqual(p1, {
      isRunning: true,
      mainRunning: true,
      activeSubagentCount: 0,
      startedAtMs: T0,
      completedAtMs: null,
      elapsedMs: 8_000,
    });

    // Phase 2: Main session stops after turn 1, but 2 subagents are still running (plus 1 already finished)
    db.prepare("UPDATE orchestration_v2_projection_provider_turns SET status = 'completed', completed_at = ? WHERE provider_turn_id = 'turn-1'").run(iso(T_TURN1_DONE));
    const runningSubs = [
      { subagent_id: "sub-1", status: "running", started_at: iso(T_SUB1_START), completed_at: null },
      { subagent_id: "sub-2", status: "running", started_at: iso(T_SUB2_START), completed_at: "" },
      { subagent_id: "sub-done", status: "completed", started_at: iso(T0 + 4_000), completed_at: iso(T0 + 10_000) },
    ];
    const p2 = backend.computeTaskRuntime(db, "thread-1", false, runningSubs, T0 + 20_000);
    assert.deepEqual(p2, {
      isRunning: true,
      mainRunning: false,
      activeSubagentCount: 2,
      startedAtMs: T0,
      completedAtMs: null,
      elapsedMs: 20_000,
    });

    // Phase 3: Subagent 1 finishes and wakes up main session with delegatedCompletion / agent / "Delegated task " messages
    insMsg.run(
      "m-wake-1",
      "thread-1",
      "run-wake-1",
      "user",
      iso(T_WAKEUP),
      JSON.stringify({
        createdBy: "agent",
        runId: "run-wake-1",
        delegatedCompletion: { childThreadId: "child-1", status: "completed" },
        text: 'Delegated task "worker · sub-1" finished.',
      })
    );
    insMsg.run(
      "m-wake-2",
      "thread-1",
      "run-wake-2",
      "user",
      iso(T_WAKEUP + 100),
      JSON.stringify({
        runId: "run-wake-2",
        delegatedCompletion: { childThreadId: "child-1b" },
        text: "Custom wakeup payload",
      })
    );
    insMsg.run(
      "m-wake-3",
      "thread-1",
      "run-wake-3",
      "user",
      iso(T_WAKEUP + 200),
      JSON.stringify({
        runId: "run-wake-3",
        text: "Delegated task completed without createdBy",
      })
    );
    insTurn.run("turn-2", "thread-1", 2, "running", iso(T_TURN2_START), null, JSON.stringify({ startedAt: iso(T_TURN2_START) }));

    const subsDuringTurn2 = [
      { subagent_id: "sub-1", status: "completed", started_at: iso(T_SUB1_START), completed_at: iso(T_SUB1_DONE) },
      { subagent_id: "sub-2", status: "running", started_at: iso(T_SUB2_START), completed_at: null },
    ];
    const p3 = backend.computeTaskRuntime(db, "thread-1", true, subsDuringTurn2, T0 + 30_000);
    assert.deepEqual(p3, {
      isRunning: true,
      mainRunning: true,
      activeSubagentCount: 1,
      startedAtMs: T0,
      completedAtMs: null,
      elapsedMs: 30_000,
    });

    // Phase 4: Turn 2 finishes at T0+35s, sub-2 finishes later at T0+42s -> freeze at T0+42s!
    db.prepare("UPDATE orchestration_v2_projection_provider_turns SET status = 'completed', completed_at = ? WHERE provider_turn_id = 'turn-2'").run(iso(T_TURN2_DONE));
    const allDoneSubs = [
      { subagent_id: "sub-1", status: "completed", started_at: iso(T_SUB1_START), completed_at: iso(T_SUB1_DONE) },
      { subagent_id: "sub-2", status: "completed", started_at: iso(T_SUB2_START), completed_at: iso(T_SUB2_DONE) },
    ];
    const p4a = backend.computeTaskRuntime(db, "thread-1", false, allDoneSubs, T0 + 50_000);
    const p4b = backend.computeTaskRuntime(db, "thread-1", false, allDoneSubs, T0 + 99_000);
    assert.deepEqual(p4a, {
      isRunning: false,
      mainRunning: false,
      activeSubagentCount: 0,
      startedAtMs: T0,
      completedAtMs: T_SUB2_DONE,
      elapsedMs: T_SUB2_DONE - T0,
    });
    assert.deepEqual(p4b, p4a, "frozen elapsedMs must not advance after completion");

    // Phase 5: New human message starts a new task -> startedAtMs resets cleanly
    insMsg.run("m-new", "thread-1", "run-2", "user", iso(T_NEW_HUMAN), JSON.stringify({ createdBy: "user", runId: "run-2", text: "Start next task" }));
    const p5 = backend.computeTaskRuntime(db, "thread-1", true, allDoneSubs, T_NEW_HUMAN + 3_500);
    assert.deepEqual(p5, {
      isRunning: true,
      mainRunning: true,
      activeSubagentCount: 0,
      startedAtMs: T_NEW_HUMAN,
      completedAtMs: null,
      elapsedMs: 3_500,
    });

    // If new task finishes without any completed turn >= T_NEW_HUMAN, old completions are excluded
    const p5NoTurnDone = backend.computeTaskRuntime(db, "thread-1", false, allDoneSubs, T_NEW_HUMAN + 5_000);
    assert.equal(p5NoTurnDone.startedAtMs, T_NEW_HUMAN);
    assert.equal(p5NoTurnDone.completedAtMs, null);
    assert.equal(p5NoTurnDone.elapsedMs, null);

    db.close();
  });

  it("falls back to latest provider turn started_at when messages table is absent or has no human message", () => {
    const db = new DatabaseSync(":memory:");
    createBaseSchema(db, { includeMessagesTable: false });
    const T1 = Date.parse("2026-12-08T11:00:00.000Z");
    const T2 = T1 + 10_000;
    db.prepare(
      "INSERT INTO orchestration_v2_projection_provider_turns (provider_turn_id, thread_id, ordinal, status, started_at, completed_at, payload_json) VALUES (?, ?, ?, ?, ?, ?, ?)"
    ).run("pt-1", "thread-fallback", 1, "completed", iso(T1), iso(T2), JSON.stringify({ startedAt: iso(T1), completedAt: iso(T2) }));

    const res = backend.computeTaskRuntime(db, "thread-fallback", false, [], T2 + 5_000);
    assert.deepEqual(res, {
      isRunning: false,
      mainRunning: false,
      activeSubagentCount: 0,
      startedAtMs: T1,
      completedAtMs: T2,
      elapsedMs: 10_000,
    });
    db.close();
  });

  it("getThreadStats collects descendant (child + grandchild) subagents in BFS and gracefully degrades on legacy schema", () => {
    if (fs.existsSync(dbPath)) fs.rmSync(dbPath, { force: true });
    const db = new DatabaseSync(dbPath);
    createBaseSchema(db, { includeSubagentRuntimeCols: true, includeMessagesTable: true });

    const T0 = Date.parse("2026-12-08T12:00:00.000Z");
    db.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-1", "T3 Hub", tmpRoot);
    db.prepare(
      "INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)"
    ).run("thread:main", "proj-1", "Main Thread", "antigravity", iso(T0), JSON.stringify({ modelSelection: { provider: "antigravity", model: "gemini-4-neon" } }));
    db.prepare(
      "INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)"
    ).run("thread:child-1", "proj-1", "Child 1", "muse", iso(T0 + 2_000), JSON.stringify({ modelSelection: { provider: "muse", model: "muse-ember-1.0" } }));
    db.prepare(
      "INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)"
    ).run("thread:grandchild-1", "proj-1", "Grandchild 1", "muse", iso(T0 + 4_000), JSON.stringify({ modelSelection: { provider: "muse", model: "muse-ember-1.0" } }));

    db.prepare(
      "INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)"
    ).run("thread:main", "antigravity", "antigravity", "gemini-4-neon", "idle", iso(T0 + 5_000));
    db.prepare(
      "INSERT INTO orchestration_v2_projection_messages VALUES (?, ?, ?, ?, ?, ?)"
    ).run("msg-main-1", "thread:main", "run-main-1", "user", iso(T0), JSON.stringify({ createdBy: "user", runId: "run-main-1", text: "Run multi-level subagents" }));
    db.prepare(
      "INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)"
    ).run("turn-main-1", "thread:main", 1, "completed", iso(T0 + 200), iso(T0 + 5_000), JSON.stringify({ startedAt: iso(T0 + 200), completedAt: iso(T0 + 5_000), turnTokenUsage: { inputTokens: 1000, outputTokens: 200 } }));

    // Child 1 is running AND spawns Grandchild 1 which is also running -> activeSubagentCount = 2
    db.prepare(
      "INSERT INTO orchestration_v2_projection_subagents VALUES (?, ?, ?, ?, ?, ?, ?)"
    ).run("sub-child-1", "thread:main", "muse", "thread:child-1", "running", iso(T0 + 2_000), null);
    db.prepare(
      "INSERT INTO orchestration_v2_projection_subagents VALUES (?, ?, ?, ?, ?, ?, ?)"
    ).run("sub-grandchild-1", "thread:child-1", "muse", "thread:grandchild-1", "running", iso(T0 + 4_000), null);
    db.close();

    const stats = backend.getThreadStats("thread:main");
    assert.equal(stats.ok, true);
    assert.equal(stats.threadId, "thread:main");
    assert.deepEqual(stats.descendantChildThreadIds, ["thread:child-1", "thread:grandchild-1"]);
    assert.ok(!stats.descendantChildThreadIds.includes("thread:main"), "descendantChildThreadIds must exclude main thread itself");
    assert.equal(stats.isRunning, false, "main session is idle");
    assert.ok(stats.taskRuntime, "taskRuntime present at top level");
    assert.equal(stats.taskRuntime.isRunning, true, "taskRuntime stays running while descendant subagents run");
    assert.equal(stats.taskRuntime.mainRunning, false);
    assert.equal(stats.taskRuntime.activeSubagentCount, 2);
    assert.equal(stats.taskRuntime.startedAtMs, T0);
    assert.equal(stats.taskRuntime.completedAtMs, null);
    assert.ok(typeof stats.taskRuntime.elapsedMs === "number" && stats.taskRuntime.elapsedMs >= 0);

    // Legacy schema without status/started_at/completed_at columns in subagents table must not throw
    fs.rmSync(dbPath, { force: true });
    const legacyDb = new DatabaseSync(dbPath);
    createBaseSchema(legacyDb, { includeSubagentRuntimeCols: false, includeMessagesTable: true });
    legacyDb.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-1", "T3 Hub", tmpRoot);
    legacyDb.prepare(
      "INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)"
    ).run("thread:legacy", "proj-1", "Legacy Thread", "codex", iso(T0), JSON.stringify({ modelSelection: { provider: "codex", model: "gpt-6.2-sol" } }));
    legacyDb.prepare(
      "INSERT INTO orchestration_v2_projection_subagents VALUES (?, ?, ?, ?)"
    ).run("sub-legacy-1", "thread:legacy", "codex", null);
    legacyDb.prepare(
      "INSERT INTO orchestration_v2_projection_messages VALUES (?, ?, ?, ?, ?, ?)"
    ).run("msg-legacy-1", "thread:legacy", "run-legacy", "user", iso(T0), JSON.stringify({ createdBy: "user", runId: "run-legacy", text: "Legacy test" }));
    legacyDb.prepare(
      "INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)"
    ).run("turn-legacy-1", "thread:legacy", 1, "completed", iso(T0 + 100), iso(T0 + 9_000), JSON.stringify({ startedAt: iso(T0 + 100), completedAt: iso(T0 + 9_000), turnTokenUsage: { inputTokens: 500, outputTokens: 100 } }));
    legacyDb.close();

    const legacyStats = backend.getThreadStats("thread:legacy");
    assert.equal(legacyStats.ok, true);
    assert.equal(legacyStats.threadId, "thread:legacy");
    assert.deepEqual(legacyStats.taskRuntime, {
      isRunning: false,
      mainRunning: false,
      activeSubagentCount: 0,
      startedAtMs: T0,
      completedAtMs: T0 + 9_000,
      elapsedMs: 9_000,
    });
  });

  it("priceRemoteProjection returns compatible taskRuntime structure", () => {
    const T0 = Date.parse("2026-12-08T13:00:00.000Z");
    const runningRemote = backend.priceRemoteProjection({
      threadId: "remote-1",
      provider: "codex",
      model: "gpt-6.2-sol",
      isRunning: false,
      sampledAtMs: T0 + 15_000,
      subagentCount: 2,
      subagents: [
        { status: "running", startedAt: iso(T0 + 2_000), completedAt: null },
        { status: "completed", startedAt: iso(T0 + 1_000), completedAt: iso(T0 + 7_000) },
      ],
      turns: [{ id: "rt-1", startedMs: T0, completedMs: T0 + 5_000, status: "completed", usage: { inputTokens: 100, outputTokens: 50 } }],
    });
    assert.equal(runningRemote.ok, true);
    assert.deepEqual(runningRemote.taskRuntime, {
      isRunning: true,
      mainRunning: false,
      activeSubagentCount: 1,
      startedAtMs: T0,
      completedAtMs: null,
      elapsedMs: 15_000,
    });

    const doneRemote = backend.priceRemoteProjection({
      threadId: "remote-1",
      provider: "codex",
      model: "gpt-6.2-sol",
      isRunning: false,
      sampledAtMs: T0 + 30_000,
      subagentCount: 1,
      subagents: [{ status: "completed", startedAt: iso(T0 + 1_000), completedAt: iso(T0 + 18_000) }],
      turns: [{ id: "rt-1", startedMs: T0, completedMs: T0 + 5_000, status: "completed", usage: { inputTokens: 100, outputTokens: 50 } }],
    });
    assert.deepEqual(doneRemote.taskRuntime, {
      isRunning: false,
      mainRunning: false,
      activeSubagentCount: 0,
      startedAtMs: T0,
      completedAtMs: T0 + 18_000,
      elapsedMs: 18_000,
    });
  });

  it("P1-4: hits indexes with zero SCAN/TEMP B-TREE on real schema and avoids redundant provider_turns queries in getThreadStats", () => {
    if (fs.existsSync(dbPath)) fs.rmSync(dbPath, { force: true });
    const db = new DatabaseSync(dbPath);
    createBaseSchema(db, { includeSubagentRuntimeCols: true, includeMessagesTable: true });
    db.exec(`
      DROP TABLE IF EXISTS orchestration_v2_projection_turn_items;
      CREATE TABLE orchestration_v2_projection_turn_items (
        turn_item_id TEXT PRIMARY KEY,
        thread_id TEXT,
        turn_id TEXT,
        provider_turn_id TEXT,
        driver TEXT,
        ordinal INTEGER,
        type TEXT,
        updated_at TEXT,
        payload_json TEXT
      );
      CREATE INDEX orchestration_v2_projection_provider_turns_thread_idx
        ON orchestration_v2_projection_provider_turns(thread_id);
      CREATE INDEX orchestration_v2_projection_messages_thread_created_idx
        ON orchestration_v2_projection_messages(thread_id, created_at, message_id);
      CREATE INDEX orchestration_v2_projection_messages_run_idx
        ON orchestration_v2_projection_messages(run_id);
      CREATE INDEX orchestration_v2_projection_subagents_thread_idx
        ON orchestration_v2_projection_subagents(thread_id, started_at, subagent_id);
      CREATE INDEX orchestration_v2_projection_turn_items_thread_ordinal_idx
        ON orchestration_v2_projection_turn_items(thread_id, ordinal, turn_item_id);
    `);

    const T0 = Date.parse("2026-12-08T15:00:00.000Z");
    db.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-idx", "Indexed Proj", tmpRoot);
    db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
      "thread:idx",
      "proj-idx",
      "Indexed Thread",
      "claudeAgent",
      iso(T0),
      JSON.stringify({ modelSelection: { provider: "claudeAgent", model: "claude-sonnet-4-5" } })
    );
    db.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
      "thread:idx",
      "claudeAgent",
      "claudeAgent",
      "claude-sonnet-4-5",
      "completed",
      iso(T0 + 5_000)
    );
    db.prepare("INSERT INTO orchestration_v2_projection_messages VALUES (?, ?, ?, ?, ?, ?)").run(
      "msg-idx-1",
      "thread:idx",
      "run-idx-1",
      "user",
      iso(T0),
      JSON.stringify({ createdBy: "user", runId: "run-idx-1", text: "Check query plans" })
    );
    db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "turn-idx-1",
      "thread:idx",
      1,
      "completed",
      iso(T0 + 100),
      iso(T0 + 4_000),
      JSON.stringify({
        driver: "claudeAgent",
        startedAt: iso(T0 + 100),
        completedAt: iso(T0 + 4_000),
        turnTokenUsage: { inputTokens: 1000, cachedInputTokens: 600, outputTokens: 120 },
      })
    );
    db.prepare(
      "INSERT INTO orchestration_v2_projection_turn_items VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
    ).run(
      "item-idx-1",
      "thread:idx",
      "turn-idx-1",
      "turn-idx-1",
      "claudeAgent",
      1,
      "tool_call",
      iso(T0 + 2_000),
      JSON.stringify({
        turnId: "turn-idx-1",
        driver: "claudeAgent",
        type: "tool_call",
        startedAt: iso(T0 + 1_000),
        completedAt: iso(T0 + 2_000),
      })
    );
    db.prepare("INSERT INTO orchestration_v2_projection_subagents VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "sub-idx-1",
      "thread:idx",
      "claudeAgent",
      null,
      "completed",
      iso(T0 + 500),
      iso(T0 + 3_000)
    );
    db.close();

    const origPrepare = DatabaseSync.prototype.prepare;
    const executedSql = [];
    try {
      DatabaseSync.prototype.prepare = function patchedPrepare(sql, ...rest) {
        if (typeof sql === "string") executedSql.push(sql);
        return origPrepare.call(this, sql, ...rest);
      };

      // 1. Idle thread: provider_turns queried at most once
      const idleStats = backend.getThreadStats("thread:idx");
      assert.equal(idleStats.ok, true);
      const idleTurnsQueries = executedSql.filter(
        (s) => /^\s*SELECT\b/i.test(s) && s.includes("orchestration_v2_projection_provider_turns")
      );
      assert.equal(idleTurnsQueries.length, 1, `expected exactly 1 provider_turns SELECT on idle poll, got ${idleTurnsQueries.length}`);

      // 2. Running thread: provider_turns STILL queried only once (reused by both active-turn check and taskRuntime)
      executedSql.length = 0;
      const wdb = new DatabaseSync(dbPath);
      wdb.prepare("UPDATE orchestration_v2_projection_provider_sessions SET status = 'running', updated_at = ? WHERE thread_id = ?").run(iso(T0 + 6_000), "thread:idx");
      wdb.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
        "turn-idx-2",
        "thread:idx",
        2,
        "running",
        iso(T0 + 6_000),
        null,
        JSON.stringify({ driver: "claudeAgent", startedAt: iso(T0 + 6_000) })
      );
      wdb.close();

      executedSql.length = 0;
      const runStats = backend.getThreadStats("thread:idx");
      assert.equal(runStats.ok, true);
      assert.equal(runStats.isRunning, true);
      const runTurnsQueries = executedSql.filter(
        (s) => /^\s*SELECT\b/i.test(s) && s.includes("orchestration_v2_projection_provider_turns")
      );
      assert.equal(runTurnsQueries.length, 1, `expected exactly 1 provider_turns SELECT on running poll, got ${runTurnsQueries.length}`);

      // 3. Standalone computeTaskRuntime with turnTimeline skips provider_turns completely
      const roDb = new DatabaseSync(dbPath, { readOnly: true });
      executedSql.length = 0;
      const reused = backend.computeTaskRuntime(
        roDb,
        "thread:idx",
        false,
        [],
        T0 + 10_000,
        [{ startedMs: T0 + 100, completedMs: T0 + 4_000 }]
      );
      assert.equal(reused.completedAtMs, T0 + 4_000);
      assert.equal(
        executedSql.filter((s) => s.includes("orchestration_v2_projection_provider_turns")).length,
        0,
        "computeTaskRuntime with turnTimeline must not query provider_turns"
      );

      // 4. Standalone computeTaskRuntime without turnTimeline + all captured SELECTs must use index (zero SCAN / TEMP B-TREE)
      executedSql.length = 0;
      backend.computeTaskRuntime(roDb, "thread:idx", false, [], T0 + 10_000);
      backend.getThreadStats("thread:idx");
      roDb.close();
    } finally {
      DatabaseSync.prototype.prepare = origPrepare;
    }

    const inspectDb = new DatabaseSync(dbPath, { readOnly: true });
    try {
      const targetTables = [
        "orchestration_v2_projection_messages",
        "orchestration_v2_projection_subagents",
        "orchestration_v2_projection_provider_turns",
        "orchestration_v2_projection_turn_items",
      ];
      for (const tbl of targetTables) {
        const queries = Array.from(
          new Set(executedSql.filter((s) => /^\s*SELECT\b/i.test(s) && s.includes(tbl)))
        );
        assert.ok(queries.length > 0, `expected at least one SELECT query on ${tbl}`);
        for (const q of queries) {
          const planRows = inspectDb.prepare(`EXPLAIN QUERY PLAN ${q}`).all();
          const details = planRows.map((r) => String(r.detail || "")).join(" | ");
          assert.match(details, /SEARCH\s+\S+\s+USING\s+INDEX/i, `expected index SEARCH for ${tbl}: ${q} => ${details}`);
          assert.doesNotMatch(details, /\bSCAN\b/i, `unexpected table SCAN for ${tbl}: ${q} => ${details}`);
          assert.doesNotMatch(details, /TEMP B-TREE/i, `unexpected TEMP B-TREE for ${tbl}: ${q} => ${details}`);
        }
      }
      // Verify safeTurnItemRows specifically uses orchestration_v2_projection_turn_items_thread_ordinal_idx
      const turnItemQueries = Array.from(
        new Set(executedSql.filter((s) => /^\s*SELECT\b/i.test(s) && s.includes("orchestration_v2_projection_turn_items")))
      );
      assert.ok(turnItemQueries.length > 0, "expected safeTurnItemRows SELECT query");
      for (const q of turnItemQueries) {
        const plan = inspectDb.prepare(`EXPLAIN QUERY PLAN ${q}`).all().map((r) => String(r.detail || "")).join(" | ");
        assert.match(plan, /SEARCH\s+orchestration_v2_projection_turn_items\s+USING\s+INDEX\s+orchestration_v2_projection_turn_items_thread_ordinal_idx/i);
        assert.doesNotMatch(plan, /\bSCAN\b|TEMP B-TREE/i);
      }
      // Also verify the run_id backfill query hits orchestration_v2_projection_messages_run_idx
      const runPlan = inspectDb
        .prepare(
          "EXPLAIN QUERY PLAN SELECT message_id, run_id, created_at, payload_json FROM orchestration_v2_projection_messages WHERE run_id = ? AND thread_id = ? AND role = 'user'"
        )
        .all()
        .map((r) => String(r.detail || ""))
        .join(" | ");
      assert.match(runPlan, /SEARCH\s+orchestration_v2_projection_messages\s+USING\s+INDEX\s+orchestration_v2_projection_messages_run_idx/i);
      assert.doesNotMatch(runPlan, /\bSCAN\b|TEMP B-TREE/i);
    } finally {
      inspectDb.close();
    }
  });

  it("P1-5: propagates real SQLITE_IOERR instead of swallowing it, while gracefully degrading on legacy missing tables/columns", () => {
    const T0 = Date.parse("2026-12-08T16:00:00.000Z");
    const memDb = new DatabaseSync(":memory:");
    createBaseSchema(memDb, { includeSubagentRuntimeCols: true, includeMessagesTable: true });

    // Reject non-whitelisted tables in getTableColumns
    assert.throws(() => backend.getTableColumns(memDb, "sqlite_master"), /Disallowed table/);

    // Inject SQLITE_IOERR on messages query -> computeTaskRuntime must throw
    const ioErr = Object.assign(new Error("SQLITE_IOERR: disk I/O error"), { errcode: 10 });
    const failingMsgDb = {
      prepare(sql) {
        if (String(sql).includes("orchestration_v2_projection_messages")) {
          throw ioErr;
        }
        return memDb.prepare(sql);
      },
    };
    assert.throws(
      () => backend.computeTaskRuntime(failingMsgDb, "thread:ioerr", true, [], T0 + 1_000),
      /SQLITE_IOERR/
    );

    // Inject SQLITE_IOERR on provider_turns when turnTimeline is not provided -> must throw
    const failingTurnsDb = {
      prepare(sql) {
        if (String(sql).includes("orchestration_v2_projection_provider_turns")) {
          throw ioErr;
        }
        return memDb.prepare(sql);
      },
    };
    assert.throws(
      () => backend.computeTaskRuntime(failingTurnsDb, "thread:ioerr", false, [], T0 + 1_000),
      /SQLITE_IOERR/
    );
    memDb.close();

    // Inject SQLITE_IOERR inside getThreadStats -> must return { ok: false, error } rather than fake empty stats
    if (fs.existsSync(dbPath)) fs.rmSync(dbPath, { force: true });
    const db = new DatabaseSync(dbPath);
    createBaseSchema(db, { includeSubagentRuntimeCols: true, includeMessagesTable: true });
    db.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-io", "IO Proj", tmpRoot);
    db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
      "thread:io",
      "proj-io",
      "IO Thread",
      "codex",
      iso(T0),
      JSON.stringify({ modelSelection: { provider: "codex", model: "gpt-6.2-sol" } })
    );
    db.close();

    const origPrepare = DatabaseSync.prototype.prepare;
    try {
      // 1) Fail on subagents table
      DatabaseSync.prototype.prepare = function patchedSubFail(sql, ...rest) {
        if (typeof sql === "string" && sql.includes("orchestration_v2_projection_subagents")) {
          throw ioErr;
        }
        return origPrepare.call(this, sql, ...rest);
      };
      const subFailStats = backend.getThreadStats("thread:io");
      assert.equal(subFailStats.ok, false);
      assert.match(String(subFailStats.error || ""), /SQLITE_IOERR/);

      // 2) Fail on messages table
      DatabaseSync.prototype.prepare = function patchedMsgFail(sql, ...rest) {
        if (typeof sql === "string" && sql.includes("orchestration_v2_projection_messages")) {
          throw ioErr;
        }
        return origPrepare.call(this, sql, ...rest);
      };
      const msgFailStats = backend.getThreadStats("thread:io");
      assert.equal(msgFailStats.ok, false);
      assert.match(String(msgFailStats.error || ""), /SQLITE_IOERR/);
    } finally {
      DatabaseSync.prototype.prepare = origPrepare;
    }

    // Legacy schema: missing messages & subagents tables entirely, and messages without run_id/message_id
    fs.rmSync(dbPath, { force: true });
    const legacyDb = new DatabaseSync(dbPath);
    legacyDb.exec(`
      CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, title TEXT, workspace_root TEXT);
      CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, default_provider TEXT, archived_at TEXT, deleted_at TEXT, updated_at TEXT, payload_json TEXT);
      CREATE TABLE orchestration_v2_projection_provider_sessions (thread_id TEXT, provider TEXT, driver TEXT, model TEXT, status TEXT, updated_at TEXT);
      CREATE TABLE orchestration_v2_projection_provider_turns (provider_turn_id TEXT, thread_id TEXT, ordinal INTEGER, status TEXT, started_at TEXT, completed_at TEXT, payload_json TEXT);
      CREATE TABLE orchestration_v2_projection_provider_threads (provider_thread_id TEXT, thread_id TEXT, driver TEXT, updated_at TEXT, payload_json TEXT);
      CREATE TABLE orchestration_v2_projection_turn_items (thread_id TEXT, payload_json TEXT);
    `);
    legacyDb.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-leg", "Legacy", tmpRoot);
    legacyDb.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
      "thread:leg-notables",
      "proj-leg",
      "No Tables",
      "codex",
      iso(T0),
      JSON.stringify({ modelSelection: { provider: "codex", model: "gpt-6.2-sol" } })
    );
    legacyDb.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "t-leg-1",
      "thread:leg-notables",
      1,
      "completed",
      iso(T0),
      iso(T0 + 7_000),
      JSON.stringify({ startedAt: iso(T0), completedAt: iso(T0 + 7_000) })
    );
    legacyDb.close();

    const noTablesStats = backend.getThreadStats("thread:leg-notables");
    assert.equal(noTablesStats.ok, true);
    assert.deepEqual(noTablesStats.descendantChildThreadIds, []);
    assert.equal(noTablesStats.taskRuntime.startedAtMs, T0);
    assert.equal(noTablesStats.taskRuntime.completedAtMs, T0 + 7_000);
    assert.equal(noTablesStats.taskRuntime.elapsedMs, 7_000);

    // Messages table missing message_id and run_id columns
    const minimalMsgDb = new DatabaseSync(":memory:");
    minimalMsgDb.exec(`
      CREATE TABLE orchestration_v2_projection_messages (thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT);
    `);
    minimalMsgDb.prepare("INSERT INTO orchestration_v2_projection_messages VALUES (?, ?, ?, ?)").run(
      "thread:minmsg",
      "user",
      iso(T0),
      JSON.stringify({ createdBy: "user", text: "Minimal schema message" })
    );
    const minRes = backend.computeTaskRuntime(minimalMsgDb, "thread:minmsg", true, [], T0 + 3_000, []);
    assert.equal(minRes.startedAtMs, T0);
    assert.equal(minRes.elapsedMs, 3_000);
    minimalMsgDb.close();
  });

  it("P2-3: preserves human start across 45 delegatedCompletion wakeups, does not drop createdBy=user starting with 'Delegated task ', and handles 25 queued messages in same run_id", () => {
    const db = new DatabaseSync(":memory:");
    createBaseSchema(db);
    const T0 = Date.parse("2026-12-08T17:00:00.000Z");
    const insMsg = db.prepare(
      "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, run_id, role, created_at, payload_json) VALUES (?, ?, ?, ?, ?, ?)"
    );
    const insTurn = db.prepare(
      "INSERT INTO orchestration_v2_projection_provider_turns (provider_turn_id, thread_id, ordinal, status, started_at, completed_at, payload_json) VALUES (?, ?, ?, ?, ?, ?, ?)"
    );

    // 1. One human prompt followed by 45 delegatedCompletion / agent wakeups + a later turn
    insMsg.run("m-human-1", "thread:wake45", "run-main", "user", iso(T0), JSON.stringify({ createdBy: "user", runId: "run-main", text: "Kick off 45 subagents" }));
    for (let i = 1; i <= 45; i++) {
      const payload =
        i % 3 === 0
          ? { createdBy: "agent", runId: `run-wake-${i}`, text: `Agent wakeup #${i}` }
          : i % 3 === 1
            ? { delegatedCompletion: { childThreadId: `child-${i}`, status: "completed" }, runId: `run-wake-${i}`, text: `Delegated task "worker · ${i}" finished.` }
            : { createdBy: "agent", delegatedCompletion: { childThreadId: `child-${i}`, status: "completed" }, runId: `run-wake-${i}`, text: `Delegated task "worker · ${i}" done.` };
      insMsg.run(`m-wake-${i}`, "thread:wake45", `run-wake-${i}`, "user", iso(T0 + i * 1_000), JSON.stringify(payload));
    }
    insTurn.run("turn-after-45", "thread:wake45", 2, "running", iso(T0 + 50_000), null, JSON.stringify({ startedAt: iso(T0 + 50_000) }));

    const r45 = backend.computeTaskRuntime(db, "thread:wake45", true, [], T0 + 60_000);
    assert.equal(r45.startedAtMs, T0, "45 delegatedCompletion wakeups must not push out the real human start");
    assert.equal(r45.elapsedMs, 60_000);

    // 2. Real human message explicitly marked createdBy: "user" starting with "Delegated task " must NOT be dropped
    const T_PREFIX = T0 + 120_000;
    insMsg.run(
      "m-user-prefix",
      "thread:wake45",
      "run-user-prefix",
      "user",
      iso(T_PREFIX),
      JSON.stringify({ createdBy: "user", runId: "run-user-prefix", text: "Delegated task timeout should be configurable" })
    );
    const rPrefix = backend.computeTaskRuntime(db, "thread:wake45", true, [], T_PREFIX + 4_000);
    assert.equal(rPrefix.startedAtMs, T_PREFIX, "createdBy='user' message starting with 'Delegated task ' must be retained");
    assert.equal(rPrefix.elapsedMs, 4_000);

    // 3. 25 queued human messages in the same run_id -> earliest timestamp wins even past LIMIT 20
    const T_QUEUE = T0 + 300_000;
    for (let i = 0; i < 25; i++) {
      insMsg.run(
        `m-q-${String(i).padStart(2, "0")}`,
        "thread:queue25",
        "run-batch",
        "user",
        iso(T_QUEUE + i * 1_000),
        JSON.stringify({ createdBy: "user", runId: "run-batch", text: `Queued prompt #${i}` })
      );
    }
    const rQueue = backend.computeTaskRuntime(db, "thread:queue25", true, [], T_QUEUE + 30_000, []);
    assert.equal(rQueue.startedAtMs, T_QUEUE, "must find earliest message of the same run_id even when >20 rows exist");
    assert.equal(rQueue.elapsedMs, 30_000);
    db.close();
  });

  it("P2-2: independently preserves prevTurnRate & prevDecodeTps across running Turn 2 and clears both on provider switch (native, sqlite-fallback, remote)", () => {
    const T0 = Date.parse("2026-12-08T18:00:00.000Z");

    // --- A. Local native path (Muse JSONL) ---
    const museNativeId = "muse-prev-test-session";
    const museLogPath = path.join(tmpMuse, `${museNativeId}.jsonl`);
    const museIndexDb = new DatabaseSync(path.join(tmpMuse, "session-index.db"));
    museIndexDb.exec("CREATE TABLE IF NOT EXISTS sessions (session_id TEXT, session_log_path TEXT)");
    museIndexDb.prepare("DELETE FROM sessions WHERE session_id = ?").run(museNativeId);
    museIndexDb.prepare("INSERT INTO sessions VALUES (?, ?)").run(museNativeId, museLogPath);
    museIndexDb.close();

    // Turn 1 native log: 200 output tokens over 2s -> 100 tok/s, cache 1600/2000 = 0.8; Turn 2 pending call started at T0+10s
    const museRows = [
      { recorded_at: (T0 + 2_000) * 1000, payload: { event: { kind: "model_response_created" } } },
      {
        recorded_at: (T0 + 4_000) * 1000,
        payload: {
          event: {
            kind: "model_completed",
            model: "muse-ember-1.0",
            duration_ms: 2_000,
            usage: { input_tokens: 2000, cache_read_tokens: 1600, output_tokens: 200 },
          },
        },
      },
      { recorded_at: (T0 + 10_000) * 1000, payload: { event: { kind: "model_response_created" } } },
    ];
    fs.writeFileSync(museLogPath, museRows.map((r) => JSON.stringify(r)).join("\n") + "\n");
    fs.utimesSync(museLogPath, new Date(T0 + 10_000), new Date(T0 + 10_000));

    if (fs.existsSync(dbPath)) fs.rmSync(dbPath, { force: true });
    const db = new DatabaseSync(dbPath);
    createBaseSchema(db);
    db.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-p22", "P22", tmpRoot);
    db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
      "thread:native-p22",
      "proj-p22",
      "Native P22",
      "muse",
      iso(T0),
      JSON.stringify({ modelSelection: { provider: "muse", model: "muse-ember-1.0" } })
    );
    db.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
      "thread:native-p22",
      "muse",
      "muse",
      "muse-ember-1.0",
      "running",
      iso(T0 + 10_000)
    );
    db.prepare("INSERT INTO orchestration_v2_projection_provider_threads VALUES (?, ?, ?, ?, ?)").run(
      "pt-native-1",
      "thread:native-p22",
      "muse",
      iso(T0 + 10_000),
      JSON.stringify({ nativeThreadRef: { nativeId: museNativeId } })
    );
    db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "t-native-1",
      "thread:native-p22",
      1,
      "completed",
      iso(T0),
      iso(T0 + 4_000),
      JSON.stringify({
        nativeTurnRef: { driver: "muse" },
        startedAt: iso(T0),
        completedAt: iso(T0 + 4_000),
        turnTokenUsage: { inputTokens: 2000, cachedInputTokens: 1600, outputTokens: 200 },
      })
    );
    db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "t-native-2",
      "thread:native-p22",
      2,
      "running",
      iso(T0 + 10_000),
      null,
      JSON.stringify({ nativeTurnRef: { driver: "muse" }, startedAt: iso(T0 + 10_000) })
    );
    db.close();

    const nativeRunning = backend.getThreadStats("thread:native-p22");
    assert.equal(nativeRunning.ok, true);
    assert.equal(nativeRunning.telemetrySource, "native");
    assert.equal(nativeRunning.isRunning, true);
    assert.equal(nativeRunning.cache.turnRate, null, "native running Turn 2 without usage keeps turnRate=null");
    assert.equal(nativeRunning.cache.lastTurnRate, null);
    assert.equal(nativeRunning.speed.lastDecodeTps, null, "native running Turn 2 without usage keeps lastDecodeTps=null");
    assert.equal(nativeRunning.cache.prevTurnRate, 0.8, "native prevTurnRate retains Turn 1 cache rate");
    assert.equal(nativeRunning.speed.prevDecodeTps, 100, "native prevDecodeTps retains Turn 1 decode speed");

    // Provider switch on native thread (UI switches selection to codex) -> prev* cleared to null
    const dbSwitchNative = new DatabaseSync(dbPath);
    dbSwitchNative.prepare("UPDATE orchestration_v2_projection_threads SET updated_at = ?, payload_json = ? WHERE thread_id = ?").run(
      iso(T0 + 20_000),
      JSON.stringify({ modelSelection: { provider: "codex", model: "gpt-6.2-sol" } }),
      "thread:native-p22"
    );
    dbSwitchNative.close();
    const nativeSwitched = backend.getThreadStats("thread:native-p22");
    assert.equal(nativeSwitched.ok, true);
    assert.equal(nativeSwitched.provider, "codex");
    assert.equal(nativeSwitched.cache.prevTurnRate, null, "native provider switch clears prevTurnRate");
    assert.equal(nativeSwitched.speed.prevDecodeTps, null, "native provider switch clears prevDecodeTps");

    // --- B. Local sqlite-fallback path (claudeAgent without native files) ---
    const dbFb = new DatabaseSync(dbPath);
    dbFb.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
      "thread:fb-p22",
      "proj-p22",
      "Fallback P22",
      "claudeAgent",
      iso(T0),
      JSON.stringify({ modelSelection: { provider: "claudeAgent", model: "claude-sonnet-4-5" } })
    );
    dbFb.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
      "thread:fb-p22",
      "claudeAgent",
      "claudeAgent",
      "claude-sonnet-4-5",
      "running",
      iso(T0 + 15_000)
    );
    dbFb.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "t-fb-1",
      "thread:fb-p22",
      1,
      "completed",
      iso(T0),
      iso(T0 + 5_000),
      JSON.stringify({
        driver: "claudeAgent",
        startedAt: iso(T0),
        completedAt: iso(T0 + 5_000),
        turnTokenUsage: { inputTokens: 1000, cachedInputTokens: 750, outputTokens: 200 },
      })
    );
    dbFb.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "t-fb-2",
      "thread:fb-p22",
      2,
      "running",
      iso(T0 + 15_000),
      null,
      JSON.stringify({ driver: "claudeAgent", startedAt: iso(T0 + 15_000) })
    );
    dbFb.close();

    const fbRunning = backend.getThreadStats("thread:fb-p22");
    assert.equal(fbRunning.ok, true);
    assert.equal(fbRunning.telemetrySource, "sqlite-fallback");
    assert.equal(fbRunning.isRunning, true);
    assert.equal(fbRunning.cache.turnRate, null, "sqlite-fallback running Turn 2 keeps turnRate=null");
    assert.equal(fbRunning.cache.lastTurnRate, null);
    assert.equal(fbRunning.speed.lastDecodeTps, null, "sqlite-fallback running Turn 2 keeps lastDecodeTps=null");
    assert.equal(fbRunning.cache.prevTurnRate, 0.75, "sqlite-fallback prevTurnRate retains Turn 1 cache rate");
    assert.equal(fbRunning.speed.prevDecodeTps, 40, "sqlite-fallback prevDecodeTps retains Turn 1 net speed");

    // Provider switch on sqlite-fallback (Turn 3 starts on codex) -> prev* cleared to null
    const dbFbSwitch = new DatabaseSync(dbPath);
    dbFbSwitch.prepare("UPDATE orchestration_v2_projection_threads SET updated_at = ?, payload_json = ? WHERE thread_id = ?").run(
      iso(T0 + 25_000),
      JSON.stringify({ modelSelection: { provider: "codex", model: "gpt-6.2-sol" } }),
      "thread:fb-p22"
    );
    dbFbSwitch.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
      "thread:fb-p22",
      "codex",
      "codex",
      "gpt-6.2-sol",
      "running",
      iso(T0 + 26_000)
    );
    dbFbSwitch.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "t-fb-3",
      "thread:fb-p22",
      3,
      "running",
      iso(T0 + 26_000),
      null,
      JSON.stringify({ driver: "codex", startedAt: iso(T0 + 26_000) })
    );
    dbFbSwitch.close();

    const fbSwitched = backend.getThreadStats("thread:fb-p22");
    assert.equal(fbSwitched.ok, true);
    assert.equal(fbSwitched.provider, "codex");
    assert.equal(fbSwitched.cache.prevTurnRate, null, "sqlite-fallback provider switch clears prevTurnRate");
    assert.equal(fbSwitched.speed.prevDecodeTps, null, "sqlite-fallback provider switch clears prevDecodeTps");

    // --- C. Remote priceRemoteProjection ---
    const remoteTurn1 = {
      id: "rt-1",
      driver: "codex",
      status: "completed",
      startedMs: T0,
      completedMs: T0 + 4_000,
      usage: { inputTokens: 1000, cachedInputTokens: 850, outputTokens: 160, reasoningTokens: 0 },
      streamDecode: { streamSec: 2, visFraction: 1 },
    };
    const remoteTurn2Running = {
      id: "rt-2",
      driver: "codex",
      status: "running",
      startedMs: T0 + 10_000,
      completedMs: null,
      usage: null,
    };
    const remoteRun = backend.priceRemoteProjection({
      threadId: "remote-p22",
      provider: "codex",
      model: "gpt-6.2-sol",
      isRunning: true,
      sampledAtMs: T0 + 12_000,
      turns: [remoteTurn1, remoteTurn2Running],
    });
    assert.equal(remoteRun.ok, true);
    assert.equal(remoteRun.cache.turnRate, null);
    assert.equal(remoteRun.cache.lastTurnRate, null);
    assert.equal(remoteRun.speed.lastDecodeTps, null);
    assert.equal(remoteRun.cache.prevTurnRate, 0.85);
    assert.equal(remoteRun.speed.prevDecodeTps, 80);

    // Remote runningWithoutActiveTurn (isRunning=true before Turn 2 row appears) also retains prev*
    const remotePreTurn2 = backend.priceRemoteProjection({
      threadId: "remote-p22",
      provider: "codex",
      model: "gpt-6.2-sol",
      isRunning: true,
      sampledAtMs: T0 + 9_000,
      turns: [remoteTurn1],
    });
    assert.equal(remotePreTurn2.cache.turnRate, null);
    assert.equal(remotePreTurn2.speed.lastDecodeTps, null);
    assert.equal(remotePreTurn2.cache.prevTurnRate, 0.85);
    assert.equal(remotePreTurn2.speed.prevDecodeTps, 80);

    // Remote provider switch (selected provider changed to antigravity) -> prev* cleared to null
    const remoteSwitched = backend.priceRemoteProjection({
      threadId: "remote-p22",
      provider: "antigravity",
      model: "gemini-4-neon",
      isRunning: false,
      sampledAtMs: T0 + 20_000,
      turns: [remoteTurn1],
    });
    assert.equal(remoteSwitched.cache.prevTurnRate, null);
    assert.equal(remoteSwitched.speed.prevDecodeTps, null);

    // Remote provider switch where Turn 2 is already running on antigravity -> prev* still null (no codex bleed)
    const remoteSwitchedRunning = backend.priceRemoteProjection({
      threadId: "remote-p22",
      provider: "antigravity",
      model: "gemini-4-neon",
      isRunning: true,
      sampledAtMs: T0 + 25_000,
      turns: [
        remoteTurn1,
        { id: "rt-3", driver: "antigravity", status: "running", startedMs: T0 + 22_000, completedMs: null, usage: null },
      ],
    });
    assert.equal(remoteSwitchedRunning.cache.prevTurnRate, null);
    assert.equal(remoteSwitchedRunning.speed.prevDecodeTps, null);
  });

  it("descendantChildThreadIds collects nested descendants, deduplicates cycles, and excludes main thread and empty IDs", () => {
    if (fs.existsSync(dbPath)) fs.rmSync(dbPath, { force: true });
    const db = new DatabaseSync(dbPath);
    createBaseSchema(db);
    const T0 = Date.parse("2026-12-08T19:00:00.000Z");
    db.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-desc", "Desc", tmpRoot);
    for (const tid of ["thread:root", "thread:c1", "thread:c2", "thread:gc1"]) {
      db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
        tid,
        "proj-desc",
        tid,
        "muse",
        iso(T0),
        JSON.stringify({ modelSelection: { provider: "muse", model: "muse-ember-1.0" } })
      );
    }
    const insSub = db.prepare("INSERT INTO orchestration_v2_projection_subagents VALUES (?, ?, ?, ?, ?, ?, ?)");
    insSub.run("s1", "thread:root", "muse", "thread:c1", "completed", iso(T0), iso(T0 + 1_000));
    insSub.run("s2", "thread:root", "muse", "thread:c2", "running", iso(T0 + 500), null);
    insSub.run("s-empty", "thread:root", "muse", "   ", "completed", iso(T0), iso(T0 + 500));
    insSub.run("s-null", "thread:root", "muse", null, "completed", iso(T0), iso(T0 + 500));
    insSub.run("s-self", "thread:c1", "muse", "thread:root", "completed", iso(T0), iso(T0 + 500)); // cycle back to root
    insSub.run("s-dup", "thread:c1", "muse", "thread:c2", "completed", iso(T0), iso(T0 + 500)); // duplicate sibling
    insSub.run("s-gc", "thread:c2", "muse", "thread:gc1", "running", iso(T0 + 1_000), null);
    db.close();

    const res = backend.getThreadStats("thread:root");
    assert.equal(res.ok, true);
    assert.deepEqual(res.descendantChildThreadIds, ["thread:c1", "thread:c2", "thread:gc1"]);
    assert.ok(!res.descendantChildThreadIds.includes("thread:root"));
  });
});

describe("Renderer bottom capsule UI, breathing dot, and t3-hud-task-runtime broadcast", () => {
  const source = fs.readFileSync(RENDERER_PATH, "utf8");

  it("renders a 12x12 monochrome database cylinder SVG icon wrapped in .t3-hud-tok-wrap before #t3-hud-tokens", () => {
    assert.match(source, /\.t3-hud-tok-wrap\s*\{[^}]*display:\s*inline-flex;[^}]*align-items:\s*center;[^}]*gap:\s*4px;/s);
    assert.match(source, /\.t3-hud-tok-icon\s*\{[^}]*color:\s*var\(--hud-muted\)/s);
    const tokBlock = source.match(/<div class="t3-hud-metric" data-hud-metric="tokens"[\s\S]*?<\/div>/)?.[0] || "";
    assert.ok(tokBlock, "tokens metric block missing");
    assert.match(tokBlock, /class="t3-hud-tok-wrap"/);
    assert.match(tokBlock, /<svg[^>]*width="12"[^>]*height="12"[^>]*stroke="currentColor"[^>]*stroke-width="1\.75"/);
    assert.match(tokBlock, /<ellipse cx="12" cy="5" rx="9" ry="3"\/>/);
    assert.match(tokBlock, /<path d="M3 5v14a9 3 0 0 0 18 0V5"\/>/);
    assert.match(tokBlock, /<path d="M3 12a9 3 0 0 0 18 0"\/>/);
    assert.ok(tokBlock.indexOf("<svg") < tokBlock.indexOf('id="t3-hud-tokens"'), "SVG icon must appear before #t3-hud-tokens");
    // Hover stats popover subagent breakdown stays intact
    assert.match(source, /s\.cost\.subagentCount[\s\S]*s\.cost\.subagentUsd[\s\S]*s\.cost\.withSubagentsUsd/);
  });

  it("removes (+N子) badge from bottom capsule, includes subagent running in breathing dot, and broadcasts t3-hud-task-runtime on signature changes & route clear", () => {
    const fnStart = source.indexOf("  let lastTopbarSig = \"\";");
    const fnEnd = source.indexOf("  function graphLaneCount(", fnStart);
    assert.ok(fnStart >= 0 && fnEnd > fnStart, "renderTopbarStats slice missing");

    const makeEl = () => ({
      className: "",
      textContent: "",
      innerHTML: "",
      title: "",
      style: {},
      attrs: {},
      setAttribute(k, v) { this.attrs[k] = v; },
      classList: { contains: () => false },
    });

    const dotEl = makeEl();
    const speedEl = makeEl();
    const speedLabelEl = makeEl();
    const cacheEl = makeEl();
    const cacheLblEl = makeEl();
    const tokensEl = makeEl();
    const costEl = makeEl();
    const contextControl = makeEl();
    const ringArcEl = makeEl();
    const branchBtnText = makeEl();
    const dirtyBadge = makeEl();
    const popover = makeEl();

    const dispatched = [];
    const win = {
      innerWidth: 1280,
      __t3HudLastTaskRuntime: undefined,
      dispatchEvent(ev) {
        dispatched.push({ type: ev.type, detail: JSON.parse(JSON.stringify(ev.detail)) });
      },
    };

    const ctx = vm.createContext({
      window: win,
      document: { querySelector: () => null, activeElement: null },
      CustomEvent,
      RING_CIRC: 32.67,
      hudLang: "zh",
      currentPathHint: "/local/thread-1",
      latestStats: null,
      liveStreamTps: null,
      lastIdleMessageId: "",
      lastIdleTextLen: 0,
      currentPopoverMode: null,
      currentPopoverProvider: null,
      turnSpeedState: { route: "/local/thread-1", active: false, baselineMessageId: "", baselineCaptured: false, baselineProvider: "" },
      sessionSpeedState: {},
      streamSampler: { samples: [], messageId: "", liveTps: null, provider: "" },
      dotEl,
      speedEl,
      speedLabelEl,
      cacheEl,
      cacheLblEl,
      tokensEl,
      costEl,
      contextControl,
      ringArcEl,
      branchBtnText,
      dirtyBadge,
      popover,
      t: (k) => ({ cache: "缓存", cacheSessionShort: "总缓", cacheSessionTitle: "", cacheUnknownTitle: "", gitGraph: "Git 图谱", graph: "图谱", contextCapacity: "上下文", sub: "子" }[k] || k),
      formatUsd: (v) => `$${Number(v || 0).toFixed(2)}`,
      formatCompactTokens: (v) => `${Math.round(Number(v || 0) / 1e6)}M`,
      cacheColor: () => "var(--hud-fg)",
      contextColor: () => "var(--hud-fg)",
      escapeHtml: (s) => String(s),
      clearActiveStreamSamples: () => {},
      getAssistantStreamSnapshot: () => ({ messageId: "", text: "" }),
      resetLiveStreamSampler: () => {},
      resolveHudTurnSpeed: () => ({ kind: "idle", value: null, routeChanged: false, started: false }),
      resolveHudSessionSpeed: () => ({ kind: "unknown", value: null }),
      resolveHudCacheDisplay: () => ({ kind: "turn", rate: 0.92 }),
      computeQuotaAndContext: () => ({ providerQuotas: [], activeQuotaRingId: null, ctxPct: 25 }),
      renderQuotaRing: () => {},
      refreshExternalQuotas: () => {},
      refreshRemoteExternalQuotas: () => {},
      updateLayoutPosition: () => {},
      renderQuotaRingPopover: () => {},
      refreshHudStatsPopover: () => {},
      renderStatsPopover: () => {},
    });

    vm.runInContext(source.slice(fnStart, fnEnd), ctx);

    // 1. Main stopped, 2 subagents running, 36 subagents total cost -> no (+36子), dot IS running, broadcast fires!
    const statsSubRunning = {
      ok: true,
      threadId: "thread-1",
      provider: "antigravity",
      isRunning: false,
      taskRuntime: {
        isRunning: true,
        mainRunning: false,
        activeSubagentCount: 2,
        startedAtMs: 1_700_000_000_000,
        completedAtMs: null,
        elapsedMs: 10_000,
      },
      tokens: { total: 196_000_000 },
      speed: { lastDecodeTps: 88.4 },
      cache: { turnRate: 0.92 },
      cost: { sessionUsd: 1.25, subagentUsd: 4.5, withSubagentsUsd: 5.75, subagentCount: 36 },
    };
    ctx.renderTopbarStats(statsSubRunning);

    assert.equal(costEl.textContent, "$5.75");
    assert.ok(!costEl.textContent.includes("子"), "bottom capsule must not show (+N子)");
    assert.ok(!costEl.innerHTML.includes("t3-hud-sub-badge"), "bottom capsule must not render sub-badge");
    assert.equal(tokensEl.textContent, "196M tok");
    assert.equal(dotEl.className, "t3-hud-dot running", "breathing dot stays active when subagent is running");
    assert.equal(dispatched.length, 1);
    assert.equal(dispatched[0].type, "t3-hud-task-runtime");
    assert.deepEqual(dispatched[0].detail, {
      threadId: "thread-1",
      ok: true,
      nonThreadRoute: null,
      taskRuntime: statsSubRunning.taskRuntime,
    });
    assert.deepEqual(JSON.parse(JSON.stringify(win.__t3HudLastTaskRuntime)), dispatched[0].detail);

    // 2. Poll tick with only elapsedMs changing -> signature unchanged -> no duplicate event!
    ctx.renderTopbarStats({
      ...statsSubRunning,
      taskRuntime: { ...statsSubRunning.taskRuntime, elapsedMs: 12_000 },
    });
    assert.equal(dispatched.length, 1, "identical runtime signature must not re-broadcast");

    // 3. activeSubagentCount drops 2 -> 1 -> broadcasts even though topbar text did not change!
    ctx.renderTopbarStats({
      ...statsSubRunning,
      taskRuntime: { ...statsSubRunning.taskRuntime, activeSubagentCount: 1, elapsedMs: 15_000 },
    });
    assert.equal(dispatched.length, 2);
    assert.equal(dispatched[1].detail.taskRuntime.activeSubagentCount, 1);

    // 4. All subagents complete -> dot turns ready, completedAtMs broadcasts!
    ctx.renderTopbarStats({
      ...statsSubRunning,
      taskRuntime: {
        isRunning: false,
        mainRunning: false,
        activeSubagentCount: 0,
        startedAtMs: 1_700_000_000_000,
        completedAtMs: 1_700_000_025_000,
        elapsedMs: 25_000,
      },
    });
    assert.equal(dotEl.className, "t3-hud-dot ready", "breathing dot turns ready after all subagents finish");
    assert.equal(dispatched.length, 3);
    assert.equal(dispatched[2].detail.taskRuntime.isRunning, false);
    assert.equal(dispatched[2].detail.taskRuntime.completedAtMs, 1_700_000_025_000);

    // 5. Route switch clears stats -> broadcasts { threadId: null, ok: false, nonThreadRoute: null, taskRuntime: null }
    ctx.renderTopbarStats({ ok: false });
    assert.equal(dispatched.length, 4);
    assert.deepEqual(dispatched[3].detail, {
      threadId: null,
      ok: false,
      nonThreadRoute: null,
      taskRuntime: null,
    });
    assert.deepEqual(JSON.parse(JSON.stringify(win.__t3HudLastTaskRuntime)), dispatched[3].detail);
  });

  it("buildLocalProjectionFallback returns compatible taskRuntime structure", () => {
    const start = source.indexOf("  function buildLocalProjectionFallback(");
    const end = source.indexOf("  // Distinct, clean Git swimlane colors", start);
    assert.ok(start >= 0 && end > start);
    const chunk = source.slice(source.indexOf("  function fallbackModelRate("), end);
    const fn = new Function(`${chunk}\nreturn buildLocalProjectionFallback;`)();
    const T0 = Date.parse("2026-12-08T14:00:00.000Z");
    const res = fn({
      threadId: "local-fallback-1",
      provider: "codex",
      model: "gpt-6.2-sol",
      isRunning: false,
      sampledAtMs: T0 + 9_000,
      activeSubagentCount: 1,
      turns: [{ id: "t1", startedMs: T0, completedMs: T0 + 4_000, status: "completed", usage: { inputTokens: 100, outputTokens: 20 } }],
    });
    assert.equal(res.ok, true);
    assert.deepEqual(res.taskRuntime, {
      isRunning: true,
      mainRunning: false,
      activeSubagentCount: 1,
      startedAtMs: T0,
      completedAtMs: null,
      elapsedMs: 9_000,
    });
  });
});

describe("OpenCode Go read-only quota reader (offline)", () => {
  const mkSandbox = (label) => {
    const dir = fs.mkdtempSync(path.join(tmpRoot, `opencode-go-${label}-`));
    return dir;
  };

  const writeAuth = (baseDir, content, { useXdg = false } = {}) => {
    const file = useXdg
      ? path.join(baseDir, "opencode", "auth.json")
      : path.join(baseDir, ".local", "share", "opencode", "auth.json");
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, typeof content === "string" ? content : JSON.stringify(content), "utf8");
    return file;
  };

  const writeT3Settings = (homeDir, obj) => {
    const file = path.join(homeDir, ".t3", "userdata", "settings.json");
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(obj), "utf8");
    return file;
  };

  it("normalizes nested and top-level usage payloads, clamps percents, and handles invalid resetsAt", () => {
    const checkedAt = "2026-12-09T01:00:00.000Z";
    const nested = backend.normalizeOpencodeGoUsageResponse({
      usage: {
        rolling: { percent: 24.46, resetsAt: "2026-12-09T06:00:00Z" },
        weekly: { used_percent: 112.5, resets_at: "2026-12-15T00:00:00Z" },
        monthly: { remainingPercent: 66.66, resetsAt: "not-a-date" },
      },
    }, checkedAt);

    assert.deepEqual(nested, {
      instanceId: "opencode-go",
      driver: "opencode",
      displayName: "OpenCode Go",
      planName: "Go",
      usageLimits: {
        source: "opencode-go-api",
        checkedAt,
        windows: [
          {
            id: "opencode-go-weekly",
            kind: "weekly",
            label: "Weekly",
            windowDurationMins: 10080,
            usedPercent: 100,
            resetsAt: "2026-12-15T00:00:00.000Z",
          },
          {
            id: "opencode-go-5h",
            kind: "5h",
            label: "5h",
            windowDurationMins: 300,
            usedPercent: 24.5,
            resetsAt: "2026-12-09T06:00:00.000Z",
          },
          {
            id: "opencode-go-monthly",
            kind: "monthly",
            label: "Monthly",
            windowDurationMins: 43200,
            usedPercent: 33.3,
            resetsAt: null,
          },
        ],
      },
    });

    const topLevel = backend.normalizeOpencodeGoUsageResponse({
      rolling: { usedPercent: -5, resetsAt: "2026-12-09T05:00:00.000Z" },
      weekly: { percent: "invalid" },
    }, checkedAt);
    assert.equal(topLevel.usageLimits.windows.length, 1);
    assert.equal(topLevel.usageLimits.windows[0].id, "opencode-go-5h");
    assert.equal(topLevel.usageLimits.windows[0].usedPercent, 0);

    assert.equal(backend.normalizeOpencodeGoUsageResponse({ usage: {} }, checkedAt), null);
    assert.equal(backend.normalizeOpencodeGoUsageResponse(null, checkedAt), null);
  });

  it("reads 200 payload with 120s cache reuse, force bypass, XDG path, in-flight dedup, and zero key leakage", async () => {
    const homeDir = mkSandbox("ok");
    const xdgDir = mkSandbox("xdg");
    const secretKey = "sk-opencode-go-secret-key-999";
    writeAuth(xdgDir, { "opencode-go": { key: secretKey } }, { useXdg: true });

    let nowMs = Date.parse("2026-12-09T02:00:00.000Z");
    const calls = [];
    let releaseFirst;
    let firstStarted;
    const firstGate = new Promise((r) => { releaseFirst = r; });
    const startedGate = new Promise((r) => { firstStarted = r; });

    const reader = backend.createOpencodeGoQuotaReader({
      homeDir,
      xdgDataHome: xdgDir,
      now: () => nowMs,
      fetchUsage: async (url, apiKey, timeoutMs) => {
        calls.push({ url, apiKey, timeoutMs });
        if (calls.length === 1) {
          firstStarted();
          await firstGate;
        }
        return {
          status: 200,
          data: {
            usage: {
              rolling: { percent: calls.length === 1 ? 18 : 32, resetsAt: "2026-12-09T07:00:00Z" },
              weekly: { percent: 44.2, resetsAt: "2026-12-16T00:00:00Z" },
              monthly: { percent: 12.5, resetsAt: "2027-01-01T00:00:00Z" },
            },
          },
        };
      },
    });

    // Concurrent calls share one in-flight request
    const p1 = reader.readOpencodeGoQuota();
    await startedGate;
    const p2 = reader.readOpencodeGoQuota();
    releaseFirst();
    const [r1, r2] = await Promise.all([p1, p2]);

    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "https://opencode.ai/zen/go/v1/usage");
    assert.equal(calls[0].apiKey, secretKey);
    assert.equal(calls[0].timeoutMs, 4_000);
    assert.equal(r1.available, true);
    assert.equal(r1.cached, false);
    assert.deepEqual(r2, r1);
    assert.equal(r1.provider.instanceId, "opencode-go");
    assert.equal(r1.provider.driver, "opencode");
    assert.equal(r1.provider.displayName, "OpenCode Go");
    assert.equal(r1.provider.planName, "Go");
    assert.equal(r1.provider.usageLimits.source, "opencode-go-api");
    assert.deepEqual(
      r1.provider.usageLimits.windows.map((w) => [w.id, w.kind, w.windowDurationMins, w.usedPercent]),
      [
        ["opencode-go-weekly", "weekly", 10080, 44.2],
        ["opencode-go-5h", "5h", 300, 18],
        ["opencode-go-monthly", "monthly", 43200, 12.5],
      ]
    );
    assert.ok(!JSON.stringify(r1).includes(secretKey), "API key must never appear in returned object");

    // Within 120s TTL -> cached reuse
    nowMs += 119_000;
    const rCached = await reader.readOpencodeGoQuota();
    assert.equal(calls.length, 1);
    assert.equal(rCached.available, true);
    assert.equal(rCached.cached, true);
    assert.equal(rCached.provider.usageLimits.windows[1].usedPercent, 18);

    // force: true bypasses cache
    const rForced = await reader.readOpencodeGoQuota({ force: true });
    assert.equal(calls.length, 2);
    assert.equal(rForced.available, true);
    assert.equal(rForced.cached, false);
    assert.equal(rForced.provider.usageLimits.windows[1].usedPercent, 32);
  });

  it("handles 403 EntitlementError silently with 300s backoff and zero workspace/org leakage", async () => {
    const homeDir = mkSandbox("403");
    writeAuth(homeDir, { "opencode-go": { key: "sk-go-expired-123" } });

    let nowMs = Date.parse("2026-12-09T03:00:00.000Z");
    let calls = 0;
    let mode = "ok";
    const reader = backend.createOpencodeGoQuotaReader({
      homeDir,
      now: () => nowMs,
      fetchUsage: async () => {
        calls += 1;
        if (mode === "ok") {
          return {
            status: 200,
            data: { usage: { weekly: { percent: 10, resetsAt: "2026-12-16T00:00:00Z" } } },
          };
        }
        if (mode === "resp403") {
          return {
            status: 403,
            data: {
              error: "EntitlementError",
              message: "Go plan inactive",
              workspaceId: "ws_private_leak_check",
              orgId: "org_private_leak_check",
            },
          };
        }
        const err = new Error("EntitlementError workspace=ws_private_leak_check org=org_private_leak_check");
        err.statusCode = 403;
        throw err;
      },
    });

    // Seed a valid response first, then expire via 403 to confirm stale provider is cleared
    const first = await reader.readOpencodeGoQuota();
    assert.equal(first.available, true);
    assert.equal(calls, 1);

    mode = "resp403";
    const expired = await reader.readOpencodeGoQuota({ force: true });
    assert.equal(calls, 2);
    assert.equal(expired.ok, true);
    assert.equal(expired.available, false);
    assert.equal(expired.provider, null);
    const dumped = JSON.stringify(expired);
    assert.ok(!dumped.includes("ws_private_leak_check"), "must not leak workspaceId");
    assert.ok(!dumped.includes("org_private_leak_check"), "must not leak orgId");
    assert.ok(!dumped.includes("sk-go-expired-123"), "must not leak API key");

    // Within 300s backoff -> zero extra requests
    nowMs += 299_000;
    const backedOff = await reader.readOpencodeGoQuota();
    assert.equal(calls, 2);
    assert.equal(backedOff.available, false);
    assert.equal(backedOff.cached, true);
    assert.equal(backedOff.provider, null);

    // After 300s backoff expires -> retries; thrown 403 error also stays silent and leak-free
    nowMs += 2_000;
    mode = "throw403";
    const thrownRes = await reader.readOpencodeGoQuota();
    assert.equal(calls, 3);
    assert.equal(thrownRes.available, false);
    assert.equal(thrownRes.provider, null);
    assert.ok(!JSON.stringify(thrownRes).includes("ws_private_leak_check"));
    assert.ok(!JSON.stringify(thrownRes).includes("org_private_leak_check"));

    nowMs += 150_000;
    const stillBackedOff = await reader.readOpencodeGoQuota();
    assert.equal(calls, 3);
    assert.equal(stillBackedOff.available, false);
    assert.equal(stillBackedOff.cached, true);
  });

  it("safely returns available:false with zero requests for missing auth, non-go key, symlink, oversized file, and disabled T3 settings", async () => {
    let calls = 0;
    const failIfCalled = async () => {
      calls += 1;
      throw new Error("fetchUsage must not be called");
    };

    // 1. Missing auth.json
    const missingHome = mkSandbox("missing");
    const rMissing = await backend.createOpencodeGoQuotaReader({
      homeDir: missingHome,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rMissing.available, false);
    assert.equal(calls, 0);

    // 2. auth.json has only `opencode`, no `opencode-go`
    const onlyOpencodeHome = mkSandbox("only-opencode");
    writeAuth(onlyOpencodeHome, { opencode: { key: "sk-opencode-only" } });
    const rOnly = await backend.createOpencodeGoQuotaReader({
      homeDir: onlyOpencodeHome,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rOnly.available, false);
    assert.equal(calls, 0);

    // 3. Symlink auth.json must be rejected
    const symlinkHome = mkSandbox("symlink");
    const realTarget = path.join(symlinkHome, "real-auth.json");
    fs.writeFileSync(realTarget, JSON.stringify({ "opencode-go": { key: "sk-symlink-key" } }), "utf8");
    const linkPath = path.join(symlinkHome, ".local", "share", "opencode", "auth.json");
    fs.mkdirSync(path.dirname(linkPath), { recursive: true });
    fs.symlinkSync(realTarget, linkPath);
    const rSymlink = await backend.createOpencodeGoQuotaReader({
      homeDir: symlinkHome,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rSymlink.available, false);
    assert.equal(calls, 0);

    // 4. Oversized (> 256KB) auth.json must be rejected
    const oversizedHome = mkSandbox("oversized");
    writeAuth(oversizedHome, JSON.stringify({
      "opencode-go": { key: "sk-huge-key" },
      pad: "x".repeat(260 * 1024),
    }));
    const rOversized = await backend.createOpencodeGoQuotaReader({
      homeDir: oversizedHome,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rOversized.available, false);
    assert.equal(calls, 0);

    // 5. settings.json explicitly disables providers.opencode
    const disabledProvidersHome = mkSandbox("disabled-providers");
    writeAuth(disabledProvidersHome, { "opencode-go": { key: "sk-disabled-1" } });
    writeT3Settings(disabledProvidersHome, { providers: { opencode: { enabled: false } } });
    const rDisabled1 = await backend.createOpencodeGoQuotaReader({
      homeDir: disabledProvidersHome,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rDisabled1.available, false);
    assert.equal(calls, 0);

    // 6. settings.json explicitly disables providerInstances.opencode
    const disabledInstancesHome = mkSandbox("disabled-instances");
    writeAuth(disabledInstancesHome, { "opencode-go": { key: "sk-disabled-2" } });
    writeT3Settings(disabledInstancesHome, { providerInstances: { opencode: { enabled: false } } });
    const rDisabled2 = await backend.createOpencodeGoQuotaReader({
      homeDir: disabledInstancesHome,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rDisabled2.available, false);
    assert.equal(calls, 0);
  });

  it("handles mid-stream aborted/error/close and hard deadline without hanging inFlight, and force does not bypass 403 backoff", async () => {
    const { EventEmitter } = require("node:events");
    // 1. Mid-stream partial JSON + aborted/close settles immediately (never hangs)
    const mockReqFactory = (mode) => (_opts, onRes) => {
      const req = new EventEmitter();
      req.destroyed = false;
      req.destroy = () => { req.destroyed = true; };
      req.end = () => {
        if (mode === "stall") return; // never responds -> hard deadline must fire
        const res = new EventEmitter();
        res.statusCode = 200;
        res.complete = false;
        res.setEncoding = () => {};
        res.resume = () => {};
        onRes(res);
        res.emit("data", '{"usage":{"weekly":');
        if (mode === "aborted") {
          res.emit("aborted");
          res.emit("close");
        } else if (mode === "close-incomplete") {
          res.emit("close");
        }
      };
      return req;
    };

    await assert.rejects(
      backend.defaultFetchOpencodeGoUsage("https://opencode.ai/zen/go/v1/usage", "sk-test", 200, { httpsRequest: mockReqFactory("aborted") }),
      /aborted/
    );
    await assert.rejects(
      backend.defaultFetchOpencodeGoUsage("https://opencode.ai/zen/go/v1/usage", "sk-test", 200, { httpsRequest: mockReqFactory("close-incomplete") }),
      /aborted/
    );
    await assert.rejects(
      backend.defaultFetchOpencodeGoUsage("https://opencode.ai/zen/go/v1/usage", "sk-test", 40, { httpsRequest: mockReqFactory("stall") }),
      /timeout/
    );

    // 2. force: true must NOT bypass 403 error backoff
    const home = mkSandbox("force-backoff");
    writeAuth(home, { "opencode-go": { key: "sk-backoff-key" } });
    let clock = 1_796_750_000_000;
    let calls = 0;
    const reader = backend.createOpencodeGoQuotaReader({
      homeDir: home,
      now: () => clock,
      cacheTtlMs: 120_000,
      errorBackoffMs: 300_000,
      fetchUsage: async () => {
        calls++;
        const err = new Error("http_403");
        err.statusCode = 403;
        throw err;
      },
    });
    const r1 = await reader.readOpencodeGoQuota();
    assert.equal(r1.available, false);
    assert.equal(calls, 1);

    clock += 10_000;
    const rForced = await reader.readOpencodeGoQuota({ force: true });
    assert.equal(rForced.available, false);
    assert.equal(rForced.cached, true);
    assert.equal(calls, 1, "force: true must respect 300s 403 error backoff");

    // 3. quota:external uses observedEnvId fallback when environmentId is omitted
    const backendSrc = fs.readFileSync(path.join(__dirname, "../src/backend.cjs"), "utf8");
    assert.match(backendSrc, /const opencodeEnv = targetEnv \|\| observed;[\s\S]*isOpencodeRemote[\s\S]*skipOpencodeGo/);
  });

  it("P1-1: rejects parent-directory symlink escape and FIFO without blocking, and destroys res & req on HTTP 500/403", async () => {
    const { EventEmitter } = require("node:events");
    const { spawnSync } = require("node:child_process");
    let calls = 0;
    const failIfCalled = async () => {
      calls += 1;
      throw new Error("fetchUsage must not be called");
    };

    // 1. Parent directory symlink escape (`~/.local/share/opencode` -> outside dir) must be rejected
    const escapeHome = mkSandbox("parent-symlink-escape");
    const outsideDir = mkSandbox("outside-opencode-dir");
    fs.writeFileSync(
      path.join(outsideDir, "auth.json"),
      JSON.stringify({ "opencode-go": { key: "sk-escaped-parent-key" } }),
      "utf8"
    );
    const shareDir = path.join(escapeHome, ".local", "share");
    fs.mkdirSync(shareDir, { recursive: true });
    fs.symlinkSync(outsideDir, path.join(shareDir, "opencode"));

    const rEscaped = await backend.createOpencodeGoQuotaReader({
      homeDir: escapeHome,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rEscaped.available, false);
    assert.equal(rEscaped.reason, "no_credentials");
    assert.equal(calls, 0);

    // 2. XDG parent directory symlink escape (`xdgDataHome/opencode` -> outside dir) must also be rejected
    const xdgEscapeBase = mkSandbox("xdg-escape");
    fs.symlinkSync(outsideDir, path.join(xdgEscapeBase, "opencode"));
    const rXdgEscaped = await backend.createOpencodeGoQuotaReader({
      homeDir: escapeHome,
      xdgDataHome: xdgEscapeBase,
      fetchUsage: failIfCalled,
    }).readOpencodeGoQuota();
    assert.equal(rXdgEscaped.available, false);
    assert.equal(calls, 0);

    // 3. FIFO at auth.json must not block (O_NONBLOCK + fstatSync isFile check)
    const fifoHome = mkSandbox("fifo-auth");
    const fifoDir = path.join(fifoHome, ".local", "share", "opencode");
    fs.mkdirSync(fifoDir, { recursive: true });
    const fifoPath = path.join(fifoDir, "auth.json");
    const mkfifoRes = spawnSync("mkfifo", [fifoPath], { encoding: "utf8" });
    if (mkfifoRes.status === 0) {
      const rFifo = await backend.createOpencodeGoQuotaReader({
        homeDir: fifoHome,
        fetchUsage: failIfCalled,
      }).readOpencodeGoQuota();
      assert.equal(rFifo.available, false);
      assert.equal(rFifo.reason, "no_credentials");
      assert.equal(calls, 0);
    }

    // 4. HTTP 500 and 403 non-2xx responses immediately invoke res.resume(), res.destroy(), and req.destroy()
    for (const statusCode of [500, 403]) {
      let resResumed = false;
      let resDestroyed = false;
      let reqDestroyed = false;
      const mockHttpsRequest = (_opts, onRes) => {
        const req = new EventEmitter();
        req.destroy = () => { reqDestroyed = true; };
        req.end = () => {
          const res = new EventEmitter();
          res.statusCode = statusCode;
          res.resume = () => { resResumed = true; };
          res.destroy = () => { resDestroyed = true; };
          onRes(res);
        };
        return req;
      };
      await assert.rejects(
        backend.defaultFetchOpencodeGoUsage("https://opencode.ai/zen/go/v1/usage", "sk-test", 200, { httpsRequest: mockHttpsRequest }),
        new RegExp(`http_${statusCode}`)
      );
      assert.equal(resResumed, true, `HTTP ${statusCode} must call res.resume()`);
      assert.equal(resDestroyed, true, `HTTP ${statusCode} must call res.destroy()`);
      assert.equal(reqDestroyed, true, `HTTP ${statusCode} must call req.destroy()`);
    }
  });

  it("P1-2: invalidates in-flight response and cache when opencode is disabled or credentials rotate", async () => {
    const homeDir = mkSandbox("p1-2-inflight-disable");
    writeAuth(homeDir, { "opencode-go": { key: "sk-go-key-v1" } });
    writeT3Settings(homeDir, { providers: { opencode: { enabled: true } } });

    let nowMs = Date.parse("2026-12-09T04:00:00.000Z");
    const fetchKeys = [];
    let releaseFirst;
    let firstStarted;
    const firstGate = new Promise((r) => { releaseFirst = r; });
    const startedGate = new Promise((r) => { firstStarted = r; });

    const reader = backend.createOpencodeGoQuotaReader({
      homeDir,
      now: () => nowMs,
      fetchUsage: async (_url, apiKey) => {
        fetchKeys.push(apiKey);
        if (fetchKeys.length === 1) {
          firstStarted();
          await firstGate;
        }
        return {
          status: 200,
          data: {
            usage: {
              rolling: { percent: fetchKeys.length * 10, resetsAt: "2026-12-09T09:00:00Z" },
              weekly: { percent: 25, resetsAt: "2026-12-16T00:00:00Z" },
            },
          },
        };
      },
    });

    // 1. Start in-flight request, then disable opencode in settings.json before 200 arrives
    const p1 = reader.readOpencodeGoQuota();
    await startedGate;
    writeT3Settings(homeDir, { providers: { opencode: { enabled: false } } });
    releaseFirst();

    const r1 = await p1;
    assert.equal(r1.ok, true);
    assert.equal(r1.available, false, "disabled mid-flight response must be discarded");
    assert.equal(r1.provider, null);
    assert.equal(fetchKeys.length, 1);

    // 2. Subsequent call while still disabled must return available:false (never hit old cache)
    const r2 = await reader.readOpencodeGoQuota();
    assert.equal(r2.available, false);
    assert.equal(r2.reason, "disabled");
    assert.equal(r2.provider, null);
    assert.equal(fetchKeys.length, 1);

    // 3. Re-enable -> cache must NOT contain discarded response; must fetch fresh
    writeT3Settings(homeDir, { providers: { opencode: { enabled: true } } });
    const r3 = await reader.readOpencodeGoQuota();
    assert.equal(r3.available, true);
    assert.equal(r3.cached, false);
    assert.equal(fetchKeys.length, 2);
    assert.equal(r3.provider.usageLimits.windows.find((w) => w.kind === "5h").usedPercent, 20);

    // 4. Disable AFTER valid cache populated -> immediately clears cache instead of serving cached data
    writeT3Settings(homeDir, { providers: { opencode: { enabled: false } } });
    const r4 = await reader.readOpencodeGoQuota();
    assert.equal(r4.available, false);
    assert.equal(r4.reason, "disabled");
    assert.equal(r4.provider, null);

    // 5. Re-enable and rotate credentials -> key change invalidates old cache immediately
    writeT3Settings(homeDir, { providers: { opencode: { enabled: true } } });
    const r5 = await reader.readOpencodeGoQuota();
    assert.equal(r5.available, true);
    assert.equal(fetchKeys.length, 3);
    assert.equal(fetchKeys[2], "sk-go-key-v1");

    writeAuth(homeDir, { "opencode-go": { key: "sk-go-key-v2" } });
    const r6 = await reader.readOpencodeGoQuota();
    assert.equal(r6.available, true);
    assert.equal(r6.cached, false, "rotated API key must bypass stale cache");
    assert.equal(fetchKeys.length, 4);
    assert.equal(fetchKeys[3], "sk-go-key-v2");
  });
});

describe("P1-5 & P1-6 release audit regressions", () => {
  it("P1-5: switching ACP instances never inherits another instance's or unattributed bare acpRegistry turn's prevTurnRate / prevDecodeTps", () => {
    const T0 = Date.parse("2026-12-09T05:00:00.000Z");

    const buildDb = (setupFn) => {
      if (fs.existsSync(dbPath)) fs.rmSync(dbPath, { force: true });
      const db = new DatabaseSync(dbPath);
      createBaseSchema(db, { includeSubagentRuntimeCols: true, includeMessagesTable: true });
      db.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-acp", "ACP Proj", tmpRoot);
      setupFn(db);
      db.close();
    };

    // Case 1a: acpRegistry_a Turn 1 completed (95% cache, 40 tok/s, providerInstanceId set, NO providerThreadId) -> switched idle to acpRegistry_b
    buildDb((db) => {
      db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
        "thread:acp-switch-idle",
        "proj-acp",
        "ACP Switch Idle",
        "acpRegistry_b",
        iso(T0 + 10_000),
        JSON.stringify({ modelSelection: { provider: "acpRegistry_b", instanceId: "acpRegistry_b", model: "model-b" } })
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
        "thread:acp-switch-idle",
        "acpRegistry_a",
        "acpRegistry",
        "model-a",
        "completed",
        iso(T0 + 5_000)
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
        "turn-acp-a-1",
        "thread:acp-switch-idle",
        1,
        "completed",
        iso(T0),
        iso(T0 + 5_000),
        JSON.stringify({
          id: "turn-acp-a-1",
          driver: "acpRegistry",
          providerInstanceId: "acpRegistry_a",
          startedAt: iso(T0),
          completedAt: iso(T0 + 5_000),
          turnTokenUsage: { inputTokens: 1000, cachedInputTokens: 950, outputTokens: 200 },
        })
      );
    });
    const idleSwitch = backend.getThreadStats("thread:acp-switch-idle");
    assert.equal(idleSwitch.ok, true);
    assert.equal(idleSwitch.provider, "acpRegistry_b");
    assert.equal(idleSwitch.cache.prevTurnRate, null, "must not inherit acpRegistry_a 95% cache after switch");
    assert.equal(idleSwitch.speed.prevDecodeTps, null, "must not inherit acpRegistry_a 40 tok/s after switch");

    // Case 1b: acpRegistry_a Turn 1 completed (no providerThreadId) + Turn 2 running on acpRegistry_b
    buildDb((db) => {
      db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
        "thread:acp-switch-run",
        "proj-acp",
        "ACP Switch Running",
        "acpRegistry_b",
        iso(T0 + 10_000),
        JSON.stringify({ modelSelection: { provider: "acpRegistry_b", instanceId: "acpRegistry_b", model: "model-b" } })
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
        "thread:acp-switch-run",
        "acpRegistry_b",
        "acpRegistry",
        "model-b",
        "running",
        iso(T0 + 10_000)
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
        "turn-acp-a-1",
        "thread:acp-switch-run",
        1,
        "completed",
        iso(T0),
        iso(T0 + 5_000),
        JSON.stringify({
          id: "turn-acp-a-1",
          driver: "acpRegistry",
          providerInstanceId: "acpRegistry_a",
          startedAt: iso(T0),
          completedAt: iso(T0 + 5_000),
          turnTokenUsage: { inputTokens: 1000, cachedInputTokens: 950, outputTokens: 200 },
        })
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
        "turn-acp-b-2",
        "thread:acp-switch-run",
        2,
        "running",
        iso(T0 + 10_000),
        null,
        JSON.stringify({
          id: "turn-acp-b-2",
          driver: "acpRegistry",
          providerInstanceId: "acpRegistry_b",
          startedAt: iso(T0 + 10_000),
        })
      );
    });
    const runSwitch = backend.getThreadStats("thread:acp-switch-run");
    assert.equal(runSwitch.ok, true);
    assert.equal(runSwitch.provider, "acpRegistry_b");
    assert.equal(runSwitch.cache.prevTurnRate, null, "running acpRegistry_b must not inherit acpRegistry_a cache");
    assert.equal(runSwitch.speed.prevDecodeTps, null, "running acpRegistry_b must not inherit acpRegistry_a speed");

    // Case 2a & 2b: Bare `acpRegistry` turn (missing BOTH providerInstanceId and providerThreadId) must NOT pollute acpRegistry_b
    buildDb((db) => {
      db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
        "thread:acp-bare-idle",
        "proj-acp",
        "ACP Bare Idle",
        "acpRegistry_b",
        iso(T0 + 10_000),
        JSON.stringify({ modelSelection: { provider: "acpRegistry_b", instanceId: "acpRegistry_b", model: "model-b" } })
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
        "thread:acp-bare-idle",
        "acpRegistry_b",
        "acpRegistry",
        "model-b",
        "completed",
        iso(T0 + 10_000)
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
        "turn-acp-bare-1",
        "thread:acp-bare-idle",
        1,
        "completed",
        iso(T0),
        iso(T0 + 5_000),
        JSON.stringify({
          id: "turn-acp-bare-1",
          driver: "acpRegistry",
          startedAt: iso(T0),
          completedAt: iso(T0 + 5_000),
          turnTokenUsage: { inputTokens: 1000, cachedInputTokens: 950, outputTokens: 200 },
        })
      );
    });
    const bareIdle = backend.getThreadStats("thread:acp-bare-idle");
    assert.equal(bareIdle.ok, true);
    assert.equal(bareIdle.provider, "acpRegistry_b");
    assert.equal(bareIdle.cache.prevTurnRate, null, "bare acpRegistry turn must not contaminate acpRegistry_b when idle");
    assert.equal(bareIdle.speed.prevDecodeTps, null, "bare acpRegistry turn must not contaminate acpRegistry_b speed when idle");

    buildDb((db) => {
      db.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
        "thread:acp-bare-run",
        "proj-acp",
        "ACP Bare Running",
        "acpRegistry_b",
        iso(T0 + 10_000),
        JSON.stringify({ modelSelection: { provider: "acpRegistry_b", instanceId: "acpRegistry_b", model: "model-b" } })
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
        "thread:acp-bare-run",
        "acpRegistry_b",
        "acpRegistry",
        "model-b",
        "running",
        iso(T0 + 10_000)
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
        "turn-acp-bare-1",
        "thread:acp-bare-run",
        1,
        "completed",
        iso(T0),
        iso(T0 + 5_000),
        JSON.stringify({
          id: "turn-acp-bare-1",
          driver: "acpRegistry",
          startedAt: iso(T0),
          completedAt: iso(T0 + 5_000),
          turnTokenUsage: { inputTokens: 1000, cachedInputTokens: 950, outputTokens: 200 },
        })
      );
      db.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
        "turn-acp-b-2",
        "thread:acp-bare-run",
        2,
        "running",
        iso(T0 + 10_000),
        null,
        JSON.stringify({
          id: "turn-acp-b-2",
          driver: "acpRegistry",
          providerInstanceId: "acpRegistry_b",
          startedAt: iso(T0 + 10_000),
        })
      );
    });
    const bareRun = backend.getThreadStats("thread:acp-bare-run");
    assert.equal(bareRun.ok, true);
    assert.equal(bareRun.provider, "acpRegistry_b");
    assert.equal(bareRun.cache.prevTurnRate, null, "bare acpRegistry turn must not contaminate running acpRegistry_b cache");
    assert.equal(bareRun.speed.prevDecodeTps, null, "bare acpRegistry turn must not contaminate running acpRegistry_b speed");

    // Case 3: Remote projection also refuses bare acpRegistry & acpRegistry_a bleed into acpRegistry_b
    const remoteBleed = backend.priceRemoteProjection({
      threadId: "remote-acp",
      provider: "acpRegistry_b",
      model: "model-b",
      isRunning: true,
      turns: [
        {
          id: "rt-1",
          driver: "acpRegistry",
          providerInstanceId: "acpRegistry_a",
          status: "completed",
          startedMs: T0,
          completedMs: T0 + 5_000,
          usage: { inputTokens: 1000, cachedInputTokens: 950, outputTokens: 200 },
        },
        {
          id: "rt-2",
          driver: "acpRegistry",
          status: "completed",
          startedMs: T0 + 6_000,
          completedMs: T0 + 11_000,
          usage: { inputTokens: 1000, cachedInputTokens: 950, outputTokens: 200 },
        },
        {
          id: "rt-3",
          driver: "acpRegistry",
          providerInstanceId: "acpRegistry_b",
          status: "running",
          startedMs: T0 + 15_000,
        },
      ],
    });
    assert.equal(remoteBleed.ok, true);
    assert.equal(remoteBleed.cache.prevTurnRate, null);
    assert.equal(remoteBleed.speed.prevDecodeTps, null);
  });

  it("P1-6: stale running subagent from run_1 never drags out run_2 timer (local computeTaskRuntime, getThreadStats, and remote buildRemoteTaskRuntime)", () => {
    const T1 = Date.parse("2026-12-09T06:00:00.000Z");
    const T2 = T1 + 60_000;

    // 1. Local computeTaskRuntime
    const db = new DatabaseSync(":memory:");
    createBaseSchema(db, { includeSubagentRuntimeCols: true, includeMessagesTable: true });
    const insMsg = db.prepare(
      "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, run_id, role, created_at, payload_json) VALUES (?, ?, ?, ?, ?, ?)"
    );
    const insTurn = db.prepare(
      "INSERT INTO orchestration_v2_projection_provider_turns (provider_turn_id, thread_id, ordinal, status, started_at, completed_at, payload_json) VALUES (?, ?, ?, ?, ?, ?, ?)"
    );
    insMsg.run("m-1", "thread-p16", "run_1", "user", iso(T1), JSON.stringify({ createdBy: "user", runId: "run_1", text: "Old task" }));
    insTurn.run("t-1", "thread-p16", 1, "completed", iso(T1 + 100), iso(T1 + 10_000), JSON.stringify({ startedAt: iso(T1 + 100), completedAt: iso(T1 + 10_000) }));
    insMsg.run("m-2", "thread-p16", "run_2", "user", iso(T2), JSON.stringify({ createdBy: "user", runId: "run_2", text: "New task" }));
    insTurn.run("t-2", "thread-p16", 2, "completed", iso(T2 + 100), iso(T2 + 5_000), JSON.stringify({ startedAt: iso(T2 + 100), completedAt: iso(T2 + 5_000) }));

    const staleOnlySubs = [
      { subagent_id: "sub-old-1", run_id: "run_1", status: "running", started_at: iso(T1 + 500), completed_at: null },
      // Even if timestamp happens to be near T2, mismatched run_id must be excluded
      { subagent_id: "sub-old-2", run_id: "run_1", status: "running", started_at: iso(T2 + 200), completed_at: null },
    ];
    const localDone = backend.computeTaskRuntime(db, "thread-p16", false, staleOnlySubs, T2 + 30_000);
    assert.deepEqual(localDone, {
      isRunning: false,
      mainRunning: false,
      activeSubagentCount: 0,
      startedAtMs: T2,
      completedAtMs: T2 + 5_000,
      elapsedMs: 5_000,
    });

    // When run_2 itself has an active subagent, timer stays running
    const withCurrentSub = [
      ...staleOnlySubs,
      { subagent_id: "sub-cur-1", run_id: "run_2", status: "running", started_at: iso(T2 + 1_000), completed_at: null },
    ];
    const localRunning = backend.computeTaskRuntime(db, "thread-p16", false, withCurrentSub, T2 + 12_000);
    assert.deepEqual(localRunning, {
      isRunning: true,
      mainRunning: false,
      activeSubagentCount: 1,
      startedAtMs: T2,
      completedAtMs: null,
      elapsedMs: 12_000,
    });
    db.close();

    // 2. End-to-end getThreadStats with run_id column in orchestration_v2_projection_subagents
    if (fs.existsSync(dbPath)) fs.rmSync(dbPath, { force: true });
    const fileDb = new DatabaseSync(dbPath);
    createBaseSchema(fileDb, { includeSubagentRuntimeCols: true, includeMessagesTable: true });
    fileDb.exec("ALTER TABLE orchestration_v2_projection_subagents ADD COLUMN run_id TEXT;");
    fileDb.prepare("INSERT INTO projection_projects VALUES (?, ?, ?)").run("proj-p16", "P16 Proj", tmpRoot);
    fileDb.prepare("INSERT INTO orchestration_v2_projection_threads VALUES (?, ?, ?, ?, NULL, NULL, ?, ?)").run(
      "thread:p16-main",
      "proj-p16",
      "Main",
      "codex",
      iso(T2 + 5_000),
      JSON.stringify({ modelSelection: { provider: "codex", model: "gpt-6.2-sol" } })
    );
    fileDb.prepare("INSERT INTO orchestration_v2_projection_provider_sessions VALUES (?, ?, ?, ?, ?, ?)").run(
      "thread:p16-main",
      "codex",
      "codex",
      "gpt-6.2-sol",
      "completed",
      iso(T2 + 5_000)
    );
    fileDb.prepare("INSERT INTO orchestration_v2_projection_messages VALUES (?, ?, ?, ?, ?, ?)").run(
      "m-p16-1", "thread:p16-main", "run_1", "user", iso(T1), JSON.stringify({ createdBy: "user", runId: "run_1", text: "Old" })
    );
    fileDb.prepare("INSERT INTO orchestration_v2_projection_messages VALUES (?, ?, ?, ?, ?, ?)").run(
      "m-p16-2", "thread:p16-main", "run_2", "user", iso(T2), JSON.stringify({ createdBy: "user", runId: "run_2", text: "New" })
    );
    fileDb.prepare("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?, ?, ?, ?, ?, ?, ?)").run(
      "turn-p16-2", "thread:p16-main", 2, "completed", iso(T2 + 50), iso(T2 + 5_000),
      JSON.stringify({ driver: "codex", startedAt: iso(T2 + 50), completedAt: iso(T2 + 5_000), turnTokenUsage: { inputTokens: 200, outputTokens: 40 } })
    );
    fileDb.prepare(
      "INSERT INTO orchestration_v2_projection_subagents (subagent_id, thread_id, driver, child_thread_id, status, started_at, completed_at, run_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
    ).run("sub-old-run1", "thread:p16-main", "muse", null, "running", iso(T1 + 500), null, "run_1");
    fileDb.close();

    const stats = backend.getThreadStats("thread:p16-main");
    assert.equal(stats.ok, true);
    assert.equal(stats.taskRuntime.isRunning, false);
    assert.equal(stats.taskRuntime.activeSubagentCount, 0);
    assert.equal(stats.taskRuntime.elapsedMs, 5_000);

    // 3. Remote buildRemoteTaskRuntime
    const remoteTurns = [
      { id: "rt-1", startedMs: T1, completedMs: T1 + 10_000, status: "completed" },
      { id: "rt-2", startedMs: T2 + 100, completedMs: T2 + 5_000, status: "completed" },
    ];
    const remoteDone = backend.buildRemoteTaskRuntime({
      isRunning: false,
      taskRunId: "run_2",
      taskStartedAtMs: T2,
      sampledAtMs: T2 + 25_000,
      activeSubagentCount: 1,
      subagents: [
        { subagentId: "r-sub-old", runId: "run_1", status: "running", startedAt: iso(T1 + 1_000), completedAt: null },
      ],
    }, remoteTurns);
    assert.deepEqual(remoteDone, {
      isRunning: false,
      mainRunning: false,
      activeSubagentCount: 0,
      startedAtMs: T2,
      completedAtMs: T2 + 5_000,
      elapsedMs: 5_000,
    });

    const remoteRunning = backend.buildRemoteTaskRuntime({
      isRunning: false,
      taskRunId: "run_2",
      taskStartedAtMs: T2,
      sampledAtMs: T2 + 12_000,
      subagents: [
        { subagentId: "r-sub-old", runId: "run_1", status: "running", startedAt: iso(T1 + 1_000), completedAt: null },
        { subagentId: "r-sub-cur", runId: "run_2", status: "running", startedAt: iso(T2 + 1_000), completedAt: null },
      ],
    }, remoteTurns);
    assert.deepEqual(remoteRunning, {
      isRunning: true,
      mainRunning: false,
      activeSubagentCount: 1,
      startedAtMs: T2,
      completedAtMs: null,
      elapsedMs: 12_000,
    });
  });
});
