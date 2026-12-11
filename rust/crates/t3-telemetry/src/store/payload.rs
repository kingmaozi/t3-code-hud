//! Payload parsing, driver resolution, AGY token adjustment, context-window estimation,
//! and JSON numeric coercion helpers for telemetry aggregation.

use super::types::ProviderTurnRow;
use crate::rates::OfficialRateCatalog;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

pub(super) fn adjust_agy_input_tokens(raw_input: u64, cached_read: u64, driver: &str) -> u64 {
    if driver == "antigravity" && raw_input >= cached_read.saturating_mul(2) {
        raw_input.saturating_sub(cached_read)
    } else {
        raw_input
    }
}

pub(super) fn latest_provider_turn_cache_rate(
    turn_rows: &[ProviderTurnRow],
    provider_thread_driver_by_id: &HashMap<String, String>,
    fallback_driver: Option<&str>,
) -> Option<f64> {
    for tr in turn_rows.iter().rev() {
        let Some(p) = parse_json_opt(tr.payload_json.as_deref()) else {
            continue;
        };
        let Some(u) = p.get("turnTokenUsage").and_then(Value::as_object) else {
            continue;
        };
        if u.get("usageStatus").and_then(Value::as_str) == Some("unavailable") {
            continue;
        }
        let Some(raw_inp) = u.get("inputTokens").and_then(val_finite_nonneg_u64) else {
            continue;
        };
        let Some(cr) = u.get("cachedInputTokens").and_then(val_finite_nonneg_u64) else {
            continue;
        };
        let drv = resolve_turn_driver(&p, provider_thread_driver_by_id)
            .or_else(|| fallback_driver.map(str::to_owned))
            .unwrap_or_default();
        let inp = adjust_agy_input_tokens(raw_inp, cr, &drv);
        if inp > 0 {
            return Some((cr.min(inp) as f64) / (inp as f64));
        }
    }
    None
}

pub(super) fn resolve_context_max(
    reported_max: Option<u64>,
    reported_source: Option<String>,
    catalog: Option<&OfficialRateCatalog>,
    model: Option<&str>,
    driver: Option<&str>,
) -> (Option<u64>, Option<String>) {
    if let Some(m) = reported_max {
        return (
            Some(m),
            reported_source.or_else(|| Some("reported".to_owned())),
        );
    }
    if let Some(cat) = catalog
        && let Some(cat_max) = cat.lookup_context_max(model, driver)
    {
        return (Some(cat_max), Some("local-catalog".to_owned()));
    }
    match driver {
        Some("antigravity") => {
            let mdl = model.unwrap_or("").to_lowercase();
            let is_claude = mdl.contains("opus")
                || mdl.contains("sonnet")
                || mdl.contains("haiku")
                || mdl.contains("claude");
            (
                Some(if is_claude { 1_000_000 } else { 1_048_576 }),
                Some("estimated".to_owned()),
            )
        }
        Some("muse") => (Some(1_007_997), Some("estimated".to_owned())),
        Some("acpRegistry_devin") => {
            let mdl = model.unwrap_or("").to_lowercase();
            if mdl.contains("swe-2") {
                (Some(262_000), Some("estimated".to_owned()))
            } else {
                (None, None)
            }
        }
        _ => (None, None),
    }
}

pub(super) fn record_agy_conv_profile(
    map: &mut BTreeMap<String, Option<String>>,
    conv_id: &str,
    profile: Option<&str>,
) {
    let candidate = profile.map(str::trim).filter(|s| !s.is_empty());
    match map.get_mut(conv_id) {
        Some(existing) => {
            let existing_is_specific = existing.as_deref().is_some_and(|p| p != "antigravity");
            if !existing_is_specific && let Some(p) = candidate {
                *existing = Some(p.to_owned());
            }
        }
        None => {
            map.insert(conv_id.to_owned(), candidate.map(str::to_owned));
        }
    }
}

pub(super) fn extract_agy_profile_id(payload: Option<&Value>) -> Option<String> {
    let p = payload?;
    let candidates = [
        p.get("providerProfileId").and_then(Value::as_str),
        p.get("profileId").and_then(Value::as_str),
        p.get("profile").and_then(Value::as_str),
        p.get("nativeThreadRef")
            .and_then(|r| r.get("providerProfileId"))
            .and_then(Value::as_str),
        p.get("nativeThreadRef")
            .and_then(|r| r.get("profile"))
            .and_then(Value::as_str),
        p.get("nativeThreadRef")
            .and_then(|r| r.get("providerInstanceId"))
            .and_then(Value::as_str),
        p.get("nativeTurnRef")
            .and_then(|r| r.get("providerProfileId"))
            .and_then(Value::as_str),
        p.get("nativeTurnRef")
            .and_then(|r| r.get("profile"))
            .and_then(Value::as_str),
        p.get("nativeTurnRef")
            .and_then(|r| r.get("providerInstanceId"))
            .and_then(Value::as_str),
        p.get("providerInstanceId").and_then(Value::as_str),
    ];
    let mut generic_seen = false;
    for raw in candidates.into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "antigravity" {
            generic_seen = true;
            continue;
        }
        return Some(trimmed.to_owned());
    }
    if generic_seen {
        Some("antigravity".to_owned())
    } else {
        None
    }
}

