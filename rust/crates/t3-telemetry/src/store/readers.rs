//! Native SQLite session readers for Antigravity `conversations/<convId>.db`
//! and Devin CLI `sessions.db`.

use super::payload::{val_finite_f64, val_nonneg_u64, val_positive_u64};
use super::sqlite::{
    is_missing_schema_error, open_readonly_sqlite, sqlite_value_to_key_part, sqlite_value_to_ms,
    table_columns,
};
use crate::jsonl_tail::{UsageStepSample, UsageSummary, parse_iso8601_ms};
use crate::protobuf::{MAX_PROTO_BYTES, decode_agy_step_metadata};
use crate::rates::{OfficialRateCatalog, TokenUsageCounts, price_step};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use t3_core::{T3Error, T3Result};

const EPOCH_2000_MS: f64 = 946_684_800_000.0;

/// Reads an Antigravity `conversations/<convId>.db` strictly read-only and extracts token/speed metrics.
pub fn read_antigravity_conv_db(
    db_path: impl AsRef<Path>,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    let Some(conn) = open_readonly_sqlite(db_path.as_ref())? else {
        return Ok(None);
    };
    read_antigravity_conv_conn(&conn, fallback_model, catalog)
}

fn read_antigravity_conv_conn(
    conn: &Connection,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    let has_step_type = table_columns(conn, "steps")
        .map(|cols| cols.contains("step_type"))
        .unwrap_or(false);

    let max_proto_bytes = i64::try_from(MAX_PROTO_BYTES).unwrap_or(1024 * 1024);
    let sql = if has_step_type {
        "SELECT idx, step_type, \
                CASE WHEN metadata IS NOT NULL AND length(metadata) <= ?1 THEN metadata ELSE NULL END AS metadata, \
                CASE WHEN metadata IS NOT NULL AND length(metadata) > ?1 THEN 1 ELSE 0 END AS oversized \
         FROM steps \
         WHERE (metadata IS NOT NULL AND length(metadata) <= ?1) OR step_type = 15 \
         ORDER BY idx ASC"
    } else {
        "SELECT idx, NULL AS step_type, metadata, 0 AS oversized \
         FROM steps \
         WHERE metadata IS NOT NULL AND length(metadata) <= ?1 \
         ORDER BY idx ASC"
    };

    let mut stmt = match conn.prepare_cached(sql) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };

    let mut rows = stmt
        .query([max_proto_bytes])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;

    let mut summary = UsageSummary {
        model: fallback_model.map(str::to_owned),
        ..UsageSummary::default()
    };
    let mut last_stream_sec: Option<f64> = None;

    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        let step_type: Option<i64> = row.get(1).ok();
        let metadata: Option<Vec<u8>> = row.get(2).ok();
        let oversized: i64 = row.get(3).unwrap_or(0);
        if oversized != 0 {
            continue;
        }

        let Some(meta_bytes) = metadata else {
            if step_type == Some(15) {
                summary.last_decode_tps = None;
                last_stream_sec = None;
                summary.last_step_cache_rate = None;
                summary.last_speed_event_ms = None;
                summary.has_pending_unfinished_call_after_last_usage = true;
            }
            continue;
        };

        let Ok(decoded) = decode_agy_step_metadata(&meta_bytes) else {
            continue;
        };

        if let Some(ev_ms) = decoded.event_ms {
            summary.last_event_ms = Some(ev_ms);
        }

        if let Some(st) = step_type
            && st != 15
        {
            match decoded.usage {
                Some(u) if u.total_tokens() > 0 => {}
                _ => continue,
            }
        }

        let Some(usage) = decoded.usage else {
            if step_type == Some(15) {
                summary.last_decode_tps = None;
                last_stream_sec = None;
                summary.last_step_cache_rate = None;
                summary.last_speed_event_ms = None;
                summary.has_pending_unfinished_call_after_last_usage = true;
            }
            continue;
        };

        summary.last_decode_tps = None;
        last_stream_sec = None;
        summary.last_speed_event_ms = None;
        summary.last_step_cache_rate = None;

        let prompt_total = usage.prompt_total();
        if prompt_total.saturating_add(usage.output) == 0 {
            if step_type == Some(15) {
                summary.has_pending_unfinished_call_after_last_usage = true;
            }
            continue;
        }

        summary.step_count = summary.step_count.saturating_add(1);
        summary.last_usage_event_ms = decoded.event_ms;
        summary.has_pending_unfinished_call_after_last_usage = false;

        if let Some(m) = decoded.model {
            summary.model = Some(m);
        }

        let bounded_reasoning = usage.reasoning.min(usage.output);
        summary.uncached = summary.uncached.saturating_add(usage.uncached);
        summary.cached = summary.cached.saturating_add(usage.cache_read);
        summary.cache_write = summary.cache_write.saturating_add(usage.cache_write);
        summary.output = summary.output.saturating_add(usage.output);
        summary.reasoning = summary.reasoning.saturating_add(bounded_reasoning);

        let priced = price_step(
            catalog,
            TokenUsageCounts {
                uncached: usage.uncached,
                cached: usage.cache_read,
                cache_write: usage.cache_write,
                output: usage.output,
            },
            summary.model.as_deref(),
            Some("gemini"),
        );
        summary.usd += priced.usd;
        summary.saved_usd += priced.saved_usd;

        if prompt_total > 0 {
            summary.last_step_cache_rate = Some((usage.cache_read as f64) / (prompt_total as f64));
            summary.last_context_prompt = Some(prompt_total.saturating_add(usage.output));
            summary.usage_steps.push(UsageStepSample {
                event_ms: decoded.event_ms,
                prompt: prompt_total,
                cached: usage.cache_read,
            });
        }

        if let (Some(t1), Some(t7)) = (decoded.t1_sec, decoded.t7_sec)
            && t7 > t1 + 0.05
            && usage.output > 0
        {
            summary.e2e_tokens_sum = summary.e2e_tokens_sum.saturating_add(usage.output);
            summary.e2e_sec_sum += t7 - t1;
        }

        let stream_tok = if usage.visible_out > 0 {
            usage.visible_out
        } else {
            usage.output
        };
        if let (Some(t6), Some(t7)) = (decoded.t6_sec, decoded.t7_sec)
            && t7 - t6 >= 0.18
            && stream_tok >= 25
        {
            let s_dur = t7 - t6;
            let s_tps = (stream_tok as f64) / s_dur;
            if s_tps <= 900.0 {
                summary.decode_tokens_sum = summary.decode_tokens_sum.saturating_add(stream_tok);
                summary.decode_sec_sum += s_dur;
                if let Some(m) = summary.model.as_deref() {
                    let bucket = summary.by_model_decode.entry(m.to_owned()).or_default();
                    bucket.tok = bucket.tok.saturating_add(stream_tok);
                    bucket.sec += s_dur;
                }
                summary.last_decode_tps = Some(s_tps);
                last_stream_sec = Some(s_dur);
                summary.last_speed_event_ms = decoded.event_ms;
            }
        }
    }

    let avg_decode_tps = if summary.decode_sec_sum > 0.2 {
        Some((summary.decode_tokens_sum as f64) / summary.decode_sec_sum)
    } else {
        None
    };
    let avg_e2e_tps = if summary.e2e_sec_sum > 0.2 {
        Some((summary.e2e_tokens_sum as f64) / summary.e2e_sec_sum)
    } else {
        None
    };

    summary.avg_decode_tps = avg_decode_tps;
    summary.e2e_tok_per_sec = avg_e2e_tps;
    summary.tok_per_sec = avg_decode_tps.or(summary.last_decode_tps).or(avg_e2e_tps);
    summary.duration_sec = last_stream_sec;

    Ok(Some(summary))
}

