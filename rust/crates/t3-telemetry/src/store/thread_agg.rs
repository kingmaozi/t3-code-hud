//! Single-thread telemetry aggregation combining native provider logs/DBs and `statev2.sqlite` turn fallback.

use super::context::{Window, token_count};
use super::paths::{
    TelemetryPaths, find_antigravity_conv_db, find_codex_session_jsonl_guarded,
    find_muse_session_jsonl_guarded, is_safe_telemetry_id, latest_file_mtime_ms,
};
use super::payload::{
    adjust_agy_input_tokens, extract_agy_profile_id, extract_session_id_from_payload,
    extract_turn_dedup_id, extract_turn_native_session_ids, extract_turn_provider_session_id,
    extract_turn_provider_thread_id, is_turn_active, is_uuid_like, latest_provider_turn_cache_rate,
    normalize_effective_driver, parse_json_opt, record_agy_conv_profile, resolve_context_max,
    resolve_turn_driver, turn_driver, val_finite_nonneg_u64, val_nonneg_u64, val_positive_u64,
};
use super::queries::{load_provider_threads, load_provider_turns};
use super::readers::{read_antigravity_conv_db, read_devin_session_db};
use super::task_runtime::TurnTiming;
use super::turn_metrics::{Turn, TurnMetrics, attach_items};
use super::types::{DriverContextInfo, NativePart, SingleThreadTelemetry, ThreadAggregationTarget};
use crate::jsonl_tail::{IncrementalJsonlTailer, JsonlFormat, ModelDecodeBucket, parse_iso8601_ms};
use crate::rates::{OfficialRateCatalog, TokenUsageCounts, price_step};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use t3_core::T3Result;

