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
    pub source_sequence: i64,
    pub strategy_revision: i64,
    pub strict_cas: bool,
    pub project_clear_generation: i64,
    pub expected_grill: Option<&'a Value>,
}
impl Store {
    pub(crate) fn project_clear_generation(db: &Connection, scope: &ScopeKey) -> Result<i64> {
        if scope.environment_id != "local" {
            return Ok(0);
        }
        let marker_scope = json!(["project_clear", scope.project_id]).to_string();
        Ok(db
            .query_row(
                "SELECT hit_count FROM companion_observations \
                 WHERE scope_key=?1 AND kind='project_chat_clear' \
                   AND fingerprint='generation' AND status='internal'",
                [marker_scope],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default())
    }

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
        let mut current = Session::read(&tx, scope)?;
        if Self::project_clear_generation(&tx, scope)? != turn.project_clear_generation {
            return Err(Error::CasConflict);
        }
        if turn.strict_cas {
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
                tx.execute(
                    "INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,suggested_reply,refs_json,model_id,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?)",
                    params![
                        key,
                        turn.request_id,
                        kind,
                        user.unwrap_or_default(),
                        reply,
                        draft,
                        analysis["refs"].to_string(),
                        turn.model_id,
                        now
                    ],
                )?;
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
            return Ok(());
        }
        if current.generation != session.generation {
            return Err(Error::CasConflict);
        }
        if turn.manual {
            let kind = format!(
                "{}:{}",
                analysis["verdict"].as_str().unwrap_or_default(),
                analysis["decision_kind"].as_str().unwrap_or_default()
            );
            tx.execute(
                "INSERT INTO companion_exchanges(scope_key,request_id,kind,user_text,assistant_text,suggested_reply,refs_json,model_id,created_at_ms) VALUES(?,?,?,?,?,?,?,?,?)",
                params![
                    key,
                    turn.request_id,
                    kind,
                    user.unwrap_or_default(),
                    reply,
                    draft,
                    analysis["refs"].to_string(),
                    turn.model_id,
                    now
                ],
            )?;
            if let Some(delta) = analysis["working_delta"].as_object() {
                for (k, v) in delta {
                    if current.working.get(k).is_some() && v.is_string() {
                        current.working[k] = v.clone();
                    }
                }
            }
        }
        if let Some(expected) = turn.expected_grill
            && &current.grill == expected
        {
            current.grill = session.grill.clone();
        }
        if let Some(n) = turn.through {
            current.analyzed = current.analyzed.max(n);
        }
        let incoming_tab_write = std::mem::replace(
            &mut session.tab_suggestion_write,
            v3::TabSuggestionWrite::Keep,
        );
        current.tab_suggestion_write = match incoming_tab_write {
            v3::TabSuggestionWrite::Keep => v3::TabSuggestionWrite::Keep,
            write => {
                let target_seq = match &write {
                    v3::TabSuggestionWrite::Set { sequence, .. } => *sequence,
                    v3::TabSuggestionWrite::Clear | v3::TabSuggestionWrite::Keep => {
                        turn.source_sequence
                    }
                };
                let cursor_seq: i64 = tx
                    .query_row(
                        "SELECT sequence FROM sync_cursors WHERE scope_key=?1",
                        [&key],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_default();
                let existing_tab_seq = v3::read_tab_suggestion(&tx, scope)?
                    .map(|(seq, _)| seq)
                    .unwrap_or_default();
                if cursor_seq > target_seq || existing_tab_seq > target_seq {
                    v3::TabSuggestionWrite::Keep
                } else {
                    write
                }
            }
        };
        current.save(&tx, scope)?;
        tx.commit()?;
        *session = current;
        Ok(())
    }

    pub fn list_chat_turns(
        &mut self,
        scope: &ScopeKey,
        limit: usize,
        all_threads: bool,
    ) -> Result<(Vec<ChatTurn>, usize)> {
        let key = scope.canonical()?;
        let (where_clause, value) = if all_threads {
            if scope.environment_id != "local" {
                return Err(Error::Invalid);
            }
            (
                "json_valid(scope_key)=1 AND json_extract(scope_key,'$[0]')='local' AND json_extract(scope_key,'$[1]')=?1",
                &scope.project_id,
            )
        } else {
            ("scope_key=?1", &key)
        };
        self.session(scope)?;
        // Reserve the complete dispatch envelope, including the largest possible count.
        let mut remaining = MAX_HISTORY_RESPONSE_BYTES
            - br#"{"ok":true,"turns":[],"total":18446744073709551615}"#.len();
        // One snapshot for the page and its unpaginated count, even during sibling writes.
        let mut turns = Vec::new();
        let mut total = 0;
        {
            let mut stmt = self.db.prepare(&format!(
                "WITH selected AS (SELECT *,json_extract(scope_key,'$[3]') thread_id FROM companion_exchanges WHERE {where_clause}),
                turns AS (
                SELECT id*2-1 id,scope_key,thread_id,'user' role,user_text redacted_text,NULL draft_prompt,NULL verdict,NULL decision_kind,'[]' refs_json,created_at_ms FROM selected WHERE user_text<>''
                UNION ALL SELECT id*2,scope_key,thread_id,'assistant',assistant_text,suggested_reply,nullif(substr(kind,1,instr(kind,':')-1),''),nullif(substr(kind,instr(kind,':')+1),''),refs_json,created_at_ms FROM selected)
                SELECT *,count(*) OVER() FROM turns ORDER BY id DESC LIMIT ?2"
            ))?;
            let mut rows = stmt.query(params![value, limit.clamp(1, 100) as i64])?;
            let mut filtered_out = 0usize;
            while let Some(row) = rows.next()? {
                total = usize::try_from(row.get::<_, i64>(10)?).map_err(|_| Error::Invalid)?;
                let row_scope_key = row.get_ref(1)?.as_str().map_err(|_| Error::Invalid)?;
                let raw_text: String = row.get(4)?;
                let raw_draft: Option<String> = row.get(5)?;
                let mut turn = ChatTurn {
                    id: row.get(0)?,
                    thread_id: row.get(2)?,
                    role: row.get(3)?,
                    text: raw_text.clone(),
                    draft_prompt: raw_draft.clone(),
                    verdict: row.get(6)?,
                    decision_kind: row.get(7)?,
                    refs: serde_json::from_str(
                        row.get_ref(8)?.as_str().map_err(|_| Error::Invalid)?,
                    )?,
                    created_at_ms: row.get(9)?,
                };
                let is_sibling_unloaded = all_threads
                    && row_scope_key != key
                    && !self.sessions.contains_key(row_scope_key);
                let row_vault = self.sessions.get(row_scope_key);
                if let Some(vault) = row_vault {
                    turn.text = vault.restore_for_ui(&turn.text);
                    turn.draft_prompt = turn
                        .draft_prompt
                        .as_deref()
                        .map(|s| vault.restore_for_ui(s));
                }
                let text_forgotten = if is_sibling_unloaded {
                    v3::is_forgotten_in_project_exact_and_raw(&self.db, scope, &raw_text)?
                } else {
                    let vaults: Vec<&SessionVault> = row_vault.into_iter().collect();
                    v3::is_forgotten_in_project_with_vaults(&self.db, scope, &raw_text, &vaults)?
                        || v3::is_forgotten_in_project_with_vaults(
                            &self.db, scope, &turn.text, &vaults,
                        )?
                };
                if text_forgotten {
                    filtered_out += 1;
                    continue;
                }
                if let Some(ref draft_now) = turn.draft_prompt {
                    let draft_raw = raw_draft.as_deref().unwrap_or_default();
                    let draft_forgotten = if is_sibling_unloaded {
                        v3::is_forgotten_in_project_exact_and_raw(&self.db, scope, draft_raw)?
                    } else {
                        let vaults: Vec<&SessionVault> = row_vault.into_iter().collect();
                        v3::is_forgotten_in_project_with_vaults(
                            &self.db, scope, draft_raw, &vaults,
                        )? || v3::is_forgotten_in_project_with_vaults(
                            &self.db, scope, draft_now, &vaults,
                        )?
                    };
                    if draft_forgotten {
                        turn.draft_prompt = None;
                    }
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
            total = total.saturating_sub(filtered_out);
        }
        turns.reverse();
        Ok((turns, total))
    }

    pub fn clear_chat_turns(&mut self, scope: &ScopeKey, all_threads: bool) -> Result<usize> {
        if all_threads && scope.environment_id != "local" {
            return Err(Error::Invalid);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = scope.canonical()?;
        if !all_threads {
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
            return Ok(count as usize);
        }
        let count = tx.query_row(
            "SELECT coalesce(sum(1+(user_text<>'')),0) FROM companion_exchanges \
             WHERE json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' AND json_extract(scope_key,'$[1]')=?1",
            [&scope.project_id],
            |r| r.get::<_, u32>(0),
        )?;
        tx.execute(
            "DELETE FROM companion_chat_turns \
             WHERE json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' AND json_extract(scope_key,'$[1]')=?1",
            [&scope.project_id],
        )?;
        tx.execute(
            "DELETE FROM companion_exchanges \
             WHERE json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' AND json_extract(scope_key,'$[1]')=?1",
            [&scope.project_id],
        )?;
        let default_working =
            r#"{"constraints":"","decisions":"","goal":"","nextStep":"","openQuestion":""}"#;
        let default_grill = crate::grill::default_state_value().to_string();
        let default_l2 =
            r#"{"authGeneration":0,"maxRounds":5,"pendingAttempt":null,"sentRounds":0}"#;
        let now = now_epoch_ms();
        tx.execute(
            "INSERT OR IGNORE INTO companion_session(\
                scope_key,revision,generation,working_state_json,locked_constraints_json,\
                grill_state_json,model_override_json,l2_state_json,analyzed_through,updated_at_ms\
             ) SELECT scope_key,0,0,?3,'[]',?4,NULL,?5,0,?6 FROM sync_cursors \
               WHERE json_valid(scope_key)=1 \
                 AND json_extract(scope_key,'$[0]')='local' \
                 AND json_extract(scope_key,'$[1]')=?1 \
                 AND scope_key<>?2",
            params![
                &scope.project_id,
                &key,
                default_working,
                default_grill,
                default_l2,
                now
            ],
        )?;
        tx.execute(
            "UPDATE companion_session \
             SET revision=revision+1, generation=generation+1, updated_at_ms=?3 \
             WHERE json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' \
               AND json_extract(scope_key,'$[1]')=?1 \
               AND scope_key<>?2",
            params![&scope.project_id, &key, now],
        )?;
        let marker_scope = json!(["project_clear", scope.project_id]).to_string();
        tx.execute(
            "INSERT INTO companion_observations(\
                scope_key,kind,fingerprint,hit_count,first_sequence,last_sequence,\
                evidence_ids_json,shown_at_ms,suppressed_until_ms,status\
             ) VALUES(?1,'project_chat_clear','generation',1,0,0,'[]',0,0,'internal') \
             ON CONFLICT(scope_key,kind,fingerprint) DO UPDATE SET hit_count=hit_count+1",
            params![marker_scope],
        )?;
        let mut s = Session::read(&tx, scope)?;
        s.generation += 1;
        s.save(&tx, scope)?;
        tx.execute(
            "DELETE FROM companion_observations \
             WHERE kind=?2 AND fingerprint=?3 \
               AND json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' \
               AND json_extract(scope_key,'$[1]')=?1",
            params![
                &scope.project_id,
                v3::TAB_SUGGESTION_KIND,
                v3::TAB_SUGGESTION_FINGERPRINT
            ],
        )?;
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
