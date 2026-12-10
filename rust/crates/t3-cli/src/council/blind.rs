//! `prepare-r2` and `verify-r0` subcommands, identity-leak guard, and
//! deterministic blinding shuffle.

use super::io_guard::{
    MAX_REGULAR_FILE_BYTES, assert_valid_hash_format, detect_summary_identity_leak,
    find_forbidden_credential_key, is_hex_hash_16, read_and_hash_r0, read_regular_file_limited,
    scan_credential_text,
};
use super::plan_eval::evaluate_quorum;
use super::{
    CouncilError, FIXED_OTHER_SEATS, OPUS_SOURCE_AGY, OPUS_SOURCE_DEVIN, OrderedMap,
    format_pretty_json, parse_flags, single_option_map,
};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::collections::hash_map::RandomState;
use std::fmt::Write as _;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

const ALLOWED_STANCES: [&str; 4] = [
    "approve",
    "conditional",
    "reject",
    "refuse_insufficient_evidence",
];

const ALIASES: [&str; 3] = ["甲", "乙", "丙"];

const DEVILS_ADVOCATE_PROMPT: &str = "【强制反方任务】R1 出现全票一致，你被指定为强制反方（Devil's Advocate）：必须假设该方案在 30 天后彻底暴雷/失败，逆推完整失败路径（隐性前提崩塌、二阶连锁反应、现金流/合规失控点），并给出可量化的硬性止损红线。";

const BLIND_MAP_NOTICE: &str =
    "仅供主助理留底还原，严禁将 blindMap 或任何 seatId/模型名/provider 喂给 R2 线程";

pub(super) fn deterministic_shuffle<T>(mut items: Vec<T>, seed: &str) -> Vec<T> {
    if items.len() <= 1 {
        return items;
    }
    for i in (1..items.len()).rev() {
        let mut hasher = Sha256::new();
        hasher.update(format!("{seed}:{i}").as_bytes());
        let digest = hasher.finalize();
        let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let j = (val as usize) % (i + 1);
        items.swap(i, j);
    }
    items
}

