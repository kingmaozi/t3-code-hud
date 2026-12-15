INSERT INTO scopes(scope_key,project_slug,canonical_root,worktree_id,updated_at)
SELECT sk,project_slug,project_root,CASE WHEN memory_scope='worktree' THEN worktree_id ELSE '' END,updated_at
FROM legacy_engineering WHERE /*selection*/ 1
ON CONFLICT(scope_key) DO NOTHING;

INSERT INTO records(id,scope_key,record_type,protected,legacy_module,title,statement,raw_hash,norm_hash,
                    current_rev_id,version,created_at,updated_at)
SELECT id,sk,primitive,pinned,module,title,content,content_hash,content_hash,
       lower(hex(randomblob(16))),coalesce(version,1),created_at,updated_at
FROM legacy_engineering WHERE /*selection*/ 1
ON CONFLICT(id) DO UPDATE SET
    scope_key=excluded.scope_key,protected=excluded.protected,
    record_type=CASE WHEN records.legacy_module<>excluded.legacy_module THEN excluded.record_type ELSE records.record_type END,
    legacy_module=excluded.legacy_module,title=excluded.title,statement=excluded.statement,
    raw_hash=excluded.raw_hash,norm_hash=excluded.norm_hash,version=excluded.version,
    current_rev_id=excluded.current_rev_id,updated_at=excluded.updated_at,
    evidence_state=CASE WHEN records.statement<>excluded.statement OR records.title<>excluded.title
        THEN 'unverified' ELSE records.evidence_state END;
