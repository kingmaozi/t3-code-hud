//! Read-only SQLite projection queries against T3 `statev2.sqlite`.

use super::sqlite::{is_missing_schema_error, table_columns};
use super::types::{
    ProjectSummary, ProviderSessionRow, ProviderThreadRow, ProviderTurnRow, SubagentRow, ThreadRow,
};
use rusqlite::{Connection, OptionalExtension};
use t3_core::{T3Error, T3Result};

pub(super) fn load_thread_row(
    conn: &Connection,
    thread_id: Option<&str>,
) -> T3Result<Option<ThreadRow>> {
    if let Some(tid) = thread_id {
        let mut stmt = match conn.prepare_cached(
            "SELECT thread_id, project_id, title, default_provider, payload_json \
             FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
        ) {
            Ok(s) => s,
            Err(err) if is_missing_schema_error(&err) => return Ok(None),
            Err(err) => return Err(T3Error::Sqlite(err.to_string())),
        };
        let row = stmt
            .query_row([tid], map_thread_row)
            .optional()
            .map_err(|err| T3Error::Sqlite(err.to_string()))?;
        return Ok(row);
    }

    let cols = table_columns(conn, "orchestration_v2_projection_threads").unwrap_or_default();
    let sql = if cols.contains("archived_at") && cols.contains("deleted_at") {
        "SELECT thread_id, project_id, title, default_provider, payload_json \
         FROM orchestration_v2_projection_threads \
         WHERE archived_at IS NULL AND deleted_at IS NULL \
         ORDER BY updated_at DESC LIMIT 1"
    } else {
        "SELECT thread_id, project_id, title, default_provider, payload_json \
         FROM orchestration_v2_projection_threads \
         ORDER BY updated_at DESC LIMIT 1"
    };
    let mut stmt = match conn.prepare_cached(sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let row = stmt
        .query_row([], map_thread_row)
        .optional()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    Ok(row)
}

fn map_thread_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ThreadRow> {
    Ok(ThreadRow {
        thread_id: row.get(0)?,
        project_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        title: row.get(2)?,
        default_provider: row.get(3)?,
        payload_json: row.get(4)?,
    })
}

pub(super) fn load_project_row(
    conn: &Connection,
    project_id: &str,
) -> T3Result<Option<ProjectSummary>> {
    if project_id.is_empty() {
        return Ok(None);
    }
    let mut stmt = match conn.prepare_cached(
        "SELECT project_id, title, workspace_root, updated_at FROM projection_projects WHERE project_id = ?1",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    stmt.query_row([project_id], |row| {
        Ok(ProjectSummary {
            project_id: row.get(0)?,
            title: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            workspace_root: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            updated_at: row.get(3)?,
        })
    })
    .optional()
    .map_err(|err| T3Error::Sqlite(err.to_string()))
}

pub(super) fn load_latest_provider_session(
    conn: &Connection,
    thread_id: &str,
) -> T3Result<Option<ProviderSessionRow>> {
    let mut stmt = match conn.prepare_cached(
        "SELECT provider, driver, model, status \
         FROM orchestration_v2_projection_provider_sessions \
         WHERE thread_id = ?1 ORDER BY updated_at DESC, rowid DESC LIMIT 1",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    stmt.query_row([thread_id], |row| {
        Ok(ProviderSessionRow {
            provider: row.get(0)?,
            driver: row.get(1)?,
            model: row.get(2)?,
            status: row.get(3)?,
        })
    })
    .optional()
    .map_err(|err| T3Error::Sqlite(err.to_string()))
}

pub(super) fn load_provider_threads(
    conn: &Connection,
    thread_id: &str,
) -> T3Result<Vec<ProviderThreadRow>> {
    let mut stmt = match conn.prepare_cached(
        "SELECT provider_thread_id, driver, updated_at, payload_json \
         FROM orchestration_v2_projection_provider_threads \
         WHERE thread_id = ?1 ORDER BY rowid ASC",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let mut rows = stmt
        .query([thread_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        out.push(ProviderThreadRow {
            provider_thread_id: row.get(0).ok(),
            driver: row.get(1).ok(),
            updated_at: row.get(2).ok(),
            payload_json: row.get(3).ok(),
        });
    }
    Ok(out)
}

pub(super) fn load_provider_turns(
    conn: &Connection,
    thread_id: &str,
) -> T3Result<Vec<ProviderTurnRow>> {
    let cols =
        table_columns(conn, "orchestration_v2_projection_provider_turns").unwrap_or_default();
    if !cols.contains("thread_id") {
        return Ok(Vec::new());
    }
    let turn_id_expr = if cols.contains("provider_turn_id") {
        "provider_turn_id"
    } else if cols.contains("turn_id") {
        "turn_id AS provider_turn_id"
    } else {
        "NULL AS provider_turn_id"
    };
    let pt_id_expr = if cols.contains("provider_thread_id") {
        "provider_thread_id"
    } else {
        "NULL AS provider_thread_id"
    };
    let ps_id_expr = if cols.contains("provider_session_id") {
        "provider_session_id"
    } else {
        "NULL AS provider_session_id"
    };
    let status_expr = if cols.contains("status") {
        "status"
    } else {
        "NULL AS status"
    };
    let started_expr = if cols.contains("started_at") {
        "started_at"
    } else {
        "NULL AS started_at"
    };
    let completed_expr = if cols.contains("completed_at") {
        "completed_at"
    } else {
        "NULL AS completed_at"
    };
    let payload_expr = if cols.contains("payload_json") {
        "payload_json"
    } else {
        "NULL AS payload_json"
    };
    let sql = format!(
        "SELECT {turn_id_expr}, {pt_id_expr}, {ps_id_expr}, {status_expr}, {started_expr}, {completed_expr}, {payload_expr} \
         FROM orchestration_v2_projection_provider_turns WHERE thread_id = ?1 ORDER BY rowid ASC"
    );
    let mut stmt = match conn.prepare_cached(&sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let mut rows = stmt
        .query([thread_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        out.push(ProviderTurnRow {
            provider_turn_id: row.get(0).ok(),
            provider_thread_id: row.get(1).ok(),
            provider_session_id: row.get(2).ok(),
            status: row.get(3).ok(),
            started_at: row.get(4).ok(),
            completed_at: row.get(5).ok(),
            payload_json: row.get(6).ok(),
        });
    }
    Ok(out)
}

pub(super) fn load_subagent_rows(
    conn: &Connection,
    parent_thread_id: &str,
) -> T3Result<Vec<SubagentRow>> {
    let cols = table_columns(conn, "orchestration_v2_projection_subagents").unwrap_or_default();
    if !cols.contains("thread_id") {
        return Ok(Vec::new());
    }
    let sub_id = if cols.contains("subagent_id") {
        "subagent_id"
    } else {
        "NULL AS subagent_id"
    };
    let run_id = if cols.contains("run_id") {
        "run_id"
    } else {
        "NULL AS run_id"
    };
    let driver = if cols.contains("driver") {
        "driver"
    } else {
        "NULL AS driver"
    };
    let child_tid = if cols.contains("child_thread_id") {
        "child_thread_id"
    } else {
        "NULL AS child_thread_id"
    };
    let status = if cols.contains("status") {
        "status"
    } else {
        "NULL AS status"
    };
    let started = if cols.contains("started_at") {
        "started_at"
    } else {
        "NULL AS started_at"
    };
    let completed = if cols.contains("completed_at") {
        "completed_at"
    } else {
        "NULL AS completed_at"
    };
    let sql = format!(
        "SELECT {sub_id}, {run_id}, {driver}, {child_tid}, {status}, {started}, {completed} \
         FROM orchestration_v2_projection_subagents WHERE thread_id = ?1"
    );
    let mut stmt = match conn.prepare_cached(&sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };
    let mut rows = stmt
        .query([parent_thread_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        out.push(SubagentRow {
            subagent_id: row.get(0).ok(),
            run_id: row.get(1).ok(),
            driver: row.get(2).ok(),
            child_thread_id: row.get(3).ok(),
            status: row.get(4).ok(),
            started_at: row.get(5).ok(),
            completed_at: row.get(6).ok(),
        });
    }
    Ok(out)
}
