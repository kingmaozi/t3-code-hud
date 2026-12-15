//! Only locally registered host sessions may be read. The tool accepts a
//! literal query, never a filename. Registration is deliberately out of band.
//! memory-access.json must enable transcriptSearchEnabled and specify
//! transcriptSessions entries containing host, sessionId, projectRoot and
//! worktreeId. T3 uses transcripts/<sessionId>.jsonl under the Hub. Codex and
//! Claude also require hostRelativeFile under their fixed session directories.
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use t3_core::{
    SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, contains_secret, normalize_space,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    project_root: String,
    query: String,
    limit: Option<u8>,
}

fn denied() -> T3Error {
    T3Error::Protocol("Transcript search disabled. Enable transcriptSearchEnabled and register project sessions in memory-access.json locally.".into())
}

pub(crate) fn search(
    hub: Option<&Path>,
    identity: &VerifiedProjectIdentity,
    args: &Value,
) -> T3Result<Value> {
    let q: Query = serde_json::from_value(args.clone())
        .map_err(|_| T3Error::Protocol("only projectRoot, query and limit are accepted".into()))?;
    let needle = q.query.trim().to_lowercase();
    if needle.is_empty()
        || needle.len() > 512
        || Path::new(&q.project_root) != identity.canonical_root()
    {
        return Err(T3Error::Protocol("invalid query or project".into()));
    }
    let hub = hub.ok_or_else(denied)?;
    let guard = SafePathGuard::open_existing_dir_no_follow(hub).map_err(|_| denied())?;
    let bytes = guard
        .read_regular_limited("memory-access.json", 65536)
        .map_err(|_| denied())?;
    let access: Value = serde_json::from_slice(&bytes).map_err(|_| denied())?;
    if access["transcriptSearchEnabled"] != true || access["enabled"] != true {
        return Err(denied());
    }
    let sessions = access["transcriptSessions"].as_array().ok_or_else(denied)?;
    let root = identity.canonical_root().to_string_lossy();
    let wid = &identity.worktree().worktree_id;
    let limit = usize::from(q.limit.unwrap_or(5).clamp(1, 20));
    let mut items = Vec::new();
    let mut budget = 32 * 1024 * 1024;
    for s in sessions
        .iter()
        .filter(|s| s["projectRoot"] == root.as_ref() && s["worktreeId"] == *wid)
        .take(32)
    {
        identity.verify_unchanged()?;
        let Some(id) = s["sessionId"].as_str().filter(|v| {
            !v.is_empty()
                && v.len() <= 128
                && !contains_secret(v)
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }) else {
            continue;
        };
        let Some(host) = s["host"].as_str() else {
            continue;
        };
        let Ok(blob) = (match host {
            "t3" => guard.read_regular_limited(
                format!("transcripts/{id}.jsonl"),
                budget.min(8 * 1024 * 1024),
            ),
            "claude" | "codex" => {
                let Some(home) = hub
                    .parent()
                    .filter(|p| p.file_name() == Some(std::ffi::OsStr::new(".t3")))
                    .and_then(Path::parent)
                else {
                    continue;
                };
                let Ok(home) = SafePathGuard::open_existing_dir_no_follow(home) else {
                    continue;
                };
                let Some(rel) = s["hostRelativeFile"].as_str().filter(|r| {
                    r.ends_with(&format!("{id}.jsonl"))
                        && r.split('/').all(|p| !matches!(p, "" | "." | ".."))
                        && !r.contains('\\')
                }) else {
                    continue;
                };
                let base = if host == "claude" {
                    ".claude/projects"
                } else {
                    ".codex/sessions"
                };
                home.read_regular_limited(format!("{base}/{rel}"), budget.min(8 * 1024 * 1024))
            }
            _ => continue,
        }) else {
            continue;
        };
        budget = budget.saturating_sub(blob.len() as u64);
        let Ok(text) = std::str::from_utf8(&blob) else {
            continue;
        };
        let mut pending = Vec::new();
        let mut matched = false;
        let mut invalid = false;
        for (line, raw) in text.lines().enumerate() {
            if raw.is_empty() {
                continue;
            }
            let Ok(row) = serde_json::from_str::<Value>(raw) else {
                invalid = true;
                break;
            };
            if host == "codex" && row["type"] == "session_meta" && row["payload"]["id"] != id {
                invalid = true;
                break;
            }
            for meta in [Some(&row), row.get("payload"), row.get("message")]
                .into_iter()
                .flatten()
            {
                for key in ["projectRoot", "cwd"] {
                    if let Some(path) = meta.get(key) {
                        if path != root.as_ref() {
                            invalid = true;
                        } else if meta.get("worktreeId").is_some() || host != "t3" {
                            matched = true
                        }
                    }
                }
                if meta.get("worktreeId").is_some_and(|v| v != wid)
                    || meta.get("sessionId").is_some_and(|v| v != id)
                {
                    invalid = true
                }
            }
            if invalid {
                break;
            }
            if raw.len() > 65536 || pending.len() + items.len() >= limit {
                continue;
            }
            if let Some((role, excerpt)) = excerpt(&row, &needle) {
                pending.push(
                    json!({"host":host,"sessionId":id,"line":line+1,"role":role,"excerpt":excerpt}),
                );
            }
        }
        if matched && !invalid {
            items.extend(pending)
        }
        if items.len() >= limit || budget == 0 {
            break;
        }
    }
    identity.verify_unchanged()?;
    Ok(json!({"ok":true,"items":items}))
}

fn excerpt<'a>(row: &'a Value, needle: &str) -> Option<(&'a str, String)> {
    if !matches!(
        row.get("type").and_then(Value::as_str),
        None | Some("user" | "assistant" | "message" | "response_item")
    ) {
        return None;
    }
    let msg = row
        .get("message")
        .or_else(|| row.get("payload"))
        .unwrap_or(row);
    if !matches!(
        msg.get("type").and_then(Value::as_str),
        None | Some("message" | "user" | "assistant")
    ) {
        return None;
    }
    let role = msg["role"].as_str()?;
    if !matches!(role, "user" | "assistant") || row.get("role").is_some_and(|r| r != role) {
        return None;
    }
    let text = match &msg["content"] {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| {
                matches!(
                    b["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                )
            })
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let lower = text.to_lowercase();
    if contains_secret(&text)
        || [
            "<think",
            "</think",
            "<reason",
            "</reason",
            "<system",
            "redacted_thinking",
            "<analysis",
            "<tool",
            "api_key",
            "api-key",
            "authorization:",
            "bearer ",
        ]
        .iter()
        .any(|s| lower.contains(s))
    {
        return None;
    }
    let pos = lower.find(needle)?;
    let offset = lower[..pos].chars().count().saturating_sub(90);
    let excerpt = normalize_space(&text.chars().skip(offset).take(320).collect::<String>());
    (!contains_secret(&excerpt)).then_some((role, excerpt))
}
