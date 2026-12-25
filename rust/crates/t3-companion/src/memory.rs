use crate::*;
use serde::Serialize;
pub(crate) fn negated(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "别",
        "不",
        "没",
        "勿",
        "禁止",
        "拒绝",
        "撤销",
        "取消",
        "反讽",
        "当成",
        "未经",
        "不能",
        "?",
        "？",
        "never",
        "don't",
        "do not",
        "not ",
        "cannot",
        "can't",
        "no permission",
    ]
    .iter()
    .any(|s| text.contains(s))
}
impl Claim {
    pub fn anchor(
        scope: &ScopeKey,
        source: &Message,
        id: &str,
        kind: Kind,
        polarity: Polarity,
        quote: &str,
    ) -> Result<Self> {
        if quote.trim().is_empty()
            || source.streaming
            || (polarity == Polarity::Allow
                && (source.actor != Actor::Human || negated(&source.redacted_text)))
        {
            return Err(Error::Invalid);
        }
        let start = source.redacted_text.find(quote).ok_or(Error::Invalid)?;
        Ok(Self {
            id: id.into(),
            scope_key: scope.clone(),
            kind,
            polarity,
            text: quote.into(),
            source_message_id: source.message_id.clone(),
            source_version: source.version,
            source_span: (start, start + quote.len()),
            source_hash: source.content_hash.clone(),
            actor: source.actor,
            status: ClaimStatus::Anchored,
            supersedes_id: None,
            expires_at_ms: None,
            evidence_ids: vec![],
            revision: 0,
        })
    }
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pointer {
    pub message_id: String,
    pub excerpt: String,
}
impl Store {
    /// Conservative UTF-8 byte ceiling, including JSON framing, bounds token use.
    pub fn precheck(&self, scope: &ScopeKey, query: &str, window: &[&str]) -> Result<Vec<Pointer>> {
        let mut q = query.to_owned();
        let mut recall = false;
        for cue in ["之前", "上次", "说过", "定的", "还记得"] {
            if q.contains(cue) {
                recall = true;
                q = q.replace(cue, " ");
            }
        }
        let candidates = if recall && t3_memory::lexical_tokens(&q).is_empty() {
            let mut stmt=self.db.prepare("SELECT message_id FROM companion_messages WHERE scope_key=? AND deleted=0 AND streaming_state=0 ORDER BY seq DESC LIMIT 100")?;
            let ids = stmt
                .query_map([scope.canonical()?], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut rows = vec![];
            for id in ids {
                if let Some(m) = self.message(scope, &id)? {
                    rows.push(m)
                }
            }
            rows
        } else {
            self.search_messages_fts(scope, &q, window.len().saturating_add(24))?
        };
        let mut out = Vec::new();
        for m in candidates {
            if window.contains(&m.message_id.as_str()) || m.streaming {
                continue;
            }
            let text = m.redacted_text;
            let excerpt = if text.len() > 96 {
                format!(
                    "{}…（原文 {} 字）",
                    &text[..text.floor_char_boundary(72)],
                    text.chars().count()
                )
            } else {
                text
            };
            out.push(Pointer {
                message_id: m.message_id,
                excerpt,
            });
            if serde_json::to_vec(&out)?.len() > 400 {
                out.pop();
            }
            if out.len() == 3 {
                break;
            }
        }
        Ok(out)
    }
    /// Budget measured in Unicode scalar values; never partially render a constraint.
    pub fn render_prompt(&self, scope: &ScopeKey, budget: usize) -> Result<String> {
        let (hard, rest): (Vec<_>, Vec<_>) = self
            .claims(scope)?
            .into_iter()
            .partition(|c| c.kind == Kind::Prohibition);
        let mut lines: Vec<_> = hard.into_iter().map(|c| c.text).collect();
        let mut used = lines.join("\n").chars().count();
        if used > budget {
            return Err(Error::ConstraintOverflow);
        }
        for c in rest {
            let line = format!("[{:?}/{:?}] {}", c.status, c.polarity, c.text);
            let n = line.chars().count() + usize::from(!lines.is_empty());
            if used + n <= budget {
                lines.push(line);
                used += n;
            }
        }
        Ok(lines.join("\n"))
    }
}

use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Clone)]
pub struct HubBoundaryRef {
    pub id: String,
    pub category: String,
    pub summary: String,
}
#[cfg(test)]
std::thread_local! {
    static TEST_VAULT_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct TestVaultGuard(Option<PathBuf>);

#[cfg(test)]
impl TestVaultGuard {
    pub(crate) fn set(dir: PathBuf) -> Self {
        let prev = TEST_VAULT_OVERRIDE.with(|cell| cell.borrow_mut().replace(dir));
        Self(prev)
    }
}

#[cfg(test)]
impl Drop for TestVaultGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        TEST_VAULT_OVERRIDE.with(|cell| *cell.borrow_mut() = prev);
    }
}

