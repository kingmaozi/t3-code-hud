use super::*;
use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use t3_memory::time::now_epoch_ms;

const MAX_USER_TEXT_BYTES: usize = 16 * 1024;
const MAX_REPLY_TEXT_BYTES: usize = 16 * 1024;
const MAX_DRAFT_PROMPT_BYTES: usize = 32 * 1024;
const MAX_HISTORY_RESPONSE_BYTES: usize = 512 * 1024;
const MAX_PLACEHOLDER_BYTES: usize = 64;

fn is_vault_placeholder_body(inner: &str) -> bool {
    let Some((kind, hex)) = inner.rsplit_once('_') else {
        return false;
    };
    !kind.is_empty()
        && kind
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && hex.len() == 16
        && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn clip(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let mut end = text.floor_char_boundary(limit);
    // A vault token cannot contain another opener. Include one byte past the cut
    // to catch a split "{{", but keep ordinary braces in code and templates.
    let from = text.ceil_char_boundary(end.saturating_sub(MAX_PLACEHOLDER_BYTES));
    let to = text.ceil_char_boundary(end + 1);
    if let Some(offset) = text[from..to].rfind("{{") {
        let start = from + offset;
        let stop = text.floor_char_boundary((start + MAX_PLACEHOLDER_BYTES).min(text.len()));
        if let Some((inner, _)) = text[start + 2..stop].split_once("}}")
            && start + inner.len() + 4 > end
            && is_vault_placeholder_body(inner)
        {
            end = start;
        }
    }
    text.truncate(end);
}

fn clean_bounded(vault: &mut SessionVault, raw: &str, limit: usize) -> Result<String> {
    let mut text = vault.clean(raw)?;
    clip(&mut text, limit);
    Ok(text)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatTurn {
    pub id: i64,
    pub thread_id: String,
    pub role: String,
    pub text: String,
    pub draft_prompt: Option<String>,
    pub verdict: Option<String>,
    pub decision_kind: Option<String>,
    pub refs: Vec<String>,
    pub created_at_ms: i64,
}

// A legacy row or restored business term can exceed an entire page. Shrink the
// larger field and remeasure escaped JSON, keeping a prefix of both when possible.
fn fit_newest(turn: &mut ChatTurn, mut size: usize, budget: usize) -> Result<bool> {
    while size > budget {
        let field = match &mut turn.draft_prompt {
            Some(draft) if draft.len() > turn.text.len() => draft,
            _ => &mut turn.text,
        };
        if field.is_empty() {
            return Ok(false); // Even the non-text metadata alone exceeds the budget.
        }
        let cut = (size - budget).min(field.len().div_ceil(2));
        clip(field, field.len() - cut);
        size = serde_json::to_vec(&turn)?.len();
    }
    Ok(true)
}

impl Store {
    /// One manual exchange. Roles are SQL literals, never supplied by a client or model.
    pub(crate) fn append_chat_turn(
        &mut self,
        scope: &ScopeKey,
        user_text: &str,
        analysis: &Value,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let key = scope.canonical()?;
        let vault = self.session(scope)?;
        let user = (!user_text.trim().is_empty())
            .then(|| clean_bounded(vault, user_text, MAX_USER_TEXT_BYTES))
            .transpose()?
            .filter(|s| !s.trim().is_empty());
        let raw_reply = analysis["text"].as_str().ok_or(Error::Invalid)?;
        let mut reply = clean_bounded(vault, raw_reply, MAX_REPLY_TEXT_BYTES)?;
        if reply.trim().is_empty() {
            reply = clean_bounded(vault, raw_reply.trim(), MAX_REPLY_TEXT_BYTES)?;
            if reply.trim().is_empty() {
                return Err(Error::Invalid);
            }
        }
        let draft = analysis["primary_action"]["draft_prompt"]
            .as_str()
            .map(|s| clean_bounded(vault, s, MAX_DRAFT_PROMPT_BYTES))
            .transpose()?
            .filter(|s| !s.trim().is_empty());
        let now = now_epoch_ms();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(user) = user {
            tx.execute(
                "INSERT INTO companion_chat_turns(scope_key,project_id,thread_id,role,redacted_text,created_at_ms)
                 VALUES(?,?,?,'user',?,?)",
                params![key, scope.project_id, scope.thread_id, user, now],
            )?;
        }
        tx.execute(
            "INSERT INTO companion_chat_turns(scope_key,project_id,thread_id,role,redacted_text,draft_prompt,verdict,decision_kind,refs_json,created_at_ms)
             VALUES(?,?,?,'assistant',?,?,?,?,?,?)",
            params![
                key, scope.project_id, scope.thread_id, reply, draft,
                analysis["verdict"].as_str(), analysis["decision_kind"].as_str(),
                serde_json::to_string(&analysis["refs"])?, now,
            ],
        )?;
        tx.execute(
            "DELETE FROM companion_chat_turns WHERE scope_key=?1 AND id <=
             (SELECT id FROM companion_chat_turns WHERE scope_key=?1 ORDER BY id DESC LIMIT 1 OFFSET 200)",
            [&key],
        )?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_chat_turns(
        &mut self,
        scope: &ScopeKey,
        limit: usize,
        all_threads: bool,
    ) -> Result<(Vec<ChatTurn>, usize)> {
        let key = scope.canonical()?;
        let (column, value) = if all_threads {
            if scope.environment_id != "local" {
                return Err(Error::Invalid);
            }
            ("project_id", &scope.project_id)
        } else {
            ("scope_key", &key)
        };
        let vault = if all_threads {
            None
        } else {
            self.session(scope)?;
            self.sessions.get(&key)
        };
        // Reserve the complete dispatch envelope, including the largest possible count.
        let mut remaining = MAX_HISTORY_RESPONSE_BYTES
            - br#"{"ok":true,"turns":[],"total":18446744073709551615}"#.len();
        // One snapshot for the page and its unpaginated count, even during sibling writes.
        let mut turns = Vec::new();
        let mut total = 0;
        {
            let mut stmt = self.db.prepare(&format!(
                "SELECT id,thread_id,role,redacted_text,draft_prompt,verdict,decision_kind,refs_json,created_at_ms,
                 (SELECT count(*) FROM companion_chat_turns WHERE {column}=?1)
                 FROM companion_chat_turns WHERE {column}=?1 ORDER BY id DESC LIMIT ?2"
            ))?;
            let mut rows = stmt.query(params![value, limit.clamp(1, 100) as i64])?;
            while let Some(row) = rows.next()? {
                total = usize::try_from(row.get::<_, i64>(9)?).map_err(|_| Error::Invalid)?;
                let mut turn = ChatTurn {
                    id: row.get(0)?,
                    thread_id: row.get(1)?,
                    role: row.get(2)?,
                    text: row.get(3)?,
                    draft_prompt: row.get(4)?,
                    verdict: row.get(5)?,
                    decision_kind: row.get(6)?,
                    refs: serde_json::from_str(
                        row.get_ref(7)?.as_str().map_err(|_| Error::Invalid)?,
                    )?,
                    created_at_ms: row.get(8)?,
                };
                if let Some(vault) = vault {
                    turn.text = vault.restore_for_ui(&turn.text);
                    turn.draft_prompt = turn
                        .draft_prompt
                        .as_deref()
                        .map(|s| vault.restore_for_ui(s));
                }
                let size = serde_json::to_vec(&turn)?.len() + usize::from(!turns.is_empty());
                if size > remaining {
                    if turns.is_empty() && fit_newest(&mut turn, size, remaining)? {
                        turns.push(turn);
                    }
                    break;
                }
                remaining -= size;
                turns.push(turn);
            }
        }
        turns.reverse();
        Ok((turns, total))
    }

    pub fn clear_chat_turns(&mut self, scope: &ScopeKey) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM companion_chat_turns WHERE scope_key=?",
            [scope.canonical()?],
        )?)
    }

    pub fn recent_chat_history(
        &self,
        scope: &ScopeKey,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        // Skip legacy blank rows before counting the requested number of turns.
        let mut stmt = self.db.prepare(
            "SELECT role,redacted_text FROM companion_chat_turns WHERE scope_key=? ORDER BY id DESC LIMIT 200"
        )?;
        let mut history = stmt
            .query_map([scope.canonical()?], |row| {
                let text: String = row.get(1)?;
                Ok((!text.trim().is_empty()).then_some((row.get(0)?, text)))
            })?
            .filter_map(|row| row.transpose())
            .take(limit)
            .collect::<rusqlite::Result<Vec<_>>>()?;
        history.reverse();
        Ok(history)
    }
}
