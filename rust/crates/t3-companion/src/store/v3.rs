//! Private storage. Archive before the SQL transaction so an interrupted import
//! can resume from the digest-named file without re-exposing the old brief.
use super::*;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::OpenOptionsExt};
use t3_core::SafePathGuard;
use t3_memory::time::now_epoch_ms;

fn read_legacy(guard: &SafePathGuard, name: &str) -> Result<(String, Vec<u8>)> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut file = guard.open_regular_nofollow(name)?;
    let meta = file.metadata()?;
    if meta.nlink() != 1 {
        return Err(Error::Invalid);
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    // Hash the entire file even if a damaged legacy file exceeds its old
    // schema limit. Archive it intact, without allocating or parsing it.
    let mut bytes = Vec::new();
    let mut hash = Sha256::new();
    let mut chunk = [0u8; 16384];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hash.update(&chunk[..n]);
        if total <= brief::MAX_BYTES {
            bytes.extend_from_slice(&chunk[..n]);
        }
    }
    if total > brief::MAX_BYTES {
        bytes.clear();
    }
    let live = fs::symlink_metadata(guard.anchor().join(name))?;
    if live.ino() != meta.ino() || live.dev() != meta.dev() || live.len() != total {
        return Err(Error::Integrity);
    }
    let mut digest = String::with_capacity(64);
    for b in hash.finalize() {
        use std::fmt::Write;
        write!(&mut digest, "{b:02x}").map_err(|_| Error::Invalid)?;
    }
    Ok((digest, bytes))
}
fn archive(dir: &Path) -> Result<Option<(String, Vec<u8>)>> {
    let guard = SafePathGuard::open_existing_dir_no_follow(dir)?;
    let public = dir.join("PROJECT_BRIEF.json");
    if public.try_exists()? {
        let (digest, bytes) = read_legacy(&guard, "PROJECT_BRIEF.json")?;
        let target = dir.join(format!(".private-brief-{digest}.json"));
        fs::rename(public, target)?;
        fs::File::open(dir)?.sync_all()?;
        return Ok(Some((digest, bytes)));
    }
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(digest) = name
            .strip_prefix(".private-brief-")
            .and_then(|n| n.strip_suffix(".json"))
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let (actual, bytes) = read_legacy(&guard, name)?;
            if actual != digest {
                return Err(Error::Integrity);
            }
            return Ok(Some((actual, bytes)));
        }
    }
    Ok(None)
}
const MAX_CARD_BYTES: usize = 64 * 1024;

fn import(db: &Connection, key: &str, digest: &str, bytes: &[u8], config: &Config) -> Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Legacy {
        schema_version: u32,
        #[serde(default)]
        cto_mode: brief::CtoMode,
        #[serde(default)]
        confirmed_rules: Vec<brief::BriefRule>,
    }
    let Ok(old) = serde_json::from_slice::<Legacy>(bytes) else {
        return Ok(());
    };
    if old.schema_version != 1 {
        return Ok(());
    }
    let mut vault = SessionVault::new(config.clone())?;
    let mode = match old.cto_mode {
        brief::CtoMode::Milestone => "stable",
        brief::CtoMode::Explore => "active",
    };
    let mut card =
        json!({"revision":1,"mode":mode,"items":[],"preferences":{},"legacyDigest":digest});
    // Charge the exact encoded size, including escaping and array separators.
    let mut used = serde_json::to_vec(&card)?.len();
    let items = card["items"].as_array_mut().ok_or(Error::Invalid)?;
    for rule in old.confirmed_rules {
        let kind = if rule.kind == Kind::Prohibition || rule.polarity == Polarity::Forbid {
            "redline"
        } else {
            "goal"
        };
        let (id, text) = match vault
            .clean(&rule.id)
            .and_then(|id| vault.clean(&rule.text).map(|text| (id, text)))
        {
            Ok(pair) => pair,
            Err(Error::Blocked | Error::ConstraintOverflow) => continue,
            Err(e) => return Err(e),
        };
        let item = json!({"id":id,"kind":kind,"text":text,"source":"legacy_confirmed"});
        let size = serde_json::to_vec(&item)?.len() + usize::from(!items.is_empty());
        if used + size > MAX_CARD_BYTES {
            continue;
        }
        used += size;
        items.push(item);
    }
    save_card(db, key, &card)
}

