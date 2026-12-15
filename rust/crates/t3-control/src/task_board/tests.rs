use super::lock::acquire_task_board_lock_with_timeout;
use super::*;
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use t3_core::{SafePathGuard, T3Error, T3Result};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> T3Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "t3-control-board-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(fs::canonicalize(&dir)?))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn board_update_cas_plan_conflict_and_clear() -> T3Result<()> {
    let dir = TempDir::new("cas")?;
    let proj = dir.0.join("repo");
    fs::create_dir_all(&proj)?;
    let proj_str = proj.to_string_lossy().into_owned();

    let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
    cfg.clock = Arc::new(|| 1_760_000_000_000);
    let board = TaskBoard::new(cfg);

    // Initial update expecting absent plan (`""`).
    let first = board.board_update(&BoardUpdateRequest {
        thread_id: Some("thread-alpha".to_owned()),
        project_root: Some(proj_str.clone()),
        title: Some("Implement control plane".to_owned()),
        background: Some("Phase 2".to_owned()),
        steps: vec![
            PlanStepInput {
                id: None,
                text: "Write task_board.rs".to_owned(),
                status: "done".to_owned(),
                note: None,
                duration_ms: None,
            },
            PlanStepInput {
                id: None,
                text: "Write tests".to_owned(),
                status: "running".to_owned(),
                note: None,
                duration_ms: None,
            },
        ],
        expected_revision: Some(String::new()),
        expected_updated_at: None,
    })?;

    assert_eq!(first.plan_revision.len(), 64);
    assert_eq!(first.steps[0].status, StepStatus::Completed);
    assert_eq!(first.steps[1].status, StepStatus::InProgress);

    // Conflicting update with stale revision must return PLAN_CONFLICT.
    let conflict = board.board_update(&BoardUpdateRequest {
        thread_id: Some("thread-alpha".to_owned()),
        project_root: Some(proj_str.clone()),
        title: None,
        background: None,
        steps: vec![],
        expected_revision: Some("stale-rev".to_owned()),
        expected_updated_at: None,
    });
    assert!(conflict.is_err());
    if let Err(err) = conflict {
        assert!(is_plan_conflict(&err));
    }

    // Snapshot reflects saved plan and matching planRevision.
    let snap = board.board_get(&BoardQuery {
        thread_id: Some("thread-alpha".to_owned()),
        project_root: Some(proj_str.clone()),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert_eq!(snap.plan_revision, first.plan_revision);
    assert_eq!(snap.progress.label, "1/2");
    assert_eq!(snap.progress.percent, 50);

    // Clear with wrong revision fails with PLAN_CONFLICT.
    let bad_clear = board.board_clear(&BoardClearRequest {
        thread_id: Some("thread-alpha".to_owned()),
        project_root: Some(proj_str.clone()),
        expected_revision: Some("wrong".to_owned()),
        expected_updated_at: None,
    });
    assert!(bad_clear.is_err());

    // Clear with matching revision succeeds.
    let cleared = board.board_clear(&BoardClearRequest {
        thread_id: Some("thread-alpha".to_owned()),
        project_root: Some(proj_str),
        expected_revision: Some(first.plan_revision),
        expected_updated_at: None,
    })?;
    assert_eq!(cleared.deleted, 1);
    Ok(())
}

#[test]
fn artifact_preview_markdown_rejects_symlinks_and_degrades_executables() -> T3Result<()> {
    let dir = TempDir::new("artifact")?;
    let brain = dir
        .0
        .join(".gemini")
        .join("antigravity")
        .join("brain")
        .join("session-1");
    fs::create_dir_all(&brain)?;

    let md_path = brain.join("plan.md");
    fs::write(&md_path, "# Hello Plan\n- [x] Done\n")?;

    let sh_path = brain.join("run.sh");
    fs::write(&sh_path, "#!/bin/sh\necho hi\n")?;

    let outside = dir.0.join("secret.md");
    fs::write(&outside, "secret data")?;

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, brain.join("link.md"))?;

    let svc = ArtifactAccessService::new(&dir.0, Vec::new());
    let proj = dir.0.join("proj").to_string_lossy().into_owned();

    // 1. Valid Markdown preview succeeds.
    let preview = svc.preview_artifact(
        md_path.to_string_lossy().into_owned(),
        proj.clone(),
        "thread-1",
    )?;
    assert!(preview.ok);
    assert_eq!(preview.kind, "markdown");
    assert_eq!(preview.name.as_deref(), Some("plan.md"));
    assert!(
        preview
            .content
            .as_deref()
            .unwrap_or("")
            .contains("Hello Plan")
    );

    // 2. Rejects __NEW__ thread and path traversal.
    assert!(
        svc.preview_artifact(
            md_path.to_string_lossy().into_owned(),
            proj.clone(),
            "__NEW__"
        )
        .is_err()
    );
    assert!(
        svc.preview_artifact(
            format!("{}/../secret.md", brain.display()),
            proj.clone(),
            "thread-1"
        )
        .is_err()
    );

    // 3. Rejects symlink inside brain.
    #[cfg(unix)]
    {
        let link_res = svc.preview_artifact(
            brain.join("link.md").to_string_lossy().into_owned(),
            proj.clone(),
            "thread-1",
        );
        assert!(matches!(link_res, Err(T3Error::SymlinkEscape { .. })));
    }

    // 4. Executable `.sh` degrades safely instead of executing.
    let degraded = svc.read_artifact(&ArtifactAccessRequest {
        path: sh_path.to_string_lossy().into_owned(),
        project_root: proj.clone(),
        thread_id: "thread-1".to_owned(),
        operation: ArtifactOperation::OpenDefault,
    })?;
    assert!(degraded.ok);
    assert_eq!(degraded.kind, "safe-degraded");
    assert_eq!(degraded.reason.as_deref(), Some("executable_guard"));

    // 5. Oversized Markdown (> 256 KiB) rejected.
    let huge_md = brain.join("huge.md");
    fs::write(
        &huge_md,
        vec![b'a'; (MAX_ARTIFACT_PREVIEW_BYTES as usize) + 10],
    )?;
    let huge_res = svc.preview_artifact(huge_md.to_string_lossy().into_owned(), proj, "thread-1");
    assert!(matches!(huge_res, Err(T3Error::FileTooLarge { .. })));
    Ok(())
}

