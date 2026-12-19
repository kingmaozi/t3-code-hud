use super::v3::Session;
use super::*;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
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

pub(crate) struct Commit<'a> {
    pub request_id: &'a str,
    pub model_id: &'a str,
    pub text: &'a str,
    pub result: &'a Value,
    pub manual: bool,
    pub through: Option<i64>,
    pub strategy_revision: i64,
}
impl Store {
    /// One manual exchange. Roles are SQL literals, never supplied by a client or model.
    pub(crate) fn commit_analysis(
        &mut self,
        scope: &ScopeKey,
        session: &mut Session,
        turn: Commit<'_>,
    ) -> Result<()> {
        let analysis = turn.result;
        let user_text = turn.text;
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
        let draft = analysis["suggested_reply"]
            .as_str()
            .or_else(|| analysis["primary_action"]["draft_prompt"].as_str())
            .map(|s| clean_bounded(vault, s, MAX_DRAFT_PROMPT_BYTES))
            .transpose()?
            .filter(|s| !s.trim().is_empty());
        let now = now_epoch_ms();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = Session::read(&tx, scope)?;
        if (current.revision, current.generation) != (session.revision, session.generation)
            || v3::card_revision(&tx, scope)? != turn.strategy_revision
        {
            return Err(Error::CasConflict);
        }
        if turn.manual {
            let kind = format!(
                "{}:{}",
                analysis["verdict"].as_str().unwrap_or_default(),
                analysis["decision_kind"].as_str().unwrap_or_default()
            );
            tx.execute("INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,suggested_reply,refs_json,model_id,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?)",params![key,turn.request_id,kind,user.unwrap_or_default(),reply,draft,analysis["refs"].to_string(),turn.model_id,now])?;
            if let Some(delta) = analysis["working_delta"].as_object() {
                for (k, v) in delta {
                    if session.working.get(k).is_some() && v.is_string() {
                        session.working[k] = v.clone();
                    }
                }
            }
        }
        if let Some(n) = turn.through {
            session.analyzed = n;
        }
        session.save(&tx, scope)?;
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
            ("json_extract(scope_key,'$[1]')", &scope.project_id)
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
                "WITH selected AS (SELECT *,json_extract(scope_key,'$[3]') thread_id FROM companion_exchanges WHERE {column}=?1),
                turns AS (
                SELECT id*2-1 id,thread_id,'user' role,user_text redacted_text,NULL draft_prompt,NULL verdict,NULL decision_kind,'[]' refs_json,created_at_ms FROM selected WHERE user_text<>''
                UNION ALL SELECT id*2,thread_id,'assistant',assistant_text,suggested_reply,nullif(substr(kind,1,instr(kind,':')-1),''),nullif(substr(kind,instr(kind,':')+1),''),refs_json,created_at_ms FROM selected)
                SELECT *,count(*) OVER() FROM turns ORDER BY id DESC LIMIT ?2"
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
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = scope.canonical()?;
        let count = tx.query_row(
            "SELECT coalesce(sum(1+(user_text<>'')),0) FROM companion_exchanges WHERE scope_key=?",
            [&key],
            |r| r.get::<_, u32>(0),
        )?;
        // A user clearing a migrated scope also clears its original V2 rows.
        tx.execute("DELETE FROM companion_chat_turns WHERE scope_key=?", [&key])?;
        tx.execute("DELETE FROM companion_exchanges WHERE scope_key=?", [key])?;
        let mut s = Session::read(&tx, scope)?;
        s.generation += 1;
        s.save(&tx, scope)?;
        v3::clear_tab_suggestion_tx(&tx, scope)?;
        tx.commit()?;
        Ok(count as usize)
    }
    pub(crate) fn replay(&self, scope: &ScopeKey, id: &str) -> Result<Option<Value>> {
        let mut stmt=self.db.prepare("SELECT assistant_text,suggested_reply,kind,refs_json FROM companion_exchanges WHERE scope_key=? AND request_id=?")?;
        let key = scope.canonical()?;
        let mut rows = stmt.query(params![key, id])?;
        let Some(r) = rows.next()? else {
            return Ok(None);
        };
        let kind: String = r.get(2)?;
        let (verdict, decision) = kind.split_once(':').ok_or(Error::Invalid)?;
        let mut text: String = r.get(0)?;
        let mut draft: Option<String> = r.get(1)?;
        if let Some(vault) = self.sessions.get(&key) {
            text = vault.restore_for_ui(&text);
            draft = draft.as_deref().map(|s| vault.restore_for_ui(s));
        }
        // Only the exchange is persisted. Never repeat side effects or invent usage.
        Ok(Some(json!({
            "schema_version":3, "type":"Final", "verdict":verdict, "decision_kind":decision,
            "text":text, "suggested_reply":draft, "execution_intent":null, "primary_action":null,
            "refs":serde_json::from_str::<Value>(&r.get::<_,String>(3)?)?,
            "working_delta":null, "strategy_candidate":null, "signal":null, "grill":null,
            "usage":null, "hop":null
        })))
    }
}