// The directory lock serializes retries. Publish only a complete, synced copy.
fn backup_once(db: &Connection, path: &Path, version: i64) -> Result<()> {
    let backup = path.with_added_extension(format!("v{version}.bak"));
    match fs::symlink_metadata(&backup) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => return Ok(()),
        Ok(_) => return Err(Error::Integrity),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let temp = backup.with_added_extension(format!("{}.tmp", std::process::id()));
    let file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| -> Result<()> {
        db.execute("VACUUM INTO ?", [temp.to_str().ok_or(Error::Invalid)?])?;
        file.sync_all()?;
        fs::rename(&temp, &backup)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    fs::File::open(path.parent().ok_or(Error::Invalid)?)?.sync_all()?;
    Ok(())
}

pub(super) fn migrate(
    db: &mut Connection,
    path: Option<&Path>,
    existing: bool,
    config: &Config,
) -> Result<()> {
    let version =
        |db: &Connection| db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0));
    db.execute_batch("PRAGMA busy_timeout=5000;")?;
    if version(db)? > 3 {
        return Err(Error::Invalid);
    }
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; PRAGMA cache_size=-64000;")?;
    let dir = path.and_then(Path::parent);
    let _guard = if let Some(dir) = dir {
        let f = fs::File::open(dir)?;
        f.lock()?;
        Some(f)
    } else {
        None
    };
    let v = version(db)?;
    if v > 3 {
        return Err(Error::Invalid);
    }
    if v == 3 {
        if let Some(dir) = dir
            && path
                .and_then(Path::file_name)
                .is_some_and(|f| f == "companion.sqlite")
            && dir.join("PROJECT_BRIEF.json").try_exists()?
        {
            archive(dir)?;
        }
        return Ok(());
    }
    if existing && let Some(path) = path {
        backup_once(db, path, v)?;
    }
    let project_dir = dir.filter(|_| {
        path.and_then(Path::file_name)
            .is_some_and(|f| f == "companion.sqlite")
    });
    let legacy = project_dir.map(archive).transpose()?.flatten();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(include_str!("../schema.sql"))?;
    if v < 2 {
        tx.execute_batch("DELETE FROM sync_cursors; PRAGMA user_version=2;")?;
    }
    tx.execute_batch(include_str!("../migrations/003_private_memory.sql"))?;
    if let (Some(dir), Some((digest, bytes))) = (project_dir, legacy) {
        let key = dir
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Error::Invalid)?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM companion_strategy WHERE project_key=?)",
            [key],
            |r| r.get::<_, bool>(0),
        )? {
            import(&tx, key, &digest, &bytes, config)?;
        }
    }
    tx.execute_batch("PRAGMA user_version=3;")?;
    tx.commit()?;
    Ok(())
}

fn save_card(db: &Connection, key: &str, card: &Value) -> Result<()> {
    if serde_json::to_vec(card)?.len() > MAX_CARD_BYTES {
        return Err(Error::ConstraintOverflow);
    }
    db.execute("INSERT INTO companion_strategy VALUES(?,?,?,?,?,?,?) ON CONFLICT(project_key) DO UPDATE SET revision=excluded.revision,mode=excluded.mode,items_json=excluded.items_json,preferences_json=excluded.preferences_json,updated_at_ms=excluded.updated_at_ms",
 params![key,card["revision"].as_i64(),card["mode"].as_str(),card["items"].to_string(),card["preferences"].to_string(),card["legacyDigest"].as_str().unwrap_or_default(),now_epoch_ms()])?;
    Ok(())
}

fn parse(s: String) -> Result<Value> {
    Ok(serde_json::from_str(&s)?)
}
pub(crate) fn card_revision(db: &Connection, scope: &ScopeKey) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT revision FROM companion_strategy WHERE project_key=?",
            [brief::project_brief_key(&scope.project_id)?],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}
