//! V3 dual-mode 7-symptom anti-false-positive adjudication engine,
//! idempotent observation tracking, milestone armory nudges, and
//! deterministic L2 execution template firewall.
pub use crate::context::Purpose;
use crate::{
    Error, ExecutionIntent, RedactionOutcome, Result, ScopeKey, SessionVault, Store,
    workspace::WorkspaceContext,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use t3_core::sha256_hex;

/// Cooldown window between distinct milestone armory nudges in the same scope (30 minutes).
pub const ARMORY_NUDGE_COOLDOWN_MS: i64 = 30 * 60 * 1000;

/// Seven prioritized supervision symptoms (1 = highest priority, 7 = lowest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymptomKind {
    RedlineConflict,
    ScopeBloat,
    MissingVerification,
    RepeatMistake,
    RootCauseBypass,
    JargonOrVague,
    ActiveExplore,
}

impl SymptomKind {
    pub const ALL: [Self; 7] = [
        Self::RedlineConflict,
        Self::ScopeBloat,
        Self::MissingVerification,
        Self::RepeatMistake,
        Self::RootCauseBypass,
        Self::JargonOrVague,
        Self::ActiveExplore,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RedlineConflict => "redline_conflict",
            Self::ScopeBloat => "scope_bloat",
            Self::MissingVerification => "missing_verification",
            Self::RepeatMistake => "repeat_mistake",
            Self::RootCauseBypass => "root_cause_bypass",
            Self::JargonOrVague => "jargon_or_vague",
            Self::ActiveExplore => "active_explore",
        }
    }

    pub fn from_str_kind(s: &str) -> Option<Self> {
        match s {
            "redline_conflict" => Some(Self::RedlineConflict),
            "scope_bloat" => Some(Self::ScopeBloat),
            "missing_verification" => Some(Self::MissingVerification),
            "repeat_mistake" => Some(Self::RepeatMistake),
            "root_cause_bypass" => Some(Self::RootCauseBypass),
            "jargon_or_vague" => Some(Self::JargonOrVague),
            "active_explore" => Some(Self::ActiveExplore),
            _ => None,
        }
    }

    pub fn priority(self) -> u8 {
        match self {
            Self::RedlineConflict => 1,
            Self::ScopeBloat => 2,
            Self::MissingVerification => 3,
            Self::RepeatMistake => 4,
            Self::RootCauseBypass => 5,
            Self::JargonOrVague => 6,
            Self::ActiveExplore => 7,
        }
    }
}

/// Persisted row from `companion_observations` (excluding internal rows when listed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservationRecord {
    pub kind: String,
    pub fingerprint: String,
    pub hit_count: i64,
    pub first_sequence: i64,
    pub last_sequence: i64,
    pub evidence_ids: Vec<String>,
    pub shown_at_ms: i64,
    pub suppressed_until_ms: i64,
    pub status: String,
}

/// Parsed supervision preferences from `companion_strategy.preferences_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisionPreferences {
    pub sensitivity: String,
    pub enabled_symptoms: BTreeMap<String, bool>,
    pub tab_length: String,
}

impl Default for SupervisionPreferences {
    fn default() -> Self {
        Self {
            sensitivity: "normal".to_owned(),
            enabled_symptoms: BTreeMap::new(),
            tab_length: "medium".to_owned(),
        }
    }
}

impl SupervisionPreferences {
    pub fn from_value(v: &Value) -> Self {
        let mut prefs = Self::default();
        let Some(obj) = v.as_object() else {
            return prefs;
        };
        if let Some(s) = obj.get("sensitivity").and_then(Value::as_str)
            && matches!(s, "low" | "normal" | "high")
        {
            prefs.sensitivity = s.to_owned();
        }
        if let Some(t) = obj.get("tabLength").and_then(Value::as_str)
            && matches!(t, "short" | "medium" | "long")
        {
            prefs.tab_length = t.to_owned();
        }
        if let Some(map) = obj.get("enabledSymptoms").and_then(Value::as_object) {
            for (k, val) in map {
                if SymptomKind::from_str_kind(k).is_some()
                    && let Some(enabled) = val.as_bool()
                {
                    prefs.enabled_symptoms.insert(k.clone(), enabled);
                }
            }
        }
        prefs
    }

    pub fn is_symptom_enabled(&self, kind: SymptomKind) -> bool {
        self.enabled_symptoms
            .get(kind.as_str())
            .copied()
            .unwrap_or(true)
    }