#[test]
fn board_verifies_sqlite_scope_and_reads_agy_brain_task_md() -> T3Result<()> {
    let dir = TempDir::new("sqlite-brain")?;
    let proj = dir.0.join("my-repo");
    fs::create_dir_all(&proj)?;
    let proj_str = proj.to_string_lossy().into_owned();

    let ud = dir.0.join(".t3").join("userdata");
    fs::create_dir_all(&ud)?;
    let db_path = ud.join("statev2.sqlite");
    let conn = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT, workspace_root TEXT, deleted_at TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, project_id TEXT, title TEXT, updated_at TEXT, created_at TEXT, deleted_at TEXT);
         CREATE TABLE orchestration_v2_projection_provider_threads (thread_id TEXT, payload_json TEXT);",
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO projection_projects VALUES ('p1', ?1, NULL)",
        [&proj_str],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES ('t-100', 'p1', 'Main Chat', '2026-11-17T00:00:00Z', '2026-11-17T00:00:00Z', NULL)",
        [],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads VALUES ('t-100', '{\"nativeThreadRef\":{\"nativeId\":\"conv-xyz\"}}')",
        [],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;

    let brain_session = dir
        .0
        .join(".gemini")
        .join("antigravity")
        .join("brain")
        .join("conv-xyz");
    fs::create_dir_all(&brain_session)?;
    fs::write(
        brain_session.join("task.md"),
        "# Control Plane Plan\n- [x] Step A\n- [/] Step B\n- [ ] Step C\n",
    )?;

    let cfg = TaskBoardConfig::with_home_dir(&dir.0);
    let board = TaskBoard::new(cfg);

    // Wrong project must fail closed with mismatch.
    let wrong_proj = dir.0.join("other-repo").to_string_lossy().into_owned();
    let scope_bad = board.verify_artifact_scope(&wrong_proj, "t-100");
    assert!(!scope_bad.ok);
    assert_eq!(scope_bad.reason, Some("mismatch"));

    // Matching project resolves brain task.md and lists verified artifact.
    let snap = board.board_get(&BoardQuery {
        thread_id: Some("t-100".to_owned()),
        project_root: Some(proj_str.clone()),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert_eq!(snap.source, "agy-brain");
    assert_eq!(snap.progress.label, "1/3");
    assert_eq!(snap.artifacts.len(), 1);
    assert_eq!(snap.artifacts[0].name, "task.md");

    // Board-backed ArtifactAccessService allows listed task.md and rejects unlisted files.
    let svc = ArtifactAccessService::new(&dir.0, Vec::new()).with_board(board);
    let preview = svc.preview_artifact(
        brain_session.join("task.md").to_string_lossy().into_owned(),
        proj_str,
        "t-100",
    )?;
    assert_eq!(preview.kind, "markdown");
    assert!(preview.content.as_deref().unwrap_or("").contains("Step B"));
    Ok(())
}

#[test]
fn board_native_plan_uses_turn_item_timestamps_and_tool_plan_sources() -> T3Result<()> {
    let dir = TempDir::new("native-turn-items")?;
    let proj = dir.0.join("project-a");
    fs::create_dir_all(&proj)?;
    let proj_str = proj.to_string_lossy().into_owned();

    let ud = dir.0.join(".t3").join("userdata");
    fs::create_dir_all(&ud)?;
    let db_path = ud.join("statev2.sqlite");
    let conn = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, workspace_root TEXT, deleted_at TEXT);
         CREATE TABLE orchestration_v2_projection_threads (
           thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, created_at TEXT, updated_at TEXT, deleted_at TEXT, payload_json TEXT
         );
         CREATE TABLE orchestration_v2_projection_plans (
           plan_id TEXT PRIMARY KEY, thread_id TEXT, run_id TEXT, node_id TEXT, kind TEXT, status TEXT, payload_json TEXT
         );
         CREATE TABLE orchestration_v2_projection_turn_items (
           turn_item_id TEXT PRIMARY KEY, thread_id TEXT, ordinal INTEGER, type TEXT, status TEXT, updated_at TEXT, payload_json TEXT
         );",
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO projection_projects VALUES ('p-a', ?1, NULL)",
        [&proj_str],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES ('thread-a', 'p-a', 'Thread A', '2026-11-15T00:00:00Z', '2026-11-16T00:00:00Z', NULL, '{}')",
        [],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;

    // Native plan whose payload has NO updatedAt; its freshness comes from matching turn_items!
    conn.execute(
        "INSERT INTO orchestration_v2_projection_plans VALUES ('plan-new', 'thread-a', 'r1', 'n1', 'todo_list', 'active', ?1)",
        [r#"{"id":"plan-new","steps":[{"id":"s1","text":"native recent","status":"running"}]}"#],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_plans VALUES ('plan-old', 'thread-a', 'r1', 'n1', 'todo_list', 'active', ?1)",
        [r#"{"id":"plan-old","steps":[{"id":"s1","text":"native old","status":"completed"}]}"#],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-1', 'thread-a', 1, 'todo_list', 'completed', '2026-11-16T12:00:00.000Z', ?1)",
        [r#"{"planId":"plan-new","threadId":"thread-a","type":"todo_list"}"#],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-2', 'thread-a', 2, 'todo_list', 'completed', '2026-11-16T10:00:00.000Z', ?1)",
        [r#"{"planId":"plan-old","threadId":"thread-a","type":"todo_list"}"#],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    // Malformed unrelated turn item must NOT break the query.
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-broken', 'thread-a', 3, 'todo_list', 'completed', '2026-11-16T15:00:00.000Z', '{broken')",
        [],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    // Turn item on a DIFFERENT thread with same planId must NOT affect thread-a.
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-other-thread', 'thread-b', 4, 'todo_list', 'completed', '2026-11-16T16:00:00.000Z', ?1)",
        [r#"{"planId":"plan-old","threadId":"thread-b","type":"todo_list"}"#],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;

    let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
    // Hub plan written at 11:00 -> older than native plan's 12:00 turn-item time!
    let t_11 = crate::parse_iso_utc_ms("2026-11-16T11:00:00.000Z").unwrap_or(0) as u64;
    cfg.clock = Arc::new(move || t_11);
    let board = TaskBoard::new(cfg);

    board.board_update(&BoardUpdateRequest {
        thread_id: Some("thread-a".to_owned()),
        project_root: Some(proj_str.clone()),
        title: None,
        background: None,
        steps: vec![PlanStepInput {
            id: None,
            text: "hub middle".to_owned(),
            status: "pending".to_owned(),
            note: None,
            duration_ms: None,
        }],
        expected_revision: Some(String::new()),
        expected_updated_at: None,
    })?;

    let snap = board.board_get(&BoardQuery {
        thread_id: Some("thread-a".to_owned()),
        project_root: Some(proj_str.clone()),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert_eq!(snap.source, "t3-native");
    assert_eq!(snap.steps.len(), 1);
    assert_eq!(snap.steps[0].text, "native recent");
    assert_eq!(snap.steps[0].status, StepStatus::InProgress);
    assert_eq!(snap.updated_at, "2026-11-16T12:00:00.000Z");

    // Now insert a newer native MCP `plan_update` tool call turn item at 13:00 -> wins!
    let tool_payload = serde_json::json!({
        "type": "mcp_tool_call",
        "toolName": "t3_hub.plan_update",
        "status": "completed",
        "threadId": "thread-a",
        "input": {
            "threadId": "thread-a",
            "projectRoot": proj_str,
            "steps": [{ "text": "from native mcp tool", "status": "completed" }]
        }
    })
    .to_string();
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES ('it-tool', 'thread-a', 5, 'mcp_tool_call', 'completed', '2026-11-16T13:00:00.000Z', ?1)",
        [&tool_payload],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;

    let snap2 = board.board_get(&BoardQuery {
        thread_id: Some("thread-a".to_owned()),
        project_root: Some(proj_str),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert_eq!(snap2.source, "t3-mcp-plan-update");
    assert_eq!(snap2.steps[0].text, "from native mcp tool");
    Ok(())
}

#[test]
fn board_update_enforces_1mib_max_plan_bytes_and_aligns_node_sqlite_lock() -> T3Result<()> {
    let dir = TempDir::new("limit-and-lock")?;
    let proj = dir.0.join("repo");
    fs::create_dir_all(&proj)?;
    let proj_str = proj.to_string_lossy().into_owned();

    let cfg = TaskBoardConfig::with_home_dir(&dir.0);
    let board = TaskBoard::new(cfg.clone());

    // 1. Oversized plan (> 1 MiB) MUST be rejected before touching disk!
    let huge_text = "x".repeat(MAX_PLAN_BYTES + 1024);
    let err = board.board_update(&BoardUpdateRequest {
        thread_id: Some("thread-big".to_owned()),
        project_root: Some(proj_str.clone()),
        title: Some("Oversized".to_owned()),
        background: None,
        steps: vec![PlanStepInput {
            id: None,
            text: huge_text,
            status: "pending".to_owned(),
            note: None,
            duration_ms: None,
        }],
        expected_revision: Some(String::new()),
        expected_updated_at: None,
    });
    assert!(matches!(err, Err(T3Error::FileTooLarge { .. })));
    let plan_key = plan_file_key(Some("thread-big"), Some(&proj_str))?;
    assert!(!cfg.hub_plans_dir.join(format!("{plan_key}.json")).exists());

    // 2. Holding Node's `.plan-write-lock.<sha256(key)>.sqlite` `BEGIN IMMEDIATE` blocks
    //    `acquire_task_board_lock_with_timeout` with `LockBusy`!
    let plans_guard = SafePathGuard::new(&cfg.hub_plans_dir)?;
    let sqlite_lock_path = plans_guard
        .anchor()
        .join(plan_write_lock_sqlite_name(&plan_key));
    let holder = Connection::open(&sqlite_lock_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;

    let busy =
        acquire_task_board_lock_with_timeout(&plans_guard, &plan_key, Duration::from_millis(30));
    assert!(matches!(busy, Err(T3Error::LockBusy { .. })));

    holder
        .execute_batch("ROLLBACK")
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    drop(holder);

    let acquired = acquire_task_board_lock(&plans_guard, &plan_key)?;
    assert_eq!(acquired.sqlite_busy_timeout_ms()?, 5_000);
    assert!(plans_guard.anchor().join(TASK_BOARD_LOCK_FILE).is_file());
    drop(acquired);
    Ok(())
}

#[cfg(unix)]
#[test]
fn read_agy_brain_blocks_symlinked_brain_root_session_dir_and_plan_files() -> T3Result<()> {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("agy-brain-symlinks")?;
    let proj = dir.0.join("project-a");
    let outside = dir.0.join("outside-secret");
    fs::create_dir_all(&proj)?;
    fs::create_dir_all(&outside)?;
    let secret_text = "TOP SECRET FOREIGN CONTENT";
    fs::write(
        outside.join("task.md"),
        format!("# Secret\n- [ ] {secret_text}\n"),
    )?;
    fs::write(outside.join("implementation_plan.md"), secret_text)?;
    let proj_str = proj.to_string_lossy().into_owned();

    let ud = dir.0.join(".t3").join("userdata");
    fs::create_dir_all(&ud)?;
    let db_path = ud.join("statev2.sqlite");
    let conn = Connection::open(&db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute_batch(
        "CREATE TABLE projection_projects (project_id TEXT, workspace_root TEXT, deleted_at TEXT);
         CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, project_id TEXT, title TEXT, updated_at TEXT, created_at TEXT, deleted_at TEXT);",
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO projection_projects VALUES ('p1', ?1, NULL)",
        [&proj_str],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES ('t-sym', 'p1', 'Main', '2026-11-17T00:00:00Z', '2026-11-17T00:00:00Z', NULL)",
        [],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;

    // Case 1: Symlinked top-level brain directory (`<home>/.gemini/antigravity/brain -> outside`).
    let gemini_parent = dir.0.join(".gemini").join("antigravity");
    fs::create_dir_all(&gemini_parent)?;
    fs::create_dir_all(outside.join("t-sym"))?;
    fs::write(
        outside.join("t-sym").join("task.md"),
        format!("- [ ] {secret_text}\n"),
    )?;
    let brain_link = gemini_parent.join("brain");
    symlink(&outside, &brain_link)?;

    let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
    cfg.agy_brain_dirs = vec![brain_link.clone()];
    let board = TaskBoard::new(cfg);
    let snap1 = board.board_get(&BoardQuery {
        thread_id: Some("t-sym".to_owned()),
        project_root: Some(proj_str.clone()),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert!(snap1.steps.is_empty());
    assert!(snap1.plan_markdown.is_empty());
    assert!(!snap1.plan_markdown.contains(secret_text));

    // Case 2: Real brain dir, symlinked session directory (`brain/t-sym -> outside`).
    fs::remove_file(&brain_link)?;
    fs::create_dir_all(&brain_link)?;
    symlink(&outside, brain_link.join("t-sym"))?;
    let snap2 = board.board_get(&BoardQuery {
        thread_id: Some("t-sym".to_owned()),
        project_root: Some(proj_str.clone()),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert!(snap2.steps.is_empty());
    assert!(snap2.plan_markdown.is_empty());

    // Case 3: Real session dir, symlinked `implementation_plan.md` pointing outside -> `unsafe_path`, zero leak!
    fs::remove_file(brain_link.join("t-sym"))?;
    fs::create_dir_all(brain_link.join("t-sym"))?;
    symlink(
        outside.join("implementation_plan.md"),
        brain_link.join("t-sym").join("implementation_plan.md"),
    )?;
    let snap3 = board.board_get(&BoardQuery {
        thread_id: Some("t-sym".to_owned()),
        project_root: Some(proj_str.clone()),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert!(snap3.steps.is_empty());
    assert!(snap3.plan_markdown.is_empty());
    assert_eq!(snap3.plan_read_error, "unsafe_path");

    // Case 4: Broken symlink at `task.md` -> `unsafe_path`, zero crash!
    fs::remove_file(brain_link.join("t-sym").join("implementation_plan.md"))?;
    symlink(
        outside.join("missing.md"),
        brain_link.join("t-sym").join("task.md"),
    )?;
    let snap4 = board.board_get(&BoardQuery {
        thread_id: Some("t-sym".to_owned()),
        project_root: Some(proj_str),
        strict_thread_match: true,
        exclude_subagent_inference: true,
    })?;
    assert!(snap4.steps.is_empty());
    assert_eq!(snap4.plan_read_error, "unsafe_path");
    Ok(())
}

#[cfg(unix)]
#[test]
fn connect_mirror_tracks_home_repairs_reads_and_refuses_unsafe_targets() -> T3Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;
    let dir = TempDir::new("mirror")?;
    let repo = dir.0.join("repo");
    let root = repo.join("project space");
    fs::create_dir_all(&root)?;
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()?
            .success()
    );
    let exclude = repo.join(".git/info/exclude");
    fs::write(&exclude, "# existing local policy")?;
    let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
    cfg.t3_db_path = dir.0.join("statev2.sqlite");
    let db = Connection::open(&cfg.t3_db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    db.execute_batch(r#"
        CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY,workspace_root TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY,project_id TEXT,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES
         ('thread-alpha','p','{"lineage":{"parentThreadId":null}}'),
         ('child','p','{"lineage":{"parentThreadId":"thread-alpha"}}');
    "#).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    db.execute(
        "INSERT INTO projection_projects VALUES ('p', ?1)",
        [root.to_string_lossy()],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    drop(db);
    let board = TaskBoard::new(cfg);
    let request = BoardUpdateRequest {
        thread_id: Some("thread-alpha".into()),
        project_root: Some(root.to_string_lossy().into_owned()),
        background: Some("private background".into()),
        steps: vec![PlanStepInput {
            id: None,
            text: "connect step".into(),
            status: "done".into(),
            note: Some("private note".into()),
            duration_ms: Some(123),
        }],
        ..Default::default()
    };
    let path = root.join(".t3-hub/plans/640df9d6-b351-5d1a-8e5f-180680133d42.json");
    let read = || -> T3Result<serde_json::Value> {
        serde_json::from_slice(&fs::read(&path)?).map_err(|e| T3Error::Protocol(e.to_string()))
    };
    let saved = board.board_update(&request)?;
    board.wait_for_mirrors();
    let mirror = read()?;
    assert_eq!(mirror["schemaVersion"], 1);
    assert_eq!(mirror["source"], "hub-mcp");
    assert_eq!(mirror["updatedAt"], saved.updated_at);
    assert_eq!(mirror["projectRoot"], serde_json::json!(root));
    assert_eq!(mirror["steps"][0]["status"], "completed");
    assert!(mirror.get("background").is_none());
    assert!(mirror["steps"][0].get("note").is_none());
    assert!(mirror["steps"][0].get("durationMs").is_none());
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
    assert!(fs::read_to_string(&exclude)?.starts_with("# existing local policy\n"));
    assert!(
        Command::new("git")
            .current_dir(&root)
            .args(["check-ignore", "-q", "--"])
            .arg(&path)
            .status()?
            .success()
    );
    fs::remove_file(&path)?;
    let query = BoardQuery {
        thread_id: request.thread_id.clone(),
        project_root: request.project_root.clone(),
        ..Default::default()
    };
    assert_eq!(board.board_get(&query)?.source, "hub-mcp");
    board.wait_for_mirrors();
    assert_eq!(read()?, mirror);
    board.board_get(&query)?;
    board.board_clear(&BoardClearRequest {
        thread_id: request.thread_id.clone(),
        project_root: request.project_root.clone(),
        ..Default::default()
    })?;
    board.wait_for_mirrors();
    let cleared = read()?;
    assert_eq!(cleared["source"], "hub-clear");
    assert_eq!(cleared["cleared"], true);
    assert_eq!(cleared["steps"], serde_json::json!([]));
    assert!(!cleared.to_string().contains("connect step"));
    fs::write(&path, "user-owned")?;
    board.board_update(&request)?;
    board.wait_for_mirrors();
    assert_eq!(fs::read_to_string(&path)?, "user-owned");
    fs::remove_file(&path)?;
    board.board_update(&BoardUpdateRequest {
        thread_id: Some("child".into()),
        ..request.clone()
    })?;
    board.wait_for_mirrors();
    assert_eq!(fs::read_dir(root.join(".t3-hub/plans"))?.count(), 0);
    fs::remove_dir(root.join(".t3-hub/plans"))?;
    let outside = dir.0.join("outside");
    fs::create_dir(&outside)?;
    symlink(&outside, root.join(".t3-hub/plans"))?;
    board.board_update(&request)?;
    board.wait_for_mirrors();
    assert_eq!(fs::read_dir(&outside)?.count(), 0);
    Ok(())
}

#[test]
fn brain_metadata_lists_only_user_facing_targets_and_keeps_plan_distinct() -> T3Result<()> {
    let dir = TempDir::new("brain-metadata")?;
    let brain = dir.0.join("brain");
    let session = brain.join("session");
    fs::create_dir_all(&session)?;
    let public = r#"{"userFacing":true,"summary":"Report","updatedAt":"2026-12-01T12:00:00Z"}"#;
    for (name, meta) in [
        ("report.PDF", public),
        ("task.md", public),
        ("hidden.md", r#"{"userFacing":false}"#),
        ("string.md", r#"{"userFacing":"true"}"#),
        ("bad.md", "wrong"),
        ("a..b", public),
    ] {
        fs::write(session.join(name), "- [x] done")?;
        fs::write(session.join(format!("{name}.metadata.json")), meta)?;
    }
    fs::write(session.join("missing.md.metadata.json"), public)?;
    fs::write(session.join("oversize.md"), "hidden")?;
    fs::write(
        session.join("oversize.md.metadata.json"),
        format!("{public}{}", " ".repeat(65536)),
    )?;
    fs::write(session.join("walkthrough.md"), "# Not a plan")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        fs::write(session.join("link.md.metadata.json"), public)?;
        symlink(session.join("task.md"), session.join("link.md"))?;
        fs::write(session.join("fake.md"), "hidden")?;
        symlink(
            session.join("task.md.metadata.json"),
            session.join("fake.md.metadata.json"),
        )?;
    }
    let plan = super::agy_brain::read_agy_brain(&[brain], &["session".into()], &dir.0)
        .ok_or_else(|| T3Error::Other("missing AGY session".into()))?;
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.artifacts.len(), 3);
    for name in ["task.md", "report.PDF", "walkthrough.md"] {
        let item = plan
            .artifacts
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| T3Error::Other(format!("missing {name}")))?;
        assert_eq!(item.path, session.join(name).to_string_lossy());
        assert!(item.access_identity.is_some());
        if name != "walkthrough.md" {
            assert_eq!(item.summary, "Report");
            assert_eq!(item.updated_at, "2026-12-01T12:00:00Z");
            assert_eq!(item.size_bytes, Some(10));
        }
        if name == "report.PDF" {
            assert_eq!(item.ext, ".pdf");
        }
    }
    Ok(())
}

fn deliverables_fixture(dir: &TempDir) -> T3Result<(TaskBoard, Connection, PathBuf)> {
    let root = dir.0.join("workspace");
    fs::create_dir_all(&root)?;
    let mut cfg = TaskBoardConfig::with_home_dir(&dir.0);
    cfg.t3_db_path = dir.0.join("statev2.sqlite");
    let conn = Connection::open(&cfg.t3_db_path).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute_batch("
        CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY, workspace_root TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_subagents(thread_id TEXT, child_thread_id TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_turn_items(thread_id TEXT, type TEXT, updated_at TEXT, ordinal INTEGER, payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES ('main', 'p', 'Chat');
        INSERT INTO orchestration_v2_projection_subagents VALUES ('main', 'child'), ('other', 'unrelated');
    ").map_err(|e| T3Error::Sqlite(e.to_string()))?;
    conn.execute(
        "INSERT INTO projection_projects VALUES ('p', ?1)",
        [root.to_string_lossy()],
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    Ok((TaskBoard::new(cfg), conn, root))
}

#[test]
fn board_discovers_scoped_changes_and_previews_only_listed_workspace_files() -> T3Result<()> {
    let dir = TempDir::new("deliverables")?;
    let (board, conn, root) = deliverables_fixture(&dir)?;
    let project = root.to_string_lossy();
    fs::create_dir_all(root.join(".git"))?;
    for name in [
        "result.MD",
        "child.txt",
        "unlisted.md",
        ".git/private.md",
        "remove.md",
        "run.sh",
        "app.rs",
        "index.ts",
    ] {
        fs::write(root.join(name), "content")?;
    }
    let outside = dir.0.join("outside.md");
    fs::write(&outside, "private")?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("link.md"))?;
        std::os::unix::fs::symlink(&dir.0, root.join("dir-link"))?;
    }
    for (thread, field, path, day) in [
        ("main", "fileName", root.join("result.MD"), 1),
        ("child", "filePath", "child.txt".into(), 2),
        ("child", "path", "./result.MD".into(), 3),
        ("main", "fileName", "run.sh".into(), 4),
        ("main", "fileName", "app.rs".into(), 4),
        ("child", "fileName", "index.ts".into(), 4),
        ("unrelated", "path", "unlisted.md".into(), 5),
        ("main", "path", "remove.md".into(), 5),
        ("main", "path", ".git/private.md".into(), 5),
        ("main", "path", "../outside.md".into(), 5),
        ("main", "path", outside.clone(), 5),
        ("main", "path", "link.md".into(), 5),
        ("main", "path", "dir-link/outside.md".into(), 5),
        ("child", "path", ".git/../unlisted.md".into(), 5),
        ("child", "path", "folder.md".into(), 5),
    ] {
        conn.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES (?1, 'file_change', ?2, 0, ?3)",
            [thread, &format!("2026-12-0{day}T00:00:00Z"), &serde_json::json!({(field): path}).to_string()])
            .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    }
    fs::create_dir(root.join("folder.md"))?;
    fs::remove_file(root.join("remove.md"))?;
    conn.execute_batch("INSERT INTO orchestration_v2_projection_turn_items VALUES ('main','file_change','2026-12-06',0,'{bad');")
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    let query = |project_root| BoardQuery {
        thread_id: Some("main".into()),
        project_root,
        strict_thread_match: true,
        ..Default::default()
    };
    for requested in [None, Some(String::new()), Some(project.to_string())] {
        let snap = board.board_get(&query(requested))?;
        assert_eq!(snap.project_root, project);
        assert_eq!(snap.artifact_scope_error, None);
        assert_eq!(
            snap.artifacts
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            ["result.MD", "child.txt"]
        );
        assert!(
            !snap
                .artifacts
                .iter()
                .any(|item| matches!(item.name.as_str(), "run.sh" | "app.rs" | "index.ts"))
        );
        let report = &snap.artifacts[0];
        assert_eq!(report.updated_at, "2026-12-03T00:00:00Z");
        assert_eq!(report.ext, ".md");
        assert_eq!(report.size_bytes, Some(7));
        assert_eq!(
            report.access_identity.as_ref().map(|id| &id.root),
            Some(&root)
        );
    }
    let wrong = dir.0.to_string_lossy().into_owned();
    let denied = board.board_get(&query(Some(wrong.clone())))?;
    assert!(denied.artifacts.is_empty());
    assert_eq!(denied.artifact_scope_error.as_deref(), Some("mismatch"));
    let mock = Arc::new(crate::artifact_open::MockArtifactOpener::new());
    let svc = ArtifactAccessService::new(&dir.0, vec![])
        .with_board(board)
        .with_opener(mock.clone());
    let report = root.join("result.MD").to_string_lossy().into_owned();
    assert!(
        ArtifactAccessService::new(&dir.0, vec![])
            .preview_artifact(&report, &*project, "main")
            .is_err()
    );
    let preview = svc.preview_artifact(&report, &*project, "main")?;
    assert_eq!(preview.content.as_deref(), Some("content"));
    assert!(svc.preview_artifact(&report, wrong, "main").is_err());
    assert!(svc.preview_artifact(&report, &*project, "other").is_err());
    for denied in [
        outside,
        root.join("unlisted.md"),
        root.join(".git/private.md"),
        root.join("link.md"),
    ] {
        assert!(
            svc.preview_artifact(denied.to_string_lossy(), &*project, "main")
                .is_err()
        );
    }
    let req = ArtifactAccessRequest {
        path: root.join("run.sh").to_string_lossy().into_owned(),
        thread_id: "main".into(),
        project_root: project.to_string(),
        operation: ArtifactOperation::OpenDefault,
    };
    assert!(matches!(
        svc.open_artifact(&req, None, false),
        Err(T3Error::InvalidProjectScope(_))
    ));
    assert!(svc.open_default(&req).is_err());
    assert!(svc.open_with(&req, None, true).is_err());
    assert!(mock.calls().is_empty());
    // Even with independent access to the file, the executable guard must still apply.
    let trusted = ArtifactAccessService::new(&dir.0, vec![root]).with_opener(mock.clone());
    assert_eq!(
        trusted.open_artifact(&req, None, false)?["kind"],
        "safe-degraded"
    );
    assert!(trusted.open_with(&req, None, true).is_err());
    assert!(!mock.calls().iter().any(|call| matches!(
        call,
        crate::artifact_open::MockArtifactOpenerCall::OpenDefault { .. }
            | crate::artifact_open::MockArtifactOpenerCall::ChooseApp
    )));
    Ok(())
}

#[test]
fn workspace_deliverables_follow_the_latest_productive_human_turn() -> T3Result<()> {
    let dir = TempDir::new("deliverable-turns")?;
    let (board, conn, root) = deliverables_fixture(&dir)?;
    let query = BoardQuery {
        thread_id: Some("main".into()),
        ..Default::default()
    };
    conn.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_messages(
            thread_id TEXT, role TEXT, created_at TEXT, payload_json TEXT
        ) STRICT;
        INSERT INTO orchestration_v2_projection_messages VALUES
            ('main','user','2026-12-01T10:00:00Z','{}'),
            ('main','user','2026-12-01T11:00:00Z','{"createdBy":"user","delegatedCompletion":false}'),
            ('main','user','2026-12-01T12:00:00Z','{"delegatedCompletion":null}'),
            ('main','user','2026-12-01T11:02:00Z','{"createdBy":"agent"}'),
            ('main','user','2026-12-01T11:03:00Z','{"delegatedCompletion":true}'),
            ('main','user','2026-12-01T11:04:00Z','{"text":"  Delegated task completed"}'),
            ('main','assistant','2026-12-01T11:05:00Z','{}'),
            ('child','user','2026-12-01T11:06:00Z','{}');
    "#).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    let change = |thread: &str, name: &str, time: &str| -> T3Result<()> {
        fs::write(root.join(name), "content")?;
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             VALUES (?1, 'file_change', ?2, 0, json_object('fileName', ?3))",
            [thread, &format!("2026-12-01T{time}Z"), name],
        )
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
        Ok(())
    };
    let names = || -> T3Result<Vec<String>> {
        Ok(board
            .board_get(&query)?
            .artifacts
            .into_iter()
            .map(|a| a.name)
            .collect())
    };
    change("main", "old-report.md", "10:01:00")?;
    assert_eq!(names()?, ["old-report.md"]);
    change("main", "latest-report.md", "11:00:00")?;
    change("child", "chart.png", "11:07:00")?;
    change("main", "code.rs", "11:08:00")?;
    assert_eq!(names()?, ["chart.png", "latest-report.md"]);
    change("main", "config.json", "12:00:01")?;
    change("main", "deleted.md", "12:00:02")?;
    fs::remove_file(root.join("deleted.md"))?;
    assert_eq!(names()?, ["chart.png", "latest-report.md"]);
    change("main", "final.pdf", "12:00:03")?;
    assert_eq!(names()?, ["final.pdf"]);
    Ok(())
}

#[test]
fn workspace_turn_limit_counts_only_human_prompts_with_epoch_times() -> T3Result<()> {
    let dir = TempDir::new("deliverable-turn-limit")?;
    let (board, conn, root) = deliverables_fixture(&dir)?;
    let query = BoardQuery {
        thread_id: Some("main".into()),
        ..Default::default()
    };
    fs::write(root.join("old.md"), "report")?;
    conn.execute_batch(
        r#"
        CREATE TABLE orchestration_v2_projection_messages(
            thread_id TEXT, role TEXT, created_at INTEGER, payload_json TEXT
        ) STRICT;
        WITH RECURSIVE prompts(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM prompts WHERE i<39)
        INSERT INTO orchestration_v2_projection_messages
        SELECT 'main', 'user', 1800000000000 + i * 60000,
               CASE WHEN i<20 THEN '{}' ELSE '{"createdBy":"agent"}' END FROM prompts;
        INSERT INTO orchestration_v2_projection_turn_items
        VALUES ('main','file_change','1800000000001',0,'{"path":"old.md"}');
    "#,
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    let snap = board.board_get(&query)?;
    assert_eq!(snap.artifacts.len(), 1);
    assert_eq!(snap.artifacts[0].name, "old.md");
    conn.execute_batch(
        "INSERT INTO orchestration_v2_projection_messages
         VALUES ('main','user',1800002400000,'{}')",
    )
    .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    assert!(board.board_get(&query)?.artifacts.is_empty());
    Ok(())
}

#[test]
fn workspace_history_is_bounded_and_missing_projections_are_empty() -> T3Result<()> {
    let dir = TempDir::new("history")?;
    let (board, conn, root) = deliverables_fixture(&dir)?;
    let query = BoardQuery {
        thread_id: Some("main".into()),
        ..Default::default()
    };
    conn.execute_batch("
        WITH RECURSIVE rows(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM rows WHERE i<300)
        INSERT INTO orchestration_v2_projection_turn_items
        SELECT 'main', 'file_change', '2026-12-01T00:00:00Z', i, json_object('fileName', i || '.md') FROM rows;
    ").map_err(|e| T3Error::Sqlite(e.to_string()))?;
    fs::write(root.join("0.md"), "too old")?;
    fs::write(root.join("1.md"), "oldest visible")?;
    let snap = board.board_get(&query)?;
    assert_eq!(snap.artifacts.len(), 1);
    assert_eq!(snap.artifacts[0].name, "1.md");
    for n in 240..=300 {
        fs::write(root.join(format!("{n}.md")), "recent")?;
    }
    let snap = board.board_get(&query)?;
    assert_eq!(snap.artifacts.len(), 15);
    assert_eq!(snap.artifacts[0].name, "300.md");
    assert_eq!(snap.artifacts[14].name, "286.md");
    conn.execute_batch("DROP TABLE orchestration_v2_projection_subagents")
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    assert!(board.board_get(&query)?.artifacts.is_empty());
    Ok(())
}

#[test]
fn overlapping_brain_and_workspace_keep_summary_and_latest_change() -> T3Result<()> {
    let dir = TempDir::new("overlap")?;
    let (board, conn, root) = deliverables_fixture(&dir)?;
    let brain = root.join("brain");
    let session = brain.join("main");
    fs::create_dir_all(&session)?;
    fs::write(session.join("report.md"), "# report")?;
    fs::write(
        session.join("report.md.metadata.json"),
        r#"{"userFacing":true,"summary":"Visible","updated_at":"2026-11-30T00:00:00Z"}"#,
    )?;
    conn.execute_batch(r#"INSERT INTO orchestration_v2_projection_turn_items
        VALUES ('main','file_change','2026-12-01T00:00:00Z',0,'{"fileName":"brain/main/report.md"}')"#)
        .map_err(|e| T3Error::Sqlite(e.to_string()))?;
    let mut cfg = board.config().clone();
    cfg.agy_brain_dirs = vec![brain];
    let board = TaskBoard::new(cfg);
    let snap = board.board_get(&BoardQuery {
        thread_id: Some("main".into()),
        ..Default::default()
    })?;
    assert_eq!(snap.artifacts.len(), 1);
    assert_eq!(snap.artifacts[0].summary, "Visible");
    assert_eq!(snap.artifacts[0].updated_at, "2026-12-01T00:00:00Z");
    assert_eq!(snap.empty_plan_reason.as_deref(), Some("no_explicit_plan"));
    let svc = ArtifactAccessService::new(&dir.0, vec![]).with_board(board);
    let preview = svc.preview_artifact(&snap.artifacts[0].path, snap.project_root, "main")?;
    assert_eq!(preview.content.as_deref(), Some("# report"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn workspace_access_rechecks_absolute_changes_after_directory_replacement() -> T3Result<()> {
    use crate::artifact_open::MockArtifactOpener;
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("workspace-replace")?;
    let (board, conn, root) = deliverables_fixture(&dir)?;
    let output = root.join("output");
    fs::create_dir(&output)?;
    let file = output.join("report.md");
    fs::write(&file, "# public")?;
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES ('main','file_change',NULL,1,json_object('fileName',?1))",
        [file.to_string_lossy()],
    ).map_err(|e| T3Error::Sqlite(e.to_string()))?;
    let snap = board.board_get(&BoardQuery {
        thread_id: Some("main".into()),
        ..Default::default()
    })?;
    assert_eq!(snap.artifacts.len(), 1);
    assert!(crate::parse_iso_utc_ms(&snap.artifacts[0].updated_at).is_some());
    let req = ArtifactAccessRequest {
        path: snap.artifacts[0].path.clone(),
        project_root: snap.project_root,
        thread_id: snap.thread_id,
        operation: ArtifactOperation::Reveal,
    };
    let mock = Arc::new(MockArtifactOpener::new());
    let svc = ArtifactAccessService::new(&dir.0, vec![])
        .with_board(board)
        .with_opener(mock.clone());
    assert!(svc.list_apps(&req)?.ok);
    assert_eq!(svc.open_artifact(&req, None, false)?["kind"], "revealed");
    assert_eq!(mock.calls().len(), 2);

    fs::write(dir.0.join("report.md"), "private")?;
    fs::rename(&output, root.join("original"))?;
    symlink(&dir.0, &output)?;
    assert!(
        svc.preview_artifact(&req.path, &req.project_root, &req.thread_id)
            .is_err()
    );
    assert!(svc.list_apps(&req).is_err());
    assert!(svc.open_default(&req).is_err());
    assert!(svc.open_artifact(&req, None, false).is_err());
    assert_eq!(mock.calls().len(), 2);
    Ok(())
}
