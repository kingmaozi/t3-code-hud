//! Pass B manual semantic integration RPC handlers (`Preview -> Confirm ->
//! Atomic Apply`) plus the Companion↔Vault A boundary reconcile.
//!
//! Strictly manual: these handlers run only from explicit
//! `companion:dream:passBPreview` / `passBApply` / `companion:memory:reconcile`
//! requests. Nothing here is hooked into the background wiki/dream workers,
//! so Pass B can never execute automatically.
use super::*;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};
use t3_core::{VerifiedProjectIdentity, contains_secret};
use t3_memory::{PassBApplyRequest, PassBKind, PassBProposal};
use t3_protocol::memory::{DefectSeverity, DefectState, MemoryRecord, MemoryScope, SourceOrigin};

fn has_unclosed_placeholder_fragment(s: &str) -> bool {
    let mut offset = 0;
    while let Some(rel_open) = s[offset..].find("{{") {
        let start = offset + rel_open + 2;
        let tail = &s[start..];
        let end = tail.find("}}");
        let slice = match end {
            Some(pos) => &tail[..pos],
            None => tail,
        };
        // An unclosed `{{KIND...` fragment with no matching `}}` anywhere after it.
        if end.is_none()
            && !slice.is_empty()
            && slice.len() <= 64
            && slice.bytes().all(|b| {
                b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'a'..=b'f')
            })
        {
            return true;
        }
        // A truncated/malformed token inside braces like `{{PRIVATE_IP_dead` or `{{BIZ_TERM_123}}`
        // that doesn't match the full 16-hex placeholder format.
        if end.is_some()
            && slice.contains('_')
            && slice.len() <= 64
            && slice.bytes().all(|b| {
                b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'_' | b'a'..=b'f')
            })
            && crate::redact::placeholder_kind(&format!("{{{{{slice}}}}}")).is_none()
            && slice.split('_').next().is_some_and(|head| {
                !head.is_empty() && head.bytes().all(|b| b.is_ascii_uppercase())
            })
        {
            return true;
        }
        offset = start;
    }
    false
}

fn contains_synthetic_media_marker(s: &str) -> bool {
    s.contains("[file:") || s.contains("[PDF]") || s.contains("[image]")
}

/// Validate and restore an LLM-returned Pass B field while the preview's
/// `SessionVault` is still alive:
/// 1. Run `guard.clean` first so any newly introduced `Action::Block` phrase
///    is rejected and any newly hallucinated secret gets tokenized.
/// 2. Restore ONLY reversible tokens captured from the outbound Vault A inputs
///    (`outbound_tokens`) back to their original local plaintext.
/// 3. Reject ANY remaining `{{KIND_<16hex>}}` placeholder, truncated
///    placeholder fragment, synthetic `[file:]`/`[PDF]`/`[image]` marker (unless
///    the inputs already carried one), or secret so irreversible HMAC tokens
///    can NEVER be written to local Vault A.
fn restore_and_validate_pass_b_text(
    guard: &mut SessionVault,
    outbound_tokens: &HashMap<String, String>,
    input_had_media_marker: bool,
    raw: &str,
) -> Option<String> {
    let cleaned = guard.clean(raw).ok()?;
    let mut restored = cleaned;
    for (token, plaintext) in outbound_tokens {
        if restored.contains(token.as_str()) {
            restored = restored.replace(token.as_str(), plaintext.as_str());
        }
    }
    let trimmed = restored.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !crate::redact::find_placeholders(trimmed).is_empty()
        || has_unclosed_placeholder_fragment(trimmed)
    {
        return None;
    }
    if !input_had_media_marker && contains_synthetic_media_marker(trimmed) {
        return None;
    }
    if contains_secret(trimmed) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Re-validate restored plaintext against a policy snapshot: `Ok(true)` only
/// for an `Error::Blocked` hit (drop/reject the proposal); other vault errors
/// propagate. The masked output is discarded on purpose — this is a block
/// check, never a re-masking step for already-restored preview text.
fn pass_b_text_blocked_by(vault: &mut SessionVault, text: &str) -> Result<bool> {
    match vault.clean(text) {
        Ok(_) => Ok(false),
        Err(Error::Blocked) => Ok(true),
        Err(e) => Err(e),
    }
}

const PREVIEW_TTL_MS: i64 = 900_000;
const MAX_PREVIEWS: usize = 8;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// One cached Pass B preview awaiting explicit user confirmation.
pub(super) struct PassBPreview {
    pub(super) preview_id: String,
    pub(super) expires_at_ms: i64,
    pub(super) canonical_root: String,
    pub(super) scope_key: String,
    pub(super) record_gen_snapshot: i64,
    pub(super) forgotten_digest: String,
    pub(super) expected_revisions: HashMap<String, String>,
    pub(super) proposals: Vec<PassBProposal>,
    pub(super) policy_epoch: u64,
}

fn record_is_boss_protected(record: &MemoryRecord) -> bool {
    t3_memory::is_auto_evolve_protected(record)
        || record.spec.source_origin == Some(SourceOrigin::CompanionBoss)
}

fn record_is_defect_governed(record: &MemoryRecord) -> bool {
    matches!(
        record.spec.defect_state,
        Some(DefectState::Open | DefectState::Deferred)
    ) || record.spec.release_blocker == Some(true)
        || matches!(
            record.spec.severity,
            Some(DefectSeverity::Critical | DefectSeverity::High)
        )
}

fn record_is_boundary_mirror(record: &MemoryRecord) -> bool {
    record
        .spec
        .evidence_ref
        .as_deref()
        .is_some_and(|ev| ev.trim().starts_with("companion-boundary:"))
}

/// Deterministic per-project `SessionVault` key so `boundarySet`,
/// `memory_reconcile(dryRun=true)`, and `memory_reconcile(dryRun=false)`
/// produce identical masked placeholders (`{{BIZ_TERM_<stable>}}`) instead of
/// rotating `/dev/urandom` HMACs on every call.
pub(super) fn boundary_vault_sanitizer(
    policy: crate::redact::Config,
    canonical_root: &str,
) -> Result<SessionVault> {
    let hex =
        t3_core::sha256_hex(format!("t3-companion-boundary-vault-v1:{canonical_root}").as_bytes());
    let mut key = [0u8; 32];
    for (slot, pair) in key.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        if let Ok(s) = std::str::from_utf8(pair)
            && let Ok(byte) = u8::from_str_radix(s, 16)
        {
            *slot = byte;
        }
    }
    SessionVault::with_key(policy, key)
}

fn empty_preview(scope_key: &str, record_gen_snapshot: i64, skipped_blocked: usize) -> Value {
    json!({
        "ok": true,
        "previewId": "",
        "expiresAtMs": 0,
        "recordGenSnapshot": record_gen_snapshot,
        "scopeKey": scope_key,
        "proposals": [],
        "skippedBlocked": skipped_blocked,
    })
}

