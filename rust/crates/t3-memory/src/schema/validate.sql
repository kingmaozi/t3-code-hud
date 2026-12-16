WITH before_counts AS (
    SELECT sk,state,count(*) FROM expected GROUP BY sk,state
), after_counts AS (
    SELECT scope_key,lifecycle_state,count(*) FROM records WHERE NOT deleted GROUP BY scope_key,lifecycle_state
)
SELECT CASE
WHEN (SELECT count(*) FROM memories)<>(SELECT count(*) FROM expected)+(SELECT count(*) FROM legacy_unmigrated)
  OR (SELECT value FROM meta WHERE key='legacy_unmigrated_count') IS NOT CAST((SELECT count(*) FROM legacy_unmigrated) AS TEXT)
THEN 'legacy audit counts'
WHEN EXISTS(SELECT * FROM before_counts EXCEPT SELECT * FROM after_counts)
  OR EXISTS(SELECT * FROM after_counts EXCEPT SELECT * FROM before_counts)
THEN 'scope or lifecycle counts'
WHEN EXISTS(
    SELECT 1 FROM expected e JOIN legacy_engineering m USING(id)
    LEFT JOIN records r ON r.id=e.id LEFT JOIN scopes s ON s.scope_key=r.scope_key
    WHERE r.id IS NULL OR r.deleted OR r.scope_key IS NOT e.sk OR r.lifecycle_state IS NOT e.state
       OR s.project_slug IS NOT m.project_slug OR s.canonical_root IS NOT e.canonical_root
       OR s.worktree_id IS NOT e.worktree_id OR r.protected IS NOT m.pinned
       OR r.raw_hash IS NOT e.raw_hash OR r.norm_hash IS NOT e.norm_hash
       OR coalesce(r.legacy_content_hash,r.norm_hash) IS NOT m.content_hash
       OR r.title IS NOT m.title OR r.statement IS NOT m.content OR r.legacy_module IS NOT m.module
       OR r.tags_json IS NOT m.tags_json OR r.kind IS NOT m.kind OR r.agent IS NOT m.agent
       OR r.hit_count IS NOT m.hit_count OR r.last_recalled_at IS NOT m.last_recalled_at
       OR r.history_json IS NOT m.history_json OR r.supersedes_id IS NOT m.supersedes_id
       OR r.branch_name IS NOT m.branch_name OR r.version IS NOT m.version
       OR r.created_at IS NOT m.created_at OR r.updated_at IS NOT m.updated_at
) THEN 'record mismatch'
WHEN (SELECT count(*) FROM expected_vectors)<>(SELECT count(*) FROM memory_vectors)
  OR EXISTS(SELECT 1 FROM expected_vectors e LEFT JOIN memory_vectors v ON v.id=e.id
        WHERE v.id IS NULL OR e.model_id IS NOT v.model_id OR e.dim IS NOT v.dim
        OR e.vec_f32 IS NOT v.vec_f32 OR e.updated_at IS NOT v.updated_at)
  OR EXISTS(SELECT 1 FROM memory_vectors JOIN expected USING(id) WHERE dim<=0 OR length(vec_f32)<>4*dim)
THEN 'vector mismatch'
WHEN (SELECT count(*) FROM expected)<>(SELECT count(*) FROM memories_fts_map)
  OR (SELECT count(*) FROM expected)<>(SELECT count(*) FROM memories_fts)
  OR EXISTS(SELECT 1 FROM expected e LEFT JOIN memories_fts_map m USING(id)
            LEFT JOIN memories_fts f ON f.rowid=m.fts_rowid WHERE f.id IS NOT e.id)
THEN 'FTS mismatch'
WHEN EXISTS(SELECT 1 FROM pragma_foreign_key_check) THEN 'foreign keys'
END
