use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use rusqlite::Connection;
use serde_json::Value;
use t3_core::SafePathGuard;

use super::artifact::listed_artifact;
use super::parse::{compute_elapsed_sec, normalize_step_status, same_project};
use super::types::{BoardArtifact, PlanCandidate, PlanStep, SubagentSummary};

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name = ?1 LIMIT 1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    if let Ok(mut stmt) = conn.prepare(&sql)
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1))
    {
        for col in rows.flatten() {
            cols.insert(col);
        }
    }
    cols
}

fn pick_threads_table(conn: &Connection) -> Option<(&'static str, bool)> {
    if table_exists(conn, "orchestration_v2_projection_threads") {
        Some(("orchestration_v2_projection_threads", true))
    } else if table_exists(conn, "projection_threads") {
        Some(("projection_threads", false))
    } else {
        None
    }
}

pub(super) fn lookup_thread_workspace_root(conn: &Connection, thread_id: &str) -> Option<String> {
    let (table, _) = pick_threads_table(conn)?;
    let cols = table_columns(conn, table);
    if !cols.contains("project_id") {
        return None;
    }
    let project_id: String = conn
        .query_row(
            &format!("SELECT project_id FROM {table} WHERE thread_id = ?1 LIMIT 1"),
            [thread_id],
            |row| row.get(0),
        )
        .ok()?;
    if project_id.is_empty() {
        return None;
    }
    for proj_table in ["projection_projects", "projects"] {
        if !table_exists(conn, proj_table) {
            continue;
        }
        let pcols = table_columns(conn, proj_table);
        if !pcols.contains("workspace_root") {
            continue;
        }
        let sql = if pcols.contains("deleted_at") {
            format!(
                "SELECT workspace_root FROM {proj_table} WHERE project_id = ?1 AND deleted_at IS NULL LIMIT 1"
            )
        } else {
            format!("SELECT workspace_root FROM {proj_table} WHERE project_id = ?1 LIMIT 1")
        };
        if let Ok(root) = conn.query_row(&sql, [&project_id], |row| row.get::<_, String>(0))
            && !root.trim().is_empty()
        {
            return Some(root);
        }
    }
    None
}

fn projection_ms(raw: &str) -> Option<i64> {
    raw.trim()
        .parse()
        .ok()
        .or_else(|| crate::parse_iso_utc_ms(raw))
}