/// Strict JSON schema for the Pass B proposal LLM reply.
fn pass_b_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["proposals"],
        "properties": {
            "proposals": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["proposalId", "kind", "targetIds", "summary", "mergedContent", "reason"],
                    "properties": {
                        "proposalId": { "type": "string" },
                        "kind": {
                            "type": "string",
                            "enum": ["supersede", "retire", "merge", "resolve_conflict"]
                        },
                        "targetIds": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "summary": { "type": "string" },
                        "mergedContent": {
                            "anyOf": [{ "type": "string" }, { "type": "null" }]
                        },
                        "reason": { "type": "string" }
                    }
                }
            }
        }
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawPassBOutput {
    proposals: Vec<RawPassBProposal>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RawPassBProposal {
    proposal_id: String,
    kind: String,
    target_ids: Vec<String>,
    summary: String,
    #[serde(default)]
    merged_content: Option<String>,
    reason: String,
}

fn strip_outer_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest.strip_prefix("json").unwrap_or(rest).trim_start();
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

fn boundary_expected_content(plain: &str, trigger: &str) -> String {
    if trigger.trim().is_empty() {
        plain.trim().to_owned()
    } else {
        format!("{} → {}", trigger.trim(), plain.trim())
    }
}

impl Service {
    /// `companion:dream:passBPreview`: read-only Vault snapshot -> outbound
    /// redaction -> manual LLM proposal -> inbound redaction -> cached preview.
    /// Never writes Vault A and never creates the database.
    #[allow(
        clippy::too_many_arguments,
        reason = "epoch+cancel context threads through dream_request with the vault coordinates"
    )]
    pub(super) fn pass_b_preview(
        &self,
        _p: &Value,
        s: &ScopeKey,
        cfg: &Settings,
        root: &Path,
        identity: &VerifiedProjectIdentity,
        vault_dir: &Path,
        pre_policy_epoch: u64,
        preview_cancel: &AtomicBool,
    ) -> Result<Value> {
        let scope_key = s.canonical()?;
        if !vault_dir.join("index.sqlite").is_file() {
            return Ok(empty_preview(&scope_key, 0, 0));
        }
        let vault = t3_memory::MemoryVault::open_readonly_offline(vault_dir)?;
        let (records, record_gen) = vault.list_active_records_with_identity(identity, 30)?;
        if records.len() < 2 {
            return Ok(empty_preview(&scope_key, record_gen, 0));
        }
        let revisions = vault.active_record_revisions_with_identity(identity)?;
        let open_conflict_pairs: HashSet<(String, String)> = vault
            .list_conflicts_with_identity(identity, true)?
            .into_iter()
            .map(|conflict| (conflict.existing_record_id, conflict.proposed_record_id))
            .collect();
        drop(vault);

        let mut guard = SessionVault::new(cfg.policy()?)?;
        let mut outbound_tokens: HashMap<String, String> = HashMap::new();
        let mut input_had_media_marker = false;
        let mut skipped_blocked = 0usize;
        let mut usable: Vec<MemoryRecord> = Vec::new();
        let pre_forgotten_digest = {
            let mut slot = None;
            let db = self.store(s, cfg, &mut slot)?;
            let digest = wiki_compiler::forgotten_digest(&db.db, s)?;
            for record in records {
                // Match sibling LLM paths: never send records containing
                // project-level forgotten terms to an external LLM CLI.
                if store::v3::is_forgotten_in_project_with_store(db, s, &record.title)?
                    || store::v3::is_forgotten_in_project_with_store(db, s, &record.content)?
                {
                    skipped_blocked += 1;
                    continue;
                }
                if contains_synthetic_media_marker(&record.title)
                    || contains_synthetic_media_marker(&record.content)
                {
                    input_had_media_marker = true;
                }
                let title = match guard.clean(&record.title) {
                    Ok(title) => title,
                    Err(Error::Blocked) => {
                        skipped_blocked += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let content = match guard.clean(&record.content) {
                    Ok(content) => content,
                    Err(Error::Blocked) => {
                        skipped_blocked += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                for field in [&title, &content] {
                    for (tok, _) in crate::redact::find_placeholders(field) {
                        if let Some(plain) = guard.known_token_plaintext(tok)
                            && !contains_secret(plain)
                        {
                            outbound_tokens.insert(tok.to_owned(), plain.to_owned());
                        }
                    }
                }
                let mut cleaned = record;
                cleaned.title = title;
                cleaned.content = content;
                usable.push(cleaned);
            }
            digest
        };
        if usable.len() < 2 {
            return Ok(empty_preview(&scope_key, record_gen, skipped_blocked));
        }

        let input_ids: HashSet<String> = usable.iter().map(|r| r.id.clone()).collect();
        let record_scope: HashMap<String, (MemoryScope, String)> = usable
            .iter()
            .map(|r| (r.id.clone(), (r.scope, r.worktree_id.clone())))
            .collect();
        let boss_protected: HashMap<String, bool> = usable
            .iter()
            .map(|r| (r.id.clone(), record_is_boss_protected(r)))
            .collect();
        let defect_governed: HashMap<String, bool> = usable
            .iter()
            .map(|r| (r.id.clone(), record_is_defect_governed(r)))
            .collect();
        let boundary_mirror: HashMap<String, bool> = usable
            .iter()
            .map(|r| (r.id.clone(), record_is_boundary_mirror(r)))
            .collect();

        let mut prompt = String::from(
            "你是 T3 Memory Vault 的语义整合审查员。下面是当前项目 Vault A 中至多 30 条活跃记忆（已脱敏）。\
请只输出一个严格符合 JSON Schema 的 JSON 对象，逐条提出需要老板确认的语义整合提案，严禁输出任何 JSON 之外的内容。\n\
规则：supersede 的 targetIds=[存活记录ID, 被取代记录ID]；retire 的 targetIds=[被退役记录ID]；\
merge 的 targetIds=[存活记录ID, 被合并记录ID...] 且 mergedContent 必须为合并后的完整正文；\
resolve_conflict 的 targetIds=[既有记录ID, 提议记录ID]，mergedContent 可为合并正文或 null（保留既有）。\
targetIds 只能引用下方列出的 ID，且同一提案内的 targetIds 必须属于完全相同的作用域（禁止混用 shared 与 worktree）；\
每条提案 proposalId 必须唯一；summary 与 reason 用中文简述；\
不得编造下方没有的记录；没有可整合提案时返回空 proposals 数组。\n",
        );
        for record in &usable {
            let is_protected = boss_protected.get(&record.id).copied().unwrap_or(false)
                || defect_governed.get(&record.id).copied().unwrap_or(false)
                || boundary_mirror.get(&record.id).copied().unwrap_or(false);
            let scope_label = match record.scope {
                MemoryScope::Worktree => format!("worktree({})", record.worktree_id),
                MemoryScope::Shared => "shared".to_owned(),
            };
            prompt.push_str(&format!(
                "\n---\nID: {}\n作用域: {}\n标题: {}\n受保护: {}\n正文: {}\n",
                record.id, scope_label, record.title, is_protected, record.content
            ));
        }
        if !open_conflict_pairs.is_empty() {
            let mut pairs: Vec<&(String, String)> = open_conflict_pairs.iter().collect();
            pairs.sort();
            prompt.push_str("\n当前 open 冲突方向（resolve_conflict 必须按此方向填写 targetIds=[existing, proposed]）：\n");
            for (existing_id, proposed_id) in pairs {
                prompt.push_str(&format!(
                    "- existing={existing_id} proposed={proposed_id}\n"
                ));
            }
        }

        let schema = pass_b_schema();
        let override_cfg = cfg.wiki_compile_override();
        if preview_cancel.load(Ordering::Acquire) || self.shutdown_token().load(Ordering::Acquire) {
            return Ok(json!({"ok": false, "code": "CANCELLED"}));
        }
        let output =
            self.runner
                .run_with_schema(&override_cfg, &prompt, &schema, preview_cancel)?;
        // The LLM ran unlocked: re-check the policy epoch before parsing or
        // restoring anything. A concurrent redaction/security change makes
        // this preview stale — never surface restored plaintext for it.
        if self.tab_policy_epoch.load(Ordering::SeqCst) != pre_policy_epoch {
            return Ok(json!({
                "ok": false,
                "code": "STALE_PREVIEW",
                "error": "脱敏或安全策略已变更，请重新预览。",
            }));
        }
        if preview_cancel.load(Ordering::Acquire) || self.shutdown_token().load(Ordering::Acquire) {
            return Ok(json!({"ok": false, "code": "CANCELLED"}));
        }
        // Snapshot the latest policy under the config lock and re-verify the
        // epoch atomically against `companion:config:set`.
        let latest_cfg = {
            let config_guard = lock(&self.config)?;
            if self.tab_policy_epoch.load(Ordering::SeqCst) != pre_policy_epoch {
                return Ok(json!({
                    "ok": false,
                    "code": "STALE_PREVIEW",
                    "error": "脱敏或安全策略已变更，请重新预览。",
                }));
            }
            config_guard.clone()
        };
        let mut latest_vault = SessionVault::new(latest_cfg.policy()?)?;
        let raw: RawPassBOutput = serde_json::from_str(strip_outer_code_fence(&output.text))
            .map_err(|_| Error::Invalid)?;

        // Re-open the project store after the unlocked LLM call to enforce
        // `forgotten_digest` CAS and inbound forgotten-term filtering.
        let mut post_slot = None;
        let post_db = self.store(s, cfg, &mut post_slot)?;
        let post_forgotten_digest = wiki_compiler::forgotten_digest(&post_db.db, s)?;
        if post_forgotten_digest != pre_forgotten_digest {
            return Ok(json!({
                "ok": false,
                "code": "STALE_PREVIEW",
                "error": "项目遗忘规则已变更，请重新预览。",
            }));
        }

        let mut kept: Vec<PassBProposal> = Vec::new();
        let mut used_targets: HashSet<String> = HashSet::new();
        let mut seen_pids: HashSet<String> = HashSet::new();
        for raw_proposal in raw.proposals {
            let proposal_id = raw_proposal.proposal_id.trim().to_owned();
            if proposal_id.is_empty() || !seen_pids.insert(proposal_id.clone()) {
                continue;
            }
            let kind = match raw_proposal.kind.as_str() {
                "supersede" => PassBKind::Supersede,
                "retire" => PassBKind::Retire,
                "merge" => PassBKind::Merge,
                "resolve_conflict" => PassBKind::ResolveConflict,
                _ => continue,
            };
            let count_ok = match kind {
                PassBKind::Retire => raw_proposal.target_ids.len() == 1,
                PassBKind::Supersede | PassBKind::ResolveConflict => {
                    raw_proposal.target_ids.len() == 2
                }
                PassBKind::Merge => raw_proposal.target_ids.len() >= 2,
            };
            if !count_ok {
                continue;
            }
            let mut local_seen: HashSet<&str> = HashSet::new();
            if raw_proposal.target_ids.iter().any(|t| {
                t.trim().is_empty() || !input_ids.contains(t) || !local_seen.insert(t.as_str())
            }) {
                continue;
            }
            if raw_proposal
                .target_ids
                .iter()
                .any(|t| used_targets.contains(t))
            {
                continue;
            }
            // Reject any proposal that mixes targets from different scopes
            // (e.g. shared project vs linked worktree private).
            let Some(first_scope) = record_scope.get(&raw_proposal.target_ids[0]) else {
                continue;
            };
            if raw_proposal.target_ids[1..]
                .iter()
                .any(|t| record_scope.get(t) != Some(first_scope))
            {
                continue;
            }
            let protected_target = match kind {
                PassBKind::Retire => {
                    let t = &raw_proposal.target_ids[0];
                    boss_protected.get(t).copied().unwrap_or(false)
                        || defect_governed.get(t).copied().unwrap_or(false)
                }
                PassBKind::Supersede => {
                    let t = &raw_proposal.target_ids[1];
                    boss_protected.get(t).copied().unwrap_or(false)
                        || defect_governed.get(t).copied().unwrap_or(false)
                }
                PassBKind::Merge => {
                    let keeper_t = &raw_proposal.target_ids[0];
                    defect_governed.get(keeper_t).copied().unwrap_or(false)
                        || boundary_mirror.get(keeper_t).copied().unwrap_or(false)
                        || raw_proposal.target_ids[1..].iter().any(|t| {
                            boss_protected.get(t).copied().unwrap_or(false)
                                || defect_governed.get(t).copied().unwrap_or(false)
                        })
                }
                PassBKind::ResolveConflict => {
                    let existing_t = &raw_proposal.target_ids[0];
                    let proposed_t = &raw_proposal.target_ids[1];
                    let overwrites_body = raw_proposal
                        .merged_content
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty());
                    boss_protected.get(proposed_t).copied().unwrap_or(false)
                        || defect_governed.get(proposed_t).copied().unwrap_or(false)
                        || defect_governed.get(existing_t).copied().unwrap_or(false)
                        || (overwrites_body
                            && boundary_mirror.get(existing_t).copied().unwrap_or(false))
                }
            };
            if protected_target {
                continue;
            }
            if kind == PassBKind::ResolveConflict
                && !open_conflict_pairs.contains(&(
                    raw_proposal.target_ids[0].clone(),
                    raw_proposal.target_ids[1].clone(),
                ))
            {
                continue;
            }
            let Some(summary) = restore_and_validate_pass_b_text(
                &mut guard,
                &outbound_tokens,
                input_had_media_marker,
                &raw_proposal.summary,
            ) else {
                continue;
            };
            let Some(reason) = restore_and_validate_pass_b_text(
                &mut guard,
                &outbound_tokens,
                input_had_media_marker,
                &raw_proposal.reason,
            ) else {
                continue;
            };
            let merged_content = match kind {
                PassBKind::Merge => {
                    let Some(raw_text) = raw_proposal
                        .merged_content
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                    else {
                        continue;
                    };
                    let Some(restored) = restore_and_validate_pass_b_text(
                        &mut guard,
                        &outbound_tokens,
                        input_had_media_marker,
                        raw_text,
                    ) else {
                        continue;
                    };
                    Some(restored)
                }
                PassBKind::ResolveConflict => {
                    match raw_proposal
                        .merged_content
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                    {
                        None => None,
                        Some(raw_text) => {
                            let Some(restored) = restore_and_validate_pass_b_text(
                                &mut guard,
                                &outbound_tokens,
                                input_had_media_marker,
                                raw_text,
                            ) else {
                                continue;
                            };
                            Some(restored)
                        }
                    }
                }
                PassBKind::Supersede | PassBKind::Retire => None,
            };
            // Inbound forgotten-term guard: reject any proposal whose restored
            // summary, reason, or merged content mentions a forgotten term.
            if store::v3::is_forgotten_in_project_with_store(post_db, s, &summary)?
                || store::v3::is_forgotten_in_project_with_store(post_db, s, &reason)?
                || merged_content
                    .as_deref()
                    .map(|mc| store::v3::is_forgotten_in_project_with_store(post_db, s, mc))
                    .transpose()?
                    .unwrap_or(false)
            {
                continue;
            }
            // Defense-in-depth against the latest policy snapshot: restored
            // plaintext that hits a current Block rule drops the proposal
            // before any of its targets are claimed.
            if pass_b_text_blocked_by(&mut latest_vault, &summary)?
                || pass_b_text_blocked_by(&mut latest_vault, &reason)?
                || merged_content
                    .as_deref()
                    .map(|mc| pass_b_text_blocked_by(&mut latest_vault, mc))
                    .transpose()?
                    .unwrap_or(false)
            {
                continue;
            }
            let protected = raw_proposal.target_ids.iter().any(|t| {
                boss_protected.get(t).copied().unwrap_or(false)
                    || defect_governed.get(t).copied().unwrap_or(false)
            });
            for target in &raw_proposal.target_ids {
                used_targets.insert(target.clone());
            }
            kept.push(PassBProposal {
                proposal_id,
                kind,
                target_ids: raw_proposal.target_ids,
                summary: summary.trim().to_owned(),
                merged_content,
                reason: reason.trim().to_owned(),
                protected,
            });
        }

        drop(post_slot);
        if kept.is_empty() {
            return Ok(empty_preview(&scope_key, record_gen, skipped_blocked));
        }

        let now = now_ms();
        let expires_at_ms = now.saturating_add(PREVIEW_TTL_MS);
        let seed_material = format!(
            "passb:{now}:{record_gen}:{}",
            usable
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
        let digest = t3_core::sha256_hex(seed_material.as_bytes());
        let preview_id = format!("pb_{}", &digest[..24]);
        let expected_revisions: HashMap<String, String> = usable
            .iter()
            .filter_map(|r| revisions.get(&r.id).map(|rev| (r.id.clone(), rev.clone())))
            .collect();
        let preview = PassBPreview {
            preview_id: preview_id.clone(),
            expires_at_ms,
            canonical_root: root.to_string_lossy().into_owned(),
            scope_key: scope_key.clone(),
            record_gen_snapshot: record_gen,
            forgotten_digest: post_forgotten_digest,
            expected_revisions,
            proposals: kept.clone(),
            policy_epoch: pre_policy_epoch,
        };
        {
            // Hold config -> passb_previews (the `companion:config:set`
            // clear order) so a policy change either lands first (epoch
            // mismatch, stale return) or clears right after this insert.
            let _config_guard = lock(&self.config)?;
            if self.tab_policy_epoch.load(Ordering::SeqCst) != pre_policy_epoch {
                return Ok(json!({
                    "ok": false,
                    "code": "STALE_PREVIEW",
                    "error": "脱敏或安全策略已变更，请重新预览。",
                }));
            }
            let mut map = lock(&self.passb_previews)?;
            map.retain(|_, pv| pv.expires_at_ms > now);
            while map.len() >= MAX_PREVIEWS {
                let oldest = map
                    .values()
                    .min_by_key(|pv| pv.expires_at_ms)
                    .map(|pv| pv.preview_id.clone());
                match oldest {
                    Some(id) => {
                        map.remove(&id);
                    }
                    None => break,
                }
            }
            map.insert(preview_id.clone(), preview);
        }
        Ok(json!({
            "ok": true,
            "previewId": preview_id,
            "expiresAtMs": expires_at_ms,
            "recordGenSnapshot": record_gen,
            "scopeKey": scope_key,
            "proposals": kept,
            "skippedBlocked": skipped_blocked,
        }))
    }

    /// `companion:dream:passBApply`: consume-once cached preview -> atomic
    /// Vault A apply. The preview is removed inside the lock before any
    /// write so concurrent double-clicks and replays cannot re-apply.
    pub(super) fn pass_b_apply(
        &self,
        p: &Value,
        s: &ScopeKey,
        cfg: &Settings,
        root: &Path,
        identity: &VerifiedProjectIdentity,
        vault_dir: &Path,
    ) -> Result<Value> {
        let invalid =
            |error: &str| Ok(json!({"ok": false, "code": "INVALID_PARAMS", "error": error}));
        let Some(preview_id) = p
            .get("previewId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
        else {
            return invalid("previewId is required");
        };
        let Some(raw_ids) = p.get("proposalIds").and_then(Value::as_array) else {
            return invalid("proposalIds is required");
        };
        let mut proposal_ids: Vec<String> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        for item in raw_ids {
            let Some(id) = item.as_str().map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            if seen_ids.insert(id.to_owned()) {
                proposal_ids.push(id.to_owned());
            }
        }
        if proposal_ids.is_empty() {
            return invalid("proposalIds must not be empty");
        }
        let scope_key = s.canonical()?;
        let canonical_root = root.to_string_lossy().into_owned();
        let now = now_ms();
        // Atomically snapshot the current policy epoch + settings under the
        // config lock so the cached preview is judged against one policy.
        let (cur_policy_epoch, latest_cfg) = {
            let config_guard = lock(&self.config)?;
            (
                self.tab_policy_epoch.load(Ordering::SeqCst),
                config_guard.clone(),
            )
        };
        let (
            record_gen_snapshot,
            expected_forgotten_digest,
            expected_revisions,
            selected,
            preview_policy_epoch,
        ) = {
            let mut map = lock(&self.passb_previews)?;
            let Some(preview) = map.get(&preview_id) else {
                return Ok(json!({"ok": false, "code": "PREVIEW_NOT_FOUND"}));
            };
            if now > preview.expires_at_ms {
                map.remove(&preview_id);
                return Ok(json!({"ok": false, "code": "PREVIEW_EXPIRED"}));
            }
            if preview.canonical_root != canonical_root || preview.scope_key != scope_key {
                return Ok(json!({"ok": false, "code": "PROJECT_MISMATCH"}));
            }
            let cached_policy_epoch = preview.policy_epoch;
            if cached_policy_epoch != cur_policy_epoch {
                map.remove(&preview_id);
                return Ok(json!({
                    "ok": false,
                    "code": "STALE_PREVIEW",
                    "error": "脱敏或安全策略已变更，预览已失效，请重新预览。",
                }));
            }
            if !proposal_ids
                .iter()
                .all(|id| preview.proposals.iter().any(|x| &x.proposal_id == id))
            {
                return Ok(json!({"ok": false, "code": "PREVIEW_NOT_FOUND"}));
            }
            let preview = map.remove(&preview_id).ok_or(Error::Unavailable)?;
            let preview_policy_epoch = preview.policy_epoch;
            let wanted: HashSet<&str> = proposal_ids.iter().map(String::as_str).collect();
            let selected: Vec<PassBProposal> = preview
                .proposals
                .into_iter()
                .filter(|proposal| wanted.contains(proposal.proposal_id.as_str()))
                .collect();
            (
                preview.record_gen_snapshot,
                preview.forgotten_digest,
                preview.expected_revisions,
                selected,
                preview_policy_epoch,
            )
        };
        // Enforce `forgotten_digest` CAS + defense-in-depth forgotten check
        // before mutating Vault A so concurrent `companion:ledger:forget`
        // invalidates pre-forget previews cleanly.
        {
            let mut slot = None;
            let db = self.store(s, cfg, &mut slot)?;
            let cur_forgotten_digest = wiki_compiler::forgotten_digest(&db.db, s)?;
            if cur_forgotten_digest != expected_forgotten_digest {
                return Ok(json!({
                    "ok": false,
                    "code": "STALE_PREVIEW",
                    "error": "项目遗忘规则已变更，预览已失效，请重新预览。",
                }));
            }
            for proposal in &selected {
                if store::v3::is_forgotten_in_project_with_store(db, s, &proposal.summary)?
                    || store::v3::is_forgotten_in_project_with_store(db, s, &proposal.reason)?
                    || proposal
                        .merged_content
                        .as_deref()
                        .map(|mc| store::v3::is_forgotten_in_project_with_store(db, s, mc))
                        .transpose()?
                        .unwrap_or(false)
                {
                    return Ok(json!({
                        "ok": false,
                        "code": "STALE_PREVIEW",
                        "error": "选中提案包含已遗忘词，预览已失效，请重新预览。",
                    }));
                }
            }
        }
        // Defense-in-depth: re-validate every selected proposal against the
        // entry policy snapshot (and confirm the epoch never moved) before
        // Vault A is touched. A Block hit rejects the whole apply.
        if self.tab_policy_epoch.load(Ordering::SeqCst) != preview_policy_epoch {
            return Ok(json!({
                "ok": false,
                "code": "STALE_PREVIEW",
                "error": "脱敏或安全策略已变更，预览已失效，请重新预览。",
            }));
        }
        let mut latest_vault = SessionVault::new(latest_cfg.policy()?)?;
        for proposal in &selected {
            if pass_b_text_blocked_by(&mut latest_vault, &proposal.summary)?
                || pass_b_text_blocked_by(&mut latest_vault, &proposal.reason)?
                || proposal
                    .merged_content
                    .as_deref()
                    .map(|mc| pass_b_text_blocked_by(&mut latest_vault, mc))
                    .transpose()?
                    .unwrap_or(false)
            {
                return Ok(json!({
                    "ok": false,
                    "code": "REDACTION_BLOCKED",
                    "error": "选中提案命中当前脱敏阻断策略，已拒绝写入。",
                }));
            }
        }
        let req = PassBApplyRequest {
            expected_record_gen: record_gen_snapshot,
            expected_revisions,
            proposals: selected,
        };
        let vault = t3_memory::MemoryVault::open_offline(vault_dir)?;
        match vault.apply_pass_b_with_identity(identity, &req) {
            Ok(result) => Ok(json!({
                "ok": true,
                "applied": result.applied,
                "skipped": result.skipped,
                "newRecordGen": result.new_record_gen,
            })),
            Err(t3_core::T3Error::Protocol(code))
                if code == "STALE_PREVIEW" || code == "PROTECTED_RECORD_REJECTED" =>
            {
                Ok(json!({"ok": false, "code": code, "error": code}))
            }
            Err(t3_core::T3Error::InvalidProjectScope(code)) if code == "CROSS_SCOPE_REJECTED" => {
                Ok(json!({"ok": false, "code": code, "error": code}))
            }
            Err(e) => Err(Error::Core(e)),
        }
    }

    /// `companion:memory:reconcile`: compare Companion confirmed boundaries
    /// (aggregated across all worktrees of the project to match Vault A's
    /// project-shared `{slug}::shared` mirror scope) against Vault A
    /// boss-boundary mirrors. `dryRun` defaults to `true` (strictly read-only,
    /// never creates the vault database).
    pub(super) fn memory_reconcile(
        &self,
        p: &Value,
        s: &ScopeKey,
        cfg: &Settings,
        root: &Path,
        identity: &VerifiedProjectIdentity,
        vault_dir: &Path,
    ) -> Result<Value> {
        let dry_run = p.get("dryRun").and_then(Value::as_bool).unwrap_or(true);
        let project_key = crate::wiki::key(s)?;
        // Aggregate boundaries across ALL worktrees inside this project's
        // `companion.sqlite` so a linked Git worktree never treats main-repo
        // or sibling-worktree confirmed Boss boundaries as `orphan` in shared
        // Vault A `{slug}::shared`. Keep the latest row per `boundary_id`
        // (preferring the current worktree on timestamp ties), and retain it
        // only when its latest status is `confirmed` and not forgotten.
        let confirmed: Vec<(String, String, String, String)> = {
            let mut slot = None;
            let db = self.store(s, cfg, &mut slot)?;
            let rows: Vec<(String, String, String, String, String)> = {
                let mut stmt = db.db.prepare(
                    "SELECT boundary_id, level, plain_text, trigger_text, status \
                     FROM companion_wiki_boundaries \
                     WHERE status != 'pending' \
                     ORDER BY boundary_id ASC, \
                              updated_at_ms DESC, \
                              CASE WHEN project_key = ?1 THEN 0 ELSE 1 END ASC, \
                              project_key ASC",
                )?;
                stmt.query_map([&project_key], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut seen_bids: HashSet<String> = HashSet::new();
            let mut out = Vec::new();
            for (bid, level, plain, trigger, status) in rows {
                if !seen_bids.insert(bid.clone()) {
                    continue;
                }
                if status != "confirmed" {
                    continue;
                }
                if store::v3::is_forgotten_in_project_with_store(db, s, &plain)?
                    || store::v3::is_forgotten_in_project_with_store(db, s, &trigger)?
                {
                    continue;
                }
                out.push((bid, level, plain, trigger));
            }
            out
        };

        let mut vault_contents: HashMap<String, Vec<String>> = HashMap::new();
        if vault_dir.join("index.sqlite").is_file() {
            let vault = t3_memory::MemoryVault::open_readonly_offline(vault_dir)?;
            let records = vault.list_active_companion_boundary_mirrors_with_identity(identity)?;
            for record in records {
                let Some(evidence_ref) = record.spec.evidence_ref.as_deref() else {
                    continue;
                };
                let Some(boundary_id) = evidence_ref.strip_prefix("companion-boundary:") else {
                    continue;
                };
                vault_contents
                    .entry(boundary_id.to_owned())
                    .or_default()
                    .push(record.content);
            }
        }

        // Anchor the deterministic sanitizer key to the project-level shared
        // repository path (`canonical_project_path`) so main checkouts and
        // linked worktrees derive identical placeholders for `{slug}::shared`.
        let canonical_project_str = identity.canonical_project_path().to_string_lossy();
        let mut guard = boundary_vault_sanitizer(cfg.policy()?, &canonical_project_str)?;

        let confirmed_ids: HashSet<&str> =
            confirmed.iter().map(|(id, _, _, _)| id.as_str()).collect();
        let mut missing: Vec<String> = Vec::new();
        let mut stale: Vec<String> = Vec::new();
        let mut blocked: Vec<String> = Vec::new();
        let mut to_repair: Vec<(&str, &str, String, String)> = Vec::new();
        for (boundary_id, level, plain, trigger) in &confirmed {
            let title_raw: String = plain.trim().chars().take(60).collect();
            let content_raw = boundary_expected_content(plain, trigger);
            let cleaned = (|| -> Result<Option<(String, String)>> {
                let ct = match guard.clean(&title_raw) {
                    Ok(cleaned) => cleaned,
                    Err(Error::Blocked) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let cc = match guard.clean(&content_raw) {
                    Ok(cleaned) => cleaned,
                    Err(Error::Blocked) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let ct_trim = ct.trim();
                let cc_trim = cc.trim();
                if ct_trim.is_empty()
                    || cc_trim.is_empty()
                    || contains_secret(ct_trim)
                    || contains_secret(cc_trim)
                {
                    return Ok(None);
                }
                Ok(Some((ct_trim.to_owned(), cc_trim.to_owned())))
            })()?;

            let Some((cleaned_title, cleaned_content)) = cleaned else {
                // Report drift truthfully AND surface policy block in both
                // dry-run and repair modes, never attempting to write it.
                match vault_contents.get(boundary_id) {
                    None => missing.push(boundary_id.clone()),
                    Some(_) => stale.push(boundary_id.clone()),
                }
                blocked.push(boundary_id.clone());
                continue;
            };

            match vault_contents.get(boundary_id) {
                None => {
                    missing.push(boundary_id.clone());
                    to_repair.push((boundary_id, level, cleaned_title, cleaned_content));
                }
                Some(contents)
                    if contents.len() > 1
                        || contents.iter().any(|c| c.trim() != cleaned_content.trim()) =>
                {
                    stale.push(boundary_id.clone());
                    to_repair.push((boundary_id, level, cleaned_title, cleaned_content));
                }
                Some(_) => {}
            }
        }
        let mut orphan: Vec<String> = vault_contents
            .keys()
            .filter(|id| !confirmed_ids.contains(id.as_str()))
            .cloned()
            .collect();
        orphan.sort();

        if dry_run {
            return Ok(json!({
                "ok": true,
                "dryRun": true,
                "missing": missing,
                "stale": stale,
                "orphan": orphan,
                "blocked": blocked,
                "repaired": 0,
            }));
        }

        let mut repaired = 0usize;
        for (boundary_id, level, cleaned_title, cleaned_content) in to_repair {
            // `write_boss_boundary_to_vault` delegates to
            // `upsert_companion_boundary_mirror_with_identity`, atomically
            // retiring any stale mirror(s) and inserting the single canonical
            // verified CompanionBoss mirror without non-structured dedup collision.
            match crate::memory::write_boss_boundary_to_vault(
                root,
                &self.hub,
                boundary_id,
                &cleaned_title,
                &cleaned_content,
                level,
            ) {
                Ok(Some(_)) => repaired += 1,
                _ => blocked.push(boundary_id.to_owned()),
            }
        }
        for boundary_id in &orphan {
            match crate::memory::retire_boss_boundary_in_vault(root, &self.hub, boundary_id) {
                Ok(_) => repaired += 1,
                Err(_) => blocked.push(boundary_id.clone()),
            }
        }
        Ok(json!({
            "ok": true,
            "dryRun": false,
            "missing": missing,
            "stale": stale,
            "orphan": orphan,
            "blocked": blocked,
            "repaired": repaired,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{CompanionRunner, Output, Usage};
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use t3_protocol::memory::{
        EvidenceState, MemoryModule, RecordSpec, SaveRequest, SourceOrigin, VaultTier,
    };

    type DynamicResponder = Box<dyn Fn(&str) -> String + Send>;

    struct StubRunner {
        response: Mutex<String>,
        responder: Mutex<Option<DynamicResponder>>,
        captured_prompt: Mutex<String>,
    }
    impl StubRunner {
        fn new(response: String) -> Arc<Self> {
            Arc::new(Self {
                response: Mutex::new(response),
                responder: Mutex::new(None),
                captured_prompt: Mutex::new(String::new()),
            })
        }
        fn set_response(&self, response: String) {
            if let Ok(mut guard) = self.response.lock() {
                *guard = response;
            }
        }
        fn set_responder<F>(&self, f: F)
        where
            F: Fn(&str) -> String + Send + 'static,
        {
            if let Ok(mut guard) = self.responder.lock() {
                *guard = Some(Box::new(f));
            }
        }
        fn prompt(&self) -> String {
            self.captured_prompt
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }
    }
    impl CompanionRunner for StubRunner {
        fn run(&self, _: &Settings, prompt: &str, _: &AtomicBool) -> Result<Output> {
            if let Ok(mut guard) = self.captured_prompt.lock() {
                *guard = prompt.to_owned();
            }
            let text = self
                .responder
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|f| f(prompt)))
                .unwrap_or_else(|| self.response.lock().map(|g| g.clone()).unwrap_or_default());
            Ok(Output {
                text,
                usage: Usage::default(),
            })
        }
        fn run_with_schema(
            &self,
            settings: &Settings,
            prompt: &str,
            _schema: &Value,
            cancel: &AtomicBool,
        ) -> Result<Output> {
            self.run(settings, prompt, cancel)
        }
    }

    /// Runner that parks inside `run_with_schema` until the test releases it,
    /// records the cancellation flag it was handed, then ignores that flag
    /// and returns the canned proposal JSON anyway.
    struct BlockingRunner {
        response: Mutex<String>,
        entered: Arc<std::sync::Barrier>,
        release: Arc<std::sync::Barrier>,
        observed_cancel: Arc<std::sync::atomic::AtomicBool>,
    }
    impl BlockingRunner {
        fn new(
            response: String,
            entered: Arc<std::sync::Barrier>,
            release: Arc<std::sync::Barrier>,
            observed_cancel: Arc<std::sync::atomic::AtomicBool>,
        ) -> Arc<Self> {
            Arc::new(Self {
                response: Mutex::new(response),
                entered,
                release,
                observed_cancel,
            })
        }
    }
    impl CompanionRunner for BlockingRunner {
        fn run(&self, _: &Settings, _: &str, _: &AtomicBool) -> Result<Output> {
            Ok(Output {
                text: self.response.lock().map(|g| g.clone()).unwrap_or_default(),
                usage: Usage::default(),
            })
        }
        fn run_with_schema(
            &self,
            _: &Settings,
            _: &str,
            _: &Value,
            cancel: &AtomicBool,
        ) -> Result<Output> {
            let _entered = self.entered.wait();
            let _released = self.release.wait();
            self.observed_cancel.store(
                cancel.load(AtomicOrdering::Acquire),
                AtomicOrdering::Release,
            );
            Ok(Output {
                text: self.response.lock().map(|g| g.clone()).unwrap_or_default(),
                usage: Usage::default(),
            })
        }
    }

    struct Fixture {
        root: PathBuf,
        project: PathBuf,
        service: Service,
        stub: Arc<StubRunner>,
        _vault_guard: crate::memory::TestVaultGuard,
    }
    impl Fixture {
        fn new(label: &str) -> Result<Self> {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let root = std::env::temp_dir()
                .canonicalize()?
                .join(format!("t3-passb-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let project = root.join("project");
            fs::create_dir_all(&project)?;
            let vault_guard = crate::memory::TestVaultGuard::set(root.join("memory"));
            let stub = StubRunner::new(json!({"proposals": []}).to_string());
            let runner: Arc<dyn CompanionRunner> = stub.clone();
            let service = Service::new(&root, runner)?;
            Ok(Self {
                root,
                project,
                service,
                stub,
                _vault_guard: vault_guard,
            })
        }
        fn vault_dir(&self) -> PathBuf {
            self.root.join("memory")
        }
        fn payload(&self) -> Value {
            json!({
                "environmentId": "local",
                "projectId": "p",
                "worktreeId": "w",
                "threadId": "t1",
                "projectRoot": self.project,
                "memoryEnabled": true,
            })
        }
        fn identity(&self) -> t3_core::T3Result<VerifiedProjectIdentity> {
            t3_core::ProjectBinding::bind(&self.project).and_then(|b| b.resolve_identity())
        }
        fn seed(
            &self,
            title: &str,
            content: &str,
            tags: &[&str],
            spec: RecordSpec,
        ) -> t3_core::T3Result<String> {
            let identity = self.identity()?;
            let vault = t3_memory::MemoryVault::open_offline(self.vault_dir())?;
            let req = SaveRequest {
                project_root: Some(self.project.to_string_lossy().into_owned()),
                project_slug: None,
                id: None,
                supersedes_id: None,
                module: Some(MemoryModule::Constraints),
                kind: Some("constraint".to_owned()),
                title: title.to_owned(),
                content: content.to_owned(),
                agent: Some("passb-test".to_owned()),
                tags: tags.iter().map(|t| (*t).to_owned()).collect(),
                scope: None,
                worktree_id: None,
                branch_name: None,
                record_history: None,
                reject_protected_supersedes: None,
                conflict_guard: Some(false),
                spec,
                auto_evolve: Some(false),
            };
            let saved = vault.save_with_identity_and_options(
                &identity,
                &req,
                t3_memory::SaveOptions { auto_evolve: false },
            )?;
            drop(vault);
            saved
                .item
                .map(|item| item.id)
                .ok_or_else(|| t3_core::T3Error::Other("missing seeded record".into()))
        }
        fn inject_block_rule(&self) -> Result<()> {
            let mut guard = lock(&self.service.config)?;
            guard.redaction.custom_rules.push(crate::Rule::Regex {
                pattern: r"FORBIDDEN_PASSB_TAG_\S+".to_owned(),
                action: crate::Action::Block,
            });
            Ok(())
        }
        fn insert_boundary(
            &self,
            boundary_id: &str,
            level: &str,
            plain: &str,
            trigger: &str,
        ) -> Result<()> {
            let scope = ScopeKey::new("local", "p", "w", "t1")?;
            let cfg = lock(&self.service.config)?.clone();
            let mut slot = None;
            let db = self.service.store(&scope, &cfg, &mut slot)?;
            db.db.execute(
                "INSERT INTO companion_wiki_boundaries \
                 (project_key, boundary_id, level, plain_text, trigger_text, tech_text, source_kind, status, revision, created_at_ms, updated_at_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, '', 'manual', 'confirmed', 1, 0, 0)",
                rusqlite::params![crate::wiki::key(&scope)?, boundary_id, level, plain, trigger],
            )?;
            Ok(())
        }
        fn active_ids(&self) -> t3_core::T3Result<HashSet<String>> {
            let identity = self.identity()?;
            let vault = t3_memory::MemoryVault::open_readonly_offline(self.vault_dir())?;
            let (records, _) = vault.list_active_records_with_identity(&identity, 30)?;
            Ok(records.into_iter().map(|r| r.id).collect())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn pass_b_preview_apply_closed_loop_and_replay_rejected() -> Result<()> {
        let f = Fixture::new("closed-loop")?;
        let keeper = f.seed(
            "Keeper closed loop",
            "Keeper closed loop body.",
            &[],
            RecordSpec::default(),
        )?;
        let dup = f.seed(
            "Dup closed loop",
            "Dup closed loop body.",
            &[],
            RecordSpec::default(),
        )?;
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-1",
                "kind": "supersede",
                "targetIds": [keeper, dup],
                "summary": "dup covered by keeper",
                "mergedContent": null,
                "reason": "same topic",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        let preview_id = preview["previewId"].as_str().unwrap_or("").to_owned();
        assert!(!preview_id.is_empty(), "{preview}");
        assert_eq!(
            preview["proposals"].as_array().map(Vec::len),
            Some(1),
            "{preview}"
        );

        let apply_payload = json!({
            "environmentId": "local", "projectId": "p", "worktreeId": "w", "threadId": "t1",
            "projectRoot": f.project, "memoryEnabled": true,
            "previewId": preview_id, "proposalIds": ["pb-1"],
        });
        let applied = f
            .service
            .dispatch("companion:dream:passBApply", &apply_payload);
        assert_eq!(applied["ok"], true, "{applied}");
        assert_eq!(applied["applied"], 1, "{applied}");
        assert!(f.active_ids().map_err(Error::Core)?.contains(&keeper));
        assert!(!f.active_ids().map_err(Error::Core)?.contains(&dup));

        let replay = f
            .service
            .dispatch("companion:dream:passBApply", &apply_payload);
        assert_eq!(replay["ok"], false, "{replay}");
        assert_eq!(replay["code"], "PREVIEW_NOT_FOUND", "{replay}");
        Ok(())
    }

    #[test]
    fn pass_b_preview_cross_project_isolation() -> Result<()> {
        let f = Fixture::new("cross-project")?;
        let keeper = f.seed(
            "Keeper cross",
            "Keeper cross body.",
            &[],
            RecordSpec::default(),
        )?;
        let dup = f.seed("Dup cross", "Dup cross body.", &[], RecordSpec::default())?;
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-1", "kind": "supersede", "targetIds": [keeper, dup],
                "summary": "s", "mergedContent": null, "reason": "r",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        let preview_id = preview["previewId"].as_str().unwrap_or("").to_owned();
        assert!(!preview_id.is_empty(), "{preview}");

        let other = f.root.join("other-project");
        fs::create_dir_all(&other)?;
        let foreign = json!({
            "environmentId": "local", "projectId": "p", "worktreeId": "w", "threadId": "t1",
            "projectRoot": other, "memoryEnabled": true,
            "previewId": preview_id, "proposalIds": ["pb-1"],
        });
        let res = f.service.dispatch("companion:dream:passBApply", &foreign);
        assert_eq!(res["code"], "PROJECT_MISMATCH", "{res}");
        Ok(())
    }

    #[test]
    fn pass_b_outbound_block_skips_record_and_counts() -> Result<()> {
        let f = Fixture::new("outbound-block")?;
        f.inject_block_rule()?;
        let keeper = f.seed(
            "Keeper outbound",
            "Keeper outbound body.",
            &[],
            RecordSpec::default(),
        )?;
        let dup = f.seed(
            "Dup outbound",
            "Dup outbound body.",
            &[],
            RecordSpec::default(),
        )?;
        f.seed(
            "Blocked outbound note",
            "note carries FORBIDDEN_PASSB_TAG_alpha inside",
            &[],
            RecordSpec::default(),
        )?;
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-1", "kind": "supersede", "targetIds": [keeper, dup],
                "summary": "s", "mergedContent": null, "reason": "r",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(preview["skippedBlocked"], 1, "{preview}");
        assert_eq!(
            preview["proposals"].as_array().map(Vec::len),
            Some(1),
            "{preview}"
        );
        assert!(
            !f.stub.prompt().contains("FORBIDDEN_PASSB_TAG"),
            "blocked text must never reach the LLM prompt"
        );
        Ok(())
    }

    #[test]
    fn pass_b_inbound_block_drops_proposal() -> Result<()> {
        let f = Fixture::new("inbound-block")?;
        f.inject_block_rule()?;
        let keeper = f.seed(
            "Keeper inbound",
            "Keeper inbound body.",
            &[],
            RecordSpec::default(),
        )?;
        let dup = f.seed(
            "Dup inbound",
            "Dup inbound body.",
            &[],
            RecordSpec::default(),
        )?;
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-1", "kind": "merge", "targetIds": [keeper, dup],
                "summary": "s",
                "mergedContent": "merged carries FORBIDDEN_PASSB_TAG_beta inside",
                "reason": "r",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(preview["previewId"], "", "{preview}");
        assert_eq!(
            preview["proposals"].as_array().map(Vec::len),
            Some(0),
            "{preview}"
        );
        Ok(())
    }

    #[test]
    fn pass_b_plugin_disabled_and_remote_readonly_block_all_routes() -> Result<()> {
        let f = Fixture::new("gates")?;
        for action in [
            "companion:dream:passBPreview",
            "companion:dream:passBApply",
            "companion:memory:reconcile",
        ] {
            let mut payload = f.payload();
            payload["memoryEnabled"] = json!(false);
            let res = f.service.dispatch(action, &payload);
            assert_eq!(res["code"], "PLUGIN_DISABLED", "{action} {res}");

            let mut remote = f.payload();
            remote["remote"] = json!(true);
            let res = f.service.dispatch(action, &remote);
            assert_eq!(res["code"], "REMOTE_READONLY", "{action} {res}");
        }
        let mut env_remote = f.payload();
        env_remote["environmentId"] = json!("remote-env-1");
        let res = f
            .service
            .dispatch("companion:dream:passBPreview", &env_remote);
        assert_eq!(res["code"], "REMOTE_READONLY", "{res}");
        Ok(())
    }

    #[test]
    fn reconcile_dry_run_is_readonly_and_creates_no_vault() -> Result<()> {
        let f = Fixture::new("reconcile-dry")?;
        f.insert_boundary("b1", "red", "Missing plain text", "")?;
        let res = f
            .service
            .dispatch("companion:memory:reconcile", &f.payload());
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["dryRun"], true, "{res}");
        assert_eq!(res["missing"], json!(["b1"]), "{res}");
        assert_eq!(res["repaired"], 0, "{res}");
        assert!(
            !f.vault_dir().join("index.sqlite").exists(),
            "dry-run reconcile must not create the vault database"
        );
        Ok(())
    }

    #[test]
    fn reconcile_repairs_missing_stale_orphan_and_blocked_does_not_stop_others() -> Result<()> {
        let f = Fixture::new("reconcile-repair")?;
        f.inject_block_rule()?;
        f.insert_boundary("b-missing", "red", "Missing plain text", "")?;
        f.insert_boundary("b-stale", "amber", "Stale plain text", "")?;
        f.insert_boundary(
            "b-blocked",
            "red",
            "Blocked plain FORBIDDEN_PASSB_TAG_gamma",
            "",
        )?;
        crate::memory::write_boss_boundary_to_vault(
            &f.project,
            &f.root,
            "b-stale",
            "Stale title",
            "old stale content",
            "amber",
        )?;
        crate::memory::write_boss_boundary_to_vault(
            &f.project,
            &f.root,
            "b-orphan",
            "Orphan title",
            "orphan content",
            "red",
        )?;

        let mut payload = f.payload();
        payload["dryRun"] = json!(false);
        let res = f.service.dispatch("companion:memory:reconcile", &payload);
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["dryRun"], false, "{res}");
        assert_eq!(res["missing"], json!(["b-blocked", "b-missing"]), "{res}");
        assert_eq!(res["stale"], json!(["b-stale"]), "{res}");
        assert_eq!(res["orphan"], json!(["b-orphan"]), "{res}");
        assert_eq!(res["blocked"], json!(["b-blocked"]), "{res}");
        assert_eq!(res["repaired"], 3, "{res}");

        let identity = f.identity().map_err(Error::Core)?;
        let vault = t3_memory::MemoryVault::open_readonly_offline(f.vault_dir())?;
        let records = vault.list_active_companion_boundary_mirrors_with_identity(&identity)?;
        let boss_contents: Vec<&str> = records
            .iter()
            .filter(|r| r.spec.source_origin == Some(SourceOrigin::CompanionBoss))
            .map(|r| r.content.as_str())
            .collect();
        assert!(
            boss_contents.contains(&"Missing plain text"),
            "{boss_contents:?}"
        );
        assert!(
            !records.iter().any(|r| r
                .spec
                .evidence_ref
                .as_deref()
                .is_some_and(|ev| ev == "companion-boundary:b-orphan")),
            "orphan boss record must be retired"
        );
        Ok(())
    }
    #[test]
    fn pass_b_preview_resolve_conflict_protection_and_direction() -> Result<()> {
        let f = Fixture::new("resolve-preview")?;
        let boss_spec = RecordSpec {
            source_origin: Some(SourceOrigin::CompanionBoss),
            ..RecordSpec::default()
        };
        let boss_id = f.seed(
            "Boss proposed rule rc",
            "Boss rc body must survive.",
            &["pinned", "core"],
            boss_spec,
        )?;
        let plain_id = f.seed(
            "Plain existing rc",
            "Plain existing rc body.",
            &[],
            RecordSpec::default(),
        )?;
        let plain2_id = f.seed(
            "Plain proposed rc2",
            "Plain proposed rc2 body.",
            &[],
            RecordSpec::default(),
        )?;
        let identity = f.identity().map_err(Error::Core)?;
        let scope_key = format!("{}::shared", identity.canonical_slug());
        {
            let conn = rusqlite::Connection::open(f.vault_dir().join("index.sqlite"))?;
            conn.execute(
                "INSERT INTO conflict_queue \
                 (id, scope_key, existing_record_id, proposed_record_id, conflict_reason, summary, status, created_at) \
                 VALUES ('conf_rc_boss', ?1, ?2, ?3, 'test', 's', 'open', '2026-01-01T00:00:00Z')",
                rusqlite::params![scope_key, plain_id, boss_id],
            )?;
            conn.execute(
                "INSERT INTO conflict_queue \
                 (id, scope_key, existing_record_id, proposed_record_id, conflict_reason, summary, status, created_at) \
                 VALUES ('conf_rc_ok', ?1, ?2, ?3, 'test', 's', 'open', '2026-01-01T00:00:00Z')",
                rusqlite::params![scope_key, boss_id, plain2_id],
            )?;
        }

        // Deactivating the boss-protected proposed side must be filtered out
        // at preview time, exactly like Retire/Supersede/Merge coverage.
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-rc-boss", "kind": "resolve_conflict",
                "targetIds": [plain_id, boss_id],
                "summary": "s", "mergedContent": "Merged rc boss body.", "reason": "r",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(preview["previewId"], "", "{preview}");
        assert_eq!(
            preview["proposals"].as_array().map(Vec::len),
            Some(0),
            "{preview}"
        );

        // A boss existing side surviving a plain proposed side is kept, and
        // the preview marks it protected for the confirmation UI.
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-rc-ok", "kind": "resolve_conflict",
                "targetIds": [boss_id, plain2_id],
                "summary": "s", "mergedContent": "Merged rc ok body.", "reason": "r",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(
            preview["proposals"].as_array().map(Vec::len),
            Some(1),
            "{preview}"
        );
        assert_eq!(preview["proposals"][0]["protected"], true, "{preview}");
        Ok(())
    }

    #[test]
    fn reconcile_ignores_candidate_tier_boss_mirror() -> Result<()> {
        let f = Fixture::new("reconcile-candidate")?;
        f.seed(
            "Cand boundary title",
            "Cand plain text",
            &[],
            RecordSpec {
                source_origin: Some(SourceOrigin::CompanionBoss),
                vault_tier: Some(VaultTier::Candidate),
                evidence_state: Some(EvidenceState::Unverified),
                evidence_ref: Some("companion-boundary:b-cand".to_owned()),
                ..RecordSpec::default()
            },
        )?;
        f.insert_boundary("b-cand", "red", "Cand plain text", "")?;
        let res = f
            .service
            .dispatch("companion:memory:reconcile", &f.payload());
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["missing"], json!(["b-cand"]), "{res}");
        assert_eq!(res["stale"], json!([]), "{res}");
        assert_eq!(res["orphan"], json!([]), "{res}");
        Ok(())
    }

    #[test]
    fn reconcile_stale_repair_retires_old_mirror_and_is_idempotent() -> Result<()> {
        let f = Fixture::new("reconcile-stale-idempotent")?;
        f.insert_boundary("b-stale2", "red", "Fresh plain body", "")?;
        crate::memory::write_boss_boundary_to_vault(
            &f.project,
            &f.root,
            "b-stale2",
            "Stale title",
            "old stale content",
            "red",
        )?;

        let mut payload = f.payload();
        payload["dryRun"] = json!(false);
        let res = f.service.dispatch("companion:memory:reconcile", &payload);
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["stale"], json!(["b-stale2"]), "{res}");
        assert_eq!(res["repaired"], 1, "{res}");

        let identity = f.identity().map_err(Error::Core)?;
        let vault = t3_memory::MemoryVault::open_readonly_offline(f.vault_dir())?;
        let records = vault.list_active_companion_boundary_mirrors_with_identity(&identity)?;
        let mirrors: Vec<&MemoryRecord> = records
            .iter()
            .filter(|r| r.spec.evidence_ref.as_deref() == Some("companion-boundary:b-stale2"))
            .collect();
        assert_eq!(mirrors.len(), 1, "exactly one active mirror must remain");
        assert_eq!(mirrors[0].content, "Fresh plain body");
        assert!(
            !records.iter().any(|r| r.content == "old stale content"),
            "old stale mirror must no longer be active"
        );
        drop(vault);

        let again = f
            .service
            .dispatch("companion:memory:reconcile", &f.payload());
        assert_eq!(again["ok"], true, "{again}");
        assert_eq!(again["missing"], json!([]), "{again}");
        assert_eq!(again["stale"], json!([]), "{again}");
        assert_eq!(again["orphan"], json!([]), "{again}");
        Ok(())
    }

    #[test]
    fn reconcile_migrated_duplicate_and_custom_mask_converge_idempotently() -> Result<()> {
        let f = Fixture::new("reconcile-converge")?;
        // Inject a custom Mask word (customWords) into Settings redaction.
        {
            let mut settings = f.service.config.lock().map_err(|_| Error::Unavailable)?;
            settings
                .redaction
                .custom_words
                .push("proj-internal-codename-7742".to_owned());
        }
        // 1. Seed a Migrated Constraints record with identical title & content
        //    as a confirmed boundary (must NOT swallow the boss mirror on repair!).
        f.seed(
            "Migrated rule body",
            "Migrated rule body",
            &[],
            RecordSpec {
                source_origin: Some(SourceOrigin::Migrated),
                ..RecordSpec::default()
            },
        )?;
        f.insert_boundary("b-mig", "red", "Migrated rule body", "")?;
        // 2. Seed a confirmed boundary containing the custom Mask word.
        f.insert_boundary(
            "b-mask",
            "amber",
            "Never expose proj-internal-codename-7742 in logs",
            "",
        )?;

        let mut repair = f.payload();
        repair["dryRun"] = json!(false);
        let res = f.service.dispatch("companion:memory:reconcile", &repair);
        assert_eq!(res["ok"], true, "{res}");
        assert_eq!(res["missing"], json!(["b-mask", "b-mig"]), "{res}");
        assert_eq!(res["repaired"], 2, "{res}");
        assert_eq!(res["blocked"], json!([]), "{res}");

        // Verify Vault A contains masked text (zero plaintext custom word) and both mirrors.
        let identity = f.identity().map_err(Error::Core)?;
        let vault = t3_memory::MemoryVault::open_readonly_offline(f.vault_dir())?;
        let mirrors = vault.list_active_companion_boundary_mirrors_with_identity(&identity)?;
        assert_eq!(mirrors.len(), 2, "{mirrors:?}");
        let mask_mirror = mirrors
            .iter()
            .find(|r| r.spec.evidence_ref.as_deref() == Some("companion-boundary:b-mask"))
            .ok_or(Error::Invalid)?;
        assert!(
            !mask_mirror.content.contains("proj-internal-codename-7742"),
            "custom mask word leaked into Vault A: {}",
            mask_mirror.content
        );
        assert!(mask_mirror.content.contains("{{BIZ_TERM_"));
        drop(vault);

        // Immediate dry-run reconcile MUST converge to zero missing/stale/orphan!
        let check = f
            .service
            .dispatch("companion:memory:reconcile", &f.payload());
        assert_eq!(check["ok"], true, "{check}");
        assert_eq!(check["missing"], json!([]), "{check}");
        assert_eq!(check["stale"], json!([]), "{check}");
        assert_eq!(check["orphan"], json!([]), "{check}");
        assert_eq!(check["blocked"], json!([]), "{check}");
        Ok(())
    }

    #[test]
    fn pass_b_preview_drops_merge_targeting_defect_or_boundary_mirror_keeper() -> Result<()> {
        let f = Fixture::new("preview-keeper-guard")?;
        let defect_id = f.seed(
            "Open defect keeper",
            "Critical release blocker details.",
            &[],
            RecordSpec {
                defect_state: Some(DefectState::Open),
                release_blocker: Some(true),
                severity: Some(DefectSeverity::Critical),
                ..RecordSpec::default()
            },
        )?;
        let mirror_id = crate::memory::write_boss_boundary_to_vault(
            &f.project,
            &f.root,
            "b-preview-guard",
            "Mirror keeper",
            "Mirror rule text.",
            "red",
        )?
        .ok_or(Error::Invalid)?;
        let plain_id = f.seed(
            "Plain secondary",
            "Plain secondary body.",
            &[],
            RecordSpec::default(),
        )?;
        f.stub.set_response(
            json!({"proposals": [
                {
                    "proposalId": "pb-defect-keeper",
                    "kind": "merge",
                    "targetIds": [defect_id, plain_id],
                    "summary": "Overwrite defect",
                    "mergedContent": "Mutated defect text",
                    "reason": "must be filtered"
                },
                {
                    "proposalId": "pb-mirror-keeper",
                    "kind": "merge",
                    "targetIds": [mirror_id, plain_id],
                    "summary": "Overwrite mirror",
                    "mergedContent": "Mutated mirror text",
                    "reason": "must be filtered"
                }
            ]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(
            preview["proposals"].as_array().map(Vec::len),
            Some(0),
            "defect & boundary-mirror keeper merges must be filtered: {preview}"
        );
        Ok(())
    }

    #[test]
    fn pass_b_preview_restores_reversible_tokens_and_rejects_unresolved_placeholders() -> Result<()>
    {
        let f = Fixture::new("restore-and-placeholder-guard")?;
        {
            let mut settings = f.service.config.lock().map_err(|_| Error::Unavailable)?;
            settings
                .redaction
                .custom_words
                .push("proj-internal-codename-7742".to_owned());
        }
        let rec_a = f.seed(
            "Internal staging host",
            "Reach node 192.168.1.10 or dev@example.com for proj-internal-codename-7742.",
            &[],
            RecordSpec::default(),
        )?;
        let rec_b = f.seed(
            "Internal staging alias",
            "Duplicate staging note for 192.168.1.10.",
            &[],
            RecordSpec::default(),
        )?;
        let rec_c = f.seed("Other note C", "Other body C.", &[], RecordSpec::default())?;
        let rec_d = f.seed("Other note D", "Other body D.", &[], RecordSpec::default())?;

        let id_a = rec_a.clone();
        let id_b = rec_b;
        let id_c = rec_c;
        let id_d = rec_d;
        f.stub.set_responder(move |prompt| {
            // Confirm outbound prompt redacted all PII/custom words before LLM call.
            assert!(!prompt.contains("192.168.1.10"), "{prompt}");
            assert!(!prompt.contains("dev@example.com"), "{prompt}");
            assert!(!prompt.contains("proj-internal-codename-7742"), "{prompt}");
            let placeholders: Vec<(&str, &str)> = crate::redact::find_placeholders(prompt);
            let ip_tok = placeholders
                .iter()
                .find(|(_, k)| *k == "PRIVATE_IP")
                .map(|(t, _)| *t)
                .unwrap_or("");
            let email_tok = placeholders
                .iter()
                .find(|(_, k)| *k == "EMAIL")
                .map(|(t, _)| *t)
                .unwrap_or("");
            let biz_tok = placeholders
                .iter()
                .find(|(_, k)| *k == "BIZ_TERM")
                .map(|(t, _)| *t)
                .unwrap_or("");
            json!({"proposals": [
                {
                    "proposalId": "pb-restore-ok",
                    "kind": "merge",
                    "targetIds": [id_a, id_b],
                    "summary": format!("合并 {ip_tok} 节点说明"),
                    "mergedContent": format!("Canonical host {ip_tok}, owner {email_tok}, app {biz_tok}."),
                    "reason": "重复记录合并"
                },
                {
                    "proposalId": "pb-fake-placeholder",
                    "kind": "merge",
                    "targetIds": [id_c, id_d],
                    "summary": "伪造占位符",
                    "mergedContent": "Corrupted {{PRIVATE_IP_deadbeef12345678}} body.",
                    "reason": "must drop unknown placeholder"
                }
            ]})
            .to_string()
        });

        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        let proposals = preview["proposals"].as_array().ok_or(Error::Invalid)?;
        assert_eq!(
            proposals.len(),
            1,
            "unknown placeholder proposal must be dropped: {preview}"
        );
        assert_eq!(proposals[0]["proposalId"], "pb-restore-ok");
        let merged = proposals[0]["mergedContent"]
            .as_str()
            .ok_or(Error::Invalid)?;
        assert_eq!(
            merged,
            "Canonical host 192.168.1.10, owner dev@example.com, app proj-internal-codename-7742."
        );
        assert!(
            crate::redact::find_placeholders(merged).is_empty(),
            "no placeholder may survive into preview: {merged}"
        );

        let mut apply_payload = f.payload();
        apply_payload["previewId"] = preview["previewId"].clone();
        apply_payload["proposalIds"] = json!(["pb-restore-ok"]);
        let applied = f
            .service
            .dispatch("companion:dream:passBApply", &apply_payload);
        assert_eq!(applied["ok"], true, "{applied}");
        assert_eq!(applied["applied"], 1);

        let identity = f.identity().map_err(Error::Core)?;
        let vault = t3_memory::MemoryVault::open_readonly_offline(f.vault_dir())?;
        let (active, _) = vault.list_active_records_with_identity(&identity, 30)?;
        let keeper = active
            .iter()
            .find(|r| r.id == rec_a)
            .ok_or(Error::Invalid)?;
        assert_eq!(
            keeper.content,
            "Canonical host 192.168.1.10, owner dev@example.com, app proj-internal-codename-7742."
        );
        Ok(())
    }

    #[test]
    fn reconcile_across_linked_git_worktree_preserves_main_boundaries_and_stable_mask() -> Result<()>
    {
        use std::process::Command;

        let f = Fixture::new("reconcile-cross-worktree")?;
        // Turn `f.project` into a real git repo + create a linked git worktree.
        let run_git = |cwd: &Path, args: &[&str]| -> Result<()> {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()?;
            if !status.success() {
                return Err(Error::Unavailable);
            }
            Ok(())
        };
        run_git(&f.project, &["init", "-b", "main"])?;
        fs::write(f.project.join("README.md"), "repo\n")?;
        run_git(&f.project, &["add", "README.md"])?;
        run_git(&f.project, &["commit", "-m", "init"])?;
        let linked_wt = f.root.join("project-wt");
        run_git(
            &f.project,
            &[
                "worktree",
                "add",
                "-b",
                "wt-branch",
                linked_wt.to_str().ok_or(Error::Invalid)?,
            ],
        )?;

        // Configure custom Mask word so sanitizer key stability is tested across worktrees.
        {
            let mut settings = f.service.config.lock().map_err(|_| Error::Unavailable)?;
            settings
                .redaction
                .custom_words
                .push("proj-internal-codename-7742".to_owned());
        }

        // 1. Confirm a Boss boundary with custom Mask word in the MAIN worktree via boundarySet.
        let main_set = f.service.dispatch(
            "companion:wiki:boundarySet",
            &json!({
                "environmentId": "local",
                "projectId": "p",
                "worktreeId": "w_main",
                "threadId": "t_main",
                "projectRoot": f.project,
                "op": "customAdd",
                "level": "red",
                "plainText": "Never leak proj-internal-codename-7742 from main",
                "triggerText": ""
            }),
        );
        assert_eq!(main_set["ok"], true, "{main_set}");
        let main_bid = main_set["boundary"]["boundaryId"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();

        // 2. Switch to LINKED WORKTREE and run reconcile (both dryRun=true and dryRun=false):
        //    MUST see main's boundary as aligned (0 missing, 0 stale, 0 orphan, 0 repaired).
        let wt_payload_dry = json!({
            "environmentId": "local",
            "projectId": "p",
            "worktreeId": "w_linked",
            "threadId": "t_linked",
            "projectRoot": linked_wt,
            "memoryEnabled": true,
            "dryRun": true
        });
        let dry = f
            .service
            .dispatch("companion:memory:reconcile", &wt_payload_dry);
        assert_eq!(dry["ok"], true, "{dry}");
        assert_eq!(dry["missing"], json!([]), "{dry}");
        assert_eq!(
            dry["stale"],
            json!([]),
            "sanitizer key must match across worktrees: {dry}"
        );
        assert_eq!(
            dry["orphan"],
            json!([]),
            "main-repo boundary must never be flagged orphan from linked worktree: {dry}"
        );

        let mut wt_payload_fix = wt_payload_dry;
        wt_payload_fix["dryRun"] = json!(false);
        let fix = f
            .service
            .dispatch("companion:memory:reconcile", &wt_payload_fix);
        assert_eq!(fix["ok"], true, "{fix}");
        assert_eq!(fix["orphan"], json!([]), "{fix}");
        assert_eq!(fix["repaired"], 0, "{fix}");

        // Verify main-repo Boss boundary mirror is STILL active in shared Vault A.
        let identity = VerifiedProjectIdentity::bind(&f.project).map_err(Error::Core)?;
        let vault = t3_memory::MemoryVault::open_readonly_offline(f.vault_dir())?;
        let mirrors = vault.list_active_companion_boundary_mirrors_with_identity(&identity)?;
        assert_eq!(
            mirrors.len(),
            1,
            "main mirror must survive linked-wt reconcile"
        );
        assert_eq!(
            mirrors[0].spec.evidence_ref.as_deref(),
            Some(format!("companion-boundary:{main_bid}").as_str())
        );
        assert!(
            !mirrors[0].content.contains("proj-internal-codename-7742"),
            "{}",
            mirrors[0].content
        );
        Ok(())
    }

    #[test]
    fn pass_b_enforces_forgotten_rules_cas_and_forget_retires_vault_mirror() -> Result<()> {
        let f = Fixture::new("forgotten-rules-cas")?;
        let rec_keep = f.seed(
            "Clean rule A",
            "Clean engineering body A.",
            &[],
            RecordSpec::default(),
        )?;
        let rec_dup = f.seed(
            "Clean rule B",
            "Clean engineering body B.",
            &[],
            RecordSpec::default(),
        )?;
        let _rec_forgotten = f.seed(
            "Sensitive alpha",
            "Do not expose FORGOTTEN_CODEWORD_901 anywhere.",
            &[],
            RecordSpec::default(),
        )?;

        // Confirm a Boss boundary carrying the term -> mirrored to Vault A.
        let set_res = f.service.dispatch(
            "companion:wiki:boundarySet",
            &json!({
                "environmentId": "local",
                "projectId": "p",
                "worktreeId": "w",
                "threadId": "t1",
                "projectRoot": f.project,
                "op": "customAdd",
                "level": "red",
                "plainText": "Never mention FORGOTTEN_CODEWORD_901",
                "triggerText": ""
            }),
        );
        assert_eq!(set_res["ok"], true, "{set_res}");
        let bid = set_res["boundary"]["boundaryId"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();

        // Forget the term via companion:ledger:forget -> MUST retire the Vault A boundary mirror!
        let forget_res = f.service.dispatch(
            "companion:ledger:forget",
            &json!({
                "environmentId": "local",
                "projectId": "p",
                "worktreeId": "w",
                "threadId": "t1",
                "projectRoot": f.project,
                "term": "FORGOTTEN_CODEWORD_901"
            }),
        );
        assert_eq!(forget_res["ok"], true, "{forget_res}");

        let identity = f.identity().map_err(Error::Core)?;
        let vault = t3_memory::MemoryVault::open_readonly_offline(f.vault_dir())?;
        let mirrors = vault.list_active_companion_boundary_mirrors_with_identity(&identity)?;
        assert!(
            !mirrors.iter().any(|m| m
                .spec
                .evidence_ref
                .as_deref()
                .is_some_and(|ev| ev == format!("companion-boundary:{bid}"))),
            "ledger:forget must retire matching Vault A boundary mirror: {mirrors:?}"
        );
        drop(vault);

        // 1. Outbound & inbound forgotten guard on passBPreview:
        //    - `_rec_forgotten` MUST be excluded from prompt (`skippedBlocked >= 1`)
        //    - An inbound proposal injecting `FORGOTTEN_CODEWORD_901` MUST be dropped.
        let id_keep = rec_keep.clone();
        let id_dup = rec_dup.clone();
        f.stub.set_responder(move |prompt| {
            assert!(
                !prompt.contains("FORGOTTEN_CODEWORD_901"),
                "forgotten term leaked into Pass B LLM prompt: {prompt}"
            );
            json!({"proposals": [
                {
                    "proposalId": "pb-bad-forgotten",
                    "kind": "merge",
                    "targetIds": [id_keep, id_dup],
                    "summary": "包含 FORGOTTEN_CODEWORD_901",
                    "mergedContent": "Contains FORGOTTEN_CODEWORD_901",
                    "reason": "must be filtered inbound"
                }
            ]})
            .to_string()
        });
        let preview_blocked = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview_blocked["ok"], true, "{preview_blocked}");
        assert!(
            preview_blocked["skippedBlocked"].as_u64().unwrap_or(0) >= 1,
            "{preview_blocked}"
        );
        assert_eq!(
            preview_blocked["proposals"].as_array().map(Vec::len),
            Some(0),
            "inbound forgotten proposal must be dropped: {preview_blocked}"
        );

        // 2. CAS between Preview and Apply: a valid preview MUST fail closed
        //    with STALE_PREVIEW if `companion:ledger:forget` runs before Apply.
        f.stub.set_responder(move |_| {
            json!({"proposals": [{
                "proposalId": "pb-valid",
                "kind": "supersede",
                "targetIds": [rec_keep, rec_dup],
                "summary": "合并重复规则",
                "mergedContent": null,
                "reason": "语义一致"
            }]})
            .to_string()
        });
        let preview_ok = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview_ok["ok"], true, "{preview_ok}");
        assert_eq!(preview_ok["proposals"].as_array().map(Vec::len), Some(1));

        let forget2 = f.service.dispatch(
            "companion:ledger:forget",
            &json!({
                "environmentId": "local",
                "projectId": "p",
                "worktreeId": "w",
                "threadId": "t1",
                "projectRoot": f.project,
                "term": "ANOTHER_FORGOTTEN_TERM_902"
            }),
        );
        assert_eq!(forget2["ok"], true, "{forget2}");

        let mut apply_payload = f.payload();
        apply_payload["previewId"] = preview_ok["previewId"].clone();
        apply_payload["proposalIds"] = json!(["pb-valid"]);
        let stale_apply = f
            .service
            .dispatch("companion:dream:passBApply", &apply_payload);
        assert_eq!(stale_apply["ok"], false, "{stale_apply}");
        assert_eq!(stale_apply["code"], "STALE_PREVIEW", "{stale_apply}");
        Ok(())
    }

    #[test]
    fn reconcile_pending_worktree_seed_never_shadows_confirmed_boundary() -> Result<()> {
        use std::process::Command;

        let f = Fixture::new("reconcile-pending-shadow")?;
        let run_git = |cwd: &Path, args: &[&str]| -> Result<()> {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()?;
            if !status.success() {
                return Err(Error::Unavailable);
            }
            Ok(())
        };
        run_git(&f.project, &["init", "-b", "main"])?;
        fs::write(f.project.join("README.md"), "repo\n")?;
        run_git(&f.project, &["add", "README.md"])?;
        run_git(&f.project, &["commit", "-m", "init"])?;
        let linked_wt = f.root.join("project-wt");
        run_git(
            &f.project,
            &[
                "worktree",
                "add",
                "-b",
                "wt-branch",
                linked_wt.to_str().ok_or(Error::Invalid)?,
            ],
        )?;

        let linked_scope = ScopeKey::new("local", "p", "w_linked", "t_linked")?;
        let rule_text = "Never push to production without backup check";

        // 1. Add a shared strategy-card redline, then open the main Wiki so
        //    `sync_boundaries` seeds its `pending` row for the main worktree.
        let strat = f.service.dispatch(
            "companion:strategy:apply",
            &json!({
                "environmentId": "local", "projectId": "p",
                "worktreeId": "w_main", "threadId": "t_main",
                "projectRoot": f.project,
                "op": "add", "baseRevision": 0,
                "item": {"kind": "redline", "text": rule_text}
            }),
        );
        assert_eq!(strat["ok"], true, "{strat}");
        assert_eq!(strat["revision"], 1, "{strat}");
        let get_main = f.service.dispatch(
            "companion:wiki:get",
            &json!({
                "environmentId": "local", "projectId": "p",
                "worktreeId": "w_main", "threadId": "t_main",
                "projectRoot": f.project, "memoryEnabled": true
            }),
        );
        assert_eq!(get_main["ok"], true, "{get_main}");
        let bid = get_main["boundaries"]
            .as_array()
            .ok_or(Error::Invalid)?
            .iter()
            .find(|b| b["plainText"] == rule_text)
            .and_then(|b| b["boundaryId"].as_str())
            .map(ToOwned::to_owned)
            .ok_or(Error::Invalid)?;

        // 2. Boss confirms the boundary in the main worktree (T1); the
        //    confirm path mirrors it into shared Vault A.
        let confirm = f.service.dispatch(
            "companion:wiki:boundarySet",
            &json!({
                "environmentId": "local", "projectId": "p",
                "worktreeId": "w_main", "threadId": "t_main",
                "projectRoot": f.project,
                "op": "confirm", "boundaryId": bid
            }),
        );
        assert_eq!(confirm["ok"], true, "{confirm}");
        assert_eq!(confirm["boundary"]["status"], "confirmed", "{confirm}");
        let t1 = confirm["boundary"]["updatedAtMs"]
            .as_i64()
            .ok_or(Error::Invalid)?;

        let mirror_ids = |root: &Path| -> Result<Vec<String>> {
            let identity = t3_core::ProjectBinding::bind(root)
                .and_then(|b| b.resolve_identity())
                .map_err(Error::Core)?;
            let vault = t3_memory::MemoryVault::open_readonly_offline(f.vault_dir())?;
            Ok(vault
                .list_active_companion_boundary_mirrors_with_identity(&identity)?
                .iter()
                .filter_map(|r| r.spec.evidence_ref.clone())
                .collect())
        };
        assert!(
            mirror_ids(&f.project)?.contains(&format!("companion-boundary:{bid}")),
            "confirm must mirror the boss boundary into Vault A"
        );

        // 3. Opening the linked-worktree Wiki auto-seeds a NEWER `pending`
        //    row for the same boundary (T2 > T1) in the linked shard.
        let get_linked = f.service.dispatch(
            "companion:wiki:get",
            &json!({
                "environmentId": "local", "projectId": "p",
                "worktreeId": "w_linked", "threadId": "t_linked",
                "projectRoot": linked_wt, "memoryEnabled": true
            }),
        );
        assert_eq!(get_linked["ok"], true, "{get_linked}");
        let boundary_row = |scope: &ScopeKey| -> Result<Option<(String, i64)>> {
            let cfg = lock(&f.service.config)?.clone();
            let mut slot = None;
            let db = f.service.store(scope, &cfg, &mut slot)?;
            match db.db.query_row(
                "SELECT status, updated_at_ms FROM companion_wiki_boundaries \
                 WHERE project_key=?1 AND boundary_id=?2",
                rusqlite::params![crate::wiki::key(scope)?, bid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            ) {
                Ok(row) => Ok(Some(row)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(e.into()),
            }
        };
        assert_eq!(
            boundary_row(&linked_scope)?.map(|(status, _)| status),
            Some("pending".to_owned()),
            "linked wiki:get must auto-seed a pending row"
        );
        // Pin the Carbon ordering T2 > T1 regardless of wall-clock ticks.
        {
            let cfg = lock(&f.service.config)?.clone();
            let mut slot = None;
            let db = f.service.store(&linked_scope, &cfg, &mut slot)?;
            db.db.execute(
                "UPDATE companion_wiki_boundaries SET updated_at_ms=?1 \
                 WHERE project_key=?2 AND boundary_id=?3",
                rusqlite::params![t1 + 1000, crate::wiki::key(&linked_scope)?, bid],
            )?;
        }
        assert_eq!(
            boundary_row(&linked_scope)?.map(|(_, updated)| updated),
            Some(t1 + 1000)
        );

        // 4. Reconcile from BOTH worktrees (dry-run and repair) must keep the
        //    confirmed boundary aligned: no orphan, no repair, mirror active.
        for (wt_scope, root) in [
            ("w_linked", linked_wt.as_path()),
            ("w_main", f.project.as_path()),
        ] {
            let thread = if wt_scope == "w_linked" {
                "t_linked"
            } else {
                "t_main"
            };
            for dry_run in [true, false] {
                let res = f.service.dispatch(
                    "companion:memory:reconcile",
                    &json!({
                        "environmentId": "local", "projectId": "p",
                        "worktreeId": wt_scope, "threadId": thread,
                        "projectRoot": root, "memoryEnabled": true,
                        "dryRun": dry_run
                    }),
                );
                assert_eq!(res["ok"], true, "{wt_scope} dryRun={dry_run}: {res}");
                assert_eq!(
                    res["missing"],
                    json!([]),
                    "{wt_scope} dryRun={dry_run}: {res}"
                );
                assert_eq!(
                    res["stale"],
                    json!([]),
                    "{wt_scope} dryRun={dry_run}: {res}"
                );
                assert_eq!(
                    res["orphan"],
                    json!([]),
                    "pending seed must never orphan a confirmed boundary ({wt_scope}): {res}"
                );
                assert_eq!(res["repaired"], 0, "{wt_scope} dryRun={dry_run}: {res}");
            }
        }
        assert!(
            mirror_ids(&f.project)?.contains(&format!("companion-boundary:{bid}")),
            "Vault A mirror must survive cross-worktree reconcile"
        );

        // 5. Explicit obsolete in the linked worktree (T3) wins over the T1
        //    confirm: reconcile must retire the shared Vault A mirror. The
        //    mirror is re-seeded first so only reconcile can retire it here.
        let obsolete = f.service.dispatch(
            "companion:wiki:boundarySet",
            &json!({
                "environmentId": "local", "projectId": "p",
                "worktreeId": "w_linked", "threadId": "t_linked",
                "projectRoot": linked_wt,
                "op": "obsolete", "boundaryId": bid
            }),
        );
        assert_eq!(obsolete["ok"], true, "{obsolete}");
        assert_eq!(obsolete["boundary"]["status"], "obsolete", "{obsolete}");
        crate::memory::write_boss_boundary_to_vault(
            &linked_wt, &f.root, &bid, rule_text, rule_text, "red",
        )?;
        assert!(
            mirror_ids(&f.project)?.contains(&format!("companion-boundary:{bid}")),
            "re-seeded mirror must be active before reconcile"
        );
        let retired = f.service.dispatch(
            "companion:memory:reconcile",
            &json!({
                "environmentId": "local", "projectId": "p",
                "worktreeId": "w_linked", "threadId": "t_linked",
                "projectRoot": linked_wt, "memoryEnabled": true,
                "dryRun": false
            }),
        );
        assert_eq!(retired["ok"], true, "{retired}");
        assert_eq!(retired["orphan"], json!([bid]), "{retired}");
        assert!(
            !mirror_ids(&f.project)?.contains(&format!("companion-boundary:{bid}")),
            "obsolete boundary mirror must be retired by reconcile"
        );
        Ok(())
    }

    #[test]
    fn pass_b_preview_cleared_by_config_set_and_apply_after_policy_change_fails() -> Result<()> {
        let f = Fixture::new("policy-sequential")?;
        let keeper = f.seed(
            "Keeper policy",
            "Keeper policy body.",
            &[],
            RecordSpec::default(),
        )?;
        let dup = f.seed("Dup policy", "Dup policy body.", &[], RecordSpec::default())?;
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-policy", "kind": "merge", "targetIds": [keeper, dup],
                "summary": "s",
                "mergedContent": "merged internal-codename-alpha body",
                "reason": "r",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        let preview_id = preview["previewId"].as_str().unwrap_or("").to_owned();
        assert!(!preview_id.is_empty(), "{preview}");
        assert_eq!(
            lock(&f.service.passb_previews)
                .map(|m| m.len())
                .unwrap_or(usize::MAX),
            1,
            "preview must be cached before the policy change"
        );

        // Tighten redaction: the proposal's business word becomes Block.
        let set_res = f.service.dispatch(
            "companion:config:set",
            &json!({
                "config": {"redaction": {"customRules": [
                    {"Regex": {"pattern": "internal-codename-alpha", "action": "Block"}}
                ]}}
            }),
        );
        assert_eq!(set_res["ok"], true, "{set_res}");
        assert!(
            lock(&f.service.passb_previews)
                .map(|m| m.is_empty())
                .unwrap_or(false),
            "config:set must clear cached passb previews"
        );

        let mut apply_payload = f.payload();
        apply_payload["previewId"] = json!(preview_id);
        apply_payload["proposalIds"] = json!(["pb-policy"]);
        let applied = f
            .service
            .dispatch("companion:dream:passBApply", &apply_payload);
        assert_eq!(applied["ok"], false, "{applied}");
        assert!(
            f.active_ids().map_err(Error::Core)?.contains(&dup),
            "Vault A must stay untouched after the policy change"
        );
        assert!(f.active_ids().map_err(Error::Core)?.contains(&keeper));

        // Defense-in-depth: even if a preview is re-inserted bypassing the
        // clear (same current policy epoch), apply must re-validate the
        // selected proposals against the latest policy and refuse to write.
        let scope = ScopeKey::new("local", "p", "w", "t1")?;
        let forgotten_digest = {
            let cfg = lock(&f.service.config)?.clone();
            let mut slot = None;
            let db = f.service.store(&scope, &cfg, &mut slot)?;
            wiki_compiler::forgotten_digest(&db.db, &scope)?
        };
        let cur_epoch = f.service.tab_policy_epoch.load(AtomicOrdering::SeqCst);
        {
            let mut map = lock(&f.service.passb_previews)?;
            map.insert(
                "pb_manual_current".to_owned(),
                PassBPreview {
                    preview_id: "pb_manual_current".to_owned(),
                    expires_at_ms: now_ms() + 60_000,
                    canonical_root: f.project.to_string_lossy().into_owned(),
                    scope_key: scope.canonical()?,
                    record_gen_snapshot: preview["recordGenSnapshot"].as_i64().unwrap_or(0),
                    forgotten_digest: forgotten_digest.clone(),
                    expected_revisions: HashMap::new(),
                    proposals: vec![t3_memory::PassBProposal {
                        proposal_id: "pb-manual-blocked".to_owned(),
                        kind: t3_memory::PassBKind::Merge,
                        target_ids: vec![keeper.clone(), dup.clone()],
                        summary: "s".to_owned(),
                        merged_content: Some("merged internal-codename-alpha body".to_owned()),
                        reason: "r".to_owned(),
                        protected: false,
                    }],
                    policy_epoch: cur_epoch,
                },
            );
        }
        let blocked_apply = f.service.dispatch(
            "companion:dream:passBApply",
            &json!({
                "environmentId": "local", "projectId": "p", "worktreeId": "w", "threadId": "t1",
                "projectRoot": f.project, "memoryEnabled": true,
                "previewId": "pb_manual_current", "proposalIds": ["pb-manual-blocked"],
            }),
        );
        assert_eq!(
            blocked_apply["code"], "REDACTION_BLOCKED",
            "{blocked_apply}"
        );
        assert!(
            f.active_ids().map_err(Error::Core)?.contains(&dup),
            "blocked apply must never touch Vault A"
        );

        // A re-inserted preview stamped with a stale policy epoch must be
        // rejected as STALE_PREVIEW before any policy re-validation.
        {
            let mut map = lock(&f.service.passb_previews)?;
            map.insert(
                "pb_manual_stale".to_owned(),
                PassBPreview {
                    preview_id: "pb_manual_stale".to_owned(),
                    expires_at_ms: now_ms() + 60_000,
                    canonical_root: f.project.to_string_lossy().into_owned(),
                    scope_key: scope.canonical()?,
                    record_gen_snapshot: preview["recordGenSnapshot"].as_i64().unwrap_or(0),
                    forgotten_digest,
                    expected_revisions: HashMap::new(),
                    proposals: vec![t3_memory::PassBProposal {
                        proposal_id: "pb-manual-stale".to_owned(),
                        kind: t3_memory::PassBKind::Merge,
                        target_ids: vec![keeper, dup.clone()],
                        summary: "s".to_owned(),
                        merged_content: Some("merged internal-codename-alpha body".to_owned()),
                        reason: "r".to_owned(),
                        protected: false,
                    }],
                    policy_epoch: cur_epoch.wrapping_add(1),
                },
            );
        }
        let stale_apply = f.service.dispatch(
            "companion:dream:passBApply",
            &json!({
                "environmentId": "local", "projectId": "p", "worktreeId": "w", "threadId": "t1",
                "projectRoot": f.project, "memoryEnabled": true,
                "previewId": "pb_manual_stale", "proposalIds": ["pb-manual-stale"],
            }),
        );
        assert_eq!(stale_apply["code"], "STALE_PREVIEW", "{stale_apply}");
        assert!(
            f.active_ids().map_err(Error::Core)?.contains(&dup),
            "stale apply must never touch Vault A"
        );
        Ok(())
    }

    #[test]
    fn pass_b_preview_concurrent_policy_change_returns_stale_without_caching() -> Result<()> {
        let mut f = Fixture::new("policy-toctou")?;
        let keeper = f.seed(
            "Keeper toctou",
            "Keeper toctou body.",
            &[],
            RecordSpec::default(),
        )?;
        let dup = f.seed("Dup toctou", "Dup toctou body.", &[], RecordSpec::default())?;
        let response = json!({"proposals": [{
            "proposalId": "pb-toctou", "kind": "merge", "targetIds": [keeper, dup],
            "summary": "s",
            "mergedContent": "merged internal-codename-alpha body",
            "reason": "r",
        }]})
        .to_string();
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let observed_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let runner: Arc<dyn CompanionRunner> = BlockingRunner::new(
            response,
            entered.clone(),
            release.clone(),
            observed_cancel.clone(),
        );
        f.service = Service::new(&f.root, runner)?;
        let payload = f.payload();

        // Preview thread parks inside the runner; the main thread tightens
        // redaction (cancelling the queue generation), then releases it.
        // The runner ignores cancellation and returns valid proposal JSON.
        let preview = std::thread::scope(|scope| -> Result<Value> {
            let handle =
                scope.spawn(|| f.service.dispatch("companion:dream:passBPreview", &payload));
            let _entered = entered.wait();
            let set_res = f.service.dispatch(
                "companion:config:set",
                &json!({
                    "config": {"redaction": {"customRules": [
                        {"Regex": {"pattern": "internal-codename-alpha", "action": "Block"}}
                    ]}}
                }),
            );
            assert_eq!(set_res["ok"], true, "{set_res}");
            let _released = release.wait();
            handle.join().map_err(|_| Error::Unavailable)
        })?;

        assert!(
            observed_cancel.load(AtomicOrdering::Acquire),
            "runner must observe the queue generation cancellation"
        );
        assert_eq!(preview["ok"], false, "{preview}");
        assert_eq!(preview["code"], "STALE_PREVIEW", "{preview}");
        assert!(
            !preview.to_string().contains("internal-codename-alpha"),
            "stale preview must not leak restored plaintext: {preview}"
        );
        assert!(
            lock(&f.service.passb_previews)
                .map(|m| m.is_empty())
                .unwrap_or(false),
            "stale preview must never be cached"
        );
        assert!(
            f.active_ids().map_err(Error::Core)?.contains(&dup),
            "Vault A must stay untouched after the concurrent policy change"
        );
        Ok(())
    }

    #[test]
    fn service_clear_empties_passb_previews() -> Result<()> {
        let f = Fixture::new("clear-previews")?;
        let keeper = f.seed(
            "Keeper clear",
            "Keeper clear body.",
            &[],
            RecordSpec::default(),
        )?;
        let dup = f.seed("Dup clear", "Dup clear body.", &[], RecordSpec::default())?;
        f.stub.set_response(
            json!({"proposals": [{
                "proposalId": "pb-clear", "kind": "supersede", "targetIds": [keeper, dup],
                "summary": "s", "mergedContent": null, "reason": "r",
            }]})
            .to_string(),
        );
        let preview = f
            .service
            .dispatch("companion:dream:passBPreview", &f.payload());
        assert_eq!(preview["ok"], true, "{preview}");
        assert_eq!(
            lock(&f.service.passb_previews)
                .map(|m| m.len())
                .unwrap_or(usize::MAX),
            1,
            "{preview}"
        );
        f.service.clear()?;
        assert!(
            lock(&f.service.passb_previews)
                .map(|m| m.is_empty())
                .unwrap_or(false),
            "Service::clear must empty cached passb previews"
        );
        Ok(())
    }
}
