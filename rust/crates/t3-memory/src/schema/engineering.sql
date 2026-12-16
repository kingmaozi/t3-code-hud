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

CREATE TRIGGER IF NOT EXISTS retire_legacy AFTER DELETE ON memories
BEGIN
    UPDATE records SET lifecycle_state='retired',current_rev_id=lower(hex(randomblob(16))),
        updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=OLD.id;
END;

-- One projection contract for old clients, initial import and ordinary writes.
CREATE VIEW IF NOT EXISTS legacy_engineering AS
SELECT m.*,
    project_slug || CASE WHEN memory_scope='worktree' THEN '::wt::'||worktree_id ELSE '::shared' END AS sk,
    CASE module WHEN 'pitfalls' THEN 'regression' WHEN 'constraints' THEN 'contract'
        WHEN 'topics' THEN 'decision' WHEN 'architecture' THEN 'decision'
        ELSE CASE kind WHEN 'pitfall' THEN 'regression' WHEN 'constraint' THEN 'contract' ELSE 'decision' END END AS primitive,
    EXISTS(SELECT 1 FROM json_each(CASE WHEN json_valid(tags_json) THEN tags_json ELSE '[]' END)
        WHERE lower(trim(value,char(9,10,11,12,13,32))) IN ('pinned','core')) AS pinned
FROM memories m WHERE lower(trim(project_slug)) NOT IN ('','global','_global')
    -- Absolute POSIX, Windows drive/UNC, and canonical Win32 verbatim paths.
    AND (substr(project_root,1,1)='/'
        OR project_root GLOB '[A-Za-z]:[/\]*'
        OR project_root GLOB '\\[^?./\]*\[^/\]*'
        OR project_root GLOB '\\[?]\[A-Za-z]:\*'
        OR project_root GLOB '\\[?]\UNC\[^/\]*\[^/\]*')
    AND coalesce(memory_scope,'') IN ('','shared','worktree')
    AND (memory_scope IS NOT 'worktree' OR length(worktree_id)>0);