pub(super) fn aggregate_single_thread(
    conn: &Connection,
    paths: &TelemetryPaths,
    jsonl_tailer: &mut IncrementalJsonlTailer,
    catalog: Option<&OfficialRateCatalog>,
    sources: &mut super::sources::Sources,
    target: ThreadAggregationTarget<'_>,
) -> T3Result<SingleThreadTelemetry> {
    let ThreadAggregationTarget {
        thread_id,
        fallback_model,
        fallback_provider,
        active_provider_thread_id,
    } = target;
    let active_provider_thread_id = active_provider_thread_id.filter(|id| !id.is_empty());
    let p_thread_rows = load_provider_threads(conn, thread_id)?;
    let mut turn_rows = load_provider_turns(conn, thread_id)?;
    let mut payloads: Vec<Value> = turn_rows
        .iter()
        .map(|row| parse_json_opt(row.payload_json.as_deref()).unwrap_or_default())
        .collect();
    // Import/replay can append older turns. Keep insertion order as the tie breaker.
    let stamps: Vec<_> = turn_rows
        .iter()
        .zip(&payloads)
        .map(|(row, p)| TurnTiming::from_row(row, Some(p)).map(|t| t.start))
        .collect();
    if stamps.windows(2).any(|pair| pair[0] > pair[1]) && stamps.iter().all(Option::is_some) {
        let mut ordered: Vec<_> = stamps
            .into_iter()
            .zip(turn_rows.into_iter().zip(payloads))
            .collect();
        ordered.sort_by_key(|(stamp, _)| *stamp);
        (turn_rows, payloads) = ordered.into_iter().map(|(_, pair)| pair).unzip();
    }

    let mut provider_thread_driver_by_id: HashMap<String, String> = HashMap::new();
    let mut provider_thread_profile_by_id: HashMap<String, String> = HashMap::new();
    let mut provider_thread_to_native: HashMap<String, (String, String)> = HashMap::new();
    let mut provider_session_to_native: HashMap<String, (String, String)> = HashMap::new();
    let mut known_native_sessions: BTreeSet<(String, String)> = BTreeSet::new();
    let mut contexts_by_driver: HashMap<String, DriverContextInfo> = HashMap::new();
    let mut latest_driver: Option<String> = fallback_provider.map(str::to_owned);
    let mut latest_model: Option<String> = fallback_model.map(str::to_owned);

    let mut agy_conv_profiles: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut muse_native_ids: BTreeSet<String> = BTreeSet::new();
    let mut codex_native_ids: BTreeSet<String> = BTreeSet::new();
    let mut devin_native_ids: BTreeSet<String> = BTreeSet::new();

    for pt in &p_thread_rows {
        let payload = parse_json_opt(pt.payload_json.as_deref());
        let p_instance = payload
            .as_ref()
            .and_then(|p| p.get("providerInstanceId"))
            .and_then(Value::as_str);
        let pt_driver = normalize_effective_driver(pt.driver.as_deref(), p_instance);
        let agy_profile = extract_agy_profile_id(payload.as_ref());
        if let (Some(pt_id), Some(drv)) = (pt.provider_thread_id.as_deref(), pt_driver.as_deref()) {
            provider_thread_driver_by_id.insert(pt_id.to_owned(), drv.to_owned());
            if let Some(prof) = agy_profile.as_ref() {
                provider_thread_profile_by_id.insert(pt_id.to_owned(), prof.clone());
            }
        }
        if let Some(drv) = pt_driver.as_deref() {
            latest_driver = Some(drv.to_owned());
            let updated_ms = pt.updated_at.as_deref().and_then(parse_iso8601_ms);
            let is_active = active_provider_thread_id
                .is_some_and(|aid| pt.provider_thread_id.as_deref() == Some(aid));
            let prev = contexts_by_driver.get(drv);
            let should_update = is_active
                || prev.is_none_or(|p| {
                    !p.is_active
                        && match (p.updated_ms, updated_ms) {
                            (Some(pm), Some(um)) => um >= pm,
                            (None, _) => true,
                            (Some(_), None) => false,
                        }
                });
            if should_update {
                let ctx_usage = payload.as_ref().and_then(|p| p.get("contextUsage"));
                let used = ctx_usage
                    .and_then(|cu| cu.get("usedTokens"))
                    .and_then(token_count);
                let max = ctx_usage
                    .and_then(|cu| cu.get("maxTokens"))
                    .and_then(|v| val_positive_u64(Some(v)));
                contexts_by_driver.insert(
                    drv.to_owned(),
                    DriverContextInfo {
                        used,
                        max,
                        updated_ms,
                        is_active,
                    },
                );
            }
        }

        let pt_session_id = payload.as_ref().and_then(extract_session_id_from_payload);

        if let Some(nid) = payload
            .as_ref()
            .and_then(|p| p.get("nativeThreadRef"))
            .and_then(|r| r.get("nativeId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let mut canonical_native: Option<(&str, String)> = None;
            match pt_driver.as_deref() {
                Some("muse") if is_safe_telemetry_id(nid) => {
                    muse_native_ids.insert(nid.to_owned());
                    canonical_native = Some(("muse", nid.to_owned()));
                }
                Some("codex") if is_safe_telemetry_id(nid) => {
                    codex_native_ids.insert(nid.to_owned());
                    canonical_native = Some(("codex", nid.to_owned()));
                }
                Some("acpRegistry_devin") if !nid.starts_with("pending:") => {
                    devin_native_ids.insert(nid.to_owned());
                    canonical_native = Some(("acpRegistry_devin", nid.to_owned()));
                }
                Some("antigravity") if !nid.starts_with("pending:") => {
                    if let Some(cid) = nid.split(':').next()
                        && is_safe_telemetry_id(cid)
                    {
                        record_agy_conv_profile(
                            &mut agy_conv_profiles,
                            cid,
                            agy_profile.as_deref(),
                        );
                        canonical_native = Some(("antigravity", cid.to_owned()));
                    }
                }
                _ => {}
            }
            if let Some((drv, canon_id)) = canonical_native {
                known_native_sessions.insert((drv.to_owned(), canon_id.clone()));
                if let Some(pt_id) = pt.provider_thread_id.as_deref() {
                    provider_thread_to_native
                        .insert(pt_id.to_owned(), (drv.to_owned(), canon_id.clone()));
                }
                if let Some(ps_id) = pt_session_id {
                    provider_session_to_native.insert(ps_id.to_owned(), (drv.to_owned(), canon_id));
                }
            }
        }
    }

    let latest_turn = turn_rows.last();
    let latest_turn_payload = payloads.last();
    let latest_turn_driver = latest_turn
        .zip(latest_turn_payload)
        .and_then(|(tr, p)| turn_driver(tr, p, &provider_thread_driver_by_id));
    let owner = active_provider_thread_id
        .and_then(|id| provider_thread_driver_by_id.get(id).map(String::as_str));
    let current_driver = fallback_provider
        .filter(|d| !d.is_empty())
        .or(owner)
        .or(latest_turn_driver.as_deref())
        .or(latest_driver.as_deref());
    let provider_changed = latest_turn_driver
        .as_deref()
        .or(latest_driver.as_deref())
        .is_some_and(|driver| Some(driver) != current_driver);
    let is_running =
        !provider_changed && latest_turn.is_some_and(|t| is_turn_active(t, latest_turn_payload));
    let ctx_info = current_driver
        .and_then(|d| contexts_by_driver.get(d))
        .filter(|c| active_provider_thread_id.is_none() || c.is_active);
    // The selected provider can change before its new provider thread exists.
    let owner_matches = owner.is_none_or(|d| Some(d) == current_driver);
    let mut window = Window::new(conn, thread_id)?;

    // Reuse the parsed turns for task timing, including turns without token usage.
    let mut turn_timeline = Vec::with_capacity(turn_rows.len());
    // Also harvest AGY conversation IDs directly from provider_turns (deduplicated via BTreeMap).
    let mut turns = Vec::with_capacity(turn_rows.len());
    for (tr, p) in turn_rows.iter().zip(&payloads) {
        let payload = Some(p);
        let driver = turn_driver(tr, p, &provider_thread_driver_by_id)
            .or_else(|| current_driver.map(str::to_owned));
        turns.push(Turn::new(tr, p, driver));
        if let Some(timing) = TurnTiming::from_row(tr, payload) {
            turn_timeline.push(timing);
        }
        let pt = extract_turn_provider_thread_id(tr, payload);
        if owner_matches && active_provider_thread_id.is_none_or(|active| pt == Some(active)) {
            let explicit =
                payload.and_then(|p| resolve_turn_driver(p, &provider_thread_driver_by_id));
            let mapped = pt.and_then(|id| provider_thread_driver_by_id.get(id).map(String::as_str));
            let driver = explicit.as_deref().or(mapped);
            if current_driver.is_none_or(|expected| {
                mapped.is_none_or(|d| d == expected)
                    && driver.map_or(active_provider_thread_id.is_some(), |d| d == expected)
            }) {
                window.observe(tr.attempt_id.as_deref(), payload);
            }
        }
        let turn_ref = payload.and_then(|p| p.get("nativeTurnRef"));
        if turn_ref
            .and_then(|r| r.get("driver"))
            .and_then(Value::as_str)
            == Some("antigravity")
            && let Some(nid) = turn_ref
                .and_then(|r| r.get("nativeId"))
                .and_then(Value::as_str)
            && let Some(cid) = nid.split(':').next()
            && is_safe_telemetry_id(cid)
            && is_uuid_like(cid)
        {
            let turn_profile = extract_agy_profile_id(payload).or_else(|| {
                extract_turn_provider_thread_id(tr, payload)
                    .and_then(|pt_id| provider_thread_profile_by_id.get(pt_id).cloned())
            });
            record_agy_conv_profile(&mut agy_conv_profiles, cid, turn_profile.as_deref());
            known_native_sessions.insert(("antigravity".to_owned(), cid.to_owned()));
        }
    }

    if owner_matches {
        window.compact(
            conn,
            thread_id,
            active_provider_thread_id,
            current_driver,
            ctx_info,
        )?;
    }

    // Collect native provider session logs/DBs (anchored via SafePathGuard where applicable).
    let mut native_parts: Vec<NativePart> = Vec::new();
    for mid in &muse_native_ids {
        if let Some((guard, fp)) =
            find_muse_session_jsonl_guarded(paths, mid).inspect(|(_, path)| sources.file(path))
            && let Some(d) = jsonl_tailer.tail_file_in_guard(
                &guard,
                &fp,
                JsonlFormat::Muse,
                latest_model.as_deref(),
                catalog,
            )?
            && d.step_count > 0
        {
            native_parts.push(NativePart {
                summary: d,
                driver: "muse".to_owned(),
                native_id: mid.clone(),
                mtime_ms: latest_file_mtime_ms(&fp),
            });
        }
    }
    for (cid, prof) in &agy_conv_profiles {
        if let Some(fp) = find_antigravity_conv_db(paths, cid, prof.as_deref())
            .inspect(|path| sources.database(path))
            && let Ok(Some(d)) = read_antigravity_conv_db(&fp, latest_model.as_deref(), catalog)
            && d.step_count > 0
        {
            native_parts.push(NativePart {
                summary: d,
                driver: "antigravity".to_owned(),
                native_id: cid.clone(),
                mtime_ms: latest_file_mtime_ms(&fp),
            });
        }
    }
    for xid in &codex_native_ids {
        if let Some((guard, fp)) =
            find_codex_session_jsonl_guarded(paths, xid).inspect(|(_, path)| sources.file(path))
            && let Some(d) = jsonl_tailer.tail_file_in_guard(
                &guard,
                &fp,
                JsonlFormat::Codex,
                latest_model.as_deref(),
                catalog,
            )?
            && d.step_count > 0
        {
            native_parts.push(NativePart {
                summary: d,
                driver: "codex".to_owned(),
                native_id: xid.clone(),
                mtime_ms: latest_file_mtime_ms(&fp),
            });
        }
    }
    if !devin_native_ids.is_empty() && paths.devin_sessions_db.is_file() {
        let devin_mtime = latest_file_mtime_ms(&paths.devin_sessions_db);
        for did in &devin_native_ids {
            if let Ok(Some(d)) = read_devin_session_db(
                &paths.devin_sessions_db,
                did,
                latest_model.as_deref(),
                catalog,
            ) && d.step_count > 0
            {
                let mtime_ms = d.last_event_ms.unwrap_or(devin_mtime);
                native_parts.push(NativePart {
                    summary: d,
                    driver: "acpRegistry_devin".to_owned(),
                    native_id: did.clone(),
                    mtime_ms,
                });
            }
        }
    }

    attach_items(conn, thread_id, &mut turns, is_running)?;
    native_parts.sort_by(|a, b| a.mtime_ms.total_cmp(&b.mtime_ms));
    let eff_driver =
        current_driver.or_else(|| native_parts.last().map(|part| part.driver.as_str()));
    let active_native = native_parts.iter().rev().find(|part| {
        Some(part.driver.as_str()) == eff_driver
            && active_provider_thread_id.is_none_or(|id| {
                provider_thread_to_native
                    .get(id)
                    .is_some_and(|(driver, native)| {
                        driver == &part.driver && native == &part.native_id
                    })
            })
    });
    let native = active_native.map(|part| &part.summary);
    let latest = turns
        .last()
        .zip(payloads.last())
        .filter(|_| !provider_changed);
    let last_turn_tps = latest.and_then(|(turn, p)| turn.decode(p));
    let mut turn_metrics = TurnMetrics::default();
    if is_running && let Some((turn, p)) = turns.last().zip(payloads.last()) {
        turn_metrics.active_ids = turn.ids.clone();
        turn_metrics.estimate = turn.estimate(p);
    }
    let same_provider = |t: &Turn| t.driver.as_deref() == current_driver;
    turn_metrics.latest_completion = turns
        .iter()
        .rev()
        .find(|t| same_provider(t))
        .and_then(|t| t.end);
    let completed = turns
        .iter()
        .zip(&payloads)
        .rev()
        .filter(|(turn, _)| turn.completed && same_provider(turn));
    if turns.is_empty() {
        turn_metrics.prev_speed = native.and_then(|summary| summary.last_decode_tps);
    }
    for (turn, p) in completed {
        if turn_metrics.prev_rate.is_none() {
            turn_metrics.prev_rate = turn.cache_rate(p, native);
        }
        if turn_metrics.prev_speed.is_none() {
            turn_metrics.prev_speed = native
                .filter(|summary| {
                    let ms = summary.last_speed_event_ms;
                    turn.contains(ms, 5000.0)
                        && (!is_running
                            || turns
                                .last()
                                .and_then(|t| t.start)
                                .is_none_or(|s| ms.is_some_and(|time| time < s as f64 - 50.0)))
                })
                .and_then(|summary| summary.last_decode_tps)
                .or_else(|| turn.decode(p));
        }
        if turn_metrics.prev_rate.is_some() && turn_metrics.prev_speed.is_some() {
            break;
        }
    }

    if !native_parts.is_empty() {
        let covered_native_keys: HashSet<(String, String)> = native_parts
            .iter()
            .map(|p| (p.driver.clone(), p.native_id.clone()))
            .collect();
        let covered_drivers: HashSet<String> =
            native_parts.iter().map(|p| p.driver.clone()).collect();
        let covered_provider_threads: HashSet<String> = provider_thread_to_native
            .iter()
            .filter(|(_, key)| covered_native_keys.contains(*key))
            .map(|(pt_id, _)| pt_id.clone())
            .collect();
        let covered_provider_sessions: HashSet<String> = provider_session_to_native
            .iter()
            .filter(|(_, key)| covered_native_keys.contains(*key))
            .map(|(ps_id, _)| ps_id.clone())
            .collect();
        let drivers_with_uncovered_sessions: HashSet<String> = known_native_sessions
            .iter()
            .filter(|key| !covered_native_keys.contains(*key))
            .map(|(drv, _)| drv.clone())
            .collect();

        let mut uncached = 0_u64;
        let mut cached = 0_u64;
        let mut cache_write = 0_u64;
        let mut output = 0_u64;
        let mut reasoning = 0_u64;
        let mut usd = 0.0_f64;
        let mut saved_usd = 0.0_f64;
        let mut step_count = 0_u64;
        let mut total_decode_tok = 0_u64;
        let mut total_decode_sec = 0.0_f64;
        let mut merged_by_model: BTreeMap<String, ModelDecodeBucket> = BTreeMap::new();

        for part in &native_parts {
            uncached = uncached.saturating_add(part.summary.uncached);
            cached = cached.saturating_add(part.summary.cached);
            cache_write = cache_write.saturating_add(part.summary.cache_write);
            output = output.saturating_add(part.summary.output);
            reasoning = reasoning.saturating_add(part.summary.reasoning);
            usd += part.summary.usd;
            saved_usd += part.summary.saved_usd;
            step_count = step_count.saturating_add(part.summary.step_count);
            total_decode_tok = total_decode_tok.saturating_add(part.summary.decode_tokens_sum);
            total_decode_sec += part.summary.decode_sec_sum;
            for (mk, mv) in &part.summary.by_model_decode {
                let entry = merged_by_model.entry(mk.clone()).or_default();
                entry.tok = entry.tok.saturating_add(mv.tok);
                entry.sec += mv.sec;
            }
            if let Some(m) = part.summary.model.as_deref() {
                latest_model = Some(m.to_owned());
            }
        }

        // Fine-grained session/native/turn deduplication: include turns belonging to any session
        // whose native log is missing, even when another session under the same driver WAS covered.
        let mut seen_turn_ids: HashSet<String> = HashSet::new();
        for (tr, p) in turn_rows.iter().zip(&payloads) {
            let Some(drv) = resolve_turn_driver(p, &provider_thread_driver_by_id) else {
                continue;
            };

            let turn_session_id = extract_turn_provider_session_id(tr, Some(p));
            let turn_pt_id = extract_turn_provider_thread_id(tr, Some(p));
            let turn_native_ids = extract_turn_native_session_ids(p, &drv);

            let matched_covered = turn_session_id.is_some_and(|sid| {
                covered_provider_sessions.contains(sid)
                    || covered_native_keys.contains(&(drv.clone(), sid.to_owned()))
            }) || turn_pt_id
                .is_some_and(|ptid| covered_provider_threads.contains(ptid))
                || turn_native_ids
                    .iter()
                    .any(|nid| covered_native_keys.contains(&(drv.clone(), nid.clone())));

            if matched_covered {
                continue;
            }

            let has_explicit_session_scope =
                turn_session_id.is_some() || turn_pt_id.is_some() || !turn_native_ids.is_empty();
            if !has_explicit_session_scope
                && covered_drivers.contains(&drv)
                && !drivers_with_uncovered_sessions.contains(&drv)
            {
                continue;
            }

            if let Some(tid) = extract_turn_dedup_id(tr, Some(p))
                && !seen_turn_ids.insert(tid)
            {
                continue;
            }

            let Some(u) = p.get("turnTokenUsage").and_then(Value::as_object) else {
                continue;
            };
            if u.get("usageStatus").and_then(Value::as_str) == Some("unavailable") {
                continue;
            }
            let Some(raw_inp) = u.get("inputTokens").and_then(val_finite_nonneg_u64) else {
                continue;
            };
            let cr = val_nonneg_u64(u.get("cachedInputTokens"));
            let cw = val_nonneg_u64(u.get("cacheCreationTokens"));
            let inp = adjust_agy_input_tokens(raw_inp, cr, &drv);
            let unc = inp.saturating_sub(cr.saturating_add(cw));
            let out = val_nonneg_u64(u.get("outputTokens"));
            let reas = val_nonneg_u64(u.get("reasoningTokens")).min(out);

            let turn_model = u
                .get("models")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .or_else(|| p.get("model").and_then(Value::as_str))
                .or(latest_model.as_deref());

            step_count = step_count.saturating_add(1);
            uncached = uncached.saturating_add(unc);
            cached = cached.saturating_add(cr);
            cache_write = cache_write.saturating_add(cw);
            output = output.saturating_add(out);
            reasoning = reasoning.saturating_add(reas);

            let priced = price_step(
                catalog,
                TokenUsageCounts {
                    uncached: unc,
                    cached: cr,
                    cache_write: cw,
                    output: out,
                },
                turn_model,
                Some(&drv),
            );
            usd += priced.usd;
            saved_usd += priced.saved_usd;
        }

        let last_part = &native_parts[native_parts.len() - 1];
        if provider_changed || Some(last_part.driver.as_str()) != eff_driver {
            latest_model = fallback_model.map(str::to_owned);
        }

        let current_sample = |ms: Option<f64>| {
            !provider_changed
                && turns.last().is_none_or(|turn| {
                    (!is_running && (turn.start.is_none() || ms.is_none()))
                        || turn.contains(ms, 5000.0)
                })
        };

        let prompt_total = uncached.saturating_add(cached).saturating_add(cache_write);
        let session_cache_rate = if prompt_total > 0 {
            Some((cached as f64) / (prompt_total as f64))
        } else {
            None
        };
        let session_avg_tps = if total_decode_sec > 0.1 {
            Some((total_decode_tok as f64) / total_decode_sec)
        } else {
            last_part.summary.tok_per_sec
        };

        let by_model_speed = merged_by_model
            .into_iter()
            .filter(|(_, b)| b.sec > 0.1)
            .map(|(k, b)| (k, (((b.tok as f64) / b.sec) * 10.0).round() / 10.0))
            .collect();

        let context_used = ctx_info
            .and_then(|c| c.used)
            .or_else(|| active_native.and_then(|part| part.summary.last_context_prompt));
        let (context_max, context_max_source) = resolve_context_max(
            ctx_info
                .and_then(|c| c.max)
                .or_else(|| active_native.and_then(|part| part.summary.context_max)),
            if ctx_info.and_then(|c| c.max).is_some() {
                Some("reported".to_owned())
            } else {
                active_native.and_then(|part| part.summary.context_max_source.clone())
            },
            catalog,
            latest_model.as_deref(),
            eff_driver,
        );

        return Ok(window.apply(SingleThreadTelemetry {
            source: "native".to_owned(),
            provider: eff_driver.map(str::to_owned),
            model: latest_model,
            is_running,
            turn_metrics,
            turn_timeline,
            turn_count: if turn_rows.is_empty() {
                step_count
            } else {
                turn_rows.len() as u64
            },
            step_count,
            uncached,
            cached,
            cache_write,
            input: prompt_total,
            output,
            reasoning,
            usd,
            saved_usd,
            session_cache_rate,
            turn_cache_rate: latest.and_then(|(turn, p)| turn.cache_rate(p, native)),
            last_call_cache_rate: native
                .filter(|s| current_sample(s.last_usage_event_ms))
                .and_then(|s| s.last_step_cache_rate),
            tok_per_sec: session_avg_tps,
            last_decode_tps: native
                .filter(|s| current_sample(s.last_speed_event_ms))
                .and_then(|s| s.last_decode_tps)
                .or(last_turn_tps),
            e2e_tok_per_sec: last_part.summary.e2e_tok_per_sec,
            by_model_speed,
            context_used,
            context_updated_ms: None,
            context_cleared: false,
            context_max,
            context_max_source,
        }));
    }

    // Fallback via statev2.sqlite provider turns (`turnTokenUsage`).
    let mut uncached = 0_u64;
    let mut cached = 0_u64;
    let mut cache_write = 0_u64;
    let mut output = 0_u64;
    let mut reasoning = 0_u64;
    let mut usd = 0.0_f64;
    let mut saved_usd = 0.0_f64;
    let mut completed_steps = 0_u64;
    let (mut wall_sec, mut net_sec, mut timed_output) = (0.0, 0.0, 0.0);
    let mut seen_fallback_turn_ids: HashSet<String> = HashSet::new();

    for ((tr, p), turn) in turn_rows.iter().zip(&payloads).zip(&turns) {
        if let Some(tid) = extract_turn_dedup_id(tr, Some(p))
            && !seen_fallback_turn_ids.insert(tid)
        {
            continue;
        }
        if turn.completed {
            completed_steps = completed_steps.saturating_add(1);
        }

        let Some(u) = p.get("turnTokenUsage").and_then(Value::as_object) else {
            continue;
        };
        if u.get("usageStatus").and_then(Value::as_str) == Some("unavailable") {
            continue;
        }
        let Some(raw_inp) = u.get("inputTokens").and_then(val_finite_nonneg_u64) else {
            continue;
        };

        let tr_driver = turn.driver.as_deref().unwrap_or_default();
        if latest_model.is_none()
            && let Some(m) = u
                .get("models")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
        {
            latest_model = Some(m.to_owned());
        }

        let cr = val_nonneg_u64(u.get("cachedInputTokens"));
        let cw = val_nonneg_u64(u.get("cacheCreationTokens"));
        let inp = adjust_agy_input_tokens(raw_inp, cr, tr_driver);
        let unc = inp.saturating_sub(cr.saturating_add(cw));
        let out = val_nonneg_u64(u.get("outputTokens"));
        let reas = val_nonneg_u64(u.get("reasoningTokens")).min(out);

        uncached = uncached.saturating_add(unc);
        cached = cached.saturating_add(cr);
        cache_write = cache_write.saturating_add(cw);
        output = output.saturating_add(out);
        reasoning = reasoning.saturating_add(reas);

        let priced = price_step(
            catalog,
            TokenUsageCounts {
                uncached: unc,
                cached: cr,
                cache_write: cw,
                output: out,
            },
            latest_model.as_deref(),
            if tr_driver.is_empty() {
                latest_driver.as_deref()
            } else {
                Some(tr_driver)
            },
        );
        usd += priced.usd;
        saved_usd += priced.saved_usd;

        if let Some((wall, net)) = turn.durations() {
            wall_sec += wall;
            net_sec += net;
            timed_output += out as f64;
        }
    }

    let prompt_total = uncached.saturating_add(cached).saturating_add(cache_write);
    let session_cache_rate = if prompt_total > 0 {
        Some((cached as f64) / (prompt_total as f64))
    } else {
        None
    };
    let tok_per_sec = (net_sec > 0.2 && timed_output > 0.0).then(|| timed_output / net_sec);
    let e2e_tok_per_sec = (wall_sec > 0.2 && timed_output > 0.0).then(|| timed_output / wall_sec);

    if provider_changed {
        latest_model = fallback_model.map(str::to_owned);
    }
    let (context_max, context_max_source) = resolve_context_max(
        ctx_info.and_then(|c| c.max),
        if ctx_info.and_then(|c| c.max).is_some() {
            Some("reported".to_owned())
        } else {
            None
        },
        catalog,
        latest_model.as_deref(),
        current_driver,
    );

    Ok(window.apply(SingleThreadTelemetry {
        source: "sqlite-fallback".to_owned(),
        provider: current_driver.map(str::to_owned),
        model: latest_model,
        is_running,
        turn_metrics,
        turn_timeline,
        turn_count: turn_rows.len() as u64,
        step_count: completed_steps,
        uncached,
        cached,
        cache_write,
        input: prompt_total,
        output,
        reasoning,
        usd,
        saved_usd,
        session_cache_rate,
        turn_cache_rate: if provider_changed {
            None
        } else {
            latest_provider_turn_cache_rate(&payloads, current_driver)
        },
        last_call_cache_rate: None,
        tok_per_sec,
        last_decode_tps: last_turn_tps,
        e2e_tok_per_sec,
        by_model_speed: BTreeMap::new(),
        context_used: ctx_info.and_then(|c| c.used),
        context_updated_ms: None,
        context_cleared: false,
        context_max,
        context_max_source,
    }))
}