pub(super) fn extract_session_id_from_payload(payload: &Value) -> Option<&str> {
    payload
        .get("providerSessionId")
        .or_else(|| payload.get("provider_session_id"))
        .or_else(|| payload.get("sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn extract_turn_provider_thread_id<'a>(
    tr: &'a ProviderTurnRow,
    payload: Option<&'a Value>,
) -> Option<&'a str> {
    tr.provider_thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .and_then(|p| {
                    p.get("providerThreadId")
                        .or_else(|| p.get("provider_thread_id"))
                })
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

pub(super) fn extract_turn_provider_session_id<'a>(
    tr: &'a ProviderTurnRow,
    payload: Option<&'a Value>,
) -> Option<&'a str> {
    tr.provider_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| payload.and_then(extract_session_id_from_payload))
}

pub(super) fn extract_turn_dedup_id(
    tr: &ProviderTurnRow,
    payload: Option<&Value>,
) -> Option<String> {
    tr.provider_turn_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .and_then(|p| {
                    p.get("providerTurnId")
                        .or_else(|| p.get("turnId"))
                        .or_else(|| p.get("nativeTurnRef").and_then(|r| r.get("nativeId")))
                })
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_owned)
}

pub(super) fn extract_turn_native_session_ids(payload: &Value, driver: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut push_unique = |raw: &str| {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !ids.iter().any(|existing: &String| existing == trimmed) {
            ids.push(trimmed.to_owned());
        }
    };

    for field in [
        payload
            .get("nativeThreadRef")
            .and_then(|r| r.get("nativeId"))
            .and_then(Value::as_str),
        payload.get("nativeSessionId").and_then(Value::as_str),
        payload.get("nativeId").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    {
        push_unique(field);
        if driver == "antigravity"
            && let Some(prefix) = field.split(':').next()
        {
            push_unique(prefix);
        }
    }

    if let Some(turn_native) = payload
        .get("nativeTurnRef")
        .and_then(|r| r.get("nativeId"))
        .and_then(Value::as_str)
    {
        if driver == "antigravity" {
            if let Some(prefix) = turn_native.split(':').next() {
                push_unique(prefix);
            }
        } else if let Some((prefix, _)) = turn_native.split_once(':') {
            push_unique(prefix);
        }
    }

    ids
}

pub(super) fn normalize_effective_driver(
    driver: Option<&str>,
    provider_or_instance: Option<&str>,
) -> Option<String> {
    if driver == Some("acpRegistry")
        && let Some(p) = provider_or_instance
        && p.starts_with("acpRegistry_")
    {
        return Some(p.to_owned());
    }
    driver
        .filter(|s| !s.is_empty())
        .or_else(|| provider_or_instance.filter(|s| !s.is_empty()))
        .map(str::to_owned)
}

pub(super) fn resolve_turn_driver(
    payload: &Value,
    provider_thread_driver_by_id: &HashMap<String, String>,
) -> Option<String> {
    let raw = payload
        .get("nativeTurnRef")
        .and_then(|r| r.get("driver"))
        .and_then(Value::as_str)
        .or_else(|| payload.get("driver").and_then(Value::as_str));
    let raw_instance = payload
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("nativeTurnRef")
                .and_then(|r| r.get("providerInstanceId"))
                .and_then(Value::as_str)
        })
        .or_else(|| payload.get("provider").and_then(Value::as_str));

    if raw == Some("acpRegistry")
        && let Some(inst) = raw_instance
        && inst.starts_with("acpRegistry_")
    {
        return normalize_effective_driver(raw, Some(inst));
    }
    if raw == Some("acpRegistry")
        && let Some(pt_id) = payload.get("providerThreadId").and_then(Value::as_str)
        && let Some(mapped) = provider_thread_driver_by_id.get(pt_id)
    {
        return Some(mapped.clone());
    }
    if raw.is_none()
        && let Some(inst) = raw_instance
        && !inst.is_empty()
    {
        return Some(inst.to_owned());
    }
    raw.filter(|s| !s.is_empty()).map(str::to_owned)
}

pub(super) fn is_turn_active(row: &ProviderTurnRow, payload: Option<&Value>) -> bool {
    let st = row
        .status
        .as_deref()
        .or_else(|| {
            payload
                .and_then(|p| p.get("status"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if !matches!(
        st.as_str(),
        "running" | "pending" | "starting" | "in_progress"
    ) {
        return false;
    }
    let completed = row.completed_at.as_deref().or_else(|| {
        payload
            .and_then(|p| p.get("completedAt").or_else(|| p.get("completed_at")))
            .and_then(Value::as_str)
    });
    completed.is_none_or(|c| c.trim().is_empty())
}

pub(super) fn extract_muse_subagent_uuid(subagent_id: &str) -> Option<String> {
    let idx = subagent_id.rfind(":agent:")?;
    let tail = &subagent_id[idx + 7..];
    if is_uuid_like(tail) {
        Some(tail.to_owned())
    } else {
        None
    }
}

pub(super) fn is_uuid_like(s: &str) -> bool {
    s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

pub(super) fn parse_json_opt(raw: Option<&str>) -> Option<Value> {
    let text = raw?;
    serde_json::from_str::<Value>(text).ok()
}

pub(super) fn val_finite_f64(v: &Value) -> Option<f64> {
    let f = v.as_f64()?;
    if f.is_finite() { Some(f) } else { None }
}

pub(super) fn val_finite_nonneg_u64(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(i) = v.as_i64() {
        return Some(if i > 0 { i as u64 } else { 0 });
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
    {
        return Some(if f > 0.0 { f.trunc() as u64 } else { 0 });
    }
    None
}

pub(super) fn val_nonneg_u64(v: Option<&Value>) -> u64 {
    v.and_then(val_finite_nonneg_u64).unwrap_or(0)
}

pub(super) fn val_positive_u64(v: Option<&Value>) -> Option<u64> {
    let n = val_nonneg_u64(v);
    if n > 0 { Some(n) } else { None }
}
