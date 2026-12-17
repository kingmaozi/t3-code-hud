use super::*;
use serde_json::json;
use std::collections::HashSet;

fn current(db: &Connection, key: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(revision),0) FROM ledger_events WHERE scope_key=?",
        [key],
        |r| r.get(0),
    )?)
}
fn record(db: &Connection, key: &str, rev: i64, delta: serde_json::Value) -> Result<()> {
    db.execute(
        "INSERT INTO ledger_events VALUES(?,?,?)",
        params![key, rev, delta.to_string()],
    )?;
    Ok(())
}
fn active(db: &Connection, key: &str) -> Result<Vec<Claim>> {
    let mut stmt=db.prepare("SELECT claim_json FROM claims WHERE scope_key=? AND status!='revoked' ORDER BY revision,id")?;
    stmt.query_map([key], |r| r.get::<_, String>(0))?
        .map(|s| Ok(serde_json::from_str(&s?)?))
        .collect()
}
fn write_claim(db: &Connection, key: &str, c: &Claim) -> Result<()> {
    let status = serde_json::to_value(c.status)?;
    db.execute("INSERT INTO claims VALUES(?,?,?,?,?,?) ON CONFLICT(scope_key,id) DO UPDATE SET revision=excluded.revision,status=excluded.status,claim_json=excluded.claim_json",
        params![key,c.id,c.source_message_id,c.revision,status.as_str(),serde_json::to_string(c)?])?;
    Ok(())
}
fn revoke(
    db: &Connection,
    key: &str,
    rev: i64,
    all: &[Claim],
    mut ids: HashSet<String>,
) -> Result<Vec<String>> {
    loop {
        let before = ids.len();
        for c in all {
            if c.evidence_ids.iter().any(|id| ids.contains(id)) {
                ids.insert(c.id.clone());
            }
        }
        if before == ids.len() {
            break;
        }
    }
    for c in all.iter().filter(|c| ids.contains(&c.id)) {
        let mut revoked = c.clone();
        revoked.status = ClaimStatus::Revoked;
        revoked.revision = rev;
        write_claim(db, key, &revoked)?;
    }
    Ok(ids.into_iter().collect())
}
pub(super) fn invalidate_source(db: &Connection, key: &str, id: &str) -> Result<()> {
    let claims = active(db, key)?;
    let ids: HashSet<_> = claims
        .iter()
        .filter(|c| c.source_message_id == id)
        .map(|c| c.id.clone())
        .collect();
    if !ids.is_empty() {
        let rev = current(db, key)? + 1;
        record(
            db,
            key,
            rev,
            json!({"revoke":revoke(db,key,rev,&claims,ids)?}),
        )?;
    }
    Ok(())
}
fn validate(db: &Connection, key: &str, c: &Claim) -> Result<()> {
    let src = message(db, key, &c.source_message_id)?.ok_or(Error::Invalid)?;
    let (a, b) = c.source_span;
    if c.scope_key.canonical()? != key
        || !valid_id(&c.id)
        || src.streaming
        || src.actor != c.actor
        || src.version != c.source_version
        || src.content_hash != c.source_hash
        || c.text.trim().is_empty()
        || src.redacted_text.get(a..b) != Some(c.text.as_str())
        || (c.kind == Kind::Prohibition) != (c.polarity == Polarity::Forbid)
        || (c.polarity == Polarity::Allow
            && (src.actor != Actor::Human || memory::negated(&src.redacted_text)))
        || (c.kind == Kind::Prohibition && (c.expires_at_ms.is_some() || src.actor != Actor::Human))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
impl Store {
    pub fn revision(&self, scope: &ScopeKey) -> Result<i64> {
        current(&self.db, &scope.canonical()?)
    }
    pub fn claims(&self, scope: &ScopeKey) -> Result<Vec<Claim>> {
        let now = t3_memory::time::now_epoch_ms();
        Ok(active(&self.db, &scope.canonical()?)?
            .into_iter()
            .filter(|c| c.expires_at_ms.is_none_or(|t| t > now))
            .collect())
    }
    /// Revoke one claim and its dependents without forgetting the source message.
    pub fn revoke_claim(&mut self, scope: &ScopeKey, id: &str) -> Result<i64> {
        if !valid_id(id) {
            return Err(Error::Invalid);
        }
        let key = scope.canonical()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let all = active(&tx, &key)?;
        if !all.iter().any(|c| c.id == id) {
            return Err(Error::Invalid);
        }
        let rev = current(&tx, &key)? + 1;
        let removed = revoke(&tx, &key, rev, &all, HashSet::from([id.to_owned()]))?;
        record(&tx, &key, rev, json!({"revoke": removed}))?;
        tx.commit()?;
        Ok(rev)
    }
    /// Proposals never grant authority. Only the host's explicit user action may confirm.
    pub fn append_ledger_delta_cas(
        &mut self,
        scope: &ScopeKey,
        base_revision: i64,
        ops: &[Claim],
    ) -> Result<i64> {
        let key = scope.canonical()?;
        let session = self.session(scope)?;
        if ops.iter().any(|op| session.sensitive_id(&op.id)) {
            return Err(Error::Invalid);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if current(&tx, &key)? != base_revision {
            return Err(Error::CasConflict);
        }
        if ops.is_empty() {
            return Err(Error::Invalid);
        }
        let rev = base_revision + 1;
        let mut inserted = vec![];
        for op in ops {
            validate(&tx, &key, op)?;
            if !matches!(op.status, ClaimStatus::Anchored | ClaimStatus::Inferred)
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM claims WHERE scope_key=? AND id=?)",
                    params![key, op.id],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(Error::Invalid);
            }
            let all = active(&tx, &key)?;
            for id in &op.evidence_ids {
                if !all.iter().any(|c| c.id == *id) {
                    return Err(Error::Invalid);
                }
            }
            if let Some(id) = &op.supersedes_id
                && (op.actor != Actor::Human
                    || !all.iter().any(|c| c.id == *id)
                    || op.evidence_ids.contains(id))
            {
                return Err(Error::Invalid);
            }
            let mut c = op.clone();
            c.revision = rev;
            write_claim(&tx, &key, &c)?;
            inserted.push(c);
        }
        record(&tx, &key, rev, json!({"append":inserted}))?;
        tx.commit()?;
        Ok(rev)
    }
    /// Call only from a user-initiated confirmation, never from a model delta.
    pub fn confirm_claim_cas(
        &mut self,
        scope: &ScopeKey,
        base_revision: i64,
        id: &str,
    ) -> Result<i64> {
        let key = scope.canonical()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if current(&tx, &key)? != base_revision {
            return Err(Error::CasConflict);
        }
        let all = active(&tx, &key)?;
        let mut c = all
            .iter()
            .find(|c| c.id == id && c.actor == Actor::Human && c.status == ClaimStatus::Anchored)
            .ok_or(Error::Invalid)?
            .clone();
        validate(&tx, &key, &c)?;
        let rev = base_revision + 1;
        let mut removed = vec![];
        if let Some(old) = &c.supersedes_id {
            if !all.iter().any(|c| c.id == *old) {
                return Err(Error::Invalid);
            }
            removed = revoke(&tx, &key, rev, &all, HashSet::from([old.clone()]))?;
            if removed.contains(&c.id) {
                return Err(Error::Invalid);
            }
        }
        c.status = ClaimStatus::Confirmed;
        c.revision = rev;
        write_claim(&tx, &key, &c)?;
        record(&tx, &key, rev, json!({"confirm":id,"revoke":removed}))?;
        tx.commit()?;
        Ok(rev)
    }
}