pub(crate) fn card(db: &Connection, scope: &ScopeKey) -> Result<Value> {
    let key = brief::project_brief_key(&scope.project_id)?;
    let mut stmt=db.prepare("SELECT revision,mode,items_json,preferences_json FROM companion_strategy WHERE project_key=?")?;
    let mut rows = stmt.query([key])?;
    let mut card = if let Some(r) = rows.next()? {
        json!({"revision":r.get::<_,i64>(0)?,"mode":r.get::<_,String>(1)?,"items":parse(r.get(2)?)?,"preferences":parse(r.get(3)?)?})
    } else {
        json!({"revision":0,"mode":"stable","items":[],"preferences":{}})
    };
    card["ephemeral"] = json!(scope.environment_id != "local");
    Ok(card)
}
fn field<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p[k].as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or(Error::Invalid)
}
fn cas(p: &Value, rev: i64) -> Result<()> {
    if p["baseRevision"].as_i64().ok_or(Error::Invalid)? != rev {
        return Err(Error::CasConflict);
    }
    Ok(())
}
impl Store {
    pub(crate) fn apply_card(&mut self, scope: &ScopeKey, p: &Value) -> Result<Value> {
        let vault = self.session(scope)?;
        let op = field(p, "op")?;
        let input = match op {
            "add" | "update" => workspace::clean_value(vault, &p["item"])?,
            "setPreferences" => workspace::clean_value(vault, &p["preferences"])?,
            _ => Value::Null,
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut c = card(&tx, scope)?;
        let rev = c["revision"].as_i64().ok_or(Error::Invalid)?;
        cas(p, rev)?;
        let items = c["items"].as_array_mut().ok_or(Error::Invalid)?;
        match op {
            "add" | "update" => {
                let kind = field(&input, "kind")?;
                let text = field(&input, "text")?;
                if !matches!(kind, "goal" | "redline" | "preference" | "spec")
                    || input.get("source").is_some_and(|v| v != "manual")
                {
                    return Err(Error::Invalid);
                }
                if kind == "spec" && text.len() > 16384 {
                    return Err(Error::ConstraintOverflow);
                }
                if input.get("id").is_some_and(|v| !v.is_string())
                    || p.get("id").is_some_and(|v| !v.is_string())
                    || op == "update" && input.get("id").is_none() && p.get("id").is_none()
                {
                    return Err(Error::Invalid);
                }
                let id = input["id"]
                    .as_str()
                    .or(p["id"].as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("manual-{}", rev + 1));
                if !valid_id(&id) {
                    return Err(Error::Invalid);
                }
                let item = json!({"id":id,"kind":kind,"text":text,"source":"manual"});
                match (op, items.iter_mut().find(|i| i["id"] == id)) {
                    ("add", None) => items.push(item),
                    ("update", Some(existing)) => *existing = item,
                    _ => return Err(Error::Invalid),
                }
            }
            "remove" => {
                let id = field(p, "id")?;
                let i = items
                    .iter()
                    .position(|i| i["id"] == id)
                    .ok_or(Error::Invalid)?;
                items.remove(i);
            }
            "setMode" if matches!(p["mode"].as_str(), Some("stable" | "active")) => {
                c["mode"] = p["mode"].clone()
            }
            "setPreferences" if input.is_object() => c["preferences"] = input,
            "packHandoff" => {
                let ids = p["ids"]
                    .as_array()
                    .filter(|a| !a.is_empty() && a.len() <= items.len())
                    .ok_or(Error::Invalid)?;
                let mut selected = vec![];
                let mut seen = std::collections::HashSet::new();
                for id in ids {
                    if !seen.insert(id.as_str().ok_or(Error::Invalid)?) {
                        return Err(Error::Invalid);
                    }
                    let item = items
                        .iter()
                        .find(|v| v["id"] == *id)
                        .ok_or(Error::Invalid)?;
                    selected.push(field(item, "text")?);
                }
                return Ok(json!({"revision":rev,"handoffPackage":selected.join("\n")}));
            }
            _ => return Err(Error::Invalid),
        }
        c["revision"] = json!(rev + 1);
        save_card(&tx, &brief::project_brief_key(&scope.project_id)?, &c)?;
        tx.commit()?;
        Ok(c)
    }
}

pub(crate) struct Session {
    pub revision: i64,
    pub generation: i64,
    pub working: Value,
    pub locked: Value,
    pub grill: Value,
    pub model: Value,
    pub l2: Value,
    pub analyzed: i64,
}
impl Session {
    pub fn read(db: &Connection, scope: &ScopeKey) -> Result<Self> {
        let mut stmt=db.prepare("SELECT revision,generation,working_state_json,locked_constraints_json,grill_state_json,model_override_json,l2_state_json,analyzed_through FROM companion_session WHERE scope_key=?")?;
        let mut rows = stmt.query([scope.canonical()?])?;
        if let Some(r) = rows.next()? {
            return Ok(Self {
                revision: r.get(0)?,
                generation: r.get(1)?,
                working: parse(r.get(2)?)?,
                locked: parse(r.get(3)?)?,
                grill: parse(r.get(4)?)?,
                model: r
                    .get::<_, Option<String>>(5)?
                    .map(parse)
                    .transpose()?
                    .unwrap_or_default(),
                l2: parse(r.get(6)?)?,
                analyzed: r.get(7)?,
            });
        }
        Ok(Self {
            revision: 0,
            generation: 0,
            working: json!({"goal":"","decisions":"","constraints":"","openQuestion":"","nextStep":""}),
            locked: json!([]),
            grill: json!({"step":"idle","approvalId":null,"approvedSpecDigest":null,"approvedRevision":null}),
            model: Value::Null,
            l2: json!({"authGeneration":0,"sentRounds":0,"maxRounds":5,"pendingAttempt":null}),
            analyzed: 0,
        })
    }
    pub fn save(&mut self, db: &Connection, scope: &ScopeKey) -> Result<()> {
        self.revision += 1;
        db.execute(
            "INSERT OR REPLACE INTO companion_session VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                scope.canonical()?,
                self.revision,
                self.generation,
                self.working.to_string(),
                self.locked.to_string(),
                self.grill.to_string(),
                (!self.model.is_null()).then(|| self.model.to_string()),
                self.l2.to_string(),
                self.analyzed,
                now_epoch_ms()
            ],
        )?;
        Ok(())
    }
    pub fn rounds(&self) -> u64 {
        self.l2["sentRounds"].as_u64().unwrap_or_default()
    }
    pub fn apply_model(&self, cfg: &mut config::Settings) -> Result<()> {
        if !self.model.is_null() {
            let preset = preset(&self.model)?;
            cfg.backend = preset.backend;
            cfg.model_id = preset.model_id.into();
            cfg.effort = preset.effort.into();
        }
        Ok(())
    }
}
fn preset(v: &Value) -> Result<config::Preset> {
    config::builtin_model_presets()
        .into_iter()
        .find(|m| {
            v["modelId"] == m.model_id
                && v.get("backend").is_none_or(|b| *b == json!(m.backend))
                && v.get("effort").is_none_or(|b| b == m.effort)
        })
        .ok_or(Error::Invalid)
}
impl Store {
    pub(crate) fn advance_authorization(&mut self, scope: &ScopeKey, max: u8) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut s = Session::read(&tx, scope)?;
        s.l2["authGeneration"] = json!(s.l2["authGeneration"].as_u64().ok_or(Error::Invalid)? + 1);
        s.l2["maxRounds"] = json!(max);
        s.save(&tx, scope)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn change_session(
        &mut self,
        scope: &ScopeKey,
        p: &Value,
        grill: bool,
        cfg: &config::Settings,
        supervising: bool,
    ) -> Result<Value> {
        let op = field(p, "op")?;
        let input = if grill {
            workspace::clean_value(self.session(scope)?, &p["value"])?
        } else {
            Value::Null
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut s = Session::read(&tx, scope)?;
        cas(p, s.revision)?;
        let key = scope.canonical()?;
        if grill {
            let step = field(&s.grill, "step")?;
            match (op, step) {
                ("start", "idle") => s.grill["step"] = json!("question"),
                ("answer", "question") | ("review", "question") => {
                    let v = input
                        .as_str()
                        .filter(|v| !v.trim().is_empty() && v.len() <= 16384)
                        .ok_or(Error::Invalid)?;
                    if op == "answer" {
                        s.grill["answer"] = json!(v)
                    } else {
                        s.grill["spec"] = json!(v);
                        s.grill["step"] = json!("review")
                    }
                }
                ("back", "review") => {
                    s.grill["step"] = json!("question");
                    s.grill["spec"] = Value::Null;
                }
                ("exit", "question" | "review") => {
                    s.grill = json!({"step":"idle","approvalId":null,"approvedSpecDigest":null,"approvedRevision":null})
                }
                _ => return Err(Error::Invalid),
            }
        } else {
            match op {
                "setModelOverride" => {
                    s.model = serde_json::to_value(preset(p.get("modelOverride").unwrap_or(p))?)?
                }
                "clearModelOverride" => s.model = Value::Null,
                "addLockedConstraint" => {
                    let m = message(&tx, &key, field(p, "messageId")?)?
                        .filter(|m| {
                            m.actor == Actor::Human
                                && !m.streaming
                                && m.role == "user"
                                && !m.redacted_text.trim().is_empty()
                        })
                        .ok_or(Error::Invalid)?;
                    if p.get("version").is_some_and(|v| *v != m.version)
                        || p.get("contentHash").is_some_and(|v| *v != m.content_hash)
                    {
                        return Err(Error::Invalid);
                    }
                    let locked = s.locked.as_array_mut().ok_or(Error::Invalid)?;
                    if !locked.iter().any(|v| {
                        v["message_id"] == m.message_id && v["content_hash"] == m.content_hash
                    }) {
                        locked.push(json!({"message_id":m.message_id,"version":m.version,"content_hash":m.content_hash,"text":m.redacted_text}));
                    }
                    if serde_json::to_vec(&s.locked)?.len() > 65536 {
                        return Err(Error::ConstraintOverflow);
                    }
                }
                "claimL2Attempt" => {
                    let id = field(p, "attemptId")?;
                    let digest = field(p, "draftDigest")?;
                    let seq: i64 = tx
                        .query_row(
                            "SELECT sequence FROM sync_cursors WHERE scope_key=?",
                            [key],
                            |r| r.get(0),
                        )
                        .optional()?
                        .ok_or(Error::Invalid)?;
                    let prev = &s.l2["pendingAttempt"];
                    if p["protocolVersion"] != 3
                        || !supervising
                        || !cfg.supervision.l2_auto_send_experimental
                        || cfg.muted_threads.contains(&scope.thread_id)
                        || s.rounds() >= u64::from(cfg.supervision.max_rounds)
                        || !valid_id(id)
                        || digest.len() != 64
                        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
                        || p["sourceSequence"] != seq
                        || seq <= 0
                        || p["authGeneration"] != s.l2["authGeneration"]
                        || (!prev.is_null()
                            && (prev["state"] != "confirmed"
                                || prev["attemptId"] == id
                                || prev["sourceSequence"].as_i64().is_none_or(|n| n >= seq)))
                    {
                        return Err(Error::Invalid);
                    }
                    s.l2["maxRounds"] = json!(cfg.supervision.max_rounds);
                    s.l2["pendingAttempt"] = json!({"attemptId":id,"sourceSequence":seq,"draftDigest":digest,"state":"claimed"});
                }
                "reportL2Attempt" => {
                    let id = field(p, "attemptId")?;
                    let state = field(p, "state")?;
                    let prev = &s.l2["pendingAttempt"];
                    if prev["attemptId"] != id
                        || !matches!(
                            (prev["state"].as_str(), state),
                            (Some("claimed"), "sent_unknown" | "confirmed")
                                | (Some("sent_unknown"), "confirmed")
                        )
                    {
                        return Err(Error::Invalid);
                    }
                    if state == "confirmed" {
                        s.l2["sentRounds"] = json!(s.rounds() + 1);
                    }
                    s.l2["pendingAttempt"]["state"] = json!(state);
                }
                _ => return Err(Error::Invalid),
            }
        }
        s.save(&tx, scope)?;
        tx.commit()?;
        Ok(
            json!({"sessionRevision":s.revision,"modelOverride":s.model,"pendingL2":s.l2["pendingAttempt"],"rounds":s.rounds(),"grill":s.grill}),
        )
    }
}
