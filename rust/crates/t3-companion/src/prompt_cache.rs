//! Deterministic 3-zone prompt ordering for KV prompt-cache preservation.
//!
//! Companion invokes stateless CLI backends (`muse exec --no-session-log`,
//! `claude -p --bare --no-session-persistence`, `codex exec --ephemeral`), so
//! provider KV prompt cache hit rate depends strictly on byte-identical prefixes.
//!
//! `serde_json::json!` stores object keys in a `BTreeMap` (alphabetical order),
//! which places volatile per-turn fields (`diff`, `existingWiki`, `git`,
//! `humanTimeline`, `liveStreamingPreview`, `recentMessages`) *before* stable
//! project memory (`hubMemoryBoundaries`, `lockedRules`, `privateWiki`,
//! `projectScan`, `strategy`, `workspaceOverview`) — busting KV cache on every turn.
//!
//! This module serializes a valid single JSON object with explicit 3-zone ordering:
//! - **Zone 1** (outside JSON): immutable static rules & output JSON schema
//! - **Zone 2** (prefix keys inside JSON): semi-static project memory, rules, strategy, skeleton
//! - **Zone 3** (suffix keys inside JSON): volatile per-turn diff, messages, working state, mode

use crate::runner::Usage;
use serde_json::{Map, Value};

/// Serializes `(key, value)` pairs as a single compact JSON object preserving the
/// exact supplied key order (Zone 2 stable keys first, Zone 3 volatile keys last).
///
/// Nested JSON values remain deterministically serialized by `serde_json`.
#[must_use]
pub fn format_ordered_json_object(fields: &[(&str, &Value)]) -> String {
    let mut out = String::with_capacity(256);
    out.push('{');
    for (idx, (key, val)) in fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        if let Ok(k) = serde_json::to_string(key) {
            out.push_str(&k);
        } else {
            out.push('"');
            out.push_str(key);
            out.push('"');
        }
        out.push(':');
        if let Ok(v) = serde_json::to_string(val) {
            out.push_str(&v);
        } else {
            out.push_str("null");
        }
    }
    out.push('}');
    out
}

/// Serializes a `serde_json::Map` in explicit 3-zone order:
/// 1. `stable_keys` (in exact order) if present in `map`
/// 2. `volatile_keys` (in exact order) if present in `map`
/// 3. Any remaining extra keys (sorted deterministically) at the very tail of Zone 3.
#[must_use]
pub fn format_map_three_zone(
    map: &Map<String, Value>,
    stable_keys: &[&str],
    volatile_keys: &[&str],
) -> String {
    let mut ordered: Vec<(&str, &Value)> = Vec::with_capacity(map.len());
    for &k in stable_keys {
        if let Some(v) = map.get(k) {
            ordered.push((k, v));
        }
    }
    for &k in volatile_keys {
        if !stable_keys.contains(&k)
            && let Some(v) = map.get(k)
        {
            ordered.push((k, v));
        }
    }
    for (k, v) in map {
        if !stable_keys.contains(&k.as_str()) && !volatile_keys.contains(&k.as_str()) {
            ordered.push((k.as_str(), v));
        }
    }
    format_ordered_json_object(&ordered)
}

/// Computes the prompt KV-cache hit ratio (`cached_tokens / input_tokens`) in `[0.0, 1.0]`.
#[must_use]
pub fn cache_hit_ratio(usage: &Usage) -> Option<f64> {
    if usage.input_tokens == 0 {
        return None;
    }
    let ratio = (usage.cached_tokens as f64 / usage.input_tokens as f64).clamp(0.0, 1.0);
    Some((ratio * 10_000.0).round() / 10_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ordered_json_keeps_stable_zone_byte_identical_when_volatile_tail_changes() {
        let locked = json!(["never disable sqlite WAL"]);
        let hub = json!([{"id": "mem_1", "summary": "keep project isolated"}]);
        let skeleton = json!({"files": 487, "modules": ["t3-memory", "t3-codegraph"]});

        let diff_a = json!([["src/a.rs", "+fn a() {}"]]);
        let msgs_a = json!([{"role": "user", "text": "turn 1"}]);

        let diff_b = json!([["src/b.rs", "+fn b() {}"]]);
        let msgs_b = json!([{"role": "user", "text": "turn 2 with totally different prompt"}]);

        let prompt_a = format!(
            "STATIC_RULES\n证据={}",
            format_ordered_json_object(&[
                ("lockedRules", &locked),
                ("hubMemoryBoundaries", &hub),
                ("projectScan", &skeleton),
                ("diff", &diff_a),
                ("recentMessages", &msgs_a),
            ])
        );
        let prompt_b = format!(
            "STATIC_RULES\n证据={}",
            format_ordered_json_object(&[
                ("lockedRules", &locked),
                ("hubMemoryBoundaries", &hub),
                ("projectScan", &skeleton),
                ("diff", &diff_b),
                ("recentMessages", &msgs_b),
            ])
        );

        let split_a = prompt_a.find(r#","diff":"#).unwrap_or(0);
        let split_b = prompt_b.find(r#","diff":"#).unwrap_or(0);
        assert!(split_a > 40);
        assert_eq!(split_a, split_b);
        assert_eq!(
            &prompt_a[..split_a],
            &prompt_b[..split_b],
            "Zone 1 + Zone 2 prefix must be 100% byte-identical across volatile tail updates"
        );

        // Both payloads remain valid single JSON objects after `证据=`.
        let parsed_a: Value =
            serde_json::from_str(prompt_a.rsplit_once("证据=").map(|(_, r)| r).unwrap_or(""))
                .unwrap_or(Value::Null);
        assert_eq!(parsed_a["lockedRules"], locked);
        assert_eq!(parsed_a["diff"], diff_a);
    }

    #[test]
    fn cache_hit_ratio_handles_zero_and_clamps() {
        assert_eq!(
            cache_hit_ratio(&Usage {
                input_tokens: 0,
                cached_tokens: 0,
                output_tokens: 10
            }),
            None
        );
        assert_eq!(
            cache_hit_ratio(&Usage {
                input_tokens: 1000,
                cached_tokens: 850,
                output_tokens: 100
            }),
            Some(0.85)
        );
    }
}