pub(crate) fn configured_vault() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = TEST_VAULT_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return Some(dir);
    }
    ["T3_MEMORY_VAULT_DIR", "T3_HUB_MEMORY_DIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|p| !p.is_empty())
        .map(PathBuf::from)
}
pub fn read_project_hub_boundaries(root: &Path) -> Result<Vec<HubBoundaryRef>> {
    let Some(dir) =
        configured_vault().or_else(|| std::env::home_dir().map(|p| p.join(".t3/hub/memory")))
    else {
        return Ok(vec![]);
    };
    read_project_hub_boundaries_from_vault(root, &dir)
}
pub fn read_project_hub_boundaries_from_vault(
    root: &Path,
    vault_dir: &Path,
) -> Result<Vec<HubBoundaryRef>> {
    Ok(boundaries(root, vault_dir).unwrap_or_default())
}
pub(crate) fn hub_refs(root: &Path, hub: &Path) -> (bool, Vec<HubBoundaryRef>) {
    let dir = configured_vault().unwrap_or_else(|| hub.join("memory"));
    match boundaries(root, &dir) {
        Ok(items) => (true, items),
        Err(_) => (false, vec![]),
    }
}
fn boundaries(root: &Path, dir: &Path) -> Result<Vec<HubBoundaryRef>> {
    let path = dir.join("index.sqlite");
    if !path.is_file() || path.is_symlink() {
        return Err(Error::Unavailable);
    }
    let identity = t3_core::ProjectBinding::bind(root).and_then(|b| b.resolve_identity())?;
    let vault = t3_memory::MemoryVault::open_readonly_offline(dir)?;
    // Default filters require active lifecycle and verified tier. Never include candidates or history.
    let req = serde_json::from_value(serde_json::json!({"limit":120,"trackRead":false}))?;
    let mut guard = SessionVault::new(Config::default())?;

    // Prioritize: 0 = release-blocking / high-risk defect, 1 = pinned / boss constraint,
    // 2 = constraints, 3 = pitfalls, 4 = architecture / decision.
    let mut ranked: Vec<(u8, String, HubBoundaryRef)> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    for m in vault.search_readonly_with_identity(&identity, &req)?.items {
        let module = serde_json::to_value(m.module)?;
        let is_blocker_defect = matches!(
            m.spec.defect_state,
            Some(
                t3_protocol::memory::DefectState::Open | t3_protocol::memory::DefectState::Deferred
            )
        ) && (m.spec.release_blocker == Some(true)
            || matches!(
                m.spec.severity,
                Some(
                    t3_protocol::memory::DefectSeverity::Critical
                        | t3_protocol::memory::DefectSeverity::High
                )
            ));
        let is_relevant_module = matches!(
            module.as_str(),
            Some("constraints" | "architecture" | "pitfalls")
        ) || matches!(
            m.kind.as_str(),
            "constraint" | "redline" | "boundary" | "architecture" | "decision" | "pitfall"
        ) || is_blocker_defect;

        if !is_relevant_module
            || m.tags.iter().any(|s| {
                matches!(
                    s.to_lowercase().as_str(),
                    "archived"
                        | "deprecated"
                        | "sensitive"
                        | "wip"
                        | "unverified"
                        | "已废弃"
                        | "已归档"
                )
            })
            || (!is_blocker_defect
                && m.spec.source_origin != Some(t3_protocol::memory::SourceOrigin::CompanionBoss)
                && m.spec
                    .evidence_state
                    .is_some_and(|s| serde_json::to_value(s).is_ok_and(|v| v != "verified")))
        {
            continue;
        }

        // Fix L3 over-blocking: redact sensitive spans cleanly via `guard.clean` instead of
        // silently dropping the entire legitimate rule when an L2 mask triggers. Only skip
        // on hard L1 secret block (`Error::Blocked`).
        let raw = format!("{} · {}", m.title, m.content);
        let safe_summary = match guard.clean(&raw) {
            Ok(cleaned) => cleaned,
            Err(Error::Blocked) => continue,
            Err(err) => return Err(err),
        };
        if !seen_ids.insert(m.id.clone()) {
            continue;
        }

        let is_pinned_or_boss = t3_protocol::memory::is_pinned_or_core(&m)
            || m.spec.source_origin == Some(t3_protocol::memory::SourceOrigin::CompanionBoss);
        let priority = if is_blocker_defect {
            0
        } else if is_pinned_or_boss {
            1
        } else if module.as_str() == Some("constraints") {
            2
        } else if module.as_str() == Some("pitfalls") {
            3
        } else {
            4
        };
        let category = if is_blocker_defect {
            "release_blocker".to_owned()
        } else {
            m.kind.clone()
        };
        ranked.push((
            priority,
            m.id.clone(),
            HubBoundaryRef {
                id: m.id,
                category,
                summary: safe_summary.chars().take(180).collect(),
            },
        ));
    }

    // Deterministic sort (priority, id) keeps Zone 2 byte-identical for KV prompt cache!
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    const MAX_BOUNDARY_ITEMS: usize = 48;
    const MAX_BOUNDARY_TOTAL_CHARS: usize = 8_000;
    let mut out = Vec::with_capacity(ranked.len().min(MAX_BOUNDARY_ITEMS));
    let mut total_chars = 0usize;
    for (_, _, item) in ranked {
        if out.len() >= MAX_BOUNDARY_ITEMS {
            break;
        }
        let item_chars = item.summary.chars().count() + item.id.len() + item.category.len() + 16;
        if !out.is_empty() && total_chars + item_chars > MAX_BOUNDARY_TOTAL_CHARS {
            break;
        }
        total_chars += item_chars;
        out.push(item);
    }
    Ok(out)
}

