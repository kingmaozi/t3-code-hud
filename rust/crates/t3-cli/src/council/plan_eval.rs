//! Seat & quorum evaluators (`evaluateQuorum`, `evaluateAgyCandidate`,
//! `evaluateOpusSeat`) and typed JSON output structs for `t3-hub council plan`.

use super::{OPUS_ROLE, OrderedMap, js_number_value, opus_source_def, single_option_map};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug)]
pub(super) struct QuorumEval {
    pub(super) mode: &'static str,
    pub(super) quorum_met: bool,
    pub(super) allow_r2: bool,
    pub(super) freeze_irreversible: bool,
    pub(super) active_fault_domains: Vec<String>,
}

pub(super) fn evaluate_quorum(present_fault_domains: &[&str]) -> QuorumEval {
    let mut active_fault_domains: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for &fd in present_fault_domains {
        if seen.insert(fd) {
            active_fault_domains.push(fd.to_owned());
        }
    }

    let count = present_fault_domains.len();
    let domain_count = active_fault_domains.len();

    if count == 3 && domain_count >= 2 {
        QuorumEval {
            mode: "full_council_3",
            quorum_met: true,
            allow_r2: true,
            freeze_irreversible: false,
            active_fault_domains,
        }
    } else if count == 2 && domain_count >= 2 {
        QuorumEval {
            mode: "dual_domain_2",
            quorum_met: true,
            allow_r2: true,
            freeze_irreversible: false,
            active_fault_domains,
        }
    } else if count >= 1 && domain_count < 2 {
        QuorumEval {
            mode: "single_domain_risk_only",
            quorum_met: false,
            allow_r2: false,
            freeze_irreversible: true,
            active_fault_domains,
        }
    } else {
        QuorumEval {
            mode: "suspended_no_quorum",
            quorum_met: false,
            allow_r2: false,
            freeze_irreversible: true,
            active_fault_domains,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BreachedWindowOut {
    pub(super) id: String,
    pub(super) used_percent: Value,
    pub(super) threshold: Value,
}

pub(super) struct AgyCandidateEval {
    pub(super) available: bool,
    pub(super) metering: &'static str,
    pub(super) reason: Option<&'static str>,
    pub(super) window_usage: OrderedMap<Value>,
    pub(super) breached_windows: Vec<BreachedWindowOut>,
    pub(super) missing_windows: Vec<String>,
}

pub(super) struct QuotaContext<'a> {
    pub(super) quota_available: bool,
    pub(super) quota_stale: bool,
    pub(super) strict_stale: bool,
    pub(super) threshold: f64,
    pub(super) window_map: &'a HashMap<String, f64>,
}

pub(super) fn evaluate_agy_candidate(
    quota_windows: &[&str],
    ctx: &QuotaContext<'_>,
    manual_absent: bool,
    label: &str,
    warnings: &mut Vec<String>,
) -> AgyCandidateEval {
    let mut window_usage: OrderedMap<Value> = OrderedMap::new();
    let mut missing_windows: Vec<String> = Vec::new();
    for &wid in quota_windows {
        if let Some(&val) = ctx.window_map.get(wid) {
            window_usage.insert(wid, js_number_value(val));
        } else {
            missing_windows.push(wid.to_owned());
        }
    }

    if manual_absent {
        return AgyCandidateEval {
            available: false,
            metering: "metered",
            reason: Some("manual_absent"),
            window_usage,
            breached_windows: Vec::new(),
            missing_windows,
        };
    }

    if !ctx.quota_available {
        if ctx.strict_stale {
            return AgyCandidateEval {
                available: false,
                metering: "unavailable",
                reason: Some("quota_stale"),
                window_usage,
                breached_windows: Vec::new(),
                missing_windows,
            };
        }
        return AgyCandidateEval {
            available: true,
            metering: "unmetered_try",
            reason: None,
            window_usage,
            breached_windows: Vec::new(),
            missing_windows,
        };
    }

    if ctx.quota_stale && ctx.strict_stale {
        return AgyCandidateEval {
            available: false,
            metering: "stale",
            reason: Some("quota_stale"),
            window_usage,
            breached_windows: Vec::new(),
            missing_windows,
        };
    }

    let mut breached_windows: Vec<BreachedWindowOut> = Vec::new();
    for &wid in quota_windows {
        if let Some(&val) = ctx.window_map.get(wid)
            && val >= ctx.threshold
        {
            breached_windows.push(BreachedWindowOut {
                id: wid.to_owned(),
                used_percent: js_number_value(val),
                threshold: js_number_value(ctx.threshold),
            });
        }
    }

    if !breached_windows.is_empty() {
        return AgyCandidateEval {
            available: false,
            metering: "metered",
            reason: Some("quota_threshold_exceeded"),
            window_usage,
            breached_windows,
            missing_windows,
        };
    }

    if !missing_windows.is_empty() && ctx.strict_stale {
        warnings.push(format!(
            "Missing required quota windows for {label} ({}) under --strict-stale.",
            missing_windows.join(", ")
        ));
        return AgyCandidateEval {
            available: false,
            metering: "incomplete",
            reason: Some("quota_window_missing"),
            window_usage,
            breached_windows: Vec::new(),
            missing_windows,
        };
    }

    let any_window_known = !window_usage.is_empty();
    if !any_window_known {
        warnings.push(format!(
            "No matching quota windows found for {label} ({}); treating as unmetered_try.",
            quota_windows.join(", ")
        ));
    }

    AgyCandidateEval {
        available: true,
        metering: if any_window_known {
            "metered"
        } else {
            "unmetered_try"
        },
        reason: None,
        window_usage,
        breached_windows: Vec::new(),
        missing_windows,
    }
}

struct OpusCandidateEval {
    source: &'static str,
    source_id: &'static str,
    provider_instance_id: &'static str,
    fault_domain: &'static str,
    model: &'static str,
    options: OrderedMap<String>,
    quota_windows: Vec<&'static str>,
    available: bool,
    metering: &'static str,
    reason: Option<&'static str>,
    window_usage: Option<OrderedMap<Value>>,
    breached_windows: Vec<BreachedWindowOut>,
    missing_windows: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CandidateStatusOut {
    pub(super) source_id: &'static str,
    pub(super) source: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) available: bool,
    pub(super) reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) window_usage: Option<OrderedMap<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) breached_windows: Option<Vec<BreachedWindowOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) missing_windows: Option<Vec<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FallbackTargetOut {
    pub(super) source_id: &'static str,
    pub(super) source: &'static str,
    pub(super) provider_instance_id: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) model: &'static str,
    pub(super) options: OrderedMap<String>,
    pub(super) quota_windows: Vec<&'static str>,
    pub(super) metering: &'static str,
    pub(super) fallback_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) window_usage: Option<OrderedMap<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) breached_windows: Option<Vec<BreachedWindowOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) missing_windows: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) unavailable_reason: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpusAbsentSeatOut {
    pub(super) seat_id: &'static str,
    pub(super) active_source_id: Option<&'static str>,
    pub(super) source: Option<&'static str>,
    pub(super) provider_instance_id: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) model: &'static str,
    pub(super) options: OrderedMap<String>,
    pub(super) role: &'static str,
    pub(super) quota_windows: Vec<&'static str>,
    pub(super) opus_order: Vec<String>,
    pub(super) status: &'static str,
    pub(super) metering: &'static str,
    pub(super) reason: String,
    pub(super) fallback_target: Option<FallbackTargetOut>,
    pub(super) fallback_ready: bool,
    pub(super) candidate_statuses: Vec<CandidateStatusOut>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpusPresentSeatOut {
    pub(super) seat_id: &'static str,
    pub(super) active_source_id: &'static str,
    pub(super) source: &'static str,
    pub(super) provider_instance_id: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) model: &'static str,
    pub(super) options: OrderedMap<String>,
    pub(super) role: &'static str,
    pub(super) quota_windows: Vec<&'static str>,
    pub(super) opus_order: Vec<String>,
    pub(super) status: &'static str,
    pub(super) metering: &'static str,
    pub(super) reason: Option<&'static str>,
    pub(super) failover_triggered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) primary_unavailable_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) failed_over_from: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) window_usage: Option<OrderedMap<Value>>,
    pub(super) fallback_target: Option<FallbackTargetOut>,
    pub(super) fallback_ready: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OtherFixedSeatOut {
    pub(super) seat_id: &'static str,
    pub(super) active_source_id: Option<&'static str>,
    pub(super) provider_instance_id: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) model: &'static str,
    pub(super) options: OrderedMap<String>,
    pub(super) role: &'static str,
    pub(super) quota_windows: Vec<&'static str>,
    pub(super) status: &'static str,
    pub(super) metering: &'static str,
    pub(super) reason: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OtherAgySeatOut {
    pub(super) seat_id: &'static str,
    pub(super) active_source_id: Option<&'static str>,
    pub(super) provider_instance_id: &'static str,
    pub(super) fault_domain: &'static str,
    pub(super) model: &'static str,
    pub(super) options: OrderedMap<String>,
    pub(super) role: &'static str,
    pub(super) quota_windows: Vec<&'static str>,
    pub(super) status: &'static str,
    pub(super) metering: &'static str,
    pub(super) reason: Option<&'static str>,
    pub(super) window_usage: OrderedMap<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) breached_windows: Option<Vec<BreachedWindowOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) missing_windows: Option<Vec<String>>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum SeatOut {
    OpusAbsent(OpusAbsentSeatOut),
    OpusPresent(OpusPresentSeatOut),
    OtherFixed(OtherFixedSeatOut),
    OtherAgy(OtherAgySeatOut),
}

