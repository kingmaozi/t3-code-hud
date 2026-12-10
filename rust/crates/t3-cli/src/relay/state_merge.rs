//! Task state merging and atomic locked persistence for `t3-hub relay`.

use super::RelayError;
use super::policy::json_as_int;
use super::transport::{compare_slack_ts, normalize_slack_ts};
use super::util::{
    format_iso_utc, now_millis, parse_iso_utc, resolve_dot_cli, resolve_ledger_path,
    resolve_lock_path, resolve_policy_path, resolve_state_dir, with_state_lock, write_json_atomic,
};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub struct RelayPaths {
    pub policy_path: PathBuf,
    pub state_dir: PathBuf,
    pub ledger_path: PathBuf,
    pub lock_path: PathBuf,
    pub dot_cli: Option<PathBuf>,
}

impl RelayPaths {
    pub fn from_env() -> Self {
        Self {
            policy_path: resolve_policy_path(),
            state_dir: resolve_state_dir(),
            ledger_path: resolve_ledger_path(),
            lock_path: resolve_lock_path(),
            dot_cli: resolve_dot_cli(),
        }
    }
}

pub fn task_state_lock_path(state_path: &Path) -> PathBuf {
    let mut os = state_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

fn merge_ordered_entries<F>(disk: Option<&Value>, local: Option<&Value>, key_fn: F) -> Vec<Value>
where
    F: Fn(&Value) -> String,
{
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for arr_opt in [disk, local] {
        if let Some(arr) = arr_opt.and_then(Value::as_array) {
            for item in arr {
                if !item.is_object() {
                    continue;
                }
                if seen.insert(key_fn(item)) {
                    merged.push(item.clone());
                }
            }
        }
    }
    merged.sort_by(|a, b| {
        match (
            a.get("ts").and_then(normalize_slack_ts),
            b.get("ts").and_then(normalize_slack_ts),
        ) {
            (Some(ta), Some(tb)) => compare_slack_ts(&ta, &tb),
            _ => Ordering::Equal,
        }
    });
    merged
}

fn merge_message_buffers(disk: Option<&Value>, local: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let mut keys = HashSet::new();
    if let Some(m) = disk.and_then(Value::as_object) {
        keys.extend(m.keys().cloned());
    }
    if let Some(m) = local.and_then(Value::as_object) {
        keys.extend(m.keys().cloned());
    }
    for k in keys {
        let a = disk.and_then(|d| d.get(&k)).filter(|v| v.is_object());
        let b = local.and_then(|l| l.get(&k)).filter(|v| v.is_object());
        match (a, b) {
            (None, Some(bv)) => {
                out.insert(k, bv.clone());
            }
            (Some(av), None) => {
                out.insert(k, av.clone());
            }
            (Some(av), Some(bv)) => {
                let mut merged = av.as_object().cloned().unwrap_or_default();
                if let Some(bm) = bv.as_object() {
                    for (bk, bval) in bm {
                        merged.insert(bk.clone(), bval.clone());
                    }
                }
                let a_text = av.get("text").and_then(Value::as_str).unwrap_or("");
                let b_text = bv.get("text").and_then(Value::as_str).unwrap_or("");
                let win_text = if b_text.len() >= a_text.len() {
                    b_text
                } else {
                    a_text
                };
                let a_cls = av
                    .get("lastClassifiedText")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let b_cls = bv
                    .get("lastClassifiedText")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let win_cls = if b_cls.len() >= a_cls.len() {
                    bv.get("lastClassifiedText").cloned().unwrap_or(Value::Null)
                } else {
                    av.get("lastClassifiedText").cloned().unwrap_or(Value::Null)
                };
                merged.insert("text".to_owned(), json!(win_text));
                merged.insert("lastClassifiedText".to_owned(), win_cls);
                out.insert(k, Value::Object(merged));
            }
            (None, None) => {}
        }
    }
    out
}

pub fn merge_task_state(disk_state: Option<&Value>, local_state: &Value, is_write: bool) -> Value {
    let mut merged = disk_state
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(local_obj) = local_state.as_object() {
        for (k, v) in local_obj {
            merged.insert(k.clone(), v.clone());
        }
    }

    let d_bind = disk_state
        .and_then(|d| d.get("binding"))
        .and_then(Value::as_object);
    let l_bind = local_state.get("binding").and_then(Value::as_object);
    if d_bind.is_some() || l_bind.is_some() {
        let mut bm = l_bind.cloned().unwrap_or_default();
        if let Some(db) = d_bind {
            for (k, v) in db {
                bm.insert(k.clone(), v.clone());
            }
        }
        let conv = d_bind
            .and_then(|b| b.get("conversationId"))
            .filter(|v| !v.is_null())
            .or_else(|| {
                l_bind
                    .and_then(|b| b.get("conversationId"))
                    .filter(|v| !v.is_null())
            })
            .cloned()
            .unwrap_or(Value::Null);
        bm.insert("conversationId".to_owned(), conv);
        merged.insert("binding".to_owned(), Value::Object(bm));
    }

    let msgs = merge_ordered_entries(
        disk_state.and_then(|d| d.get("messages")),
        local_state.get("messages"),
        |m| {
            format!(
                "{}::{}::{}",
                m.get("ts").and_then(normalize_slack_ts).unwrap_or_default(),
                m.get("kind").and_then(Value::as_str).unwrap_or(""),
                m.get("text").and_then(Value::as_str).unwrap_or("")
            )
        },
    );
    let clss = merge_ordered_entries(
        disk_state.and_then(|d| d.get("classifications")),
        local_state.get("classifications"),
        |c| {
            format!(
                "{}::{}::{}",
                c.get("ts").and_then(normalize_slack_ts).unwrap_or_default(),
                c.get("kind").and_then(Value::as_str).unwrap_or(""),
                c.get("preview").and_then(Value::as_str).unwrap_or("")
            )
        },
    );

    let mut best_ts: Option<String> = disk_state
        .and_then(|d| d.get("lastTs"))
        .and_then(normalize_slack_ts);
    if let Some(lt) = local_state.get("lastTs").and_then(normalize_slack_ts)
        && best_ts
            .as_deref()
            .is_none_or(|b| compare_slack_ts(&lt, b) == Ordering::Greater)
    {
        best_ts = Some(lt);
    }
    for m in &msgs {
        if let Some(mt) = m.get("ts").and_then(normalize_slack_ts)
            && best_ts
                .as_deref()
                .is_none_or(|b| compare_slack_ts(&mt, b) == Ordering::Greater)
        {
            best_ts = Some(mt);
        }
    }
    if let Some(ts) = best_ts {
        merged.insert("lastTs".to_owned(), json!(ts));
    }

    merged.insert("messages".to_owned(), Value::Array(msgs));
    merged.insert("classifications".to_owned(), Value::Array(clss));
    merged.insert(
        "messageBuffers".to_owned(),
        Value::Object(merge_message_buffers(
            disk_state.and_then(|d| d.get("messageBuffers")),
            local_state.get("messageBuffers"),
        )),
    );

    if is_write {
        let d_wd = disk_state
            .and_then(|d| d.get("writeDeadlineAt"))
            .and_then(Value::as_str)
            .and_then(parse_iso_utc);
        let l_wd = local_state
            .get("writeDeadlineAt")
            .and_then(Value::as_str)
            .and_then(parse_iso_utc);
        let locked = match (d_wd, l_wd) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        if let Some(ms) = locked {
            let iso = format_iso_utc(ms);
            merged.insert("writeDeadlineAt".to_owned(), json!(iso));
            merged.insert("deadlineAt".to_owned(), json!(ms));
            merged.insert("deadlineAtIso".to_owned(), json!(iso));
        }
    } else {
        let parse_dead = |v: &Value| {
            v.get("deadlineAt").and_then(json_as_int).or_else(|| {
                v.get("deadlineAtIso")
                    .and_then(Value::as_str)
                    .and_then(parse_iso_utc)
            })
        };
        let best = disk_state
            .and_then(parse_dead)
            .unwrap_or(0)
            .max(parse_dead(local_state).unwrap_or(0));
        if best > 0 {
            merged.insert("deadlineAt".to_owned(), json!(best));
            merged.insert("deadlineAtIso".to_owned(), json!(format_iso_utc(best)));
        }
    }

    if let Some(df) = disk_state
        .and_then(|d| d.get("final"))
        .filter(|v| !v.is_null())
        && local_state.get("final").is_none_or(Value::is_null)
    {
        merged.insert("final".to_owned(), df.clone());
    }
    if let Some(drk) = disk_state
        .and_then(|d| d.get("expectedReceiptKey"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && local_state
            .get("expectedReceiptKey")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        merged.insert("expectedReceiptKey".to_owned(), json!(drk));
    }
    if let Some(di) = disk_state
        .and_then(|d| d.get("expectedIssueNumber"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        && local_state
            .get("expectedIssueNumber")
            .and_then(Value::as_u64)
            .is_none_or(|n| n == 0)
    {
        merged.insert("expectedIssueNumber".to_owned(), json!(di));
    }
    if let Some(dac) = disk_state
        .and_then(|d| d.get("issueAutoClose"))
        .filter(|v| v.is_object())
    {
        let local_ac = local_state.get("issueAutoClose").filter(|v| v.is_object());
        let disk_closed = dac.get("closed").and_then(Value::as_bool) == Some(true);
        let disk_closing = dac.get("status").and_then(Value::as_str) == Some("closing");
        let local_closed = local_ac
            .and_then(|v| v.get("closed"))
            .and_then(Value::as_bool)
            == Some(true);
        if (disk_closed && !local_closed) || (disk_closing && local_ac.is_none()) {
            merged.insert("issueAutoClose".to_owned(), dac.clone());
        }
    }
    if disk_state
        .and_then(|d| d.get("keepOpen"))
        .and_then(Value::as_bool)
        == Some(true)
        || local_state.get("keepOpen").and_then(Value::as_bool) == Some(true)
    {
        merged.insert("keepOpen".to_owned(), json!(true));
    }
    if disk_state
        .and_then(|d| d.get("fetchReceipt"))
        .and_then(Value::as_bool)
        == Some(true)
        || local_state.get("fetchReceipt").and_then(Value::as_bool) == Some(true)
    {
        merged.insert("fetchReceipt".to_owned(), json!(true));
    }
    merged.insert("updatedAt".to_owned(), json!(format_iso_utc(now_millis())));
    Value::Object(merged)
}

pub fn persist_task_state_merged(
    state_path: &Path,
    local_state: &mut Value,
    is_write: bool,
) -> Result<Value, RelayError> {
    let lock = task_state_lock_path(state_path);
    with_state_lock(&lock, || {
        let disk_state = fs::read_to_string(state_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let merged = merge_task_state(disk_state.as_ref(), local_state, is_write);
        write_json_atomic(state_path, &merged, 0o600)?;
        *local_state = merged.clone();
        Ok(merged)
    })
}