fn human_turn_starts(conn: &Connection, thread_id: &str) -> Vec<i64> {
    // Filter notifications before LIMIT so they cannot displace real prompts.
    let Ok(mut stmt) = conn.prepare(
        "SELECT CAST(created_at AS TEXT) FROM orchestration_v2_projection_messages
         WHERE thread_id = ?1 AND role = 'user' AND created_at IS NOT NULL
           AND CASE WHEN json_valid(payload_json) THEN
             COALESCE(json_extract(payload_json, '$.createdBy'), '') != 'agent'
             AND COALESCE(json_type(payload_json, '$.delegatedCompletion'), 'null') IN ('null', 'false')
             AND ltrim(COALESCE(json_extract(payload_json, '$.text'), ''), char(9,10,11,12,13,32))
                 NOT GLOB 'Delegated task *'
           ELSE 1 END
         ORDER BY created_at DESC LIMIT 20",
    ) else {
        // Older projections have no message history to split into turns.
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([thread_id], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    let mut starts: Vec<_> = rows.flatten().filter_map(|s| projection_ms(&s)).collect();
    starts.sort_unstable_by(|a, b| b.cmp(a));
    starts
}

fn is_deliverable_ext(ext: &str) -> bool {
    matches!(
        ext,
        ".md"
            | ".markdown"
            | ".mdx"
            | ".txt"
            | ".rtf"
            | ".pdf"
            | ".doc"
            | ".docx"
            | ".xls"
            | ".xlsx"
            | ".csv"
            | ".tsv"
            | ".ppt"
            | ".pptx"
            | ".html"
            | ".htm"
            | ".svg"
            | ".png"
            | ".jpg"
            | ".jpeg"
            | ".webp"
            | ".gif"
            | ".mp4"
            | ".mov"
            | ".mp3"
            | ".wav"
            | ".zip"
            | ".dmg"
            | ".pkg"
    )
}

/// Read outputs across providers only after the board has verified the thread's workspace.
pub(super) fn read_t3_thread_deliverables(
    conn: &Connection,
    thread_id: &str,
    project_root: &Path,
    home_dir: &Path,
) -> Vec<BoardArtifact> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT CASE WHEN json_valid(payload_json) THEN COALESCE(
             NULLIF(json_extract(payload_json, '$.fileName'), ''),
             NULLIF(json_extract(payload_json, '$.filePath'), ''),
             json_extract(payload_json, '$.path')) END, COALESCE(CAST(updated_at AS TEXT), '')
         FROM orchestration_v2_projection_turn_items
         WHERE type = 'file_change' AND (thread_id = ?1 OR thread_id IN (
             SELECT child_thread_id FROM orchestration_v2_projection_subagents
             WHERE thread_id = ?1 AND child_thread_id IS NOT NULL AND child_thread_id <> ''
         ))
         ORDER BY updated_at DESC, ordinal DESC LIMIT 300",
    ) else {
        // Older projections can lack either table.
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([thread_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return Vec::new();
    };
    let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(project_root) else {
        return Vec::new();
    };
    let anchor = project_root.starts_with(home_dir).then_some(home_dir);
    let starts = human_turn_starts(conn, thread_id);
    let mut changes: Vec<_> = rows
        .flatten()
        .map(|(raw, at)| (projection_ms(&at), raw, at))
        .collect();
    // Normalize mixed ISO and epoch times while retaining ordinal order for ties.
    if !starts.is_empty() {
        changes.sort_by_key(|(ms, _, _)| std::cmp::Reverse(*ms));
    }
    let mut lower_bound = starts.last().copied();
    let mut seen = HashSet::new();
    let mut artifacts = Vec::new();
    for (ms, raw, updated_at) in changes {
        // Undated changes sort last and cannot be attributed to a known turn.
        if ms < lower_bound {
            break;
        }
        if raw.is_empty() || raw.contains(['\0', '\\']) {
            continue;
        }
        // Joining an absolute path replaces the base. Check containment before
        // any filesystem lookup, and never canonicalize away parent traversals.
        let path: PathBuf = project_root.join(raw).components().collect();
        if !path.starts_with(project_root)
            || path
                .iter()
                .any(|s| s == ".." || s.eq_ignore_ascii_case(".git"))
            || !seen.insert(path.clone())
        {
            continue;
        }
        // Avoid filesystem probes for source and configuration changes.
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_deliverable_ext(&format!(".{}", ext.to_ascii_lowercase())) {
            continue;
        }
        let Some(mut item) = listed_artifact(&guard, project_root, &path, anchor) else {
            continue;
        };
        if item.is_directory {
            continue;
        }
        // Only a verified output can switch the board to a newer turn.
        if artifacts.is_empty() {
            lower_bound = starts.iter().copied().find(|&start| Some(start) <= ms);
        }
        if !updated_at.is_empty() {
            item.updated_at = updated_at;
        }
        artifacts.push(item);
        if artifacts.len() == 15 {
            break;
        }
    }
    artifacts
}

/// Only active main threads can publish a project-visible Connect mirror.
pub(super) fn mirror_roots(conn: &Connection, tid: &str) -> Option<(String, String)> {
    let (table, modern) = pick_threads_table(conn)?;
    let columns = table_columns(conn, table);
    let payload = if columns.contains("payload_json") {
        "payload_json"
    } else {
        "NULL"
    };
    let active = if columns.contains("deleted_at") {
        " AND deleted_at IS NULL"
    } else {
        ""
    };
    let parent = if !modern || columns.contains("parent_thread_id") {
        " AND parent_thread_id IS NULL"
    } else {
        ""
    };
    let raw: Option<String> = conn
        .query_row(
            &format!("SELECT {payload} FROM {table} WHERE thread_id=?1{active}{parent} LIMIT 1"),
            [tid],
            |r| r.get(0),
        )
        .ok()?;
    let data: Value = serde_json::from_str(raw.as_deref().unwrap_or("{}")).ok()?;
    if modern && data.pointer("/lineage/parentThreadId") != Some(&Value::Null) {
        return None;
    }
    let subagents = "orchestration_v2_projection_subagents";
    if table_columns(conn, subagents).contains("child_thread_id")
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE child_thread_id=?1)",
            [tid], |row| row.get::<_, bool>(0),
        ).ok()?
    {
        return None;
    }
    let workspace = lookup_thread_workspace_root(conn, tid)?;
    let cwd = match data.get("worktreePath") {
        None | Some(Value::Null) => workspace.clone(),
        Some(value) => value.as_str()?.to_owned(),
    };
    Some((workspace, cwd))
}