impl SeatOut {
    pub(super) fn is_present(&self) -> bool {
        match self {
            Self::OpusPresent(_) => true,
            Self::OpusAbsent(_) => false,
            Self::OtherFixed(s) => s.status == "present",
            Self::OtherAgy(s) => s.status == "present",
        }
    }

    pub(super) fn seat_id(&self) -> &'static str {
        match self {
            Self::OpusAbsent(s) => s.seat_id,
            Self::OpusPresent(s) => s.seat_id,
            Self::OtherFixed(s) => s.seat_id,
            Self::OtherAgy(s) => s.seat_id,
        }
    }

    pub(super) fn active_source_id(&self) -> Option<&'static str> {
        match self {
            Self::OpusAbsent(s) => s.active_source_id,
            Self::OpusPresent(s) => Some(s.active_source_id),
            Self::OtherFixed(s) => s.active_source_id,
            Self::OtherAgy(s) => s.active_source_id,
        }
    }

    pub(super) fn fault_domain(&self) -> &'static str {
        match self {
            Self::OpusAbsent(s) => s.fault_domain,
            Self::OpusPresent(s) => s.fault_domain,
            Self::OtherFixed(s) => s.fault_domain,
            Self::OtherAgy(s) => s.fault_domain,
        }
    }

    pub(super) fn absent_reason(&self) -> Option<String> {
        match self {
            Self::OpusAbsent(s) => Some(s.reason.clone()),
            Self::OpusPresent(s) => s.reason.map(str::to_owned),
            Self::OtherFixed(s) => s.reason.map(str::to_owned),
            Self::OtherAgy(s) => s.reason.map(str::to_owned),
        }
    }
}