/// Reads a Devin CLI session from `sessions.db` strictly read-only with request-ID deduplication.
pub fn read_devin_session_db(
    db_path: impl AsRef<Path>,
    session_id: &str,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    if session_id.trim().is_empty() {
        return Ok(None);
    }
    let Some(conn) = open_readonly_sqlite(db_path.as_ref())? else {
        return Ok(None);
    };
    read_devin_session_conn(&conn, session_id, fallback_model, catalog)
}

pub(super) fn read_devin_session_conn(
    conn: &Connection,
    session_id: &str,
    fallback_model: Option<&str>,
    catalog: Option<&OfficialRateCatalog>,
) -> T3Result<Option<UsageSummary>> {
    let sess_model: Option<String> =
        match conn.prepare_cached("SELECT model FROM sessions WHERE id = ?1") {
            Ok(mut stmt) => stmt
                .query_row([session_id], |row| row.get::<_, Option<String>>(0))
                .optional()
                .map_err(|err| T3Error::Sqlite(err.to_string()))?
                .flatten()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            Err(err) if is_missing_schema_error(&err) => return Ok(None),
            Err(err) => return Err(T3Error::Sqlite(err.to_string())),
        };

    let mut stmt = match conn.prepare_cached(
        "SELECT row_id, created_at, chat_message FROM message_nodes WHERE session_id = ?1 ORDER BY row_id ASC",
    ) {
        Ok(s) => s,
        Err(err) if is_missing_schema_error(&err) => return Ok(None),
        Err(err) => return Err(T3Error::Sqlite(err.to_string())),
    };

    let mut rows = stmt
        .query([session_id])
        .map_err(|err| T3Error::Sqlite(err.to_string()))?;

    let mut summary = UsageSummary {
        model: sess_model.or_else(|| fallback_model.map(str::to_owned)),
        ..UsageSummary::default()
    };
    let mut seen_requests: HashSet<String> = HashSet::new();
    let mut last_decode_sec: Option<f64> = None;

    while let Some(row) = rows
        .next()
        .map_err(|err| T3Error::Sqlite(err.to_string()))?
    {
        let created_raw: rusqlite::types::Value =
            row.get(1).unwrap_or(rusqlite::types::Value::Null);
        let chat_msg_str: Option<String> = row.get(2).ok();
        let Some(raw_json) = chat_msg_str else {
            continue;
        };
        let Ok(cm) = serde_json::from_str::<Value>(&raw_json) else {
            continue;
        };
        if cm.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(meta) = cm.get("metadata") else {
            continue;
        };
        let Some(metrics) = meta.get("metrics").and_then(Value::as_object) else {
            continue;
        };

        let created_ms_raw = meta
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso8601_ms)
            .or_else(|| sqlite_value_to_ms(&created_raw));
        let event_ms = created_ms_raw.filter(|&ms| ms >= EPOCH_2000_MS);

        let req_key = meta
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let start_gen = meta
                    .get("started_generation_at")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let meta_created = meta
                    .get("created_at")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| sqlite_value_to_key_part(&created_raw));
                let out_key = metrics
                    .get("output_tokens")
                    .map(Value::to_string)
                    .unwrap_or_default();
                format!("{start_gen}|{meta_created}|{out_key}")
            });
        if !seen_requests.insert(req_key) {
            continue;
        }

        summary.last_step_cache_rate = None;
        summary.last_decode_tps = None;
        last_decode_sec = None;
        summary.last_speed_event_ms = None;

        if let Some(ms) = event_ms {
            summary.last_event_ms = Some(ms);
            summary.last_usage_event_ms = Some(ms);
        }

        if let Some(gen_model) = meta
            .get("generation_model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            summary.model = Some(gen_model.to_owned());
        }

        let unc = val_nonneg_u64(metrics.get("input_tokens"));
        let cr = val_nonneg_u64(
            metrics
                .get("cache_read_tokens")
                .or_else(|| metrics.get("cached_input_tokens"))
                .or_else(|| metrics.get("cache_read_input_tokens")),
        );
        let cw = val_nonneg_u64(metrics.get("cache_creation_tokens"));
        let out = val_nonneg_u64(metrics.get("output_tokens"));
        let total_prompt = unc.saturating_add(cr).saturating_add(cw);
        let ctx_in = val_positive_u64(metrics.get("context_input_tokens")).unwrap_or(total_prompt);

        summary.uncached = summary.uncached.saturating_add(unc);
        summary.cached = summary.cached.saturating_add(cr);
        summary.cache_write = summary.cache_write.saturating_add(cw);
        summary.output = summary.output.saturating_add(out);
        summary.step_count = summary.step_count.saturating_add(1);

        let priced = price_step(
            catalog,
            TokenUsageCounts {
                uncached: unc,
                cached: cr,
                cache_write: cw,
                output: out,
            },
            summary.model.as_deref(),
            Some("acpRegistry_devin"),
        );
        summary.usd += priced.usd;
        summary.saved_usd += priced.saved_usd;

        if total_prompt > 0 {
            let clamped_cr = cr.min(total_prompt);
            summary.last_step_cache_rate = Some((clamped_cr as f64) / (total_prompt as f64));
            summary.usage_steps.push(UsageStepSample {
                event_ms,
                prompt: total_prompt,
                cached: clamped_cr,
            });
        }
        if ctx_in > 0 || out > 0 {
            summary.last_context_prompt = Some(ctx_in.saturating_add(out));
        }

        let total_ms = metrics.get("total_time_ms").and_then(val_finite_f64);
        let ttft_ms = metrics.get("ttft_ms").and_then(val_finite_f64);
        let decode_sec = match (total_ms, ttft_ms) {
            (Some(t), Some(ft)) if t > ft => Some((t - ft) / 1_000.0),
            _ => None,
        };
        let e2e_sec = total_ms.filter(|&t| t > 0.0).map(|t| t / 1_000.0);

        if let Some(es) = e2e_sec
            && es >= 0.1
            && out > 0
        {
            summary.e2e_tokens_sum = summary.e2e_tokens_sum.saturating_add(out);
            summary.e2e_sec_sum += es;
        }

        let chosen_sec = if out >= 15
            && let Some(ds) = decode_sec
            && ds >= 0.15
            && (out as f64) / ds <= 1_500.0
        {
            Some(ds)
        } else if out >= 15
            && let Some(es) = e2e_sec
            && es >= 0.15
            && (out as f64) / es <= 1_500.0
        {
            Some(es)
        } else {
            None
        };

        if let Some(sec) = chosen_sec {
            let tps = (out as f64) / sec;
            summary.decode_tokens_sum = summary.decode_tokens_sum.saturating_add(out);
            summary.decode_sec_sum += sec;
            summary.last_decode_tps = Some(tps);
            last_decode_sec = Some(sec);
            if let Some(ms) = event_ms {
                summary.last_speed_event_ms = Some(ms);
            }
            if let Some(m) = summary.model.as_deref() {
                let bucket = summary.by_model_decode.entry(m.to_owned()).or_default();
                bucket.tok = bucket.tok.saturating_add(out);
                bucket.sec += sec;
            }
        }
    }

    if summary.step_count == 0 {
        return Ok(None);
    }

    let avg_decode_tps = if summary.decode_sec_sum > 0.1 {
        Some((summary.decode_tokens_sum as f64) / summary.decode_sec_sum)
    } else {
        None
    };
    let avg_e2e_tps = if summary.e2e_sec_sum > 0.1 {
        Some((summary.e2e_tokens_sum as f64) / summary.e2e_sec_sum)
    } else {
        None
    };
    summary.avg_decode_tps = avg_decode_tps;
    summary.e2e_tok_per_sec = avg_e2e_tps;
    summary.tok_per_sec = avg_decode_tps.or(summary.last_decode_tps).or(avg_e2e_tps);
    summary.duration_sec = last_decode_sec;

    Ok(Some(summary))
}
