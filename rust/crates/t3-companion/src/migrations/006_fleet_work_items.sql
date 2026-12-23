CREATE TABLE IF NOT EXISTS companion_fleet_threads (
    scope_key TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    watched INTEGER NOT NULL DEFAULT 0,
    autopilot_mode TEXT NOT NULL DEFAULT 'off' CHECK (autopilot_mode IN ('off', 'bounded', 'red_hunter', 'blue_solver')),
    model_tier TEXT NOT NULL DEFAULT 'unknown' CHECK (model_tier IN ('unknown', 'unlimited', 'limited')),
    fleet_state TEXT NOT NULL DEFAULT 'quiet' CHECK (fleet_state IN ('quiet', 'cruising', 'needs_you', 'held_quota', 'paused_circuit', 'done')),
    hold_reason TEXT,
    last_seq INTEGER NOT NULL DEFAULT 0,
    last_diff_hash TEXT NOT NULL DEFAULT '',
    last_test_sig TEXT NOT NULL DEFAULT '',
    idle_stall_count INTEGER NOT NULL DEFAULT 0,
    grill_commit_delta INTEGER NOT NULL DEFAULT 0,
    boost_rework_count INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS companion_needs_you (
    card_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    priority INTEGER NOT NULL CHECK (priority >= 0 AND priority <= 2),
    card_kind TEXT NOT NULL CHECK (card_kind IN ('circuit_break', 'defer_redline', 'grill_mini', 'boost_proposal', 'pr_ready')),
    dedupe_key TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'resolved', 'deferred_digest', 'dismissed')),
    line1_state TEXT NOT NULL,
    line2_blocker TEXT NOT NULL,
    line3_options_json TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    resolution_json TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS companion_work_items (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('bug_issue', 'boundary_gap', 'perf_proposal')),
    dedupe_key TEXT NOT NULL UNIQUE,
    priority INTEGER NOT NULL DEFAULT 50,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'leased', 'verifying', 'deferred_human', 'pr_ready', 'closed', 'rejected')),
    source_thread_id TEXT NOT NULL,
    assignee_thread_id TEXT,
    lease_owner TEXT,
    lease_expires_at_ms INTEGER,
    hop_depth INTEGER NOT NULL DEFAULT 0 CHECK (hop_depth >= 0 AND hop_depth <= 3),
    payload_json TEXT NOT NULL,
    result_json TEXT,
    fail_count INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS companion_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms INTEGER NOT NULL,
    project_id TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    initiator_kind TEXT NOT NULL CHECK (initiator_kind IN ('person', 'fleet_scheduler', 'work_bus', 'grill_periodic', 'boost_periodic')),
    actor_kind TEXT NOT NULL CHECK (actor_kind IN ('companion_ember', 'human_card_action')),
    watched INTEGER NOT NULL,
    action_kind TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('allowed', 'deferred', 'blocked_redline', 'skipped_zero_delta', 'circuit_tripped')),
    detail_json TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS companion_fleet_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_companion_needs_you_proj_status_prio
    ON companion_needs_you(project_id, status, priority, updated_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_companion_fleet_threads_proj_updated
    ON companion_fleet_threads(project_id, updated_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_companion_work_items_proj_status_prio
    ON companion_work_items(project_id, status, priority);

CREATE INDEX IF NOT EXISTS idx_companion_audit_log_proj_ts
    ON companion_audit_log(project_id, ts_ms DESC);