pub(super) fn evaluate_opus_seat(
    opus_order: &[String],
    manual_absent: &HashSet<String>,
    ctx: &QuotaContext<'_>,
    warnings: &mut Vec<String>,
) -> SeatOut {
    let whole_absent = manual_absent.contains("opus");
    let mut candidates: Vec<OpusCandidateEval> = Vec::with_capacity(opus_order.len());

    for src_key in opus_order {
        let Some(def) = opus_source_def(src_key) else {
            continue;
        };
        if src_key == "devin" {
            let is_absent = whole_absent || manual_absent.contains("devin-opus");
            candidates.push(OpusCandidateEval {
                source: def.source,
                source_id: def.source_id,
                provider_instance_id: def.provider_instance_id,
                fault_domain: def.fault_domain,
                model: def.model,
                options: single_option_map(def.option_key, def.option_val),
                quota_windows: def.quota_windows.to_vec(),
                available: !is_absent,
                metering: "unmetered_try",
                reason: if is_absent {
                    Some("manual_absent")
                } else {
                    None
                },
                window_usage: None,
                breached_windows: Vec::new(),
                missing_windows: Vec::new(),
            });
        } else {
            let agy_res = evaluate_agy_candidate(
                def.quota_windows,
                ctx,
                whole_absent || manual_absent.contains("agy-opus"),
                "agy-opus",
                warnings,
            );
            candidates.push(OpusCandidateEval {
                source: def.source,
                source_id: def.source_id,
                provider_instance_id: def.provider_instance_id,
                fault_domain: def.fault_domain,
                model: def.model,
                options: single_option_map(def.option_key, def.option_val),
                quota_windows: def.quota_windows.to_vec(),
                available: agy_res.available,
                metering: agy_res.metering,
                reason: agy_res.reason,
                window_usage: Some(agy_res.window_usage),
                breached_windows: agy_res.breached_windows,
                missing_windows: agy_res.missing_windows,
            });
        }
    }

    let selected_idx = candidates.iter().position(|c| c.available);
    let Some(primary) = candidates.first() else {
        return SeatOut::OpusAbsent(OpusAbsentSeatOut {
            seat_id: "opus",
            active_source_id: None,
            source: None,
            provider_instance_id: "",
            fault_domain: "",
            model: "",
            options: OrderedMap::new(),
            role: OPUS_ROLE,
            quota_windows: Vec::new(),
            opus_order: opus_order.to_vec(),
            status: "absent",
            metering: "unmetered_try",
            reason: String::new(),
            fallback_target: None,
            fallback_ready: false,
            candidate_statuses: Vec::new(),
        });
    };

    let Some(idx) = selected_idx else {
        let mut unique_reasons: Vec<&'static str> = Vec::new();
        for c in &candidates {
            if let Some(r) = c.reason
                && !unique_reasons.contains(&r)
            {
                unique_reasons.push(r);
            }
        }
        let summary_reason = if unique_reasons.len() == 1 {
            unique_reasons[0].to_owned()
        } else {
            candidates
                .iter()
                .map(|c| format!("{}:{}", c.source_id, c.reason.unwrap_or("null")))
                .collect::<Vec<_>>()
                .join(";")
        };

        let candidate_statuses = candidates
            .iter()
            .map(|c| CandidateStatusOut {
                source_id: c.source_id,
                source: c.source,
                fault_domain: c.fault_domain,
                available: c.available,
                reason: c.reason,
                window_usage: c.window_usage.clone(),
                breached_windows: (!c.breached_windows.is_empty())
                    .then(|| c.breached_windows.clone()),
                missing_windows: (!c.missing_windows.is_empty()).then(|| c.missing_windows.clone()),
            })
            .collect();

        return SeatOut::OpusAbsent(OpusAbsentSeatOut {
            seat_id: "opus",
            active_source_id: None,
            source: None,
            provider_instance_id: primary.provider_instance_id,
            fault_domain: primary.fault_domain,
            model: primary.model,
            options: primary.options.clone(),
            role: OPUS_ROLE,
            quota_windows: primary.quota_windows.clone(),
            opus_order: opus_order.to_vec(),
            status: "absent",
            metering: primary.metering,
            reason: summary_reason,
            fallback_target: None,
            fallback_ready: false,
            candidate_statuses,
        });
    };

    let chosen = &candidates[idx];
    let fallback_target = candidates.get(idx + 1).map(|next| FallbackTargetOut {
        source_id: next.source_id,
        source: next.source,
        provider_instance_id: next.provider_instance_id,
        fault_domain: next.fault_domain,
        model: next.model,
        options: next.options.clone(),
        quota_windows: next.quota_windows.clone(),
        metering: next.metering,
        fallback_ready: next.available,
        window_usage: next.window_usage.clone(),
        breached_windows: (!next.breached_windows.is_empty())
            .then(|| next.breached_windows.clone()),
        missing_windows: (!next.missing_windows.is_empty()).then(|| next.missing_windows.clone()),
        unavailable_reason: next.reason,
    });
    let fallback_ready = fallback_target.as_ref().is_some_and(|ft| ft.fallback_ready);
    let failover_triggered = idx > 0;

    SeatOut::OpusPresent(OpusPresentSeatOut {
        seat_id: "opus",
        active_source_id: chosen.source_id,
        source: chosen.source,
        provider_instance_id: chosen.provider_instance_id,
        fault_domain: chosen.fault_domain,
        model: chosen.model,
        options: chosen.options.clone(),
        role: OPUS_ROLE,
        quota_windows: chosen.quota_windows.clone(),
        opus_order: opus_order.to_vec(),
        status: "present",
        metering: chosen.metering,
        reason: None,
        failover_triggered,
        primary_unavailable_reason: failover_triggered.then_some(primary.reason).flatten(),
        failed_over_from: failover_triggered.then_some(primary.source_id),
        window_usage: chosen.window_usage.clone(),
        fallback_target,
        fallback_ready,
    })
}
