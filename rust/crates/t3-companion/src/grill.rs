//! Server-side `/grill-me` state machine and atomic CAS strategy approval.
//!
//! Model outputs may only propose non-approval transitions (`reframe`,
//! `question`, `spec` -> `review`, or `direct_fast_answer`). Only explicit human
//! `approve` RPCs with matching session/project CAS revisions and Rust-computed
//! `spec.digest` can persist `source: "grill_approved"` items into
//! `companion_strategy` and compile the `#3` delivery package.
use crate::{
    Error, Result, ScopeKey, SessionVault, Store, brief, prompts_v3,
    store::{
        v3::{self, Session},
        valid_id,
    },
};
use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use t3_core::sha256_hex;

pub const MAX_SPEC_BYTES: usize = 16 * 1024;
pub const MAX_DECISIONS_BYTES: usize = 32 * 1024;

fn default_one() -> u32 {
    1
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GrillStep {
    #[default]
    Idle,
    Reframe,
    Question,
    Review,
    Approved,
    PackageReady,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReframeTerm {
    pub raw: String,
    pub formal: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrillReframe {
    pub summary: String,
    #[serde(default)]
    pub terms: Vec<ReframeTerm>,
    pub goal: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrillOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub trade_off: String,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrillQuestion {
    pub id: String,
    #[serde(default = "default_one")]
    pub index: u32,
    #[serde(default = "default_one")]
    pub total: u32,
    pub question: String,
    #[serde(default)]
    pub options: Vec<GrillOption>,
    #[serde(default = "default_true")]
    pub allow_custom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrillDecision {
    pub question_id: String,
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub choice_id: Option<String>,
    pub label: String,
    #[serde(default)]
    pub custom_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrillSpec {
    pub goal: String,
    #[serde(default)]
    pub invariants: Vec<String>,
    #[serde(default)]
    pub non_goals: Vec<String>,
    #[serde(default)]
    pub contract: String,
    #[serde(default)]
    pub acceptance: Vec<String>,
    pub digest: String,
}

impl GrillSpec {
    pub fn compute_digest(&self) -> String {
        compute_spec_digest(
            &self.goal,
            &self.invariants,
            &self.non_goals,
            &self.contract,
            &self.acceptance,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GrillState {
    pub step: GrillStep,
    #[serde(default)]
    pub grill_revision: i64,
    #[serde(default)]
    pub reframe: Option<GrillReframe>,
    #[serde(default)]
    pub current_question: Option<GrillQuestion>,
    #[serde(default)]
    pub decisions: Vec<GrillDecision>,
    #[serde(default)]
    pub spec: Option<GrillSpec>,
    #[serde(default)]
    pub approval_id: Option<String>,
    #[serde(default)]
    pub approved_spec_digest: Option<String>,
    #[serde(default)]
    pub approved_revision: Option<i64>,
    #[serde(default)]
    pub handoff_package: Option<String>,
}

impl GrillState {
    fn clear_approval(&mut self) {
        self.approval_id = None;
        self.approved_spec_digest = None;
        self.approved_revision = None;
        self.handoff_package = None;
    }

    fn reset_to_idle(&mut self) {
        self.step = GrillStep::Idle;
        self.reframe = None;
        self.current_question = None;
        self.decisions.clear();
        self.spec = None;
        self.clear_approval();
        self.grill_revision += 1;
    }
}

/// Canonical SHA-256 hex digest over normalized SPEC content (never trusts external digests).
pub fn compute_spec_digest(
    goal: &str,
    invariants: &[String],
    non_goals: &[String],
    contract: &str,
    acceptance: &[String],
) -> String {
    let canonical = json!({
        "goal": goal.trim(),
        "invariants": invariants.iter().map(|s| s.trim()).collect::<Vec<_>>(),
        "nonGoals": non_goals.iter().map(|s| s.trim()).collect::<Vec<_>>(),
        "contract": contract.trim(),
        "acceptance": acceptance.iter().map(|s| s.trim()).collect::<Vec<_>>(),
    });
    sha256_hex(canonical.to_string().as_bytes())
}

/// Renders a canonical one-page SPEC into strategy item text while preserving invariants.
pub fn format_spec_for_strategy(spec: &GrillSpec) -> String {
    let mut out = format!("目标：{}", spec.goal.trim());
    if !spec.invariants.is_empty() {
        out.push_str("\n核心不变量：");
        for item in &spec.invariants {
            out.push_str("\n- ");
            out.push_str(item.trim());
        }
    }
    if !spec.non_goals.is_empty() {
        out.push_str("\n明确不做：");
        for item in &spec.non_goals {
            out.push_str("\n- ");
            out.push_str(item.trim());
        }
    }
    if !spec.contract.trim().is_empty() {
        out.push_str("\n契约与状态机：");
        out.push_str(spec.contract.trim());
    }
    if !spec.acceptance.is_empty() {
        out.push_str("\n验收标准：");
        for item in &spec.acceptance {
            out.push_str("\n- ");
            out.push_str(item.trim());
        }
    }
    out
}

/// Returns the canonical default idle `grill_state_json` Value.
pub fn default_state_value() -> Value {
    json!({
        "step": "idle",
        "grillRevision": 0,
        "reframe": null,
        "currentQuestion": null,
        "decisions": [],
        "spec": null,
        "approvalId": null,
        "approvedSpecDigest": null,
        "approvedRevision": null,
        "handoffPackage": null
    })
}

/// Normalizes any persisted `grill_state_json` (including legacy Wave 1A rows) into `GrillState`.
pub fn normalize_state(v: &Value) -> Result<GrillState> {
    if v.is_null() {
        return Ok(GrillState::default());
    }
    let obj = v.as_object().ok_or(Error::Invalid)?;
    let step: GrillStep = match obj.get("step") {
        None | Some(Value::Null) => GrillStep::Idle,
        Some(s) => serde_json::from_value(s.clone())?,
    };
    let grill_revision = obj
        .get("grillRevision")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let reframe = match obj.get("reframe") {
        None | Some(Value::Null) => None,
        Some(val) => serde_json::from_value::<GrillReframe>(val.clone()).ok(),
    };
    let current_question = match obj.get("currentQuestion") {
        None | Some(Value::Null) => None,
        Some(val) => serde_json::from_value::<GrillQuestion>(val.clone()).ok(),
    };
    let decisions = match obj.get("decisions") {
        None | Some(Value::Null) => Vec::new(),
        Some(val) => serde_json::from_value::<Vec<GrillDecision>>(val.clone()).unwrap_or_default(),
    };
    let spec = match obj.get("spec") {
        None | Some(Value::Null) => None,
        Some(Value::String(legacy)) if !legacy.trim().is_empty() => {
            let goal = legacy.trim().to_owned();
            let digest = compute_spec_digest(&goal, &[], &[], "", &[]);
            Some(GrillSpec {
                goal,
                invariants: Vec::new(),
                non_goals: Vec::new(),
                contract: String::new(),
                acceptance: Vec::new(),
                digest,
            })
        }
        Some(Value::Object(map)) => {
            let goal = map
                .get("goal")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_owned();
            if goal.is_empty() {
                None
            } else {
                let invariants = parse_raw_string_vec(map.get("invariants"));
                let non_goals = parse_raw_string_vec(map.get("nonGoals"));
                let contract = map
                    .get("contract")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                let acceptance = parse_raw_string_vec(map.get("acceptance"));
                let digest =
                    compute_spec_digest(&goal, &invariants, &non_goals, &contract, &acceptance);
                Some(GrillSpec {
                    goal,
                    invariants,
                    non_goals,
                    contract,
                    acceptance,
                    digest,
                })
            }
        }
        _ => None,
    };
    let approval_id = obj
        .get("approvalId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let approved_spec_digest = obj
        .get("approvedSpecDigest")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let approved_revision = obj.get("approvedRevision").and_then(Value::as_i64);
    let handoff_package = obj
        .get("handoffPackage")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);

    Ok(GrillState {
        step,
        grill_revision,
        reframe,
        current_question,
        decisions,
        spec,
        approval_id,
        approved_spec_digest,
        approved_revision,
        handoff_package,
    })
}

/// Normalizes any persisted `grill_state_json` into its canonical camelCase JSON representation.
pub fn normalize_value(v: &Value) -> Result<Value> {
    Ok(serde_json::to_value(normalize_state(v)?)?)
}

fn parse_raw_string_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn non_empty_str<'a>(p: &'a Value, key: &str) -> Result<&'a str> {
    p[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid)
}

fn check_tech_id<'a>(raw: &'a str, vault: &SessionVault) -> Result<&'a str> {
    let trimmed = raw.trim();
    if !valid_id(trimmed) {
        return Err(Error::Invalid);
    }
    if vault.sensitive_id(trimmed) {
        return Err(Error::Blocked);
    }
    Ok(trimmed)
}

fn clean_opt_str(vault: Option<&mut SessionVault>, v: Option<&Value>) -> Result<Option<String>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if let Some(vault) = vault {
                Ok(Some(vault.clean(trimmed)?))
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Some(_) => Err(Error::Invalid),
    }
}

fn clean_string_list(vault: Option<&mut SessionVault>, v: Option<&Value>) -> Result<Vec<String>> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            if arr.len() > 32 {
                return Err(Error::ConstraintOverflow);
            }
            let mut vault = vault;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or(Error::Invalid)?.trim();
                if !s.is_empty() {
                    if let Some(v) = vault.as_deref_mut() {
                        out.push(v.clean(s)?);
                    } else {
                        out.push(s.to_owned());
                    }
                }
            }
            Ok(out)
        }
        Some(_) => Err(Error::Invalid),
    }
}

