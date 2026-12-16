CREATE TEMP VIEW legacy_engineering AS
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