pub(super) fn resolve_current_thread(
    conn: &Connection,
    thread_id: &str,
    project_root: &str,
) -> (String, String) {
    let Some((table, modern)) = pick_threads_table(conn) else {
        return (thread_id.to_owned(), String::new());
    };
    if !thread_id.is_empty() {
        if let Ok((tid, title)) = conn.query_row(
            &format!(
                "SELECT thread_id, COALESCE(title, '') FROM {table} WHERE thread_id = ?1 LIMIT 1"
            ),
            [thread_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ) {
            return (tid, title);
        }
        return (thread_id.to_owned(), String::new());
    }
    if !project_root.is_empty() {
        if modern && table_exists(conn, "projection_projects") {
            let sql = format!(
                "SELECT t.thread_id, COALESCE(t.title, '') \
                 FROM {table} t \
                 JOIN projection_projects p ON t.project_id = p.project_id \
                 WHERE t.deleted_at IS NULL AND p.workspace_root = ?1 AND p.deleted_at IS NULL \
                 ORDER BY t.updated_at DESC LIMIT 1"
            );
            if let Ok(pair) = conn.query_row(&sql, [project_root], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            }) {
                return pair;
            }
        }
        return (String::new(), String::new());
    }
    let cols = table_columns(conn, table);
    let parent_filter = if cols.contains("parent_thread_id") {
        " AND parent_thread_id IS NULL"
    } else {
        ""
    };
    let sql = format!(
        "SELECT thread_id, COALESCE(title, '') FROM {table} WHERE deleted_at IS NULL{parent_filter} ORDER BY updated_at DESC LIMIT 1"
    );
    conn.query_row(&sql, [], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })
    .unwrap_or_default()
}

fn is_known_plan_tool_namespace(ns: &str) -> bool {
    let low = ns.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "t3_hub" | "t3-hub" | "t3_code" | "t3-code" | "briking_t3_hub" | "briking-t3-hub"
    )
}