fn random_hex_16() -> String {
    let mut buf = [0_u8; 8];
    let filled = File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok();
    if !filled {
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut h = RandomState::new().build_hasher();
        h.write_u128(now_nanos);
        h.write_u32(std::process::id());
        buf = h.finish().to_be_bytes();
    }
    let mut hex = String::with_capacity(16);
    for b in buf {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

#[derive(Clone, Debug)]
struct ResolvedR2Seat {
    canonical_seat_id: &'static str,
    source_id: &'static str,
    provider_instance_id: &'static str,
    fault_domain: &'static str,
    model: &'static str,
    option_key: &'static str,
    option_val: &'static str,
    role: &'static str,
}

fn resolve_r2_seat(
    seat_id: &str,
    explicit_fault_domain: Option<&str>,
) -> Result<ResolvedR2Seat, CouncilError> {
    match seat_id {
        "devin-opus" => {
            if let Some(fd) = explicit_fault_domain
                && fd != "devin"
            {
                return Err(CouncilError::new(
                    "INVALID_FAULT_DOMAIN",
                    format!("seatId \"devin-opus\" requires faultDomain \"devin\", got \"{fd}\""),
                ));
            }
            Ok(ResolvedR2Seat {
                canonical_seat_id: "opus",
                source_id: OPUS_SOURCE_DEVIN.source_id,
                provider_instance_id: OPUS_SOURCE_DEVIN.provider_instance_id,
                fault_domain: OPUS_SOURCE_DEVIN.fault_domain,
                model: OPUS_SOURCE_DEVIN.model,
                option_key: OPUS_SOURCE_DEVIN.option_key,
                option_val: OPUS_SOURCE_DEVIN.option_val,
                role: OPUS_SOURCE_DEVIN.role,
            })
        }
        "agy-opus" => {
            if let Some(fd) = explicit_fault_domain
                && fd != "antigravity"
            {
                return Err(CouncilError::new(
                    "INVALID_FAULT_DOMAIN",
                    format!(
                        "seatId \"agy-opus\" requires faultDomain \"antigravity\", got \"{fd}\""
                    ),
                ));
            }
            Ok(ResolvedR2Seat {
                canonical_seat_id: "opus",
                source_id: OPUS_SOURCE_AGY.source_id,
                provider_instance_id: OPUS_SOURCE_AGY.provider_instance_id,
                fault_domain: OPUS_SOURCE_AGY.fault_domain,
                model: OPUS_SOURCE_AGY.model,
                option_key: OPUS_SOURCE_AGY.option_key,
                option_val: OPUS_SOURCE_AGY.option_val,
                role: OPUS_SOURCE_AGY.role,
            })
        }
        "opus" => match explicit_fault_domain {
            Some("devin") => Ok(ResolvedR2Seat {
                canonical_seat_id: "opus",
                source_id: OPUS_SOURCE_DEVIN.source_id,
                provider_instance_id: OPUS_SOURCE_DEVIN.provider_instance_id,
                fault_domain: OPUS_SOURCE_DEVIN.fault_domain,
                model: OPUS_SOURCE_DEVIN.model,
                option_key: OPUS_SOURCE_DEVIN.option_key,
                option_val: OPUS_SOURCE_DEVIN.option_val,
                role: OPUS_SOURCE_DEVIN.role,
            }),
            Some("antigravity") => Ok(ResolvedR2Seat {
                canonical_seat_id: "opus",
                source_id: OPUS_SOURCE_AGY.source_id,
                provider_instance_id: OPUS_SOURCE_AGY.provider_instance_id,
                fault_domain: OPUS_SOURCE_AGY.fault_domain,
                model: OPUS_SOURCE_AGY.model,
                option_key: OPUS_SOURCE_AGY.option_key,
                option_val: OPUS_SOURCE_AGY.option_val,
                role: OPUS_SOURCE_AGY.role,
            }),
            other => Err(CouncilError::with_extra(
                "INVALID_FAULT_DOMAIN",
                "seatId \"opus\" requires explicit faultDomain (\"devin\" or \"antigravity\")",
                vec![
                    ("seatId", Value::String(seat_id.to_owned())),
                    (
                        "faultDomain",
                        other.map_or(Value::Null, |s| Value::String(s.to_owned())),
                    ),
                ],
            )),
        },
        _ => {
            if let Some(fixed) = FIXED_OTHER_SEATS.iter().find(|s| s.seat_id == seat_id) {
                if let Some(fd) = explicit_fault_domain
                    && fd != fixed.fault_domain
                {
                    return Err(CouncilError::new(
                        "INVALID_FAULT_DOMAIN",
                        format!(
                            "seatId \"{seat_id}\" requires faultDomain \"{}\", got \"{fd}\"",
                            fixed.fault_domain
                        ),
                    ));
                }
                return Ok(ResolvedR2Seat {
                    canonical_seat_id: fixed.seat_id,
                    source_id: fixed.seat_id,
                    provider_instance_id: fixed.provider_instance_id,
                    fault_domain: fixed.fault_domain,
                    model: fixed.model,
                    option_key: fixed.option_key,
                    option_val: fixed.option_val,
                    role: fixed.role,
                });
            }
            Err(CouncilError::with_extra(
                "UNKNOWN_SEAT_ID",
                format!(
                    "Unknown or invalid seatId \"{seat_id}\" (allowed: opus,devin-opus,agy-opus,codex-sol,agy-carbon)"
                ),
                vec![("seatId", Value::String(seat_id.to_owned()))],
            ))
        }
    }
}

struct NormalizedStance {
    seat_id: String,
    canonical_seat_id: &'static str,
    stance: String,
    summary: String,
    seat_def: ResolvedR2Seat,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RefusingSeatOut {
    seat_id: String,
    canonical_seat_id: &'static str,
    fault_domain: &'static str,
    summary: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrepareR2RefuseOutput {
    ok: bool,
    command: &'static str,
    r0_hash: Option<String>,
    allow_r2: bool,
    action: &'static str,
    freeze_irreversible: bool,
    refusing_seats: Vec<RefusingSeatOut>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrepareR2HaltOutput {
    ok: bool,
    command: &'static str,
    r0_hash: Option<String>,
    allow_r2: bool,
    mode: &'static str,
    quorum_met: bool,
    freeze_irreversible: bool,
    active_fault_domains: Vec<String>,
    action: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BlindMapEntryOut {
    seat_id: String,
    canonical_seat_id: &'static str,
    source_id: &'static str,
    provider_instance_id: &'static str,
    fault_domain: &'static str,
    model: &'static str,
    options: OrderedMap<String>,
    role: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AnonymousStanceOut {
    alias: &'static str,
    stance: String,
    summary: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RebuttalAssignmentOut {
    alias: &'static str,
    primary_target: &'static str,
    secondary_target: Option<&'static str>,
    forced_devils_advocate: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    devils_advocate_prompt: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrepareR2Output {
    ok: bool,
    command: &'static str,
    r0_hash: Option<String>,
    mode: &'static str,
    quorum_met: bool,
    allow_r2: bool,
    freeze_irreversible: bool,
    active_fault_domains: Vec<String>,
    seed: String,
    unanimous_detected: bool,
    blind_map_notice: &'static str,
    blind_map: OrderedMap<BlindMapEntryOut>,
    anonymous_stances: Vec<AnonymousStanceOut>,
    rebuttal_assignments: Vec<RebuttalAssignmentOut>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IdentityLeakItemOut {
    seat_id: String,
    matched_marker: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct IdentityLeakErrorOut {
    ok: bool,
    error: &'static str,
    message: &'static str,
    leaks: Vec<IdentityLeakItemOut>,
    hint: &'static str,
}

fn value_as_js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

pub(super) fn handle_prepare_r2(argv: &[String]) -> Result<String, CouncilError> {
    let flags = parse_flags(argv, &[], &["input", "seed", "r0-hash"], &[])?;

    let Some(input_arg) = flags.get_str("input") else {
        return Err(CouncilError::new(
            "MISSING_REQUIRED_FLAG",
            "prepare-r2 requires --input <r1.json>",
        ));
    };

    let expected_r0_hash = match flags.get_str("r0-hash") {
        Some(val) => Some(assert_valid_hash_format("r0-hash", val)?),
        None => None,
    };

    let read_res = read_regular_file_limited(
        input_arg,
        "input",
        MAX_REGULAR_FILE_BYTES,
        false,
        "INPUT_UNREADABLE",
    )?;
    let input_path = read_res.resolved;
    let buffer = read_res.buffer.unwrap_or_default();
    let raw_text = String::from_utf8_lossy(&buffer);
    scan_credential_text(&raw_text, "input", &input_path)?;

    let data: Value = serde_json::from_str(&raw_text).map_err(|_| {
        CouncilError::with_extra(
            "INVALID_JSON",
            "Invalid JSON format",
            vec![("path", Value::String(input_path.clone()))],
        )
    })?;

    let Some(data_obj) = data.as_object() else {
        return Err(CouncilError::new(
            "INVALID_INPUT",
            "Input JSON root must be an object",
        ));
    };

    if let Some((key, key_path)) = find_forbidden_credential_key(&data) {
        return Err(CouncilError::with_extra(
            "CREDENTIAL_FILE_FORBIDDEN",
            format!("Input JSON contains forbidden credential key \"{key_path}\""),
            vec![
                ("path", Value::String(input_path)),
                ("forbiddenKey", Value::String(key)),
                ("keyPath", Value::String(key_path)),
            ],
        ));
    }

    if let Some(expected) = expected_r0_hash {
        let actual = data_obj
            .get("r0Hash")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());
        let matches = actual
            .as_deref()
            .is_some_and(|a| is_hex_hash_16(a) && a == expected);
        if !matches {
            return Err(CouncilError::with_extra(
                "R0_HASH_MISMATCH",
                format!(
                    "R0 hash mismatch: expected=\"{expected}\", actual=\"{}\"",
                    actual.as_deref().unwrap_or("")
                ),
                vec![
                    ("expectedR0Hash", Value::String(expected)),
                    ("actualR0Hash", actual.map_or(Value::Null, Value::String)),
                ],
            ));
        }
    }

    let Some(stances_arr) = data_obj.get("stances").and_then(Value::as_array) else {
        return Err(CouncilError::new(
            "INVALID_INPUT",
            "Input JSON must include a non-empty \"stances\" array",
        ));
    };
    if stances_arr.is_empty() {
        return Err(CouncilError::new(
            "INVALID_INPUT",
            "Input JSON must include a non-empty \"stances\" array",
        ));
    }

    let mut seen_canonical: HashSet<&'static str> = HashSet::new();
    let mut normalized: Vec<NormalizedStance> = Vec::with_capacity(stances_arr.len());

    for (idx, item) in stances_arr.iter().enumerate() {
        if !item.is_object() && !item.is_array() {
            return Err(CouncilError::new(
                "INVALID_INPUT",
                format!("stances[{idx}] must be an object"),
            ));
        }
        let item_obj = item.as_object();
        let Some(seat_id) = item_obj
            .and_then(|o| o.get("seatId"))
            .and_then(Value::as_str)
        else {
            return Err(CouncilError::new(
                "UNKNOWN_SEAT_ID",
                format!("Missing or non-string seatId at stances[{idx}]"),
            ));
        };

        let explicit_fd = match item_obj.and_then(|o| o.get("faultDomain")) {
            None => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => {
                return Err(CouncilError::new(
                    "INVALID_FAULT_DOMAIN",
                    format!("faultDomain at stances[{idx}] must be a string"),
                ));
            }
        };

        let seat_def = resolve_r2_seat(seat_id, explicit_fd)?;
        if !seen_canonical.insert(seat_def.canonical_seat_id) {
            return Err(CouncilError::with_extra(
                "DUPLICATE_SEAT_ID",
                format!(
                    "Duplicate seat \"{seat_id}\" (canonical: \"{}\") in stances",
                    seat_def.canonical_seat_id
                ),
                vec![
                    ("seatId", Value::String(seat_id.to_owned())),
                    (
                        "canonicalSeatId",
                        Value::String(seat_def.canonical_seat_id.to_owned()),
                    ),
                ],
            ));
        }

        let stance_val = item_obj.and_then(|o| o.get("stance"));
        let valid_stance = stance_val
            .and_then(Value::as_str)
            .filter(|s| ALLOWED_STANCES.contains(s));
        let Some(stance) = valid_stance else {
            let mut extra = vec![("seatId", Value::String(seat_id.to_owned()))];
            if let Some(sv) = stance_val {
                extra.push(("stance", sv.clone()));
            }
            return Err(CouncilError::with_extra(
                "INVALID_STANCE",
                format!(
                    "Invalid stance \"{}\" for seat \"{seat_id}\" (allowed: {})",
                    value_as_js_string(stance_val),
                    ALLOWED_STANCES.join("|")
                ),
                extra,
            ));
        };

        let summary_trimmed = item_obj
            .and_then(|o| o.get("summary"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(summary) = summary_trimmed else {
            return Err(CouncilError::with_extra(
                "INVALID_SUMMARY",
                format!("Missing or empty summary for seat \"{seat_id}\""),
                vec![("seatId", Value::String(seat_id.to_owned()))],
            ));
        };

        normalized.push(NormalizedStance {
            seat_id: seat_id.to_owned(),
            canonical_seat_id: seat_def.canonical_seat_id,
            stance: stance.to_owned(),
            summary: summary.to_owned(),
            seat_def,
        });
    }

    let r0_hash_out = data_obj
        .get("r0Hash")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let refusing_seats: Vec<RefusingSeatOut> = normalized
        .iter()
        .filter(|x| x.stance == "refuse_insufficient_evidence")
        .map(|x| RefusingSeatOut {
            seat_id: x.seat_id.clone(),
            canonical_seat_id: x.canonical_seat_id,
            fault_domain: x.seat_def.fault_domain,
            summary: x.summary.clone(),
        })
        .collect();

    if !refusing_seats.is_empty() {
        let out = PrepareR2RefuseOutput {
            ok: true,
            command: "prepare-r2",
            r0_hash: r0_hash_out,
            allow_r2: false,
            action: "STOP_AND_SUPPLEMENT_R0",
            freeze_irreversible: true,
            refusing_seats,
        };
        return Ok(format_pretty_json(&out));
    }

    let domains: Vec<&str> = normalized.iter().map(|x| x.seat_def.fault_domain).collect();
    let quorum = evaluate_quorum(&domains);
    if !quorum.allow_r2 {
        let out = PrepareR2HaltOutput {
            ok: true,
            command: "prepare-r2",
            r0_hash: r0_hash_out,
            allow_r2: false,
            mode: quorum.mode,
            quorum_met: false,
            freeze_irreversible: true,
            active_fault_domains: quorum.active_fault_domains,
            action: "HALT_R2_SINGLE_DOMAIN",
        };
        return Ok(format_pretty_json(&out));
    }

    let mut leaks: Vec<IdentityLeakItemOut> = Vec::new();
    for entry in &normalized {
        if let Some(marker) = detect_summary_identity_leak(&entry.summary) {
            leaks.push(IdentityLeakItemOut {
                seat_id: entry.seat_id.clone(),
                matched_marker: marker,
            });
        }
    }
    if !leaks.is_empty() {
        let msg = "One or more R1 summaries contain identity markers and cannot enter anonymous R2";
        let payload = IdentityLeakErrorOut {
            ok: false,
            error: "SUMMARY_IDENTITY_LEAK",
            message: msg,
            leaks,
            hint: "请先移除摘要中的席位ID、模型名、Provider 名称或红队/蓝队/架构席角色标签后再运行 prepare-r2",
        };
        return Err(CouncilError::from_preformatted(
            "SUMMARY_IDENTITY_LEAK",
            msg,
            &payload,
        ));
    }

    let seed = flags
        .get_str("seed")
        .map_or_else(random_hex_16, str::to_owned);

    normalized.sort_by(|a, b| a.canonical_seat_id.cmp(b.canonical_seat_id));
    let shuffled = deterministic_shuffle(normalized, &seed);

    let unique_stances: HashSet<&str> = shuffled.iter().map(|x| x.stance.as_str()).collect();
    let unanimous_detected = unique_stances.len() == 1;

    let mut blind_map: OrderedMap<BlindMapEntryOut> = OrderedMap::new();
    let mut anonymous_stances: Vec<AnonymousStanceOut> = Vec::with_capacity(shuffled.len());

    for (i, entry) in shuffled.iter().enumerate() {
        let alias = ALIASES.get(i).copied().unwrap_or("甲");
        blind_map.insert(
            alias,
            BlindMapEntryOut {
                seat_id: entry.seat_id.clone(),
                canonical_seat_id: entry.canonical_seat_id,
                source_id: entry.seat_def.source_id,
                provider_instance_id: entry.seat_def.provider_instance_id,
                fault_domain: entry.seat_def.fault_domain,
                model: entry.seat_def.model,
                options: single_option_map(entry.seat_def.option_key, entry.seat_def.option_val),
                role: entry.seat_def.role,
            },
        );
        anonymous_stances.push(AnonymousStanceOut {
            alias,
            stance: entry.stance.clone(),
            summary: entry.summary.clone(),
        });
    }

    let rebuttal_assignments = if shuffled.len() == 3 {
        vec![
            RebuttalAssignmentOut {
                alias: "甲",
                primary_target: "乙",
                secondary_target: Some("丙"),
                forced_devils_advocate: unanimous_detected,
                devils_advocate_prompt: unanimous_detected.then_some(DEVILS_ADVOCATE_PROMPT),
            },
            RebuttalAssignmentOut {
                alias: "乙",
                primary_target: "丙",
                secondary_target: Some("甲"),
                forced_devils_advocate: false,
                devils_advocate_prompt: None,
            },
            RebuttalAssignmentOut {
                alias: "丙",
                primary_target: "甲",
                secondary_target: Some("乙"),
                forced_devils_advocate: false,
                devils_advocate_prompt: None,
            },
        ]
    } else {
        vec![
            RebuttalAssignmentOut {
                alias: "甲",
                primary_target: "乙",
                secondary_target: None,
                forced_devils_advocate: unanimous_detected,
                devils_advocate_prompt: unanimous_detected.then_some(DEVILS_ADVOCATE_PROMPT),
            },
            RebuttalAssignmentOut {
                alias: "乙",
                primary_target: "甲",
                secondary_target: None,
                forced_devils_advocate: false,
                devils_advocate_prompt: None,
            },
        ]
    };

    let out = PrepareR2Output {
        ok: true,
        command: "prepare-r2",
        r0_hash: r0_hash_out,
        mode: quorum.mode,
        quorum_met: true,
        allow_r2: true,
        freeze_irreversible: false,
        active_fault_domains: quorum.active_fault_domains,
        seed,
        unanimous_detected,
        blind_map_notice: BLIND_MAP_NOTICE,
        blind_map,
        anonymous_stances,
        rebuttal_assignments,
    };

    Ok(format_pretty_json(&out))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VerifyR0Output {
    ok: bool,
    command: &'static str,
    r0_file: String,
    r0_hash: String,
    expected_hash: String,
    r0_bytes: usize,
}

pub(super) fn handle_verify_r0(argv: &[String]) -> Result<String, CouncilError> {
    let flags = parse_flags(argv, &[], &["r0-file", "expected-hash"], &[])?;

    let Some(r0_arg) = flags.get_str("r0-file") else {
        return Err(CouncilError::new(
            "MISSING_REQUIRED_FLAG",
            "verify-r0 requires --r0-file <path>",
        ));
    };
    let Some(expected_arg) = flags.get_str("expected-hash") else {
        return Err(CouncilError::new(
            "MISSING_REQUIRED_FLAG",
            "verify-r0 requires --expected-hash <hash>",
        ));
    };

    let expected_hash = assert_valid_hash_format("expected-hash", expected_arg)?;
    let info = read_and_hash_r0(r0_arg)?;
    if info.r0_hash != expected_hash {
        return Err(CouncilError::with_extra(
            "R0_HASH_MISMATCH",
            format!(
                "R0 file drifted: expected={expected_hash}, actual={}",
                info.r0_hash
            ),
            vec![
                ("r0File", Value::String(info.resolved)),
                ("r0Hash", Value::String(info.r0_hash)),
                ("expectedHash", Value::String(expected_hash)),
                ("r0Bytes", Value::from(info.r0_bytes)),
            ],
        ));
    }

    let out = VerifyR0Output {
        ok: true,
        command: "verify-r0",
        r0_file: info.resolved,
        r0_hash: info.r0_hash,
        expected_hash,
        r0_bytes: info.r0_bytes,
    };
    Ok(format_pretty_json(&out))
}