fn parse_reframe(val: &Value, mut vault: Option<&mut SessionVault>) -> Result<GrillReframe> {
    let obj = val.as_object().ok_or(Error::Invalid)?;
    let summary = clean_opt_str(vault.as_deref_mut(), obj.get("summary"))?.unwrap_or_default();
    let goal = clean_opt_str(vault.as_deref_mut(), obj.get("goal"))?.unwrap_or_default();
    if summary.is_empty() && goal.is_empty() {
        return Err(Error::Invalid);
    }
    let mut terms = Vec::new();
    if let Some(raw_terms) = obj.get("terms")
        && !raw_terms.is_null()
    {
        let arr = raw_terms.as_array().ok_or(Error::Invalid)?;
        if arr.len() > 32 {
            return Err(Error::ConstraintOverflow);
        }
        for item in arr {
            let item_obj = item.as_object().ok_or(Error::Invalid)?;
            let raw =
                clean_opt_str(vault.as_deref_mut(), item_obj.get("raw"))?.ok_or(Error::Invalid)?;
            let formal = clean_opt_str(vault.as_deref_mut(), item_obj.get("formal"))?
                .ok_or(Error::Invalid)?;
            terms.push(ReframeTerm { raw, formal });
        }
    }
    let reframe = GrillReframe {
        summary,
        terms,
        goal,
    };
    if serde_json::to_vec(&reframe)?.len() > MAX_SPEC_BYTES {
        return Err(Error::ConstraintOverflow);
    }
    Ok(reframe)
}

