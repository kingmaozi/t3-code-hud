use super::*;

fn range(db: &Connection, key: &str, start: i64, end: i64) -> Result<Vec<Message>> {
    let mut stmt=db.prepare(&format!("SELECT {COLUMNS} FROM companion_messages m WHERE scope_key=? AND seq BETWEEN ? AND ? AND deleted=0 ORDER BY seq"))?;
    Ok(stmt
        .query_map(params![key, start, end], decode)?
        .collect::<rusqlite::Result<_>>()?)
}
fn hash(rows: &[Message]) -> Result<String> {
    // Length-safe ordered framing also detects replaced IDs, versions and boundaries.
    Ok(sha256_hex(&serde_json::to_vec(rows)?))
}
fn pending(db: &Connection, scope: &ScopeKey, level: u32) -> Result<Vec<SummaryNode>> {
    let key = scope.canonical()?;
    let mut ranges = vec![];
    if level == 0 {
        let mut stmt=db.prepare("SELECT seq,actor,streaming_state FROM companion_messages WHERE scope_key=? AND deleted=0 ORDER BY seq")?;
        let mut start = None;
        let mut end = 0;
        let mut count = 0;
        for row in stmt.query_map([&key], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })? {
            let (seq, actor, streaming) = row?;
            if streaming {
                break;
            }
            if actor == "Human" {
                if count == 16 {
                    ranges.push((start.unwrap_or(seq), end, 16));
                    count = 0;
                    start = None;
                }
                count += 1;
            }
            start.get_or_insert(seq);
            end = seq;
        }
        if count == 16
            && let Some(first) = start
        {
            ranges.push((first, end, 16));
        }
    } else {
        let mut stmt=db.prepare("SELECT msg_seq_start,msg_seq_end,turn_count FROM summary_nodes WHERE scope_key=? AND level=? AND status='active' ORDER BY msg_seq_start")?;
        let children = stmt
            .query_map(params![key, level - 1], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, u32>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for chunk in children.as_chunks::<6>().0 {
            ranges.push((chunk[0].0, chunk[5].1, chunk.iter().map(|x| x.2).sum()));
        }
    }
    let mut out = vec![];
    for (start, end, count) in ranges {
        if db.query_row("SELECT EXISTS(SELECT 1 FROM summary_nodes WHERE scope_key=? AND level=? AND msg_seq_start=? AND msg_seq_end=? AND status='active')",params![key,level,start,end],|r|r.get::<_,bool>(0))?{continue}
        let rows = range(db, &key, start, end)?;
        if rows.iter().filter(|m| m.actor == Actor::Human).count() != count as usize {
            continue;
        }
        let digest = hash(&rows)?;
        out.push(SummaryNode {
            node_id: format!("l{level}-{start}-{end}-{digest}"),
            scope_key: scope.clone(),
            level,
            parent_id: None,
            msg_seq_start: start,
            msg_seq_end: end,
            turn_count: count,
            summary_text: String::new(),
            verbatim_sha256: digest,
            status: NodeStatus::Active,
        });
    }
    Ok(out)
}
impl Store {
    pub fn pending_summaries(&self, scope: &ScopeKey, level: u32) -> Result<Vec<SummaryNode>> {
        pending(&self.db, scope, level)
    }
    /// Top-level nodes available for the next model prompt. Children of a
    /// revoked parent remain usable if their own source ranges are still valid.
    pub fn summary_roots(&self, scope: &ScopeKey) -> Result<Vec<SummaryNode>> {
        let key = scope.canonical()?;
        let mut stmt=self.db.prepare(
            "SELECT n.node_id,n.level,n.msg_seq_start,n.msg_seq_end,n.turn_count,n.summary_text,n.verbatim_sha256
             FROM summary_nodes n WHERE n.scope_key=? AND n.status='active'
             AND NOT EXISTS (SELECT 1 FROM summary_nodes p WHERE p.scope_key=n.scope_key
               AND p.node_id=n.parent_id AND p.status='active') ORDER BY n.msg_seq_start")?;
        Ok(stmt
            .query_map([key], |r| {
                Ok(SummaryNode {
                    node_id: r.get(0)?,
                    scope_key: scope.clone(),
                    level: r.get(1)?,
                    parent_id: None,
                    msg_seq_start: r.get(2)?,
                    msg_seq_end: r.get(3)?,
                    turn_count: r.get(4)?,
                    summary_text: r.get(5)?,
                    verbatim_sha256: r.get(6)?,
                    status: NodeStatus::Active,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Fill only summary_text on a returned pending node. Child links are host-owned.
    pub fn insert_summary_node(&mut self, node: &SummaryNode) -> Result<()> {
        let key = node.scope_key.canonical()?;
        let text = self.session(&node.scope_key)?.clean(&node.summary_text)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if forgotten(&tx, &key, &text)? || forgotten_raw(&tx, &key, &node.summary_text)? {
            return Err(Error::Invalid);
        }
        let mut expected = node.clone();
        expected.summary_text.clear();
        if !pending(&tx, &node.scope_key, node.level)?.contains(&expected) {
            return Err(Error::Integrity);
        }
        tx.execute("INSERT INTO summary_nodes VALUES(?,?,?,NULL,?,?,?,?,?,'active') ON CONFLICT(scope_key,node_id) DO UPDATE SET status='active',summary_text=excluded.summary_text,parent_id=NULL",
            params![key,node.node_id,node.level,node.msg_seq_start,node.msg_seq_end,node.turn_count,text,node.verbatim_sha256])?;
        if node.level > 0 {
            let n=tx.execute("UPDATE summary_nodes SET parent_id=? WHERE scope_key=? AND level=? AND status='active' AND msg_seq_start>=? AND msg_seq_end<=?",params![node.node_id,key,node.level-1,node.msg_seq_start,node.msg_seq_end])?;
            if n != 6 {
                return Err(Error::Integrity);
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn expand_summary_node(&self, scope: &ScopeKey, id: &str) -> Result<Vec<Message>> {
        let key = scope.canonical()?;
        let tx = self.db.unchecked_transaction()?;
        let (start,end,digest):(i64,i64,String)=tx.query_row("SELECT msg_seq_start,msg_seq_end,verbatim_sha256 FROM summary_nodes WHERE scope_key=? AND node_id=? AND status='active'",params![key,id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.ok_or(Error::Integrity)?;
        let rows = range(&tx, &key, start, end)?;
        if hash(&rows)? != digest {
            return Err(Error::Integrity);
        }
        tx.commit()?;
        Ok(rows)
    }
    pub fn expand_node(&self, scope: &ScopeKey, id: &str) -> Result<Vec<Message>> {
        self.expand_summary_node(scope, id)
    }
}

impl Store {
    pub(crate) fn summarize(&self, node: &SummaryNode) -> Result<String> {
        let mut slots = [String::new(), String::new(), String::new(), String::new()];
        for row in range(
            &self.db,
            &node.scope_key.canonical()?,
            node.msg_seq_start,
            node.msg_seq_end,
        )? {
            let t = &row.redacted_text;
            let i = match row.actor {
                Actor::MainAssistant => 3,
                Actor::Human
                    if [
                        "但是", "不要", "禁止", "纠正", "不能", "改为", "不得", "不许",
                    ]
                    .iter()
                    .any(|s| t.contains(s)) =>
                {
                    1
                }
                Actor::Human if t.contains(['？', '?']) => 2,
                Actor::Human if slots[0].is_empty() => 0,
                _ => continue,
            };
            // Budget escaped JSON, not just UTF-8 bytes. Never cut an
            // already serialized object or lose a correction at the end.
            let mut limit = 210;
            let mut value = context::clip(t, limit, 30);
            while serde_json::to_vec(&value)?.len() > 236 {
                limit = limit * 3 / 4;
                value = context::clip(t, limit, 30);
            }
            slots[i] = value;
        }
        Ok(serde_json::json!({"goal":slots[0],"correction":slots[1],"openQuestion":slots[2],"result":slots[3]}).to_string())
    }
}
