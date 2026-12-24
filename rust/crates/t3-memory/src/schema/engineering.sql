CREATE TABLE IF NOT EXISTS scopes (
    scope_key      TEXT PRIMARY KEY,
    project_slug   TEXT NOT NULL,
    canonical_root TEXT NOT NULL,
    worktree_id    TEXT NOT NULL DEFAULT '',
    record_gen     INTEGER NOT NULL DEFAULT 0,
    vector_gen     INTEGER NOT NULL DEFAULT 0,
    updated_at     TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS records (
    id               TEXT PRIMARY KEY,
    scope_key        TEXT NOT NULL REFERENCES scopes(scope_key),
    subsystem        TEXT NOT NULL DEFAULT 'core',
    record_type      TEXT NOT NULL CHECK (record_type IN ('contract','regression','decision')),
    vault_tier       TEXT NOT NULL DEFAULT 'verified' CHECK (vault_tier IN ('verified','candidate')),
    lifecycle_state  TEXT NOT NULL DEFAULT 'active' CHECK (lifecycle_state IN ('active','superseded','retired')),
    evidence_state   TEXT NOT NULL DEFAULT 'unverified' CHECK (evidence_state IN ('verified','drifted','unverified')),
    protected        INTEGER NOT NULL DEFAULT 0 CHECK (protected IN (0,1)),
    redirect_to      TEXT,
    kind             TEXT NOT NULL DEFAULT 'fact',
    agent            TEXT NOT NULL DEFAULT '',
    tags_json        TEXT NOT NULL DEFAULT '[]',
    hit_count        INTEGER NOT NULL DEFAULT 0,
    last_recalled_at TEXT,
    branch_name      TEXT NOT NULL DEFAULT '',
    supersedes_id    TEXT,
    history_json     TEXT NOT NULL DEFAULT '[]',
    deleted          INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0,1)),
    legacy_content_hash TEXT,
    legacy_module    TEXT NOT NULL DEFAULT 'constraints',
    title            TEXT NOT NULL,
    statement        TEXT NOT NULL,
    payload_json     TEXT NOT NULL DEFAULT '{}',
    anchors_json     TEXT NOT NULL DEFAULT '[]',
    raw_hash         TEXT NOT NULL,
    norm_hash        TEXT NOT NULL,
    current_rev_id   TEXT NOT NULL,
    version          INTEGER NOT NULL DEFAULT 1,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    source_origin    TEXT NOT NULL DEFAULT 'agent' CHECK (source_origin IN ('agent','companion_boss','dream','migrated')),
    defect_state     TEXT CHECK (defect_state IS NULL OR defect_state IN ('open','deferred','fixed','wontfix')),
    severity         TEXT CHECK (severity IS NULL OR severity IN ('critical','high','medium','low')),
    release_blocker  INTEGER NOT NULL DEFAULT 0 CHECK (release_blocker IN (0,1)),
    evidence_ref     TEXT
) STRICT;

CREATE TABLE IF NOT EXISTS revisions (
    rev_id           TEXT PRIMARY KEY,
    record_id        TEXT NOT NULL REFERENCES records(id),
    version          INTEGER NOT NULL,
    title            TEXT NOT NULL,
    statement        TEXT NOT NULL,
    payload_json     TEXT NOT NULL,
    anchors_json     TEXT NOT NULL DEFAULT '[]',
    author           TEXT NOT NULL,
    reason           TEXT NOT NULL DEFAULT 'created',
    created_at       TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS edges (
    src_id           TEXT NOT NULL REFERENCES records(id),
    dst_id           TEXT NOT NULL REFERENCES records(id),
    rel_type         TEXT NOT NULL CHECK (rel_type IN ('depends_on','supersedes','contradicts','references','subsystem_link')),
    valid_from       TEXT NOT NULL,
    valid_until      TEXT,
    PRIMARY KEY (src_id, dst_id, rel_type)
) STRICT;

CREATE TABLE IF NOT EXISTS operations (
    op_id            TEXT PRIMARY KEY,
    scope_key        TEXT NOT NULL,
    op_kind          TEXT NOT NULL,
    result_json      TEXT NOT NULL,
    created_at       TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS outbox (
    scope_key        TEXT PRIMARY KEY REFERENCES scopes(scope_key),
    payload_json     TEXT NOT NULL,
    retry_count      INTEGER NOT NULL DEFAULT 0,
    last_error       TEXT,
    updated_at       TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS records_visible ON records(scope_key,vault_tier,lifecycle_state,subsystem);
CREATE INDEX IF NOT EXISTS revisions_record ON revisions(record_id,version);
CREATE INDEX IF NOT EXISTS edges_dst ON edges(dst_id);
CREATE TRIGGER IF NOT EXISTS immutable_revision_update BEFORE UPDATE ON revisions
BEGIN SELECT RAISE(ABORT,'immutable revision'); END;
CREATE TRIGGER IF NOT EXISTS immutable_revision_delete BEFORE DELETE ON revisions
BEGIN SELECT RAISE(ABORT,'immutable revision'); END;


CREATE TABLE IF NOT EXISTS legacy_unmigrated(id TEXT PRIMARY KEY) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS scopes_owner ON scopes(project_slug,worktree_id);
CREATE INDEX IF NOT EXISTS records_updated ON records(scope_key,updated_at DESC,id);
CREATE INDEX IF NOT EXISTS records_module ON records(scope_key,legacy_module,updated_at DESC,id);
CREATE INDEX IF NOT EXISTS records_hash ON records(scope_key,legacy_module,norm_hash);

CREATE TABLE IF NOT EXISTS dream_state (
    scope_key        TEXT PRIMARY KEY,
    last_run_at_ms   INTEGER NOT NULL DEFAULT 0,
    last_source_hash TEXT NOT NULL DEFAULT '',
    last_record_gen  INTEGER NOT NULL DEFAULT 0,
    auto_enabled     INTEGER NOT NULL DEFAULT 1 CHECK (auto_enabled IN (0,1)),
    cooldown_secs    INTEGER NOT NULL DEFAULT 600 CHECK (cooldown_secs >= 0),
    last_merged_count INTEGER NOT NULL DEFAULT 0,
    last_conflicts_queued INTEGER NOT NULL DEFAULT 0,
    last_outcome     TEXT NOT NULL DEFAULT '',
    updated_at       TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS conflict_queue (
    id                 TEXT PRIMARY KEY,
    scope_key          TEXT NOT NULL,
    existing_record_id TEXT NOT NULL REFERENCES records(id),
    proposed_record_id TEXT NOT NULL REFERENCES records(id),
    conflict_reason    TEXT NOT NULL,
    summary            TEXT NOT NULL,
    status             TEXT NOT NULL DEFAULT 'open'
        CHECK (status IN ('open','resolved_keep_old','resolved_accept_new','resolved_merged','dismissed')),
    created_at         TEXT NOT NULL,
    resolved_at        TEXT
) STRICT;
CREATE INDEX IF NOT EXISTS idx_conflict_queue_scope_status ON conflict_queue(scope_key,status);
