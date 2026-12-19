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
    let req = serde_json::from_value(serde_json::json!({"limit":100,"trackRead":false}))?;
    let mut guard = SessionVault::new(Config::default())?;
    let mut out = vec![];
    for m in vault.search_readonly_with_identity(&identity, &req)?.items {
        let module = serde_json::to_value(m.module)?;
        if !(matches!(module.as_str(), Some("constraints" | "architecture"))
            || matches!(
                m.kind.as_str(),
                "constraint" | "redline" | "boundary" | "architecture" | "decision"
            ))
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
            || m.spec
                .evidence_state
                .is_some_and(|s| serde_json::to_value(s).is_ok_and(|v| v != "verified"))
        {
            continue;
        }
        let raw = format!("{} · {}", m.title, m.content);
        if !matches!(guard.redact(&format!("{} {} {}",m.id,m.kind,raw)),RedactionOutcome::Masked{kinds,..} if kinds.is_empty())
        {
            continue;
        }
        out.push(HubBoundaryRef {
            id: m.id,
            category: m.kind,
            summary: raw.chars().take(180).collect(),
        });
        if out.len() == 12 {
            break;
        }
    }
    Ok(out)
}
