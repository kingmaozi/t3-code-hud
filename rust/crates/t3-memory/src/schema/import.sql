-- Capture the pre-merge visibility state. A retired row without a legacy
-- counterpart was physically deleted in v2, unlike a rejected candidate.
CREATE TEMP TABLE expected(
    id TEXT PRIMARY KEY, sk TEXT NOT NULL, state TEXT NOT NULL, is_new INTEGER NOT NULL,
    canonical_root TEXT NOT NULL, worktree_id TEXT NOT NULL, raw_hash TEXT, norm_hash TEXT
) STRICT;
INSERT INTO expected(id,sk,state,is_new,canonical_root,worktree_id)
SELECT m.id,m.sk,coalesce(r.lifecycle_state,'active'),r.id IS NULL,
       roots.canonical,CASE WHEN m.memory_scope='worktree' THEN m.worktree_id ELSE '' END
FROM legacy_engineering m JOIN migration_roots roots ON roots.original=m.project_root
LEFT JOIN records r USING(id);
CREATE TEMP TABLE expected_vectors AS SELECT * FROM memory_vectors;
INSERT INTO legacy_unmigrated SELECT id FROM memories EXCEPT SELECT id FROM expected;
INSERT OR REPLACE INTO meta VALUES('legacy_unmigrated_count',(SELECT count(*) FROM legacy_unmigrated));
UPDATE records SET deleted=1 WHERE lifecycle_state='retired' AND id NOT IN (SELECT id FROM expected);

-- Normalize an existing owner from its own path, never from a conflicting row.
UPDATE scopes SET canonical_root=roots.canonical FROM migration_roots roots
WHERE scopes.canonical_root=roots.original AND roots.original<>roots.canonical
  AND scope_key IN (SELECT sk FROM expected UNION SELECT r.scope_key FROM records r JOIN expected USING(id));
INSERT INTO scopes(scope_key,project_slug,canonical_root,worktree_id,updated_at)
SELECT e.sk,m.project_slug,e.canonical_root,e.worktree_id,m.updated_at
FROM expected e JOIN legacy_engineering m USING(id) WHERE true ON CONFLICT(scope_key) DO NOTHING;

INSERT INTO records(id,scope_key,record_type,protected,legacy_module,title,statement,raw_hash,norm_hash,
                    current_rev_id,version,created_at,updated_at,kind,agent,tags_json,hit_count,
                    last_recalled_at,branch_name,supersedes_id,history_json)
SELECT id,sk,primitive,pinned,module,title,content,content_hash,content_hash,
       lower(hex(randomblob(16))),version,created_at,updated_at,kind,agent,tags_json,hit_count,
       last_recalled_at,branch_name,supersedes_id,history_json
FROM legacy_engineering WHERE true
ON CONFLICT(id) DO UPDATE SET
    scope_key=excluded.scope_key,protected=excluded.protected,legacy_module=excluded.legacy_module,
    title=excluded.title,statement=excluded.statement,
    current_rev_id=CASE WHEN records.title<>excluded.title OR records.statement<>excluded.statement
        OR records.version<>excluded.version THEN excluded.current_rev_id ELSE records.current_rev_id END,
    evidence_state=CASE WHEN records.title<>excluded.title OR records.statement<>excluded.statement
        THEN 'unverified' ELSE records.evidence_state END,
    kind=excluded.kind,agent=excluded.agent,tags_json=excluded.tags_json,hit_count=excluded.hit_count,
    last_recalled_at=excluded.last_recalled_at,branch_name=excluded.branch_name,
    supersedes_id=excluded.supersedes_id,history_json=excluded.history_json,
    version=excluded.version,created_at=excluded.created_at,updated_at=excluded.updated_at
WHERE records.scope_key=excluded.scope_key OR EXISTS(
    SELECT 1 FROM scopes old JOIN scopes target ON old.project_slug=target.project_slug
    WHERE old.scope_key=records.scope_key AND target.scope_key=excluded.scope_key
      AND old.canonical_root=target.canonical_root
);

INSERT INTO edges(src_id,dst_id,rel_type,valid_from)
SELECT a.id,b.id,'supersedes',a.updated_at FROM records a
JOIN records b ON b.id=a.supersedes_id AND b.scope_key=a.scope_key
WHERE a.id<>b.id AND NOT a.deleted AND NOT b.deleted
ON CONFLICT(src_id,dst_id,rel_type) DO NOTHING;
