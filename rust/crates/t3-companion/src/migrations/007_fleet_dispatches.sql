CREATE TABLE IF NOT EXISTS companion_fleet_dispatches (
    attempt_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    command_id TEXT NOT NULL UNIQUE,
    message_id TEXT NOT NULL UNIQUE,
    auth_generation INTEGER NOT NULL,
    draft_digest TEXT NOT NULL,
    prompt_text TEXT NOT NULL,
    work_item_id TEXT,
    initiator_kind TEXT NOT NULL CHECK (initiator_kind IN ('fleet_scheduler', 'work_bus', 'grill_periodic', 'boost_periodic', 'person')),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'claimed', 'sent', 'outcome_unknown', 'failed', 'cancelled')),
    ws_sequence INTEGER,
    error_text TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_companion_fleet_dispatches_scope
    ON companion_fleet_dispatches(project_id, scope_key, status, updated_at_ms DESC);
