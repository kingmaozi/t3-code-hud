INSERT INTO records(
    id,scope_key,legacy_module,kind,title,statement,agent,tags_json,norm_hash,raw_hash,
    created_at,updated_at,version,hit_count,last_recalled_at,history_json,supersedes_id,branch_name,
    protected,current_rev_id,subsystem,record_type,lifecycle_state,evidence_state,vault_tier,payload_json,anchors_json,
    source_origin,defect_state,severity,release_blocker,evidence_ref
) VALUES (
    ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,
    ?19,?20,coalesce(?21,'core'),coalesce(?22,?23),coalesce(?24,'active'),coalesce(?25,'unverified'),
    coalesce(?26,'verified'),coalesce(?27,'{}'),coalesce(?28,'[]'),
    coalesce(?29,'agent'),?30,?31,coalesce(?32,0),?33
)
ON CONFLICT(id) DO UPDATE SET
    legacy_module=excluded.legacy_module,kind=excluded.kind,title=excluded.title,
    statement=excluded.statement,agent=excluded.agent,tags_json=excluded.tags_json,
    norm_hash=excluded.norm_hash,raw_hash=excluded.raw_hash,legacy_content_hash=NULL,
    updated_at=excluded.updated_at,version=excluded.version,hit_count=excluded.hit_count,
    last_recalled_at=excluded.last_recalled_at,history_json=excluded.history_json,
    supersedes_id=excluded.supersedes_id,branch_name=excluded.branch_name,
    protected=excluded.protected,current_rev_id=excluded.current_rev_id,
    subsystem=coalesce(?21,records.subsystem),
    record_type=coalesce(?22,CASE WHEN records.legacy_module<>excluded.legacy_module
        THEN excluded.record_type ELSE records.record_type END),
    lifecycle_state=coalesce(?24,records.lifecycle_state),
    evidence_state=coalesce(?25,CASE WHEN records.statement<>excluded.statement OR records.title<>excluded.title
        THEN 'unverified' ELSE records.evidence_state END),
    vault_tier=coalesce(?26,records.vault_tier),payload_json=coalesce(?27,records.payload_json),
    anchors_json=coalesce(?28,records.anchors_json),
    source_origin=coalesce(?29,records.source_origin),
    defect_state=coalesce(?30,records.defect_state),
    severity=coalesce(?31,records.severity),
    release_blocker=coalesce(?32,records.release_blocker),
    evidence_ref=coalesce(?33,records.evidence_ref)
WHERE records.scope_key=excluded.scope_key AND NOT records.deleted