/// Vault-A-First write bridge: mirrors a boss-confirmed or custom boundary from
/// Companion directly into Vault A (`source_origin = companion_boss`, `protected = 1`
/// via `pinned` + `core` tags) so Vault A remains the Single Source of Truth.
pub fn write_boss_boundary_to_vault(
    root: &Path,
    hub: &Path,
    boundary_id: &str,
    title: &str,
    content: &str,
    level: &str,
) -> Result<Option<String>> {
    let dir = configured_vault().unwrap_or_else(|| hub.join("memory"));
    let identity = t3_core::ProjectBinding::bind(root).and_then(|b| b.resolve_identity())?;
    let vault = t3_memory::MemoryVault::open_offline(&dir)?;
    if !boundary_id.trim().is_empty() {
        let id = vault.upsert_companion_boundary_mirror_with_identity(
            &identity,
            boundary_id,
            title,
            content,
            level,
        )?;
        return Ok(Some(id));
    }
    let mut tags = vec![
        "pinned".to_owned(),
        "core".to_owned(),
        "companion-boss".to_owned(),
    ];
    if matches!(level, "red" | "amber") {
        tags.push(format!("level:{level}"));
    }
    let req = t3_protocol::memory::SaveRequest {
        project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
        project_slug: None,
        id: None,
        module: Some(t3_protocol::memory::MemoryModule::Constraints),
        kind: Some("boundary".to_owned()),
        title: title.trim().to_owned(),
        content: content.trim().to_owned(),
        agent: Some("companion-boss".to_owned()),
        tags,
        scope: Some(t3_protocol::memory::MemoryScope::Shared),
        worktree_id: None,
        branch_name: None,
        supersedes_id: None,
        conflict_guard: None,
        auto_evolve: None,
        record_history: None,
        reject_protected_supersedes: None,
        spec: t3_protocol::memory::RecordSpec {
            source_origin: Some(t3_protocol::memory::SourceOrigin::CompanionBoss),
            evidence_ref: None,
            ..t3_protocol::memory::RecordSpec::default()
        },
    };
    let resp = vault.save_with_identity(&identity, &req)?;
    Ok(resp.item.map(|i| i.id))
}