    /// Validates protocol preference fields and applies field-level redaction to
    /// non-protocol custom values without ever corrupting protocol keys, enums, or booleans.
    pub fn validate_and_clean(vault: &mut SessionVault, raw: &Value) -> Result<Value> {
        let obj = raw.as_object().ok_or(Error::Invalid)?;
        let mut out = Map::new();
        for (key, value) in obj {
            match key.as_str() {
                "sensitivity" => {
                    if value.is_null() {
                        continue;
                    }
                    let s = value.as_str().ok_or(Error::Invalid)?;
                    if !matches!(s, "low" | "normal" | "high") {
                        return Err(Error::Invalid);
                    }
                    out.insert(key.clone(), json!(s));
                }
                "tabLength" => {
                    if value.is_null() {
                        continue;
                    }
                    let t = value.as_str().ok_or(Error::Invalid)?;
                    if !matches!(t, "short" | "medium" | "long") {
                        return Err(Error::Invalid);
                    }
                    out.insert(key.clone(), json!(t));
                }
                "enabledSymptoms" => {
                    if value.is_null() {
                        continue;
                    }
                    let map = value.as_object().ok_or(Error::Invalid)?;
                    let mut clean_map = Map::new();
                    for (sym_key, sym_val) in map {
                        if SymptomKind::from_str_kind(sym_key).is_none() {
                            return Err(Error::Invalid);
                        }
                        let enabled = sym_val.as_bool().ok_or(Error::Invalid)?;
                        clean_map.insert(sym_key.clone(), Value::Bool(enabled));
                    }
                    out.insert(key.clone(), Value::Object(clean_map));
                }
                _ => {
                    validate_custom_preference_key(vault, key)?;
                    out.insert(key.clone(), clean_custom_preference_value(vault, value)?);
                }
            }
        }
        Ok(Value::Object(out))
    }
}

fn validate_custom_preference_key(vault: &mut SessionVault, key: &str) -> Result<()> {
    if !crate::store::valid_id(key) {
        return Err(Error::Invalid);
    }
    match vault.redact(key) {
        RedactionOutcome::Blocked { .. } => return Err(Error::Blocked),
        RedactionOutcome::Masked { text, kinds } => {
            if !kinds.is_empty() || text != key {
                return Err(Error::Invalid);
            }
        }
    }
    if vault.sensitive_id(key) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn clean_custom_preference_value(vault: &mut SessionVault, value: &Value) -> Result<Value> {
    match value {
        Value::String(s) => Ok(Value::String(vault.clean(s)?)),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(clean_custom_preference_value(vault, item)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                validate_custom_preference_key(vault, k)?;
                out.insert(k.clone(), clean_custom_preference_value(vault, v)?);
            }
            Ok(Value::Object(out))
        }
        _ => Ok(value.clone()),
    }
}

/// Stage-1 or Stage-2 candidate signal entering Rust Stage-3 adjudication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalCandidate {
    pub kind: SymptomKind,
    pub reason: String,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub has_objective_evidence: bool,
}

/// Single adjudicated symptom (at most 1 per turn).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdjudicatedSymptom {
    pub kind: SymptomKind,
    pub priority: u8,
    pub reason: String,
    pub fingerprint: String,
    pub hit_count: i64,
    pub repeat_escalation: bool,
    pub recommended_armory: Option<String>,
    pub evidence_ids: Vec<String>,
}

/// One-shot milestone armory nudge (`#2`, `#4`–`#8`) with observation cooldown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArmoryNudge {
    pub intent: String,
    pub label: String,
    pub reason: String,
    pub milestone_key: String,
}

/// Input to Stage-3 Rust adjudication.
pub struct AdjudicationInput<'a> {
    pub mode: &'a str,
    pub preferences: &'a Value,
    pub sequence: i64,
    pub now_ms: i64,
    pub verdict: Option<&'a str>,
    pub workspace: Option<&'a WorkspaceContext>,
    pub candidates: &'a [SignalCandidate],
}

/// Output of Stage-3 Rust adjudication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdjudicationOutcome {
    pub mode: String,
    pub symptom: Option<AdjudicatedSymptom>,
    pub armory_nudge: Option<ArmoryNudge>,
    pub soft_hint: Option<String>,
    pub dropped_count: usize,
}

fn normalize_reason_key(reason: &str) -> String {
    let collapsed = reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let trimmed = collapsed.trim_matches(|c: char| {
        matches!(c, '.' | '。' | '!' | '！' | ';' | '；' | ',' | '，' | ' ')
    });
    if trimmed.is_empty() {
        return "default".to_owned();
    }
    let end = trimmed.floor_char_boundary(trimmed.len().min(256));
    trimmed[..end].to_owned()
}