fn parse_question(
    val: &Value,
    vault: &mut SessionVault,
    already_cleaned: bool,
) -> Result<GrillQuestion> {
    if let Some(legacy) = val.as_str() {
        let text = legacy.trim();
        if text.is_empty() {
            return Err(Error::Invalid);
        }
        if text.len() > MAX_SPEC_BYTES {
            return Err(Error::ConstraintOverflow);
        }
        let cleaned = if already_cleaned {
            text.to_owned()
        } else {
            vault.clean(text)?
        };
        return Ok(GrillQuestion {
            id: format!("q-{}", &sha256_hex(cleaned.as_bytes())[..12]),
            index: 1,
            total: 1,
            question: cleaned,
            options: Vec::new(),
            allow_custom: true,
        });
    }
    let obj = val.as_object().ok_or(Error::Invalid)?;
    let raw_id = obj
        .get("id")
        .and_then(Value::as_str)
        .ok_or(Error::Invalid)?;
    let id = check_tech_id(raw_id, vault)?.to_owned();
    let text_vault = (!already_cleaned).then_some(&mut *vault);
    let question = clean_opt_str(text_vault, obj.get("question"))?.ok_or(Error::Invalid)?;
    let index = obj
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n >= 1)
        .unwrap_or(1);
    let total = obj
        .get("total")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n >= index)
        .unwrap_or(index);
    let allow_custom = obj
        .get("allowCustom")
        .map(|v| v.as_bool().ok_or(Error::Invalid))
        .transpose()?
        .unwrap_or(true);
    let mut options = Vec::new();
    if let Some(raw_opts) = obj.get("options")
        && !raw_opts.is_null()
    {
        let arr = raw_opts.as_array().ok_or(Error::Invalid)?;
        if arr.len() > 8 {
            return Err(Error::ConstraintOverflow);
        }
        for item in arr {
            let opt_obj = item.as_object().ok_or(Error::Invalid)?;
            let oid = opt_obj
                .get("id")
                .and_then(Value::as_str)
                .ok_or(Error::Invalid)?;
            let oid = check_tech_id(oid, vault)?.to_owned();
            let mut opt_vault = (!already_cleaned).then_some(&mut *vault);
            let label = clean_opt_str(opt_vault.as_deref_mut(), opt_obj.get("label"))?
                .ok_or(Error::Invalid)?;
            let trade_off = clean_opt_str(opt_vault, opt_obj.get("tradeOff"))?.unwrap_or_default();
            let recommended = opt_obj
                .get("recommended")
                .map(|v| v.as_bool().ok_or(Error::Invalid))
                .transpose()?
                .unwrap_or(false);
            options.push(GrillOption {
                id: oid,
                label,
                trade_off,
                recommended,
            });
        }
    }
    let q = GrillQuestion {
        id,
        index,
        total,
        question,
        options,
        allow_custom,
    };
    if serde_json::to_vec(&q)?.len() > MAX_SPEC_BYTES {
        return Err(Error::ConstraintOverflow);
    }
    Ok(q)
}

fn parse_spec(val: &Value, mut vault: Option<&mut SessionVault>) -> Result<GrillSpec> {
    let spec = if let Some(legacy) = val.as_str() {
        let trimmed = legacy.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid);
        }
        if trimmed.len() > MAX_SPEC_BYTES {
            return Err(Error::ConstraintOverflow);
        }
        let goal = if let Some(v) = vault.as_deref_mut() {
            v.clean(trimmed)?
        } else {
            trimmed.to_owned()
        };
        let digest = compute_spec_digest(&goal, &[], &[], "", &[]);
        GrillSpec {
            goal,
            invariants: Vec::new(),
            non_goals: Vec::new(),
            contract: String::new(),
            acceptance: Vec::new(),
            digest,
        }
    } else {
        let obj = val.as_object().ok_or(Error::Invalid)?;
        let goal = clean_opt_str(vault.as_deref_mut(), obj.get("goal"))?.ok_or(Error::Invalid)?;
        let invariants = clean_string_list(vault.as_deref_mut(), obj.get("invariants"))?;
        let non_goals = clean_string_list(vault.as_deref_mut(), obj.get("nonGoals"))?;
        let contract =
            clean_opt_str(vault.as_deref_mut(), obj.get("contract"))?.unwrap_or_default();
        let acceptance = clean_string_list(vault, obj.get("acceptance"))?;
        // Always compute digest deterministically in Rust; ignore any untrusted digest field.
        let digest = compute_spec_digest(&goal, &invariants, &non_goals, &contract, &acceptance);
        GrillSpec {
            goal,
            invariants,
            non_goals,
            contract,
            acceptance,
            digest,
        }
    };
    if serde_json::to_vec(&spec)?.len() > MAX_SPEC_BYTES
        || format_spec_for_strategy(&spec).len() > MAX_SPEC_BYTES
    {
        return Err(Error::ConstraintOverflow);
    }
    Ok(spec)
}

