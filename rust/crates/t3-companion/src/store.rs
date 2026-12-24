mod chat;
pub mod fleet;
pub(crate) mod v3;
pub use chat::ChatTurn;
pub(crate) use chat::Commit;
pub use fleet::*;
mod ledger;
mod summaries;
use crate::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{collections::HashMap, path::Path};
use t3_core::sha256_hex;

pub struct Store {
    pub(crate) db: Connection,
    pub(crate) config: Config,
    pub(crate) sessions: HashMap<String, SessionVault>,
}
fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
pub(crate) fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:%/@+".contains(&b))
}
pub(crate) const MAPPED_ID_PREFIX: &str = "cid_";
pub(crate) fn normalize_message_id(
    key: &str,
    vault: &SessionVault,
    raw_id: &str,
) -> Result<String> {
    if raw_id.trim().is_empty() {
        return Err(Error::Invalid);
    }
    if !raw_id.starts_with(MAPPED_ID_PREFIX) && valid_id(raw_id) && !vault.sensitive_id(raw_id) {
        return Ok(raw_id.to_owned());
    }
    Ok(format!(
        "{MAPPED_ID_PREFIX}{}",
        &scope_digest(key, raw_id)[..32]
    ))
}
fn callback_actor(role: &str) -> Actor {
    if role == "assistant" {
        Actor::MainAssistant
    } else {
        Actor::SubagentCallback
    }
}
const COLUMNS: &str = "m.seq,m.message_id,m.version,m.content_hash,m.role,m.actor,m.streaming_state,m.created_at_ms,m.redacted_text,m.attachments_meta_json";
fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    let role: String = row.get(4)?;
    Ok(Message {
        seq: row.get(0)?,
        message_id: row.get(1)?,
        version: row.get(2)?,
        content_hash: row.get(3)?,
        actor: match row.get::<_, String>(5)?.as_str() {
            "Human" => Actor::Human,
            "MainAssistant" => Actor::MainAssistant,
            "SubagentCallback" => Actor::SubagentCallback,
            "AgentCallback" => callback_actor(&role),
            "CompanionAuto" => Actor::CompanionAuto,
            _ => Actor::System,
        },
        role,
        streaming: row.get(6)?,
        created_at_ms: row.get(7)?,
        redacted_text: row.get(8)?,
        attachments_meta_json: row.get(9)?,
    })
}
fn message(db: &Connection, key: &str, id: &str) -> Result<Option<Message>> {
    Ok(db.query_row(&format!("SELECT {COLUMNS} FROM companion_messages m WHERE scope_key=? AND message_id=? AND deleted=0"),[key,id],decode).optional()?)
}
fn terms(text: &str) -> Vec<String> {
    let mut result: Vec<_> = t3_memory::lexical_tokens(text).into_iter().collect();
    result.sort();
    result
}
fn forgotten(db: &Connection, key: &str, text: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM forgotten_rules WHERE scope_key=? AND instr(?,term)>0)",
        [key, text],
        |r| r.get(0),
    )?)
}
// A session HMAC cannot serve as a persistent blacklist key. For masked rules
// compare scope-bound fingerprints in memory, never bind original strings to SQLite.
fn scope_digest(key: &str, raw: &str) -> String {
    sha256_hex(format!("{key}\0{raw}").as_bytes())
}
fn forgotten_raw(db: &Connection, key: &str, raw: &str) -> Result<bool> {
    let mut stmt =
        db.prepare("SELECT raw_len,digest FROM forgotten_rules WHERE scope_key=? AND raw_len>0")?;
    for row in stmt.query_map([key], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (len, digest) = row?;
        let len = usize::try_from(len).map_err(|_| Error::Invalid)?;
        for (start, _) in raw.char_indices() {
            let Some(end) = start.checked_add(len).filter(|e| *e <= raw.len()) else {
                break;
            };
            if let Some(word) = raw.get(start..end)
                && scope_digest(key, word) == digest
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn invalidate(db: &Connection, key: &str, id: &str, seq: i64) -> Result<()> {
    db.execute("DELETE FROM companion_messages_fts WHERE rowid=?", [seq])?;
    // Removing a human turn shifts all subsequent 16-turn boundaries.
    db.execute("UPDATE summary_nodes SET status='invalidated',summary_text='' WHERE scope_key=? AND msg_seq_end>=?",params![key,seq])?;
    ledger::invalidate_source(db, key, id)?;
    Ok(())
}
pub(crate) fn remove(db: &Connection, key: &str, id: &str) -> Result<()> {
    if let Some(m) = message(db, key, id)? {
        invalidate(db, key, id, m.seq)?;
        db.execute("UPDATE companion_messages SET deleted=1,redacted_text='',content_hash='',attachments_meta_json='[]',streaming_state=0 WHERE seq=?",[m.seq])?;
    }
    Ok(())
}
impl Store {
    pub fn open_default(slug: &str, config: Config) -> Result<Self> {
        if !valid_slug(slug) {
            return Err(Error::Invalid);
        }
        let home = std::env::var_os("HOME").ok_or(Error::Unavailable)?;
        let dir = Path::new(&home).join(".t3/hub/companion").join(slug);
        let guard = t3_core::SafePathGuard::open_or_create_dir_no_follow(&dir)?;
        Self::open(&guard.anchor().join("companion.sqlite"), config)
    }
    pub fn open(path: &Path, config: Config) -> Result<Self> {
        if path.is_symlink() {
            return Err(Error::Invalid);
        }
        let absolute = std::path::absolute(path)?;
        let parent = t3_core::SafePathGuard::open_existing_dir_no_follow(
            absolute.parent().ok_or(Error::Invalid)?,
        )?;
        let path = parent
            .anchor()
            .join(absolute.file_name().ok_or(Error::Invalid)?);
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let existing = path.try_exists()?;
        Self::init(
            Connection::open_with_flags(&path, flags)?,
            config,
            Some(&path),
            existing,
        )
    }
    pub fn in_memory(config: Config) -> Result<Self> {
        Self::init(Connection::open_in_memory()?, config, None, false)
    }
    fn init(
        mut db: Connection,
        config: Config,
        path: Option<&Path>,
        existing: bool,
    ) -> Result<Self> {
        SessionVault::new(config.clone())?;
        v3::migrate(&mut db, path, existing, &config)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(include_str!("migrations/004_wiki.sql"))?;
        tx.execute_batch(include_str!("migrations/005_boundaries.sql"))?;
        tx.execute_batch(include_str!("migrations/006_fleet_work_items.sql"))?;
        tx.execute_batch(include_str!("migrations/007_fleet_dispatches.sql"))?;
        // 008 uses ALTER TABLE ADD COLUMN, which is not idempotent on its own;
        // guard on the first stall column so fresh databases, 007-era
        // databases, and repeat opens all converge exactly once. The whole
        // batch runs inside this IMMEDIATE transaction, so a partial apply
        // rolls back instead of leaving a half-migrated table.
        let has_stall_columns: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('companion_fleet_threads') \
             WHERE name = 'repeat_tool_count')",
            [],
            |r| r.get(0),
        )?;
        if !has_stall_columns {
            tx.execute_batch(include_str!("migrations/008_stall_and_autoloop_budget.sql"))?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS active_blocked_messages(\
             scope_key TEXT NOT NULL,message_id TEXT NOT NULL,\
             PRIMARY KEY(scope_key,message_id)\
            ) STRICT;",
        )?;
        tx.commit()?;
        db.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_companion_messages_scope_created \
             ON companion_messages(scope_key, deleted, streaming_state, created_at_ms);",
        )?;
        Ok(Self {
            db,
            config,
            sessions: HashMap::new(),
        })
    }
    pub(crate) fn reconfigure(&mut self, config: Config) {
        self.sessions.clear();
        self.config = config;
    }
    pub fn session(&mut self, scope: &ScopeKey) -> Result<&mut SessionVault> {
        Ok(match self.sessions.entry(scope.canonical()?) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(SessionVault::new(self.config.clone())?)
            }
        })
    }
    pub fn message(&self, scope: &ScopeKey, id: &str) -> Result<Option<Message>> {
        message(&self.db, &scope.canonical()?, id)
    }
    /// False for an identical or superseded projection. Raw text never reaches SQLite.
    pub fn upsert_redacted_message(&mut self, scope: &ScopeKey, input: &Incoming) -> Result<bool> {
        let key = scope.canonical()?;
        self.session(scope)?;
        let vault = self.sessions.get_mut(&key).ok_or(Error::Invalid)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = normalize_message_id(&key, vault, &input.message_id)?;
        let result = Self::apply_message(&tx, vault, &key, &id, input, false);
        if result.is_ok() || matches!(result, Err(Error::Blocked)) {
            tx.commit()?;
        }
        result
    }
    pub(crate) fn apply_message(
        tx: &Connection,
        vault: &mut SessionVault,
        key: &str,
        id: &str,
        input: &Incoming,
        clipped: bool,
    ) -> Result<bool> {
        // Both entry points supply the internal ID. A raw cid_ must be mapped exactly once.
        if input.version < 0
            || (!input.deleted
                && (input.created_at_ms <= 0
                    || !matches!(
                        input.role.as_str(),
                        "user" | "assistant" | "system" | "tool"
                    )
                    || (input.actor == Actor::Human && input.role != "user")))
        {
            return Err(Error::Invalid);
        }

        let actor = if input.actor == Actor::AgentCallback {
            callback_actor(&input.role)
        } else {
            input.actor
        };
        let clean = (|| -> Result<(String, String)> {
            if input.deleted {
                return Ok((String::new(), "[]".into()));
            }
            let text = vault.clean(&input.text)?;
            let mut meta = Vec::new();
            for (name, mime) in &input.attachments {
                let file = name.rsplit(['/', '\\']).next().unwrap_or("");
                let mime = match mime.as_str() {
                    "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "application/pdf" => {
                        mime.as_str()
                    }
                    _ => "application/octet-stream",
                };
                meta.push((vault.clean(file)?, mime));
            }
            Ok((text, serde_json::to_string(&meta)?))
        })();

        let prior: Option<(i64, bool, bool, bool)> = tx
            .query_row(
                "SELECT version, deleted, actor='AgentCallback', actor='CompanionAuto' FROM companion_messages
                 WHERE scope_key=? AND message_id=?",
                params![key, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((v, d, _, _)) = prior {
            if v > input.version {
                return Ok(false);
            }
            if d && v == input.version {
                let active_blocked = !input.deleted
                    && tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM active_blocked_messages WHERE scope_key=? AND message_id=?)",
                        params![key, id],
                        |r| r.get::<_, bool>(0),
                    )?;
                if !active_blocked {
                    return Ok(false);
                }
            }
        }
        let actor = if prior.is_some_and(|(_, _, _, is_auto)| is_auto) {
            Actor::CompanionAuto
        } else {
            actor
        };
        if clipped
            && !input.deleted
            && !prior.is_some_and(|(v, d, _, _)| !d && v == input.version)
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM blocked_messages WHERE scope_key=? AND message_id=? AND version=?)",
                params![key, id, input.version],
                |r| r.get::<_, bool>(0),
            )?
        {
            remove(tx, key, id)?;
            tx.execute(
                "INSERT OR IGNORE INTO active_blocked_messages(scope_key,message_id) VALUES(?,?)",
                params![key, id],
            )?;
            return Err(Error::Blocked);
        }
        let (text, meta) = match clean {
            Ok(v) => v,
            Err(Error::Blocked) => {
                remove(tx, key, id)?;
                tx.execute(
                    "INSERT OR IGNORE INTO blocked_messages VALUES(?,?,?)",
                    params![key, id, input.version],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO active_blocked_messages(scope_key,message_id) VALUES(?,?)",
                    params![key, id],
                )?;

                return Err(Error::Blocked);
            }
            Err(e) => return Err(e),
        };
        tx.execute(
            "DELETE FROM active_blocked_messages WHERE scope_key=? AND message_id=?",
            params![key, id],
        )?;
        if !clipped {
            tx.execute(
                "DELETE FROM blocked_messages WHERE scope_key=? AND message_id=? AND version=?",
                params![key, id, input.version],
            )?;
        }
        let mut deleted = input.deleted
            || forgotten(tx, key, &text)?
            || forgotten(tx, key, &meta)?
            || forgotten_raw(tx, key, &input.text)?;
        for (name, _) in &input.attachments {
            deleted |= forgotten_raw(tx, key, name)?;
        }
        let hash = sha256_hex(text.as_bytes());
        if let Some(prev) = message(tx, key, id)? {
            if clipped
                && !deleted
                && prev.version == input.version
                && !prev.streaming
                && !input.streaming
                && !matches!(prior, Some((_, _, true, _)))
                && prev.actor == actor
                && prev.role == input.role
                && prev.attachments_meta_json == meta
                && prev.created_at_ms == input.created_at_ms
            {
                return Ok(false);
            }
            if !deleted
                && prev.version == input.version
                && prev.content_hash == hash
                && prev.actor == actor
                // Decoding upgrades the in-memory actor, but SQL filters need the new stored value.
                && !matches!(prior, Some((_, _, true, _)))
                && prev.streaming == input.streaming
                && prev.attachments_meta_json == meta
                && prev.role == input.role
                && prev.created_at_ms == input.created_at_ms
            {
                return Ok(false);
            }
            invalidate(tx, key, id, prev.seq)?;
        }
        tx.execute("INSERT INTO companion_messages(scope_key,message_id,version,content_hash,role,actor,streaming_state,created_at_ms,redacted_text,attachments_meta_json,deleted)
          VALUES(?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(scope_key,message_id) DO UPDATE SET version=excluded.version,content_hash=excluded.content_hash,role=excluded.role,actor=CASE WHEN companion_messages.actor='CompanionAuto' THEN 'CompanionAuto' ELSE excluded.actor END,streaming_state=excluded.streaming_state,created_at_ms=excluded.created_at_ms,redacted_text=excluded.redacted_text,attachments_meta_json=excluded.attachments_meta_json,deleted=excluded.deleted",
          params![key,id,input.version,if deleted{""}else{&hash},if deleted{"system"}else{&input.role},format!("{actor:?}"),input.streaming&&!deleted,input.created_at_ms,if deleted{""}else{&text},if deleted{"[]"}else{&meta},deleted])?;
        if !deleted {
            // A late assistant reply extends the final completed turn.
            if prior.is_none() && input.actor != Actor::Human {
                tx.execute("UPDATE summary_nodes SET status='invalidated',summary_text='' WHERE scope_key=?1 AND msg_seq_end=(SELECT max(seq) FROM companion_messages WHERE scope_key=?1 AND deleted=0 AND message_id!=?2)",params![key,id])?;
            }
            let seq: i64 = tx.query_row(
                "SELECT seq FROM companion_messages WHERE scope_key=? AND message_id=?",
                params![key, id],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO companion_messages_fts(rowid,terms) VALUES(?,?)",
                params![seq, terms(&text).join(" ")],
            )?;
        }

        Ok(true)
    }
    pub fn revoke_by_source_message(&mut self, scope: &ScopeKey, id: &str) -> Result<()> {
        let key = scope.canonical()?;
        let id = normalize_message_id(&key, self.session(scope)?, id)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        remove(&tx, &key, &id)?;
        tx.commit()?;
        Ok(())
    }
    pub fn add_forgotten_rule(&mut self, scope: &ScopeKey, term: &str) -> Result<()> {
        let key = scope.canonical()?;
        if term.trim().is_empty() {
            return Err(Error::Invalid);
        }
        let digest = scope_digest(&key, term);
        let masked = self.session(scope)?.clean(term)?;
        let raw_len = if masked == term { 0 } else { term.len() as i64 };
        let term = masked;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO forgotten_rules VALUES(?,?,?,?)",
            params![key, term, raw_len, digest],
        )?;
        let ids=tx.prepare("SELECT message_id FROM companion_messages WHERE scope_key=? AND (instr(redacted_text,?) OR instr(attachments_meta_json,?))")?.query_map(params![key,term,term],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            remove(&tx, &key, &id)?;
        }
        tx.execute("UPDATE summary_nodes SET summary_text='',status='invalidated' WHERE scope_key=? AND instr(summary_text,?)",params![key,term])?;
        tx.execute("DELETE FROM user_habits WHERE scope_key=? AND instr(observation||trigger_text||expectation,?)",params![key,term])?;
        tx.commit()?;
        Ok(())
    }
    pub fn search_messages_fts(
        &self,
        scope: &ScopeKey,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let key = scope.canonical()?;
        let expr = terms(query)
            .into_iter()
            .take(64)
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        if expr.is_empty() {
            return Ok(vec![]);
        }
        let mut stmt=self.db.prepare(&format!("SELECT {COLUMNS} FROM companion_messages_fts JOIN companion_messages m ON m.seq=companion_messages_fts.rowid WHERE companion_messages_fts MATCH ? AND m.scope_key=? AND m.deleted=0 ORDER BY rank,m.seq DESC LIMIT ?"))?;
        Ok(stmt
            .query_map(params![expr, key, limit.min(1000) as i64], decode)?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Offset is in UTF-8 bytes across the concatenated bodies of the selected window.
    pub fn read_message_around(
        &self,
        scope: &ScopeKey,
        id: &str,
        around: usize,
        mut offset: usize,
        mut max_bytes: usize,
    ) -> Result<Vec<Message>> {
        let key = scope.canonical()?;
        let seq = message(&self.db, &key, id)?.ok_or(Error::Invalid)?.seq;
        let mut stmt=self.db.prepare(&format!("SELECT {COLUMNS} FROM companion_messages m WHERE scope_key=?1 AND deleted=0 AND seq IN (
        SELECT seq FROM (SELECT seq FROM companion_messages WHERE scope_key=?1 AND deleted=0 AND seq<?2 ORDER BY seq DESC LIMIT ?3)
        UNION ALL SELECT seq FROM (SELECT seq FROM companion_messages WHERE scope_key=?1 AND deleted=0 AND seq>=?2 ORDER BY seq LIMIT ?3+1)) ORDER BY seq"))?;
        let mut out = vec![];
        for row in stmt.query_map(params![key, seq, around.min(1000) as i64], decode)? {
            let mut row = row?;
            let text = &row.redacted_text;
            if offset >= text.len() && offset != 0 {
                offset -= text.len();
                continue;
            }
            let start = text.ceil_char_boundary(offset);
            let end = text.floor_char_boundary(start.saturating_add(max_bytes).min(text.len()));
            let done = end < text.len();
            row.redacted_text = text[start..end].to_string();
            max_bytes -= end - start;
            offset = 0;
            out.push(row);
            if done || max_bytes == 0 {
                break;
            }
        }
        Ok(out)
    }
}
