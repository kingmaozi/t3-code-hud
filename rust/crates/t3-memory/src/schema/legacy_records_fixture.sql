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
    updated_at       TEXT NOT NULL
) STRICT;
