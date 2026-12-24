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
fn configured_vault() -> Option<PathBuf> {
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
    let mut tags = vec![
        "pinned".to_owned(),
        "core".to_owned(),
        "companion-boss".to_owned(),
    ];
    if matches!(level, "red" | "amber") {
        tags.push(format!("level:{level}"));
    }
    let evidence_ref = (!boundary_id.trim().is_empty())
        .then(|| format!("companion-boundary:{}", boundary_id.trim()));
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
            evidence_ref,
            ..t3_protocol::memory::RecordSpec::default()
        },
    };
    let resp = vault.save_with_identity(&identity, &req)?;
    Ok(resp.item.map(|i| i.id))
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