/// Deterministic SHA-256 fingerprint: `sha256(kind + ":" + normalized_key)`.
pub fn symptom_fingerprint(kind: SymptomKind, reason: &str) -> String {
    let key = normalize_reason_key(reason);
    sha256_hex(format!("{}:{key}", kind.as_str()).as_bytes())
}

fn looks_like_large_refactor(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    [
        "大重构",
        "全面重构",
        "架构重构",
        "重写全部",
        "全面重写",
        "推倒重来",
        "big refactor",
        "full rewrite",
        "architecture rewrite",
    ]
    .iter()
    .any(|kw| reason.contains(kw) || lower.contains(kw))
}

/// Extracts Stage-2 candidate signal(s) from a validated V3 `Final` model reply.
pub fn extract_model_candidates(
    result: &Value,
    workspace: Option<&WorkspaceContext>,
) -> Vec<SignalCandidate> {
    let mut out = Vec::new();
    let Some(sig) = result.get("signal").and_then(Value::as_object) else {
        return out;
    };
    let Some(kind_str) = sig.get("kind").and_then(Value::as_str) else {
        return out;
    };
    let Some(kind) = SymptomKind::from_str_kind(kind_str) else {
        return out;
    };
    let reason = sig
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if reason.is_empty() {
        return out;
    }
    let evidence_ids: Vec<String> = result
        .get("refs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .take(16)
                .collect()
        })
        .unwrap_or_default();
    let has_verified_refs = !evidence_ids.is_empty();
    let has_real_code_changes = workspace.is_some_and(|w| {
        !w.bloat_signals.oversized_dirty_files.is_empty()
            || w.bloat_signals.diff_churn_lines > 0
            || w.git.as_ref().is_some_and(|g| !g.status.is_empty())
    });
    let has_bloat_evidence = workspace.is_some_and(|w| {
        !w.bloat_signals.oversized_dirty_files.is_empty() || w.bloat_signals.diff_churn_lines >= 200
    });
    let has_recent_test_tool = workspace.is_some_and(|w| w.test_evidence.has_recent_test_tool);
    let has_objective_evidence = match kind {
        SymptomKind::MissingVerification => {
            has_verified_refs && (has_real_code_changes || has_recent_test_tool)
        }
        SymptomKind::ScopeBloat | SymptomKind::RootCauseBypass => {
            has_verified_refs || has_bloat_evidence
        }
        SymptomKind::ActiveExplore => has_verified_refs || has_real_code_changes,
        SymptomKind::RedlineConflict | SymptomKind::RepeatMistake | SymptomKind::JargonOrVague => {
            has_verified_refs
        }
    };
    out.push(SignalCandidate {
        kind,
        reason: reason.to_owned(),
        evidence_ids,
        has_objective_evidence,
    });
    out
}