/// Record created by a private-rule promotion into Vault A.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotedRuleRecord {
    pub record_id: String,
    pub title: String,
    pub module: String,
}

/// Promotes a private Companion strategy rule into Vault A as a quarantined
/// `Candidate` (`source_origin = companion_boss`) awaiting explicit
/// `candidate_review` approval. Title/content are redaction-cleaned first
/// (hard secrets block the promotion); the write is a structured save, so it
/// can never deduplicate into, evolve, or overwrite an existing active record.
pub fn promote_private_rule_to_vault(
    root: &Path,
    hub: &Path,
    policy: Config,
    title: &str,
    content: &str,
    module: &str,
    evidence_ref: Option<&str>,
) -> Result<PromotedRuleRecord> {
    let dir = configured_vault().unwrap_or_else(|| hub.join("memory"));
    promote_private_rule_to_vault_in(root, &dir, policy, title, content, module, evidence_ref)
}

/// Vault-dir-explicit variant of [`promote_private_rule_to_vault`] (unit tests
/// and callers that already resolved the Vault A directory).
pub fn promote_private_rule_to_vault_in(
    root: &Path,
    vault_dir: &Path,
    policy: Config,
    title: &str,
    content: &str,
    module: &str,
    evidence_ref: Option<&str>,
) -> Result<PromotedRuleRecord> {
    use t3_protocol::memory::{EvidenceState, MemoryModule, VaultTier};
    let title = title.trim();
    let content = content.trim();
    if title.is_empty() || content.is_empty() {
        return Err(Error::Invalid);
    }
    if title.chars().count() > 120 || content.chars().count() > 2000 {
        return Err(Error::Invalid);
    }
    let module_enum = match module.trim() {
        "constraints" => MemoryModule::Constraints,
        "topics" => MemoryModule::Topics,
        "architecture" => MemoryModule::Architecture,
        "pitfalls" => MemoryModule::Pitfalls,
        _ => return Err(Error::Invalid),
    };

    // Companion redaction gate under the caller's configured policy (never a
    // hardcoded default): Mask rules/words become placeholders, while Block
    // rules and block_kinds surface as Error::Blocked and reject the write.
    let mut guard = SessionVault::new(policy)?;
    let title = guard.clean(title)?;
    let content = guard.clean(content)?;
    if title.trim().is_empty() || content.trim().is_empty() {
        return Err(Error::Invalid);
    }

    let identity = t3_core::ProjectBinding::bind(root).and_then(|b| b.resolve_identity())?;
    let vault = t3_memory::MemoryVault::open_offline(vault_dir)?;
    let req = t3_protocol::memory::SaveRequest {
        project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
        project_slug: None,
        id: None,
        module: Some(module_enum),
        kind: None,
        title,
        content,
        agent: Some("companion-boss".to_owned()),
        tags: vec!["companion-promoted".to_owned(), "private-rule".to_owned()],
        scope: Some(t3_protocol::memory::MemoryScope::Shared),
        worktree_id: None,
        branch_name: None,
        supersedes_id: None,
        conflict_guard: Some(false),
        auto_evolve: Some(false),
        record_history: None,
        reject_protected_supersedes: None,
        spec: t3_protocol::memory::RecordSpec {
            vault_tier: Some(VaultTier::Candidate),
            evidence_state: Some(EvidenceState::Unverified),
            source_origin: Some(t3_protocol::memory::SourceOrigin::CompanionBoss),
            evidence_ref: evidence_ref
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            ..t3_protocol::memory::RecordSpec::default()
        },
    };
    let resp = vault.save_with_identity(&identity, &req)?;
    if !resp.ok {
        return Err(t3_core::T3Error::Other(
            resp.error
                .unwrap_or_else(|| "promoted rule was not saved".to_owned()),
        )
        .into());
    }
    let item = resp.item.ok_or(Error::Unavailable)?;
    Ok(PromotedRuleRecord {
        record_id: item.id,
        title: item.title,
        module: module_enum.as_str().to_owned(),
    })
}