fn check_allowed_keys(obj: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<()> {
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn check_bounded_str(v: &Value, max: usize) -> Result<()> {
    if v.as_str().is_some_and(|s| s.len() <= max) {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

fn check_bounded_str_array(v: &Value, max_items: usize, max_each: usize) -> Result<()> {
    let arr = v.as_array().ok_or(Error::Invalid)?;
    if arr.len() > max_items {
        return Err(Error::Invalid);
    }
    for item in arr {
        check_bounded_str(item, max_each)?;
    }
    Ok(())
}

/// Strict validator for `Final.grill` emitted by models.
///
/// Rejects any forbidden action (`approve`, `approved`, `package_ready`, etc.)
/// and any forbidden/unknown key (`approvalId`, `approvedSpecDigest`,
/// `approvedRevision`, `handoffPackage`, `digest`, `step`, etc.).
pub fn validate_model_grill(v: &Value) -> Result<()> {
    if v.is_null() {
        return Ok(());
    }
    if serde_json::to_vec(v)?.len() > MAX_DECISIONS_BYTES {
        return Err(Error::Invalid);
    }
    let obj = v.as_object().ok_or(Error::Invalid)?;
    check_allowed_keys(obj, &["action", "reframe", "question", "spec"])?;

    if let Some(action) = obj.get("action")
        && !action.is_null()
    {
        match action.as_str() {
            Some("reframe") => {
                if !obj.get("reframe").is_some_and(Value::is_object) {
                    return Err(Error::Invalid);
                }
            }
            Some("question") => {
                if !obj.get("question").is_some_and(|q| !q.is_null()) {
                    return Err(Error::Invalid);
                }
            }
            Some("spec") => {
                if !obj.get("spec").is_some_and(|s| !s.is_null()) {
                    return Err(Error::Invalid);
                }
            }
            Some("direct_fast_answer") => {}
            _ => return Err(Error::Invalid),
        }
    }

    if let Some(reframe) = obj.get("reframe")
        && !reframe.is_null()
    {
        let r = reframe.as_object().ok_or(Error::Invalid)?;
        check_allowed_keys(r, &["summary", "goal", "terms"])?;
        if let Some(s) = r.get("summary")
            && !s.is_null()
        {
            check_bounded_str(s, MAX_SPEC_BYTES)?;
        }
        if let Some(g) = r.get("goal")
            && !g.is_null()
        {
            check_bounded_str(g, MAX_SPEC_BYTES)?;
        }
        if let Some(terms) = r.get("terms")
            && !terms.is_null()
        {
            let arr = terms.as_array().ok_or(Error::Invalid)?;
            if arr.len() > 32 {
                return Err(Error::Invalid);
            }
            for t in arr {
                let to = t.as_object().ok_or(Error::Invalid)?;
                check_allowed_keys(to, &["raw", "formal"])?;
                check_bounded_str(to.get("raw").ok_or(Error::Invalid)?, 1024)?;
                check_bounded_str(to.get("formal").ok_or(Error::Invalid)?, 1024)?;
            }
        }
    }

    if let Some(question) = obj.get("question")
        && !question.is_null()
    {
        if let Some(s) = question.as_str() {
            if s.len() > MAX_SPEC_BYTES {
                return Err(Error::Invalid);
            }
        } else {
            let q = question.as_object().ok_or(Error::Invalid)?;
            check_allowed_keys(
                q,
                &["id", "index", "total", "question", "options", "allowCustom"],
            )?;
            if let Some(id) = q.get("id") {
                check_bounded_str(id, 128)?;
            }
            if let Some(idx) = q.get("index")
                && idx.as_u64().is_none()
            {
                return Err(Error::Invalid);
            }
            if let Some(tot) = q.get("total")
                && tot.as_u64().is_none()
            {
                return Err(Error::Invalid);
            }
            if let Some(qt) = q.get("question") {
                check_bounded_str(qt, MAX_SPEC_BYTES)?;
            }
            if let Some(ac) = q.get("allowCustom")
                && !ac.is_boolean()
            {
                return Err(Error::Invalid);
            }
            if let Some(opts) = q.get("options")
                && !opts.is_null()
            {
                let arr = opts.as_array().ok_or(Error::Invalid)?;
                if arr.len() > 8 {
                    return Err(Error::Invalid);
                }
                for o in arr {
                    let oo = o.as_object().ok_or(Error::Invalid)?;
                    check_allowed_keys(oo, &["id", "label", "tradeOff", "recommended"])?;
                    check_bounded_str(oo.get("id").ok_or(Error::Invalid)?, 128)?;
                    check_bounded_str(oo.get("label").ok_or(Error::Invalid)?, 2048)?;
                    if let Some(to) = oo.get("tradeOff") {
                        check_bounded_str(to, 2048)?;
                    }
                    if let Some(rec) = oo.get("recommended")
                        && !rec.is_boolean()
                    {
                        return Err(Error::Invalid);
                    }
                }
            }
        }
    }

    if let Some(spec) = obj.get("spec")
        && !spec.is_null()
    {
        if let Some(s) = spec.as_str() {
            if s.len() > MAX_SPEC_BYTES {
                return Err(Error::Invalid);
            }
        } else {
            let s = spec.as_object().ok_or(Error::Invalid)?;
            // `digest` is intentionally excluded: models must never inject a digest.
            check_allowed_keys(
                s,
                &["goal", "invariants", "nonGoals", "contract", "acceptance"],
            )?;
            if let Some(g) = s.get("goal") {
                check_bounded_str(g, MAX_SPEC_BYTES)?;
            }
            if let Some(c) = s.get("contract")
                && !c.is_null()
            {
                check_bounded_str(c, MAX_SPEC_BYTES)?;
            }
            for k in ["invariants", "nonGoals", "acceptance"] {
                if let Some(arr) = s.get(k)
                    && !arr.is_null()
                {
                    check_bounded_str_array(arr, 32, 2048)?;
                }
            }
        }
    }
    Ok(())
}

/// Field-level redaction for a validated model `Final.grill` payload.
///
/// Redacts only business text fields while preserving protocol control enums
/// (`action`) and technical identifiers (`id`). Technical IDs are still scanned
/// via `sensitive_id` to block leaked secrets.
pub(crate) fn clean_model_grill(v: &Value, vault: &mut SessionVault) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    let Some(obj) = v.as_object() else {
        return Err(Error::Invalid);
    };
    let mut out = serde_json::Map::with_capacity(obj.len());
    if let Some(action) = obj.get("action") {
        out.insert("action".into(), action.clone());
    }
    if let Some(reframe) = obj.get("reframe") {
        let cleaned = match reframe {
            Value::Null => Value::Null,
            Value::Object(r) => {
                let mut r_out = serde_json::Map::with_capacity(r.len());
                for key in ["summary", "goal"] {
                    if let Some(val) = r.get(key) {
                        r_out.insert(
                            key.into(),
                            match val {
                                Value::Null => Value::Null,
                                Value::String(s) => Value::String(vault.clean(s)?),
                                _ => return Err(Error::Invalid),
                            },
                        );
                    }
                }
                if let Some(terms) = r.get("terms") {
                    r_out.insert(
                        "terms".into(),
                        match terms {
                            Value::Null => Value::Null,
                            Value::Array(arr) => {
                                let mut t_out = Vec::with_capacity(arr.len());
                                for item in arr {
                                    let to = item.as_object().ok_or(Error::Invalid)?;
                                    let raw = to
                                        .get("raw")
                                        .and_then(Value::as_str)
                                        .ok_or(Error::Invalid)?;
                                    let formal = to
                                        .get("formal")
                                        .and_then(Value::as_str)
                                        .ok_or(Error::Invalid)?;
                                    t_out.push(json!({
                                        "raw": vault.clean(raw)?,
                                        "formal": vault.clean(formal)?,
                                    }));
                                }
                                Value::Array(t_out)
                            }
                            _ => return Err(Error::Invalid),
                        },
                    );
                }
                Value::Object(r_out)
            }
            _ => return Err(Error::Invalid),
        };
        out.insert("reframe".into(), cleaned);
    }
    if let Some(question) = obj.get("question") {
        let cleaned = match question {
            Value::Null => Value::Null,
            Value::String(s) => Value::String(vault.clean(s)?),
            Value::Object(q) => {
                let mut q_out = serde_json::Map::with_capacity(q.len());
                if let Some(id_val) = q.get("id") {
                    let s = id_val.as_str().ok_or(Error::Invalid)?;
                    let trimmed = s.trim();
                    let kept = if valid_id(trimmed) {
                        if vault.sensitive_id(trimmed) {
                            return Err(Error::Blocked);
                        }
                        trimmed.to_owned()
                    } else {
                        vault.clean(s)?
                    };
                    q_out.insert("id".into(), Value::String(kept));
                }
                for key in ["index", "total", "allowCustom"] {
                    if let Some(val) = q.get(key) {
                        q_out.insert(key.into(), val.clone());
                    }
                }
                if let Some(qt) = q.get("question") {
                    let s = qt.as_str().ok_or(Error::Invalid)?;
                    q_out.insert("question".into(), Value::String(vault.clean(s)?));
                }
                if let Some(opts) = q.get("options") {
                    q_out.insert(
                        "options".into(),
                        match opts {
                            Value::Null => Value::Null,
                            Value::Array(arr) => {
                                let mut o_out = Vec::with_capacity(arr.len());
                                for item in arr {
                                    let oo = item.as_object().ok_or(Error::Invalid)?;
                                    let mut opt_map = serde_json::Map::with_capacity(oo.len());
                                    if let Some(oid_val) = oo.get("id") {
                                        let s = oid_val.as_str().ok_or(Error::Invalid)?;
                                        let trimmed = s.trim();
                                        let kept = if valid_id(trimmed) {
                                            if vault.sensitive_id(trimmed) {
                                                return Err(Error::Blocked);
                                            }
                                            trimmed.to_owned()
                                        } else {
                                            vault.clean(s)?
                                        };
                                        opt_map.insert("id".into(), Value::String(kept));
                                    }
                                    if let Some(label) = oo.get("label") {
                                        let s = label.as_str().ok_or(Error::Invalid)?;
                                        opt_map
                                            .insert("label".into(), Value::String(vault.clean(s)?));
                                    }
                                    if let Some(trade_off) = oo.get("tradeOff") {
                                        let s = trade_off.as_str().ok_or(Error::Invalid)?;
                                        opt_map.insert(
                                            "tradeOff".into(),
                                            Value::String(vault.clean(s)?),
                                        );
                                    }
                                    if let Some(rec) = oo.get("recommended") {
                                        opt_map.insert("recommended".into(), rec.clone());
                                    }
                                    o_out.push(Value::Object(opt_map));
                                }
                                Value::Array(o_out)
                            }
                            _ => return Err(Error::Invalid),
                        },
                    );
                }
                Value::Object(q_out)
            }
            _ => return Err(Error::Invalid),
        };
        out.insert("question".into(), cleaned);
    }
    if let Some(spec) = obj.get("spec") {
        let cleaned = match spec {
            Value::Null => Value::Null,
            Value::String(s) => Value::String(vault.clean(s)?),
            Value::Object(s) => {
                let mut s_out = serde_json::Map::with_capacity(s.len());
                for key in ["goal", "contract"] {
                    if let Some(val) = s.get(key) {
                        s_out.insert(
                            key.into(),
                            match val {
                                Value::Null => Value::Null,
                                Value::String(text) => Value::String(vault.clean(text)?),
                                _ => return Err(Error::Invalid),
                            },
                        );
                    }
                }
                for key in ["invariants", "nonGoals", "acceptance"] {
                    if let Some(val) = s.get(key) {
                        s_out.insert(
                            key.into(),
                            match val {
                                Value::Null => Value::Null,
                                Value::Array(arr) => {
                                    let mut items = Vec::with_capacity(arr.len());
                                    for item in arr {
                                        let text = item.as_str().ok_or(Error::Invalid)?;
                                        items.push(Value::String(vault.clean(text)?));
                                    }
                                    Value::Array(items)
                                }
                                _ => return Err(Error::Invalid),
                            },
                        );
                    }
                }
                Value::Object(s_out)
            }
            _ => return Err(Error::Invalid),
        };
        out.insert("spec".into(), cleaned);
    }
    Ok(Value::Object(out))
}

/// Applies only safe non-approval transitions from validated model `Final.grill`.
///
/// Never transitions to `approved`/`package_ready`, never sets `approvalId` or
/// `handoffPackage`, never destroys active/approved state on `direct_fast_answer`,
/// and never touches `companion_strategy`.
pub fn apply_model_output(
    grill_json: &mut Value,
    model_grill: &Value,
    vault: &mut SessionVault,
) -> Result<bool> {
    apply_model_output_with_intent(grill_json, model_grill, None, vault)
}

/// Applies only safe non-approval transitions from validated model `Final.grill`,
/// honoring the caller's explicit `intent` (e.g. `Some("grill")` to start a new
/// round after `Approved`/`PackageReady`).
pub fn apply_model_output_with_intent(
    grill_json: &mut Value,
    model_grill: &Value,
    intent: Option<&str>,
    vault: &mut SessionVault,
) -> Result<bool> {
    apply_model_output_inner(grill_json, model_grill, intent, vault, false)
}

/// Same as `apply_model_output_with_intent`, for payloads whose business text
/// fields were already redacted once by `clean_model_grill`.
pub(crate) fn apply_cleaned_model_output_with_intent(
    grill_json: &mut Value,
    model_grill: &Value,
    intent: Option<&str>,
    vault: &mut SessionVault,
) -> Result<bool> {
    apply_model_output_inner(grill_json, model_grill, intent, vault, true)
}

fn apply_model_output_inner(
    grill_json: &mut Value,
    model_grill: &Value,
    intent: Option<&str>,
    vault: &mut SessionVault,
    already_cleaned: bool,
) -> Result<bool> {
    if model_grill.is_null() {
        return Ok(false);
    }
    validate_model_grill(model_grill)?;
    let obj = model_grill.as_object().ok_or(Error::Invalid)?;

    let action = match obj.get("action").and_then(Value::as_str) {
        Some(a) => a,
        None => {
            if obj.get("spec").is_some_and(|v| !v.is_null()) {
                "spec"
            } else if obj.get("question").is_some_and(|v| !v.is_null()) {
                "question"
            } else if obj.get("reframe").is_some_and(|v| !v.is_null()) {
                "reframe"
            } else {
                return Ok(false);
            }
        }
    };

    if action == "direct_fast_answer" {
        // Safe bypass: never reset or destroy active decisions, pending SPEC, or approved packages.
        return Ok(false);
    }

    let mut state = normalize_state(grill_json)?;
    let completed = matches!(state.step, GrillStep::Approved | GrillStep::PackageReady);
    let protected = completed || state.step == GrillStep::Review;
    if protected && intent != Some("grill") {
        // Never silently overwrite a pending review SPEC or approved/package_ready delivery package without explicit grill intent.
        return Ok(false);
    }

    match action {
        "reframe" => {
            let raw = obj.get("reframe").ok_or(Error::Invalid)?;
            let rf = parse_reframe(raw, (!already_cleaned).then_some(vault))?;
            if completed {
                state.decisions.clear();
                state.current_question = None;
            }
            state.reframe = Some(rf);
            state.spec = None;
            state.clear_approval();
            state.step = GrillStep::Reframe;
            state.grill_revision += 1;
        }
        "question" => {
            let raw = obj.get("question").ok_or(Error::Invalid)?;
            let q = parse_question(raw, vault, already_cleaned)?;
            if completed {
                state.decisions.clear();
                state.reframe = None;
            }
            state.current_question = Some(q);
            state.spec = None;
            state.clear_approval();
            state.step = GrillStep::Question;
            state.grill_revision += 1;
        }
        "spec" => {
            let raw = obj.get("spec").ok_or(Error::Invalid)?;
            let spec = parse_spec(raw, (!already_cleaned).then_some(vault))?;
            if completed {
                state.decisions.clear();
                state.reframe = None;
                state.current_question = None;
            }
            state.spec = Some(spec);
            state.clear_approval();
            state.step = GrillStep::Review;
            state.grill_revision += 1;
        }
        _ => return Err(Error::Invalid),
    }

    *grill_json = serde_json::to_value(&state)?;
    Ok(true)
}

fn check_optional_grill_cas(p: &Value, current_grill_rev: i64) -> Result<()> {
    if let Some(raw) = p.get("grillRevision")
        && !raw.is_null()
    {
        let expected = raw.as_i64().ok_or(Error::Invalid)?;
        if expected != current_grill_rev {
            return Err(Error::CasConflict);
        }
    }
    Ok(())
}

fn parse_decision(
    p: &Value,
    state: &GrillState,
    vault: &mut SessionVault,
) -> Result<GrillDecision> {
    let src = p.get("decision").filter(|v| v.is_object()).unwrap_or(p);
    let structured = src.get("questionId").is_some_and(|v| !v.is_null())
        || src.get("choiceId").is_some_and(|v| !v.is_null())
        || src.get("label").is_some_and(|v| !v.is_null())
        || src.get("customText").is_some_and(|v| !v.is_null());

    if !structured {
        // Legacy Wave 1A compatibility: `value: string`.
        let raw_val = p["value"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(Error::Invalid)?;
        if raw_val.len() > MAX_SPEC_BYTES {
            return Err(Error::ConstraintOverflow);
        }
        let cleaned = vault.clean(raw_val)?;
        let (qid, qtext) = match &state.current_question {
            Some(q) => (q.id.clone(), q.question.clone()),
            None => (format!("q-{}", state.decisions.len() + 1), String::new()),
        };
        return Ok(GrillDecision {
            question_id: qid,
            question: qtext,
            choice_id: None,
            label: cleaned.clone(),
            custom_text: Some(cleaned),
        });
    }

    let qid_raw = src
        .get("questionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| state.current_question.as_ref().map(|q| q.id.clone()))
        .unwrap_or_else(|| format!("q-{}", state.decisions.len() + 1));
    let question_id = check_tech_id(&qid_raw, vault)?.to_owned();
    let question = clean_opt_str(Some(vault), src.get("question"))?
        .or_else(|| {
            state
                .current_question
                .as_ref()
                .filter(|q| q.id == question_id)
                .map(|q| q.question.clone())
        })
        .unwrap_or_default();
    let choice_id = match src.get("choiceId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(check_tech_id(s, vault)?.to_owned()),
        Some(Value::String(_)) => None,
        Some(_) => return Err(Error::Invalid),
    };
    let custom_text = clean_opt_str(Some(vault), src.get("customText"))?;
    let label = clean_opt_str(Some(vault), src.get("label"))?
        .or_else(|| {
            let cid = choice_id.as_deref()?;
            state
                .current_question
                .as_ref()?
                .options
                .iter()
                .find(|o| o.id == cid)
                .map(|o| o.label.clone())
        })
        .or_else(|| custom_text.clone())
        .ok_or(Error::Invalid)?;

    let decision = GrillDecision {
        question_id,
        question,
        choice_id,
        label,
        custom_text,
    };
    if serde_json::to_vec(&decision)?.len() > MAX_SPEC_BYTES {
        return Err(Error::ConstraintOverflow);
    }
    Ok(decision)
}

/// Handles `companion:grill:apply` atomically inside a single `BEGIN IMMEDIATE` transaction.
pub(crate) fn apply_request(store: &mut Store, scope: &ScopeKey, p: &Value) -> Result<Value> {
    let op = non_empty_str(p, "op")?;
    let base_rev = p["baseRevision"].as_i64().ok_or(Error::Invalid)?;
    let key = scope.canonical()?;
    store.session(scope)?;

    let tx = store
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let vault = store.sessions.get_mut(&key).ok_or(Error::Unavailable)?;

    let mut session = Session::read(&tx, scope)?;
    let mut state = normalize_state(&session.grill)?;

    if op == "approve" {
        let card = v3::card(&tx, scope)?;
        let card_rev = card["revision"].as_i64().ok_or(Error::Invalid)?;
        let project_base_rev = match p.get("projectBaseRevision") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_i64().ok_or(Error::Invalid)?),
        };
        let opt_grill_rev = match p.get("grillRevision") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_i64().ok_or(Error::Invalid)?),
        };
        if base_rev < 0
            || project_base_rev.is_some_and(|pr| pr < 0)
            || opt_grill_rev.is_some_and(|gr| gr < 0)
        {
            return Err(Error::Invalid);
        }
        let approval_id = check_tech_id(non_empty_str(p, "approvalId")?, vault)?;
        let approved_digest = non_empty_str(p, "approvedSpecDigest")?;

        // Priority 1: Idempotent replay recovery when response was lost after commit.
        if matches!(state.step, GrillStep::PackageReady | GrillStep::Approved)
            && state.approval_id.as_deref() == Some(approval_id)
            && state.approved_spec_digest.as_deref() == Some(approved_digest)
            && state.handoff_package.is_some()
            && (0..=session.revision).contains(&base_rev)
            && project_base_rev.is_some_and(|pr| (0..=card_rev).contains(&pr))
            && opt_grill_rev.is_none_or(|gr| (0..=state.grill_revision).contains(&gr))
        {
            let grill_val = serde_json::to_value(&state)?;
            return Ok(json!({
                "ok": true,
                "idempotentReplay": true,
                "sessionRevision": session.revision,
                "approvedRevision": state.approved_revision,
                "approvedSpecDigest": state.approved_spec_digest,
                "approvalId": state.approval_id,
                "handoffPackage": state.handoff_package,
                "grill": grill_val,
                "strategyCard": card,
            }));
        }

        // Priority 2: Strict CAS and digest verification for fresh approval.
        if base_rev != session.revision {
            return Err(Error::CasConflict);
        }
        let expected_card_rev = project_base_rev.ok_or(Error::CasConflict)?;
        if expected_card_rev != card_rev {
            return Err(Error::CasConflict);
        }
        check_optional_grill_cas(p, state.grill_revision)?;
        if state.step != GrillStep::Review {
            return Err(Error::Invalid);
        }
        let spec = state.spec.clone().ok_or(Error::Invalid)?;
        let expected_digest = spec.compute_digest();
        if spec.digest != expected_digest || approved_digest != expected_digest {
            return Err(Error::CasConflict);
        }

        let item_id = format!("grill-{approval_id}");
        if !valid_id(&item_id) {
            return Err(Error::Invalid);
        }
        let spec_text = vault.clean(&format_spec_for_strategy(&spec))?;
        if spec_text.len() > MAX_SPEC_BYTES {
            return Err(Error::ConstraintOverflow);
        }

        let mut next_card = card;
        let items = next_card["items"].as_array_mut().ok_or(Error::Invalid)?;
        if items.iter().any(|i| i["id"] == item_id) {
            return Err(Error::CasConflict);
        }
        items.push(json!({
            "id": item_id,
            "kind": "spec",
            "text": spec_text,
            "source": "grill_approved"
        }));
        let new_card_rev = card_rev + 1;
        next_card["revision"] = json!(new_card_rev);
        let project_key = brief::project_brief_key(&scope.project_id)?;
        v3::save_card(&tx, &project_key, &next_card)?;

        let spec_val = serde_json::to_value(&spec)?;
        let handoff_package = prompts_v3::compile_delivery_package_with_vault(
            &spec_val,
            &next_card,
            &session.locked,
            vault,
        )?;

        state.step = GrillStep::PackageReady;
        state.approval_id = Some(approval_id.to_owned());
        state.approved_spec_digest = Some(expected_digest.clone());
        state.approved_revision = Some(new_card_rev);
        state.handoff_package = Some(handoff_package.clone());
        state.grill_revision += 1;

        session.grill = serde_json::to_value(&state)?;
        session.save(&tx, scope)?;
        tx.commit()?;

        return Ok(json!({
            "ok": true,
            "idempotentReplay": false,
            "sessionRevision": session.revision,
            "approvedRevision": new_card_rev,
            "approvedSpecDigest": expected_digest,
            "approvalId": approval_id,
            "handoffPackage": handoff_package,
            "grill": session.grill,
            "strategyCard": next_card,
        }));
    }

    // Non-approve ops: strict session CAS first.
    if base_rev != session.revision {
        return Err(Error::CasConflict);
    }
    check_optional_grill_cas(p, state.grill_revision)?;

    match op {
        "start" => {
            if !matches!(
                state.step,
                GrillStep::Idle | GrillStep::Approved | GrillStep::PackageReady
            ) {
                return Err(Error::Invalid);
            }
            state.decisions.clear();
            state.current_question = None;
            state.spec = None;
            state.clear_approval();
            if let Some(raw_rf) = p.get("reframe").filter(|v| !v.is_null()) {
                state.reframe = Some(parse_reframe(raw_rf, Some(vault))?);
                state.step = GrillStep::Reframe;
            } else {
                state.reframe = None;
                state.step = GrillStep::Question;
            }
            state.grill_revision += 1;
        }
        "reframe" => {
            if !matches!(state.step, GrillStep::Idle | GrillStep::Reframe) {
                return Err(Error::Invalid);
            }
            let raw_rf = p.get("reframe").filter(|v| v.is_object()).unwrap_or(p);
            state.reframe = Some(parse_reframe(raw_rf, Some(vault))?);
            state.spec = None;
            state.clear_approval();
            state.step = GrillStep::Reframe;
            state.grill_revision += 1;
        }
        "askQuestion" => {
            if !matches!(
                state.step,
                GrillStep::Idle | GrillStep::Reframe | GrillStep::Question
            ) {
                return Err(Error::Invalid);
            }
            let raw_q = p
                .get("question")
                .filter(|v| !v.is_null())
                .ok_or(Error::Invalid)?;
            state.current_question = Some(parse_question(raw_q, vault, false)?);
            state.step = GrillStep::Question;
            state.grill_revision += 1;
        }
        "answer" => {
            if !matches!(state.step, GrillStep::Question | GrillStep::Reframe) {
                return Err(Error::Invalid);
            }
            let decision = parse_decision(p, &state, vault)?;
            if let Some(existing) = state
                .decisions
                .iter_mut()
                .find(|d| d.question_id == decision.question_id)
            {
                *existing = decision;
            } else {
                state.decisions.push(decision);
            }
            if serde_json::to_vec(&state.decisions)?.len() > MAX_DECISIONS_BYTES {
                return Err(Error::ConstraintOverflow);
            }
            state.spec = None;
            state.clear_approval();
            state.step = GrillStep::Question;
            state.grill_revision += 1;
        }
        "review" => {
            if !matches!(state.step, GrillStep::Question | GrillStep::Reframe) {
                return Err(Error::Invalid);
            }
            let raw_spec = p
                .get("spec")
                .filter(|v| !v.is_null())
                .or_else(|| p.get("value").filter(|v| !v.is_null()))
                .ok_or(Error::Invalid)?;
            state.spec = Some(parse_spec(raw_spec, Some(vault))?);
            state.clear_approval();
            state.step = GrillStep::Review;
            state.grill_revision += 1;
        }
        "back" | "editDecision" => {
            if !matches!(state.step, GrillStep::Review | GrillStep::Question) {
                return Err(Error::Invalid);
            }
            if let Some(raw_qid) = p.get("questionId").filter(|v| !v.is_null()) {
                let qid = check_tech_id(raw_qid.as_str().ok_or(Error::Invalid)?, vault)?;
                let idx = state
                    .decisions
                    .iter()
                    .position(|d| d.question_id == qid)
                    .ok_or(Error::Invalid)?;
                state.decisions.truncate(idx + 1);

                let has_replacement = p.get("choiceId").is_some_and(|v| !v.is_null())
                    || p.get("label").is_some_and(|v| !v.is_null())
                    || p.get("customText").is_some_and(|v| !v.is_null())
                    || p.get("value").is_some_and(|v| !v.is_null())
                    || p.get("decision").is_some_and(|v| v.is_object());
                if has_replacement {
                    let mut updated = parse_decision(p, &state, vault)?;
                    updated.question_id = qid.to_owned();
                    if updated.question.is_empty() {
                        updated.question = state.decisions[idx].question.clone();
                    }
                    state.decisions[idx] = updated;
                    if serde_json::to_vec(&state.decisions)?.len() > MAX_DECISIONS_BYTES {
                        return Err(Error::ConstraintOverflow);
                    }
                }
            }
            state.step = GrillStep::Question;
            state.spec = None;
            state.clear_approval();
            state.grill_revision += 1;
        }
        "directFastAnswer" | "exit" => {
            state.reset_to_idle();
        }
        _ => return Err(Error::Invalid),
    }

    // Business text fields are redacted per-field during parsing/construction;
    // never run whole-tree clean_value over protocol enums, digests, or technical IDs.
    session.grill = serde_json::to_value(&state)?;
    session.save(&tx, scope)?;
    tx.commit()?;

    Ok(json!({
        "sessionRevision": session.revision,
        "modelOverride": session.model,
        "pendingL2": session.l2["pendingAttempt"],
        "rounds": session.rounds(),
        "grill": session.grill
    }))
}
