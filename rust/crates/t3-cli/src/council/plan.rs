//! `t3-hub council plan` subcommand handler, quota snapshot loader, and
//! admission screening.

use super::io_guard::{
    MAX_REGULAR_FILE_BYTES, R0_MAX_BYTES, forbidden_json_key_re, home_dir, read_and_hash_r0,
    read_regular_file_limited, scan_credential_text,
};
use super::plan_eval::{
    OtherAgySeatOut, OtherFixedSeatOut, QuotaContext, SeatOut, evaluate_agy_candidate,
    evaluate_opus_seat, evaluate_quorum,
};
use super::{
    ALLOWED_ABSENT_IDS, CouncilError, FIXED_OTHER_SEATS, OrderedMap, format_js_number,
    format_pretty_json, js_number_value, opus_source_def, parse_flags, parse_iso_date_ms,
    parse_number_strict, single_option_map,
};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Number, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use t3_memory::time::{format_epoch_ms_iso, now_epoch_ms};

/// JSON AST that preserves original document object key order (avoiding
/// `serde_json::Map`'s `BTreeMap` alphabetical sorting).
enum OrderedJson {
    Null,
    Bool,
    Number(Number),
    String(String),
    Array(Vec<OrderedJson>),
    Object(OrderedMap<OrderedJson>),
}

impl OrderedJson {
    fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    fn as_object(&self) -> Option<&OrderedMap<Self>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&Vec<Self>> {
        match self {
            Self::Array(arr) => Some(arr),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => n.as_f64(),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedJsonVisitor;

        impl<'de> Visitor<'de> for OrderedJsonVisitor {
            type Value = OrderedJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any valid JSON value")
            }

            fn visit_bool<E>(self, _v: bool) -> Result<Self::Value, E> {
                Ok(OrderedJson::Bool)
            }

            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Number(Number::from(v)))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Number(Number::from(v)))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(Number::from_f64(v).map_or(OrderedJson::Null, OrderedJson::Number))
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(OrderedJson::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = OrderedMap::new();
                while let Some((k, v)) = map.next_entry::<String, OrderedJson>()? {
                    out.insert(k, v);
                }
                Ok(OrderedJson::Object(out))
            }
        }

        deserializer.deserialize_any(OrderedJsonVisitor)
    }
}