/// Stage-3 Rust adjudication: validates mode/preferences/evidence/suppression,
/// picks at most 1 highest-priority symptom, writes idempotent `companion_observations`,
/// flags repeat escalation (`hit_count >= 2` -> `#8`), and emits cooldown-guarded
/// milestone armory nudges.
pub fn adjudicate(
    store: &mut Store,
    scope: &ScopeKey,
    input: &AdjudicationInput<'_>,
) -> Result<AdjudicationOutcome> {
    let mode = if input.mode == "active" {
        "active"
    } else {
        "stable"
    };
    let prefs = SupervisionPreferences::from_value(input.preferences);

    let mut pool: Vec<SignalCandidate> = input.candidates.to_vec();
    // Stage-1 high-sensitivity bloat heuristic (never fabricates missing_verification).
    if prefs.sensitivity == "high"
        && !pool.iter().any(|c| c.kind == SymptomKind::ScopeBloat)
        && let Some(ws) = input.workspace
        && !ws.bloat_signals.oversized_dirty_files.is_empty()
        && ws.bloat_signals.diff_churn_lines >= 600
    {
        pool.push(SignalCandidate {
            kind: SymptomKind::ScopeBloat,
            reason: format!(
                "当前改动涉及大文件且净增删达 {} 行，建议核查是否存在越界膨胀或可删简旧逻辑。",
                ws.bloat_signals.diff_churn_lines
            ),
            evidence_ids: vec![],
            has_objective_evidence: true,
        });
    }

    let mut dropped_count = 0usize;
    let mut soft_hint: Option<String> = None;
    let mut eligible: Vec<(u8, usize, SignalCandidate, String)> = Vec::new();

    for (idx, mut candidate) in pool.into_iter().enumerate() {
        let raw_reason = candidate.reason.trim();
        if raw_reason.is_empty() {
            dropped_count += 1;
            continue;
        }
        if !prefs.is_symptom_enabled(candidate.kind) {
            dropped_count += 1;
            continue;
        }
        if crate::store::v3::is_forgotten_in_project_with_store(store, scope, raw_reason)?
            || crate::store::v3::is_forgotten_in_project_with_store(
                store,
                scope,
                candidate.kind.as_str(),
            )?
        {
            dropped_count += 1;
            continue;
        }
        let cleaned_reason = match store.session(scope)?.clean(raw_reason) {
            Ok(s) => s,
            Err(Error::Blocked) => {
                dropped_count += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        let reason = cleaned_reason.trim();
        if reason.is_empty() {
            dropped_count += 1;
            continue;
        }
        if mode == "stable" {
            if candidate.kind == SymptomKind::ActiveExplore {
                dropped_count += 1;
                continue;
            }
            if !candidate.has_objective_evidence
                && candidate.evidence_ids.is_empty()
                && looks_like_large_refactor(reason)
            {
                dropped_count += 1;
                continue;
            }
        } else if candidate.kind == SymptomKind::ActiveExplore
            && !candidate.has_objective_evidence
            && candidate.evidence_ids.is_empty()
        {
            dropped_count += 1;
            continue;
        }

        // Anti-false-positive gate for missing_verification:
        // Never accuse "didn't run tests" without verified refs + real changes/test evidence.
        if candidate.kind == SymptomKind::MissingVerification && !candidate.has_objective_evidence {
            dropped_count += 1;
            soft_hint = Some(
                "最近工具列表中未见显式测试工具记录，无法据此判定未实测；如已完成验证，请补充贴出可核实的输出。"
                    .to_owned(),
            );
            continue;
        }

        if prefs.sensitivity == "low"
            && matches!(
                candidate.kind,
                SymptomKind::JargonOrVague | SymptomKind::ActiveExplore
            )
            && candidate.evidence_ids.is_empty()
        {
            dropped_count += 1;
            continue;
        }

        if crate::store::v3::is_forgotten_in_project_with_store(store, scope, reason)? {
            dropped_count += 1;
            continue;
        }

        let fp = symptom_fingerprint(candidate.kind, reason);
        if let Some(existing) =
            crate::store::v3::get_observation(&store.db, scope, candidate.kind.as_str(), &fp)?
            && existing.suppressed_until_ms > input.now_ms
        {
            dropped_count += 1;
            continue;
        }

        candidate.reason = reason.to_owned();
        eligible.push((candidate.kind.priority(), idx, candidate, fp));
    }

    eligible.sort_by_key(|(prio, idx, _, _)| (*prio, *idx));

    let symptom = if let Some((priority, _, winner, fp)) = eligible.into_iter().next() {
        let obs = store.record_observation(
            scope,
            winner.kind.as_str(),
            &fp,
            input.sequence,
            &winner.evidence_ids,
            input.now_ms,
            "active",
        )?;
        let repeat_escalation = obs.hit_count >= 2;
        let recommended_armory = repeat_escalation.then(|| "armory:immune".to_owned());
        Some(AdjudicatedSymptom {
            kind: winner.kind,
            priority,
            reason: winner.reason,
            fingerprint: fp,
            hit_count: obs.hit_count,
            repeat_escalation,
            recommended_armory,
            evidence_ids: winner.evidence_ids,
        })
    } else {
        None
    };

    let armory_nudge = resolve_milestone_nudge(store, scope, mode, input, symptom.as_ref())?;
    let soft_hint = match soft_hint {
        Some(hint) => match store.session(scope)?.clean(&hint) {
            Ok(cleaned) => Some(cleaned),
            Err(Error::Blocked) => None,
            Err(e) => return Err(e),
        },
        None => None,
    };

    Ok(AdjudicationOutcome {
        mode: mode.to_owned(),
        symptom,
        armory_nudge,
        soft_hint,
        dropped_count,
    })
}

fn clean_plan_milestone_key(vault: &mut SessionVault, raw_title: &str) -> String {
    match vault.clean(raw_title) {
        Ok(cleaned) => {
            let normalized = normalize_reason_key(&cleaned);
            if normalized == "default" {
                "plan-milestone".to_owned()
            } else {
                normalized
            }
        }
        Err(_) => "plan-milestone".to_owned(),
    }
}

fn resolve_milestone_nudge(
    store: &mut Store,
    scope: &ScopeKey,
    mode: &str,
    input: &AdjudicationInput<'_>,
    symptom: Option<&AdjudicatedSymptom>,
) -> Result<Option<ArmoryNudge>> {
    let safe_plan_title = input
        .workspace
        .and_then(|w| w.plan.as_ref())
        .filter(|p| p.total > 0 && p.completed == p.total)
        .map(|p| Ok::<_, Error>(clean_plan_milestone_key(store.session(scope)?, &p.title)))
        .transpose()?;
    let candidate =
        pick_milestone_candidate(mode, input.verdict, safe_plan_title.as_deref(), symptom);
    let Some(mut nudge) = candidate else {
        return Ok(None);
    };
    {
        let vault = store.session(scope)?;
        nudge.label = match vault.clean(&nudge.label) {
            Ok(s) => s,
            Err(Error::Blocked) => return Ok(None),
            Err(e) => return Err(e),
        };
        nudge.reason = match vault.clean(&nudge.reason) {
            Ok(s) => s,
            Err(Error::Blocked) => return Ok(None),
            Err(e) => return Err(e),
        };
    }
    let nudge_fp = sha256_hex(format!("armory_nudge:{mode}:{}", nudge.milestone_key).as_bytes());
    // Same milestone can be nudged at most once (or skipped if suppressed).
    if let Some(existing) =
        crate::store::v3::get_observation(&store.db, scope, "armory_nudge", &nudge_fp)?
        && (existing.shown_at_ms > 0 || existing.suppressed_until_ms > input.now_ms)
    {
        return Ok(None);
    }
    // Cross-milestone cooldown within the same scope prevents back-to-back spam.
    if let Some((last_seq, last_shown_ms)) =
        crate::store::v3::latest_observation_shown(&store.db, scope, "armory_nudge")?
        && (last_seq >= input.sequence
            || (last_shown_ms > 0
                && input.now_ms.saturating_sub(last_shown_ms) < ARMORY_NUDGE_COOLDOWN_MS))
    {
        return Ok(None);
    }
    let evidence_ids = symptom.map(|s| s.evidence_ids.clone()).unwrap_or_default();
    store.record_observation(
        scope,
        "armory_nudge",
        &nudge_fp,
        input.sequence,
        &evidence_ids,
        input.now_ms,
        "shown",
    )?;
    Ok(Some(nudge))
}

fn pick_milestone_candidate(
    mode: &str,
    verdict: Option<&str>,
    safe_plan_title: Option<&str>,
    symptom: Option<&AdjudicatedSymptom>,
) -> Option<ArmoryNudge> {
    // 1) Repeat escalation across turns -> #8 permanent immunity (both modes).
    if let Some(sym) = symptom
        && sym.repeat_escalation
    {
        return Some(ArmoryNudge {
            intent: "armory:immune".to_owned(),
            label: "#8 同类 Bug 永久免疫".to_owned(),
            reason: "同类问题已跨轮次复犯，建议用 #8 设计编译期/契约级永久防复发护栏。".to_owned(),
            milestone_key: format!("repeat:{}", sym.fingerprint),
        });
    }

    if mode == "stable" {
        if let Some(plan_key) = safe_plan_title
            && verdict == Some("complete")
        {
            return Some(ArmoryNudge {
                intent: "armory:redteam".to_owned(),
                label: "#7 上线前红队审查".to_owned(),
                reason: "当前计划项已全部完成，建议用 #7 做一次上线前红队与回归体检。".to_owned(),
                milestone_key: format!("release_ready:{plan_key}"),
            });
        }
        if let Some(sym) = symptom
            && matches!(
                sym.kind,
                SymptomKind::RedlineConflict
                    | SymptomKind::ScopeBloat
                    | SymptomKind::RootCauseBypass
            )
        {
            return Some(ArmoryNudge {
                intent: "armory:hunt".to_owned(),
                label: "#6 极端边界与漏洞狩猎".to_owned(),
                reason: "检测到高优先级约束或结构隐患，建议用 #6 排查极端边界与逻辑漏洞。"
                    .to_owned(),
                milestone_key: format!("stable_hunt:{}", sym.kind.as_str()),
            });
        }
        return None;
    }

    // Active mode leans toward #2 / #4 / #5 / #6.
    if let Some(sym) = symptom {
        if sym.kind == SymptomKind::ActiveExplore {
            let reason_lower = sym.reason.to_ascii_lowercase();
            if sym.reason.contains("性能")
                || sym.reason.contains("延迟")
                || sym.reason.contains("吞吐")
                || reason_lower.contains("100x")
            {
                return Some(ArmoryNudge {
                    intent: "armory:100x".to_owned(),
                    label: "#4 100 倍性能基准与瓶颈定位".to_owned(),
                    reason: "发现潜在性能瓶颈线索，建议用 #4 做基准定位并明确可删旧路径。"
                        .to_owned(),
                    milestone_key: format!("active_100x:{}", sym.fingerprint),
                });
            }
            if sym.reason.contains("删")
                || sym.reason.contains("简化")
                || sym.reason.contains("冗余")
            {
                return Some(ArmoryNudge {
                    intent: "armory:cut50".to_owned(),
                    label: "#5 删掉一半代码保全部功能".to_owned(),
                    reason: "存在可大幅精简的旧结构，建议用 #5 做极限减法评估。".to_owned(),
                    milestone_key: format!("active_cut50:{}", sym.fingerprint),
                });
            }
            if sym.reason.contains("边界")
                || sym.reason.contains("漏洞")
                || sym.reason.contains("竞态")
            {
                return Some(ArmoryNudge {
                    intent: "armory:hunt".to_owned(),
                    label: "#6 极端边界与漏洞狩猎".to_owned(),
                    reason: "发现边界风险线索，建议用 #6 深挖极端边界条件。".to_owned(),
                    milestone_key: format!("active_hunt:{}", sym.fingerprint),
                });
            }
            return Some(ArmoryNudge {
                intent: "armory:first".to_owned(),
                label: "#2 第一性原理拆解".to_owned(),
                reason: "积极模式下发现方案优化窗口，建议用 #2 从第一性原理重审最短路径。"
                    .to_owned(),
                milestone_key: format!("active_first:{}", sym.fingerprint),
            });
        }
        if sym.kind == SymptomKind::ScopeBloat {
            return Some(ArmoryNudge {
                intent: "armory:cut50".to_owned(),
                label: "#5 删掉一半代码保全部功能".to_owned(),
                reason: "检测到改动膨胀信号，建议用 #5 精简冗余分支与抽象层。".to_owned(),
                milestone_key: format!("active_bloat_cut50:{}", sym.fingerprint),
            });
        }
    }

    if let Some(plan_key) = safe_plan_title
        && verdict == Some("complete")
    {
        return Some(ArmoryNudge {
            intent: "armory:hunt".to_owned(),
            label: "#6 极端边界与漏洞狩猎".to_owned(),
            reason: "阶段目标已全部完成，建议用 #6 做一次极端边界条件排查。".to_owned(),
            milestone_key: format!("active_done_hunt:{plan_key}"),
        });
    }

    None
}

/// Deterministic L2 template rendering — byte-for-byte identical to
/// `hud-ui/src/companion/l2-permit.ts:5-12`.
pub fn render_execution_draft(intent: ExecutionIntent) -> &'static str {
    match intent {
        ExecutionIntent::RequestExistingVerification => {
            "请补充运行与本次改动对应的既有验证并贴出真实结果。"
        }
        ExecutionIntent::FillMissingResult => {
            "请补齐刚才声明完成但尚未贴出的真实执行结果或测试输出。"
        }
        ExecutionIntent::RecheckPublicAcceptance => {
            "请按本会话已公开的验收项逐条复核并贴出实测结论。"
        }
    }
}

/// Resolves an L2 execution draft strictly under server-side firewall gates.
/// Heavy armory intents (`#1`–`#8`), non-Execution purposes, un-supervised/muted threads,
/// or exhausted round caps ALWAYS yield `None`.
#[allow(
    clippy::too_many_arguments,
    reason = "explicit L2 firewall gate signature matching Wave 4A specification"
)]
pub fn resolve_execution_draft(
    purpose: Purpose,
    intent: Option<ExecutionIntent>,
    supervising: bool,
    muted: bool,
    sent_rounds: u64,
    max_rounds: u64,
    mode: &str,
    armory_intent: Option<&str>,
) -> Option<String> {
    if purpose != Purpose::Execution
        || !supervising
        || muted
        || sent_rounds >= max_rounds
        || armory_intent.is_some_and(|s| !s.trim().is_empty())
        || !matches!(mode, "stable" | "active")
    {
        return None;
    }
    intent.map(|i| render_execution_draft(i).to_owned())
}