fn first_nonempty_str<'a>(values: &[Option<&'a str>]) -> &'a str {
    values
        .iter()
        .copied()
        .flatten()
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn read_thread_plan_update_items(
    conn: &Connection,
    thread_id: &str,
    project_root: Option<&str>,
) -> Option<PlanCandidate> {
    static QUALIFIED_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static MCP_SOURCE_RE: OnceLock<Option<Regex>> = OnceLock::new();

    const TABLE: &str = "orchestration_v2_projection_turn_items";
    if thread_id.is_empty() || !table_exists(conn, TABLE) {
        return None;
    }
    let cols = table_columns(conn, TABLE);
    if !cols.contains("thread_id") || !cols.contains("payload_json") {
        return None;
    }

    let type_expr = if cols.contains("type") {
        "COALESCE(type, '')"
    } else {
        "''"
    };
    let status_expr = if cols.contains("status") {
        "COALESCE(status, '')"
    } else {
        "''"
    };
    let updated_expr = if cols.contains("updated_at") {
        "COALESCE(updated_at, '')"
    } else {
        "''"
    };
    let ordinal_expr = if cols.contains("ordinal") {
        "ordinal"
    } else {
        "NULL"
    };
    let parent_expr = if cols.contains("parent_item_id") {
        "COALESCE(parent_item_id, '')"
    } else {
        "''"
    };
    let by_type = if cols.contains("type") {
        " AND type IN ('mcp_tool_call', 'dynamic_tool', 'dynamic_tool_call', 'tool_call')"
    } else {
        ""
    };
    let sql = format!(
        "SELECT payload_json, {type_expr}, {status_expr}, {updated_expr}, {ordinal_expr}, {parent_expr} \
         FROM {TABLE} \
         WHERE thread_id = ?1{by_type} AND instr(payload_json, 'plan_update') > 0"
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let rows = stmt
        .query_map([thread_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .ok()?;

    let tool_types = [
        "mcp_tool_call",
        "dynamic_tool",
        "dynamic_tool_call",
        "tool_call",
    ];
    let completed_statuses = ["completed", "succeeded", "success", "done"];
    let qualified_re = QUALIFIED_RE
        .get_or_init(|| Regex::new(r"^(?:mcp__(.+)__plan_update|([\w.-]+)\.plan_update)$").ok())
        .as_ref();
    let mcp_source_re = MCP_SOURCE_RE
        .get_or_init(|| Regex::new(r"^mcp:([\w.-]+)$").ok())
        .as_ref();

    let mut newest: Option<(PlanCandidate, i64, i64)> = None;
    for (payload_json, row_type, row_status, row_updated, row_ordinal, row_parent) in rows.flatten()
    {
        let Ok(item) = serde_json::from_str::<Value>(&payload_json) else {
            continue;
        };
        let Some(item_obj) = item.as_object() else {
            continue;
        };
        let item_type = item_obj
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(row_type.as_str());
        if !tool_types.contains(&item_type) {
            continue;
        }
        if !row_type.is_empty() && row_type != item_type {
            continue;
        }
        if !row_parent.is_empty()
            || item_obj
                .get("parentItemId")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        {
            continue;
        }
        if let Some(itid) = item_obj.get("threadId").and_then(Value::as_str)
            && !itid.is_empty()
            && itid != thread_id
        {
            continue;
        }

        let name = first_nonempty_str(&[
            item_obj.get("toolName").and_then(Value::as_str),
            item_obj.get("tool").and_then(Value::as_str),
            item_obj.get("name").and_then(Value::as_str),
        ]);
        let server = first_nonempty_str(&[
            item_obj.get("serverName").and_then(Value::as_str),
            item_obj.get("server").and_then(Value::as_str),
        ]);
        let qualified_ns = qualified_re
            .and_then(|re| re.captures(name))
            .and_then(|caps| caps.get(1).or_else(|| caps.get(2)))
            .map(|m| m.as_str())
            .unwrap_or("");
        let mcp_source_key = item_obj
            .get("toolSource")
            .and_then(Value::as_object)
            .filter(|ts| ts.get("kind").and_then(Value::as_str) == Some("integration"))
            .and_then(|ts| ts.get("key").and_then(Value::as_str))
            .unwrap_or("");
        let source_ns = mcp_source_re
            .and_then(|re| re.captures(mcp_source_key))
            .and_then(|caps| caps.get(1))
            .map(|m| m.as_str())
            .unwrap_or("");

        let mut ns_set: HashSet<String> = HashSet::new();
        for ns in [qualified_ns, server, source_ns] {
            if !ns.is_empty() {
                ns_set.insert(ns.to_ascii_lowercase());
            }
        }
        if ns_set.len() > 1 {
            continue;
        }
        let namespace = first_nonempty_str(&[
            (!qualified_ns.is_empty()).then_some(qualified_ns),
            (!server.is_empty()).then_some(server),
            (!source_ns.is_empty()).then_some(source_ns),
        ]);
        let is_plan_tool = (!qualified_ns.is_empty() || name == "plan_update")
            && is_known_plan_tool_namespace(namespace);
        let status = first_nonempty_str(&[
            item_obj.get("status").and_then(Value::as_str),
            (!row_status.is_empty()).then_some(row_status.as_str()),
        ])
        .trim()
        .to_ascii_lowercase();
        let row_status_low = row_status.trim().to_ascii_lowercase();
        let is_error = item_obj
            .get("output")
            .and_then(|o| o.get("isError"))
            .and_then(Value::as_bool)
            == Some(true);
        if !is_plan_tool
            || !completed_statuses.contains(&status.as_str())
            || (!row_status_low.is_empty()
                && !completed_statuses.contains(&row_status_low.as_str()))
            || is_error
        {
            continue;
        }

        let Some(args) = item_obj
            .get("input")
            .or_else(|| item_obj.get("arguments"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        if let Some(atid) = args.get("threadId").and_then(Value::as_str)
            && !atid.is_empty()
            && atid != thread_id
        {
            continue;
        }
        if let Some(aroot) = args.get("projectRoot").and_then(Value::as_str)
            && !aroot.is_empty()
        {
            let matches_root = project_root.is_some_and(|r| same_project(r, aroot));
            if !matches_root {
                continue;
            }
        }

        let cleared = args.get("clear").and_then(Value::as_bool) == Some(true);
        let steps = if cleared {
            Vec::new()
        } else {
            let Some(raw_steps) = args.get("steps").and_then(Value::as_array) else {
                continue;
            };
            let mut parsed = Vec::new();
            for (i, step) in raw_steps.iter().enumerate() {
                let Some(text) = step.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if text.trim().is_empty() {
                    continue;
                }
                let Some(st_raw) = step.get("status").and_then(Value::as_str) else {
                    continue;
                };
                let step_id = step
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("step-{}", i + 1));
                parsed.push(PlanStep {
                    id: step_id,
                    text: text.to_owned(),
                    status: normalize_step_status(st_raw),
                    note: None,
                    duration_ms: None,
                });
            }
            if parsed.is_empty() {
                continue;
            }
            parsed
        };

        let updated_at = first_nonempty_str(&[
            (!row_updated.is_empty()).then_some(row_updated.as_str()),
            item_obj.get("updatedAt").and_then(Value::as_str),
            item_obj.get("completedAt").and_then(Value::as_str),
            item_obj.get("startedAt").and_then(Value::as_str),
        ])
        .to_owned();
        let call_time_raw = first_nonempty_str(&[
            item_obj.get("startedAt").and_then(Value::as_str),
            (!updated_at.is_empty()).then_some(updated_at.as_str()),
        ]);
        let call_time = crate::parse_iso_utc_ms(call_time_raw).unwrap_or(0);
        let ordinal = row_ordinal
            .or_else(|| item_obj.get("ordinal").and_then(Value::as_i64))
            .unwrap_or(0);

        let candidate = PlanCandidate {
            steps,
            title: args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            background: args
                .get("background")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            plan_markdown: String::new(),
            plan_status: String::new(),
            plan_read_error: String::new(),
            updated_at,
            source: "t3-mcp-plan-update".to_owned(),
            plan_revision: String::new(),
            cleared,
            artifacts: Vec::new(),
        };

        let replace = match &newest {
            None => true,
            Some((prev, prev_time, prev_ord)) => {
                call_time > *prev_time
                    || (call_time == *prev_time
                        && (ordinal > *prev_ord
                            || (ordinal == *prev_ord && candidate.cleared && !prev.cleared)))
            }
        };
        if replace {
            newest = Some((candidate, call_time, ordinal));
        }
    }

    newest.map(|(c, _, _)| c)
}

pub(super) fn read_t3_native_plan(
    conn: &Connection,
    thread_id: &str,
    project_root: Option<&str>,
) -> Option<PlanCandidate> {
    let tool_plan = read_thread_plan_update_items(conn, thread_id, project_root);
    if !table_exists(conn, "orchestration_v2_projection_plans") {
        return tool_plan;
    }

    let plan_cols = table_columns(conn, "orchestration_v2_projection_plans");
    let item_cols = if table_exists(conn, "orchestration_v2_projection_turn_items") {
        table_columns(conn, "orchestration_v2_projection_turn_items")
    } else {
        HashSet::new()
    };
    let has_turn_items = plan_cols.contains("plan_id")
        && item_cols.contains("thread_id")
        && item_cols.contains("type")
        && item_cols.contains("updated_at")
        && item_cols.contains("payload_json");

    let sql = if has_turn_items {
        "SELECT p.kind, COALESCE(p.status, ''), p.payload_json, \
                COALESCE(MAX(i.updated_at), '') AS item_updated_at \
         FROM orchestration_v2_projection_plans p \
         LEFT JOIN orchestration_v2_projection_turn_items i \
           ON i.thread_id = p.thread_id AND i.type = p.kind \
          AND CASE WHEN json_valid(i.payload_json) \
                   THEN json_extract(i.payload_json, '$.planId') END = p.plan_id \
         WHERE p.thread_id = ?1 GROUP BY p.rowid ORDER BY p.rowid DESC"
    } else {
        "SELECT kind, COALESCE(status, ''), payload_json, '' \
         FROM orchestration_v2_projection_plans \
         WHERE thread_id = ?1 ORDER BY rowid DESC"
    };

    let Ok(mut stmt) = conn.prepare(sql) else {
        return tool_plan;
    };
    let Ok(rows) = stmt.query_map([thread_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return tool_plan;
    };

    let mut best: Option<PlanCandidate> = tool_plan;
    for row in rows.flatten() {
        let (kind, status, payload_json, item_updated_at) = row;
        let Ok(payload) = serde_json::from_str::<Value>(&payload_json) else {
            continue;
        };
        if status == "superseded"
            || payload.get("status").and_then(Value::as_str) == Some("superseded")
        {
            continue;
        }
        let raw_steps = payload
            .get("steps")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let plan_markdown = if kind == "proposed_plan" {
            payload
                .get("markdown")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        } else {
            String::new()
        };
        if raw_steps.is_empty() && plan_markdown.trim().is_empty() {
            continue;
        }
        let steps: Vec<PlanStep> = raw_steps
            .iter()
            .enumerate()
            .map(|(i, s)| PlanStep {
                id: s
                    .get("id")
                    .or_else(|| s.get("stepId"))
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("step-{}", i + 1)),
                text: s
                    .get("text")
                    .or_else(|| s.get("title"))
                    .or_else(|| s.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                status: normalize_step_status(
                    s.get("status").and_then(Value::as_str).unwrap_or("pending"),
                ),
                note: s
                    .get("note")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                    .map(ToOwned::to_owned),
                duration_ms: s.get("durationMs").and_then(Value::as_u64),
            })
            .collect();

        let updated_at = if !item_updated_at.is_empty() {
            item_updated_at
        } else {
            payload
                .get("updatedAt")
                .or_else(|| payload.get("updated_at"))
                .or_else(|| payload.get("createdAt"))
                .or_else(|| payload.get("created_at"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let candidate = PlanCandidate {
            steps,
            title: String::new(),
            background: payload
                .get("explanation")
                .or_else(|| payload.get("background"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            plan_markdown,
            plan_status: if !status.is_empty() {
                status
            } else {
                payload
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            },
            plan_read_error: String::new(),
            updated_at,
            source: "t3-native".to_owned(),
            plan_revision: String::new(),
            cleared: false,
            artifacts: Vec::new(),
        };
        let replace = match &best {
            None => true,
            Some(prev) => {
                candidate.freshness_score().unwrap_or(i64::MIN)
                    > prev.freshness_score().unwrap_or(i64::MIN)
            }
        };
        if replace {
            best = Some(candidate);
        }
    }
    best
}

pub(super) fn read_t3_subagents(
    conn: &Connection,
    thread_id: &str,
    now_ms: u64,
) -> Vec<SubagentSummary> {
    if !table_exists(conn, "orchestration_v2_projection_subagents") {
        return Vec::new();
    }
    let cols = table_columns(conn, "orchestration_v2_projection_subagents");
    if !cols.contains("subagent_id") || !cols.contains("thread_id") || !cols.contains("status") {
        return Vec::new();
    }
    let child_expr = if cols.contains("child_thread_id") {
        "COALESCE(child_thread_id, subagent_id)"
    } else {
        "subagent_id"
    };
    let payload_expr = if cols.contains("payload_json") {
        "COALESCE(payload_json, '{}')"
    } else {
        "'{}'"
    };
    let started_expr = if cols.contains("started_at") {
        "COALESCE(started_at, '')"
    } else {
        "''"
    };
    let updated_expr = if cols.contains("updated_at") {
        "COALESCE(updated_at, '')"
    } else {
        "''"
    };
    let sql = format!(
        "SELECT {child_expr}, COALESCE(status, 'unknown'), {started_expr}, {updated_expr}, {payload_expr} \
         FROM orchestration_v2_projection_subagents WHERE thread_id = ?1"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([thread_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    }) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (child, raw_status, started_at, updated_at, payload_str) in rows.flatten() {
        let payload = serde_json::from_str::<Value>(&payload_str).unwrap_or(Value::Null);
        let title = payload
            .get("title")
            .or_else(|| payload.get("model"))
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| child.clone());
        let elapsed_sec = compute_elapsed_sec(&started_at, &updated_at, now_ms);
        out.push(SubagentSummary {
            thread_id: child,
            title,
            status: normalize_step_status(&raw_status),
            raw_status,
            provider_instance_id: payload
                .get("providerInstanceId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            model: payload
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            created_at: started_at,
            updated_at,
            elapsed_sec,
        });
    }
    out
}

pub(super) fn read_thread_native_ids(conn: &Connection, thread_id: &str) -> Vec<String> {
    let mut ids = vec![thread_id.to_owned()];
    if !table_exists(conn, "orchestration_v2_projection_provider_threads") {
        return ids;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT COALESCE(payload_json, '{}') FROM orchestration_v2_projection_provider_threads WHERE thread_id = ?1",
    ) else {
        return ids;
    };
    if let Ok(rows) = stmt.query_map([thread_id], |row| row.get::<_, String>(0)) {
        for payload_str in rows.flatten() {
            if let Ok(val) = serde_json::from_str::<Value>(&payload_str)
                && let Some(nid) = val
                    .get("nativeThreadRef")
                    .and_then(|v| v.get("nativeId"))
                    .and_then(Value::as_str)
                && !nid.is_empty()
                && !ids.iter().any(|x| x == nid)
            {
                ids.push(nid.to_owned());
            }
        }
    }
    ids
}