fn find_forbidden_credential_key_ordered(
    val: &OrderedJson,
    trail: &str,
) -> Option<(String, String)> {
    match val {
        OrderedJson::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                let next_trail = format!("{trail}[{i}]");
                if let Some(hit) = find_forbidden_credential_key_ordered(item, &next_trail) {
                    return Some(hit);
                }
            }
            None
        }
        OrderedJson::Object(map) => {
            for (key, child) in map.js_entries() {
                let key_path = if trail.is_empty() {
                    key.to_owned()
                } else {
                    format!("{trail}.{key}")
                };
                if forbidden_json_key_re().is_some_and(|re| re.is_match(key)) {
                    return Some((key.to_owned(), key_path));
                }
                if let Some(hit) = find_forbidden_credential_key_ordered(child, &key_path) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

const DEFAULT_THRESHOLD: f64 = 88.0;
const DEFAULT_MAX_STALE_HOURS: f64 = 12.0;

fn parse_opus_order(raw: Option<&str>) -> Result<Vec<String>, CouncilError> {
    let Some(raw) = raw else {
        return Ok(vec!["devin".to_owned(), "agy".to_owned()]);
    };
    let parts: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(CouncilError::new(
            "INVALID_OPUS_ORDER",
            "--opus-order must be a non-empty csv of devin|agy",
        ));
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for p in &parts {
        if opus_source_def(p).is_none() {
            return Err(CouncilError::new(
                "INVALID_OPUS_ORDER",
                format!("Unknown source \"{p}\" in --opus-order (allowed: devin,agy)"),
            ));
        }
        if !seen.insert(p.as_str()) {
            return Err(CouncilError::new(
                "INVALID_OPUS_ORDER",
                format!("Duplicate source \"{p}\" in --opus-order"),
            ));
        }
    }
    Ok(parts)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AbsentSeatOut {
    seat_id: &'static str,
    reason: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlanOutput {
    ok: bool,
    command: &'static str,
    now: String,
    should_convene: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    skip_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alternative: Option<&'static str>,
    mode: &'static str,
    quorum_met: bool,
    allow_r2: bool,
    freeze_irreversible: bool,
    active_fault_domains: Vec<String>,
    opus_order: Vec<String>,
    threshold: Value,
    max_stale_hours: Value,
    strict_stale: bool,
    quota_file: String,
    quota_available: bool,
    quota_stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale_hours: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r0_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r0_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r0_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r0_oversize: Option<bool>,
    present_seats: Vec<&'static str>,
    present_sources: Vec<Option<&'static str>>,
    absent_seats: Vec<AbsentSeatOut>,
    seats: Vec<SeatOut>,
    warnings: Vec<String>,
}

struct BestQuotaEntry<'a> {
    inst_id: String,
    ts_str: String,
    ts_ms: i64,
    windows: Option<&'a Vec<OrderedJson>>,
}

pub(super) fn handle_plan(argv: &[String]) -> Result<String, CouncilError> {
    let flags = parse_flags(
        argv,
        &["strict-stale", "pure-calc"],
        &[
            "quota-file",
            "threshold",
            "max-stale-hours",
            "opus-order",
            "absent",
            "r0-file",
            "reversible-hours",
            "max-loss-cny",
            "urgent-mins",
            "now",
        ],
        &["absent"],
    )?;

    let default_quota = home_dir()
        .join(".t3")
        .join("hud-plugin")
        .join("run")
        .join("agy-quota-state.json")
        .to_string_lossy()
        .into_owned();
    let quota_file_raw = flags.get_str("quota-file").unwrap_or(&default_quota);

    let threshold = match flags.get_str("threshold") {
        Some(v) => parse_number_strict("threshold", v, 0.0, 100.0, true)?,
        None => DEFAULT_THRESHOLD,
    };
    let max_stale_hours = match flags.get_str("max-stale-hours") {
        Some(v) => parse_number_strict("max-stale-hours", v, 0.0, f64::INFINITY, true)?,
        None => DEFAULT_MAX_STALE_HOURS,
    };
    let opus_order = parse_opus_order(flags.get_str("opus-order"))?;
    let strict_stale = flags.get_bool("strict-stale");
    let pure_calc = flags.get_bool("pure-calc");

    let reversible_hours = match flags.get_str("reversible-hours") {
        Some(v) => Some(parse_number_strict(
            "reversible-hours",
            v,
            0.0,
            f64::INFINITY,
            false,
        )?),
        None => None,
    };
    let max_loss_cny = match flags.get_str("max-loss-cny") {
        Some(v) => Some(parse_number_strict(
            "max-loss-cny",
            v,
            0.0,
            f64::INFINITY,
            false,
        )?),
        None => None,
    };
    let urgent_mins = match flags.get_str("urgent-mins") {
        Some(v) => Some(parse_number_strict(
            "urgent-mins",
            v,
            0.0,
            f64::INFINITY,
            false,
        )?),
        None => None,
    };

    let now_ms = match flags.get_str("now") {
        Some(raw_now) => parse_iso_date_ms(raw_now).ok_or_else(|| {
            CouncilError::new(
                "INVALID_NOW",
                format!("--now must be a valid ISO date string, got \"{raw_now}\""),
            )
        })?,
        None => now_epoch_ms(),
    };

    let mut manual_absent: HashSet<String> = HashSet::new();
    if let Some(absent_list) = flags.get_list("absent") {
        for raw_absent in absent_list {
            let items: Vec<&str> = raw_absent
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if items.is_empty() {
                return Err(CouncilError::new(
                    "INVALID_ABSENT",
                    "--absent must contain at least one seatId",
                ));
            }
            for id in items {
                if !ALLOWED_ABSENT_IDS.contains(&id) {
                    return Err(CouncilError::with_extra(
                        "UNKNOWN_SEAT_ID",
                        format!(
                            "Unknown seatId \"{id}\" in --absent (allowed: {})",
                            ALLOWED_ABSENT_IDS.join(",")
                        ),
                        vec![("seatId", Value::String(id.to_owned()))],
                    ));
                }
                manual_absent.insert(id.to_owned());
            }
        }
    }

    let mut warnings: Vec<String> = Vec::new();
    let mut r0_file: Option<String> = None;
    let mut r0_hash: Option<String> = None;
    let mut r0_bytes: Option<usize> = None;
    let mut r0_oversize: Option<bool> = None;

    if let Some(r0_arg) = flags.get_str("r0-file") {
        let info = read_and_hash_r0(r0_arg)?;
        let oversize = info.r0_bytes > R0_MAX_BYTES;
        if oversize {
            warnings.push(format!(
                "R0 brief is {} bytes (> {R0_MAX_BYTES} bytes limit); trim R0 before dispatching R1.",
                info.r0_bytes
            ));
        }
        r0_file = Some(info.resolved);
        r0_hash = Some(info.r0_hash);
        r0_bytes = Some(info.r0_bytes);
        r0_oversize = Some(oversize);
    }

    let quota_read = read_regular_file_limited(
        quota_file_raw,
        "quota-file",
        MAX_REGULAR_FILE_BYTES,
        true,
        "QUOTA_FILE_UNREADABLE",
    )?;
    let quota_file = quota_read.resolved;

    let mut quota_available = false;
    let mut quota_stale = false;
    let mut selected_instance_id: Option<String> = None;
    let mut checked_at: Option<String> = None;
    let mut stale_hours: Option<Value> = None;
    let mut window_map: HashMap<String, f64> = HashMap::new();

    let strict_label = if strict_stale {
        "absent (--strict-stale)"
    } else {
        "unmetered_try"
    };

    if let Some(buffer) = quota_read.buffer {
        let raw_quota_text = String::from_utf8_lossy(&buffer);
        scan_credential_text(&raw_quota_text, "quota-file", &quota_file)?;

        match serde_json::from_str::<OrderedJson>(&raw_quota_text) {
            Err(_) => {
                warnings.push(format!(
                    "Quota snapshot JSON is malformed (Invalid JSON format); AGY seats treated as {strict_label}."
                ));
            }
            Ok(parsed_quota) => {
                if !parsed_quota.is_null() {
                    if let Some((key, key_path)) =
                        find_forbidden_credential_key_ordered(&parsed_quota, "")
                    {
                        return Err(CouncilError::with_extra(
                            "CREDENTIAL_FILE_FORBIDDEN",
                            format!("Quota JSON contains forbidden credential key \"{key_path}\""),
                            vec![
                                ("path", Value::String(quota_file)),
                                ("forbiddenKey", Value::String(key)),
                                ("keyPath", Value::String(key_path)),
                            ],
                        ));
                    }

                    let instances_val = parsed_quota.as_object().and_then(|o| o.get("instances"));
                    let instance_entries: Option<Vec<(String, &OrderedJson)>> = match instances_val
                    {
                        Some(OrderedJson::Object(map)) => Some(
                            map.js_entries()
                                .into_iter()
                                .map(|(k, v)| (k.to_owned(), v))
                                .collect(),
                        ),
                        Some(OrderedJson::Array(arr)) => Some(
                            arr.iter()
                                .enumerate()
                                .map(|(idx, v)| (idx.to_string(), v))
                                .collect(),
                        ),
                        _ => None,
                    };

                    if let Some(entries) = instance_entries {
                        let mut best: Option<BestQuotaEntry<'_>> = None;
                        for (inst_id, inst_val) in entries {
                            let Some(ul) = inst_val
                                .as_object()
                                .and_then(|o| o.get("usageLimits"))
                                .and_then(OrderedJson::as_object)
                            else {
                                continue;
                            };
                            let Some(ts_str) = ul.get("checkedAt").and_then(OrderedJson::as_str)
                            else {
                                continue;
                            };
                            let Some(ts_ms) = parse_iso_date_ms(ts_str) else {
                                continue;
                            };
                            let replace = match &best {
                                None => true,
                                Some(prev) => ts_ms > prev.ts_ms,
                            };
                            if replace {
                                best = Some(BestQuotaEntry {
                                    inst_id,
                                    ts_str: ts_str.to_owned(),
                                    ts_ms,
                                    windows: ul.get("windows").and_then(OrderedJson::as_array),
                                });
                            }
                        }

                        if let Some(entry) = best {
                            quota_available = true;
                            selected_instance_id = Some(entry.inst_id);
                            let diff_ms = (now_ms - entry.ts_ms) as f64;
                            let mut sh = ((diff_ms / 3_600_000.0) * 100.0).round() / 100.0;
                            if sh == 0.0 {
                                sh = 0.0;
                            }
                            quota_stale = diff_ms > max_stale_hours * 3_600_000.0;
                            if quota_stale {
                                warnings.push(format!(
                                    "Quota snapshot is stale ({}h > {}h max-stale-hours, checkedAt={}).",
                                    format_js_number(sh),
                                    format_js_number(max_stale_hours),
                                    entry.ts_str
                                ));
                            }
                            checked_at = Some(entry.ts_str);
                            stale_hours = Some(js_number_value(sh));
                            if let Some(windows) = entry.windows {
                                for w in windows {
                                    if let Some(obj) = w.as_object()
                                        && let Some(id) =
                                            obj.get("id").and_then(OrderedJson::as_str)
                                        && let Some(pct) =
                                            obj.get("usedPercent").and_then(OrderedJson::as_f64)
                                        && pct.is_finite()
                                    {
                                        window_map.insert(id.to_owned(), pct);
                                    }
                                }
                            }
                        } else {
                            warnings.push(format!(
                                "Quota snapshot has no instance with valid usageLimits.checkedAt; AGY seats treated as {strict_label}."
                            ));
                        }
                    } else {
                        warnings.push(format!(
                            "Quota snapshot missing \"instances\" map; AGY seats treated as {strict_label}."
                        ));
                    }
                }
            }
        }
    } else {
        warnings.push(format!(
            "Quota snapshot file not found: {quota_file}; AGY seats treated as {strict_label}."
        ));
    }

    let quota_ctx = QuotaContext {
        quota_available,
        quota_stale,
        strict_stale,
        threshold,
        window_map: &window_map,
    };

    let opus_seat = evaluate_opus_seat(&opus_order, &manual_absent, &quota_ctx, &mut warnings);

    let mut seats: Vec<SeatOut> = Vec::with_capacity(3);
    seats.push(opus_seat);

    for seat in FIXED_OTHER_SEATS {
        let options = single_option_map(seat.option_key, seat.option_val);
        if seat.quota_windows.is_empty() {
            if manual_absent.contains(seat.seat_id) {
                seats.push(SeatOut::OtherFixed(OtherFixedSeatOut {
                    seat_id: seat.seat_id,
                    active_source_id: None,
                    provider_instance_id: seat.provider_instance_id,
                    fault_domain: seat.fault_domain,
                    model: seat.model,
                    options,
                    role: seat.role,
                    quota_windows: Vec::new(),
                    status: "absent",
                    metering: "unmetered_try",
                    reason: Some("manual_absent"),
                }));
            } else {
                seats.push(SeatOut::OtherFixed(OtherFixedSeatOut {
                    seat_id: seat.seat_id,
                    active_source_id: Some(seat.seat_id),
                    provider_instance_id: seat.provider_instance_id,
                    fault_domain: seat.fault_domain,
                    model: seat.model,
                    options,
                    role: seat.role,
                    quota_windows: Vec::new(),
                    status: "present",
                    metering: "unmetered_try",
                    reason: None,
                }));
            }
        } else {
            let res = evaluate_agy_candidate(
                seat.quota_windows,
                &quota_ctx,
                manual_absent.contains(seat.seat_id),
                seat.seat_id,
                &mut warnings,
            );
            seats.push(SeatOut::OtherAgy(OtherAgySeatOut {
                seat_id: seat.seat_id,
                active_source_id: res.available.then_some(seat.seat_id),
                provider_instance_id: seat.provider_instance_id,
                fault_domain: seat.fault_domain,
                model: seat.model,
                options,
                role: seat.role,
                quota_windows: seat.quota_windows.to_vec(),
                status: if res.available { "present" } else { "absent" },
                metering: res.metering,
                reason: res.reason,
                window_usage: res.window_usage,
                breached_windows: (!res.breached_windows.is_empty())
                    .then_some(res.breached_windows),
                missing_windows: (!res.missing_windows.is_empty() && strict_stale)
                    .then_some(res.missing_windows),
            }));
        }
    }

    let present_domains: Vec<&str> = seats
        .iter()
        .filter(|s| s.is_present())
        .map(SeatOut::fault_domain)
        .collect();
    let present_seats: Vec<&'static str> = seats
        .iter()
        .filter(|s| s.is_present())
        .map(SeatOut::seat_id)
        .collect();
    let present_sources: Vec<Option<&'static str>> = seats
        .iter()
        .filter(|s| s.is_present())
        .map(SeatOut::active_source_id)
        .collect();
    let absent_seats: Vec<AbsentSeatOut> = seats
        .iter()
        .filter(|s| !s.is_present())
        .map(|s| AbsentSeatOut {
            seat_id: s.seat_id(),
            reason: s.absent_reason(),
        })
        .collect();

    let quorum = evaluate_quorum(&present_domains);

    let mut should_convene = !present_seats.is_empty();
    let mut skip_reason: Option<&'static str> = None;
    let mut alternative: Option<&'static str> = None;

    if pure_calc {
        should_convene = false;
        skip_reason = Some("pure_calculation_task");
        alternative = Some(
            "先派 worker (muse/muse-ember-1.1 max) 跑脚本/回测/公式核算拿硬数据，暂不开异构圆桌。",
        );
    } else if urgent_mins.is_some_and(|m| m < 15.0) {
        should_convene = false;
        skip_reason = Some("urgent_under_15m");
        alternative = Some(
            "15 分钟内紧急事件直调单点顶模止血（涉资金/账本用 codex/gpt-6.2-sol max；涉合规/红队用 Opus 5.5 high）。",
        );
    } else if let (Some(rh), Some(ml)) = (reversible_hours, max_loss_cny)
        && rh <= 2.0
        && ml < 5000.0
    {
        should_convene = false;
        skip_reason = Some("reversible_low_loss");
        alternative = Some(
            "可逆耗时 ≤2h 且最大潜在损失 <5000 元，直接走日常主助理决策或常规 t3-gate.mjs 流程。",
        );
    } else if present_seats.is_empty() {
        should_convene = false;
        skip_reason = Some("no_available_seats");
        alternative =
            Some("所有圆桌席位均缺席，暂停推进不可逆动作，等待配额恢复或解除手动缺席后重算。");
    }

    let out = PlanOutput {
        ok: true,
        command: "plan",
        now: format_epoch_ms_iso(now_ms),
        should_convene,
        skip_reason,
        alternative,
        mode: quorum.mode,
        quorum_met: quorum.quorum_met,
        allow_r2: if should_convene {
            quorum.allow_r2
        } else {
            false
        },
        freeze_irreversible: quorum.freeze_irreversible,
        active_fault_domains: quorum.active_fault_domains,
        opus_order,
        threshold: js_number_value(threshold),
        max_stale_hours: js_number_value(max_stale_hours),
        strict_stale,
        quota_file,
        quota_available,
        quota_stale,
        selected_instance_id,
        checked_at,
        stale_hours,
        r0_file,
        r0_hash,
        r0_bytes,
        r0_oversize,
        present_seats,
        present_sources,
        absent_seats,
        seats,
        warnings,
    };

    Ok(format_pretty_json(&out))
}
