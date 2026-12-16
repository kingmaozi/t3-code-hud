use crate::*;
use serde::Serialize;
use serde_json::json;
use std::path::Path;
use t3_memory::{MemoryVault, MicroIndexRequest};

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

/// Construct with host-verified paths only. Disabled reads return before path validation.
pub struct ProjectMemory<'a> {
    pub memory_enabled: bool,
    pub vault_dir: &'a Path,
    pub project_root: &'a Path,
}
impl ProjectMemory<'_> {
    pub fn micro_index(&self) -> Result<String> {
        if !self.memory_enabled {
            return Ok(String::new());
        }
        let identity = t3_core::ProjectBinding::bind(self.project_root)?.resolve_identity()?;
        let vault = MemoryVault::open_readonly_offline(self.vault_dir)?;
        Ok(vault
            .build_micro_index_with_identity(&identity, &MicroIndexRequest::default())?
            .text)
    }
    pub fn search(&self, query: &str, limit: u32) -> Result<Vec<(String, String, String)>> {
        if !self.memory_enabled || query.trim().is_empty() || limit == 0 {
            return Ok(vec![]);
        }
        let identity = t3_core::ProjectBinding::bind(self.project_root)?.resolve_identity()?;
        let vault = MemoryVault::open_readonly_offline(self.vault_dir)?;
        let request = serde_json::from_value(json!({"query":query,"limit":limit.min(50)}))?;
        Ok(vault
            .search_readonly_with_identity(&identity, &request)?
            .items
            .into_iter()
            .map(|m| (m.id, m.title, m.content))
            .collect())
    }
}