/// Retires the Vault A mirror corresponding to an obsoleted Companion boss boundary
/// so Vault A never resurrects a boundary the boss explicitly retired.
pub fn retire_boss_boundary_in_vault(root: &Path, hub: &Path, boundary_id: &str) -> Result<usize> {
    if boundary_id.trim().is_empty() {
        return Ok(0);
    }
    let dir = configured_vault().unwrap_or_else(|| hub.join("memory"));
    if !dir.join("index.sqlite").is_file() {
        return Ok(0);
    }
    let identity = t3_core::ProjectBinding::bind(root).and_then(|b| b.resolve_identity())?;
    let vault = t3_memory::MemoryVault::open_offline(&dir)?;
    let evidence_ref = format!("companion-boundary:{}", boundary_id.trim());
    Ok(vault.retire_companion_boundary_with_identity(&identity, &evidence_ref)?)
}

/// Idempotently migrates confirmed Companion boundaries (`companion_wiki_boundaries`)
/// into Vault A tagged with `source_origin = migrated` (deduplicated by `norm_hash`).
pub fn import_companion_boundaries_to_vault(
    db: &Store,
    scope: &ScopeKey,
    root: &Path,
    hub: &Path,
) -> Result<usize> {
    let dir = configured_vault().unwrap_or_else(|| hub.join("memory"));
    let identity = t3_core::ProjectBinding::bind(root).and_then(|b| b.resolve_identity())?;
    let vault = t3_memory::MemoryVault::open_offline(&dir)?;
    let project_key = crate::wiki::key(scope)?;
    let mut stmt = db.db.prepare(
        "SELECT level, plain_text, trigger_text FROM companion_wiki_boundaries \
         WHERE project_key = ?1 AND status = 'confirmed' ORDER BY boundary_id ASC",
    )?;
    let rows = stmt
        .query_map([project_key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut imported = 0usize;
    for (level, plain, trigger) in rows {
        let content = if trigger.trim().is_empty() {
            plain.clone()
        } else {
            format!("{} → {}", trigger.trim(), plain.trim())
        };
        let title: String = plain.chars().take(60).collect();
        if title.trim().is_empty() || content.trim().is_empty() {
            continue;
        }
        let req = t3_protocol::memory::SaveRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug: None,
            id: None,
            module: Some(t3_protocol::memory::MemoryModule::Constraints),
            kind: Some("boundary".to_owned()),
            title,
            content,
            agent: Some("companion-migrator".to_owned()),
            tags: vec![
                "pinned".to_owned(),
                "core".to_owned(),
                "migrated-from-companion".to_owned(),
                format!("level:{level}"),
            ],
            scope: Some(t3_protocol::memory::MemoryScope::Shared),
            worktree_id: None,
            branch_name: None,
            supersedes_id: None,
            conflict_guard: None,
            auto_evolve: None,
            record_history: None,
            reject_protected_supersedes: None,
            spec: t3_protocol::memory::RecordSpec {
                source_origin: Some(t3_protocol::memory::SourceOrigin::Migrated),
                ..t3_protocol::memory::RecordSpec::default()
            },
        };
        if let Ok(resp) = vault.save_with_identity(&identity, &req)
            && resp.ok
            && resp.deduplicated != Some(true)
        {
            imported += 1;
        }
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture {
        root: PathBuf,
        project: PathBuf,
        vault_dir: PathBuf,
    }

    impl Fixture {
        fn new(label: &str) -> Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "t3-promote-rule-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            let project = root.join("project");
            std::fs::create_dir_all(project.join(".git"))?;
            std::fs::write(project.join(".git").join("HEAD"), "ref: refs/heads/main\n")?;
            Ok(Self {
                vault_dir: root.join("vault"),
                root,
                project,
            })
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn promote_private_rule_writes_candidate_redacts_and_never_overwrites_active() -> Result<()> {
        let fx = Fixture::new("candidate")?;
        let identity =
            t3_core::ProjectBinding::bind(&fx.project).and_then(|b| b.resolve_identity())?;

        // Pre-existing active record that promotion must never overwrite.
        let active_id = {
            let vault = t3_memory::MemoryVault::open_offline(&fx.vault_dir)?;
            let req: t3_protocol::memory::SaveRequest =
                serde_json::from_value(serde_json::json!({
                    "projectRoot": fx.project.to_string_lossy(),
                    "title": "既有规则标题",
                    "content": "既有正文保持不变，禁止覆盖。",
                    "module": "constraints"
                }))?;
            let resp = vault.save_with_identity(&identity, &req)?;
            assert!(resp.ok, "{:?}", resp.error);
            resp.item.ok_or(Error::Unavailable)?.id
        };

        let promoted = promote_private_rule_to_vault_in(
            &fx.project,
            &fx.vault_dir,
            Config::default(),
            "晋升规则标题",
            "部署前联系 alice@example.com 确认窗口",
            "constraints",
            Some("companion-strategy:r1"),
        )?;
        assert_eq!(promoted.module, "constraints");
        assert!(!promoted.record_id.is_empty());
        assert_ne!(promoted.record_id, active_id);

        // Candidate quarantine: visible only with includeCandidates, tier and
        // origin pinned, and the raw email redacted to a placeholder.
        let ro = t3_memory::MemoryVault::open_readonly_offline(&fx.vault_dir)?;
        let req: t3_protocol::memory::SearchRequest = serde_json::from_value(
            serde_json::json!({"query": "晋升规则标题", "includeCandidates": true, "trackHits": false}),
        )?;
        let found = ro.search_readonly_with_identity(&identity, &req)?;
        let cand = found
            .items
            .iter()
            .find(|i| i.id == promoted.record_id)
            .ok_or(Error::Invalid)?;
        assert_eq!(
            cand.spec.vault_tier,
            Some(t3_protocol::memory::VaultTier::Candidate)
        );
        assert_eq!(
            cand.spec.source_origin,
            Some(t3_protocol::memory::SourceOrigin::CompanionBoss)
        );
        assert!(
            !cand.content.contains("alice@example.com"),
            "redaction leaked raw email: {}",
            cand.content
        );
        assert!(
            cand.content.contains("{{EMAIL"),
            "expected EMAIL placeholder: {}",
            cand.content
        );
        drop(ro);

        // Default (verified-only) search hides the candidate but still
        // returns the untouched active record.
        let ro = t3_memory::MemoryVault::open_readonly_offline(&fx.vault_dir)?;
        let req: t3_protocol::memory::SearchRequest = serde_json::from_value(
            serde_json::json!({"query": "既有规则标题", "trackHits": false}),
        )?;
        let visible = ro.search_readonly_with_identity(&identity, &req)?;
        let active = visible
            .items
            .iter()
            .find(|i| i.id == active_id)
            .ok_or(Error::Invalid)?;
        assert_eq!(active.content, "既有正文保持不变，禁止覆盖。");
        assert!(
            !visible.items.iter().any(|i| i.id == promoted.record_id),
            "candidate leaked into verified search"
        );
        drop(ro);

        // Re-promoting the same text creates a fresh candidate; the active
        // record is still never silently overwritten or merged away.
        let promoted2 = promote_private_rule_to_vault_in(
            &fx.project,
            &fx.vault_dir,
            Config::default(),
            "既有规则标题",
            "既有正文保持不变，禁止覆盖。",
            "constraints",
            None,
        )?;
        assert_ne!(promoted2.record_id, active_id);
        assert_ne!(promoted2.record_id, promoted.record_id);

        // Illegal inputs are rejected before any write.
        for (title, content, module) in [
            ("", "正文内容", "constraints"),
            ("标题", "", "constraints"),
            ("标题", "正文内容", "bogus-module"),
        ] {
            assert!(matches!(
                promote_private_rule_to_vault_in(
                    &fx.project,
                    &fx.vault_dir,
                    Config::default(),
                    title,
                    content,
                    module,
                    None,
                ),
                Err(Error::Invalid)
            ));
        }
        assert!(matches!(
            promote_private_rule_to_vault_in(
                &fx.project,
                &fx.vault_dir,
                Config::default(),
                &"题".repeat(121),
                "正文内容",
                "constraints",
                None,
            ),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            promote_private_rule_to_vault_in(
                &fx.project,
                &fx.vault_dir,
                Config::default(),
                "标题",
                &"文".repeat(2001),
                "constraints",
                None,
            ),
            Err(Error::Invalid)
        ));
        Ok(())
    }

    #[test]
    fn promote_private_rule_uses_caller_policy_mask_and_block() -> Result<()> {
        let fx = Fixture::new("policy")?;
        let identity =
            t3_core::ProjectBinding::bind(&fx.project).and_then(|b| b.resolve_identity())?;

        // Mask: a caller-configured custom word is masked before Vault A write.
        let mask_policy = Config {
            words: vec![Word {
                text: "部署窗口".to_owned(),
                any_case: false,
                whole_word: false,
            }],
            ..Config::default()
        };
        let promoted = promote_private_rule_to_vault_in(
            &fx.project,
            &fx.vault_dir,
            mask_policy,
            "策略标题",
            "冻结部署窗口期间禁止发版",
            "constraints",
            None,
        )?;
        let ro = t3_memory::MemoryVault::open_readonly_offline(&fx.vault_dir)?;
        let req: t3_protocol::memory::SearchRequest = serde_json::from_value(
            serde_json::json!({"query": "策略标题", "includeCandidates": true, "trackHits": false}),
        )?;
        let found = ro.search_readonly_with_identity(&identity, &req)?;
        let cand = found
            .items
            .iter()
            .find(|i| i.id == promoted.record_id)
            .ok_or(Error::Invalid)?;
        assert!(
            !cand.content.contains("部署窗口"),
            "custom word leaked into Vault A: {}",
            cand.content
        );
        assert!(
            cand.content.contains("{{BIZ_TERM"),
            "expected BIZ_TERM mask placeholder: {}",
            cand.content
        );
        drop(ro);

        // Block: a caller Block rule rejects the promotion and writes nothing.
        let block_policy = Config {
            rules: vec![Rule::Regex {
                pattern: "绝密口令".to_owned(),
                action: Action::Block,
            }],
            ..Config::default()
        };
        assert!(matches!(
            promote_private_rule_to_vault_in(
                &fx.project,
                &fx.vault_dir,
                block_policy,
                "阻断标题",
                "内容含绝密口令不得落库",
                "constraints",
                None,
            ),
            Err(Error::Blocked)
        ));
        let ro = t3_memory::MemoryVault::open_readonly_offline(&fx.vault_dir)?;
        let req: t3_protocol::memory::SearchRequest = serde_json::from_value(
            serde_json::json!({"query": "阻断标题", "includeCandidates": true, "trackHits": false}),
        )?;
        let after = ro.search_readonly_with_identity(&identity, &req)?;
        assert!(
            !after.items.iter().any(|i| i.title == "阻断标题"),
            "blocked rule was written to Vault A: {:?}",
            after.items
        );
        Ok(())
    }
}
