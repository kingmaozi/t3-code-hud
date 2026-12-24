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
pub(crate) const MAX_CARD_BYTES: usize = 64 * 1024;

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

pub(crate) fn save_card(db: &Connection, key: &str, card: &Value) -> Result<()> {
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
        let key = scope.canonical()?;
        self.session(scope)?;
        let op = field(p, "op")?;
        let input = {
            let vault = self.sessions.get_mut(&key).ok_or(Error::Unavailable)?;
            match op {
                "add" | "update" => workspace::clean_value(vault, &p["item"])?,
                "setPreferences" => crate::supervision::SupervisionPreferences::validate_and_clean(
                    vault,
                    &p["preferences"],
                )?,
                _ => Value::Null,
            }
        };
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let vault = self.sessions.get_mut(&key).ok_or(Error::Unavailable)?;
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
                    selected.push((field(item, "kind")?, field(item, "text")?));
                }
                let package = prompts_v3::format_handoff_items(&selected, vault)?;
                return Ok(json!({"revision":rev,"handoffPackage":package}));
            }
            _ => return Err(Error::Invalid),
        }
        c["revision"] = json!(rev + 1);
        save_card(&tx, &brief::project_brief_key(&scope.project_id)?, &c)?;
        tx.commit()?;
        Ok(c)
    }
}

pub(crate) const TAB_SUGGESTION_KIND: &str = "tab_suggestion";
pub(crate) const TAB_SUGGESTION_FINGERPRINT: &str = "latest";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct TabDirection {
    pub tag: String,
    pub tone: String,
    pub label: String,
    pub prompt: String,
}

fn truncate_chars_clean(s: &str, max_chars: usize) -> String {
    let mut char_indices = s.char_indices();
    let Some((mut cut_byte, _)) = char_indices.nth(max_chars) else {
        return s.to_owned();
    };
    for (tok, _) in crate::redact::find_placeholders(s) {
        let start = tok.as_ptr() as usize - s.as_ptr() as usize;
        let end = start + tok.len();
        if start < cut_byte && cut_byte < end {
            cut_byte = start;
            break;
        }
    }
    s[..cut_byte].to_owned()
}

pub(crate) fn normalize_tab_directions(raw: Vec<TabDirection>) -> Vec<TabDirection> {
    const DEFAULT_TAGS: [&str; 4] = ["推进", "优化", "探讨", "土豆姐"];
    const DEFAULT_TONES: [&str; 4] = ["green", "amber", "blue", "purple"];

    let mut out = Vec::with_capacity(raw.len().min(4));
    let mut seen_prompts = std::collections::HashSet::new();

    for item in raw {
        if out.len() >= 4 {
            break;
        }
        let label_trimmed = item.label.trim();
        let prompt_trimmed = item.prompt.trim();
        if label_trimmed.is_empty() || prompt_trimmed.is_empty() {
            continue;
        }
        let label = truncate_chars_clean(label_trimmed, 48);
        let prompt = truncate_chars_clean(prompt_trimmed, 600);
        if label.trim().is_empty() || prompt.trim().is_empty() {
            continue;
        }
        if !seen_prompts.insert(prompt.clone()) {
            continue;
        }
        let idx = out.len();
        let tag_clipped = truncate_chars_clean(item.tag.trim(), 12);
        let tag = if tag_clipped.trim().is_empty() {
            DEFAULT_TAGS[idx].to_owned()
        } else {
            tag_clipped
        };
        let tone = match item.tone.trim() {
            "green" => "green".to_owned(),
            "amber" => "amber".to_owned(),
            "blue" => "blue".to_owned(),
            "purple" => "purple".to_owned(),
            _ => DEFAULT_TONES[idx].to_owned(),
        };
        out.push(TabDirection {
            tag,
            tone,
            label,
            prompt,
        });
    }
    out
}

#[derive(Debug, Default)]
pub(crate) enum TabSuggestionWrite {
    #[default]
    Keep,
    Set {
        sequence: i64,
        text: String,
    },
    Clear,
}

pub(crate) struct Session {
    pub revision: i64,
    pub generation: i64,
    initial_generation: i64,
    pub working: Value,
    pub locked: Value,
    pub grill: Value,
    pub model: Value,
    pub l2: Value,
    pub analyzed: i64,
    pub(crate) tab_suggestion_write: TabSuggestionWrite,
}
impl Session {
    pub fn read(db: &Connection, scope: &ScopeKey) -> Result<Self> {
        let mut stmt=db.prepare("SELECT revision,generation,working_state_json,locked_constraints_json,grill_state_json,model_override_json,l2_state_json,analyzed_through FROM companion_session WHERE scope_key=?")?;
        let mut rows = stmt.query([scope.canonical()?])?;
        if let Some(r) = rows.next()? {
            let generation: i64 = r.get(1)?;
            return Ok(Self {
                revision: r.get(0)?,
                generation,
                initial_generation: generation,
                working: parse(r.get(2)?)?,
                locked: parse(r.get(3)?)?,
                grill: grill::normalize_value(&parse(r.get(4)?)?)?,
                model: r
                    .get::<_, Option<String>>(5)?
                    .map(parse)
                    .transpose()?
                    .unwrap_or_default(),
                l2: parse(r.get(6)?)?,
                analyzed: r.get(7)?,
                tab_suggestion_write: TabSuggestionWrite::Keep,
            });
        }
        Ok(Self {
            revision: 0,
            generation: 0,
            initial_generation: 0,
            working: json!({"goal":"","decisions":"","constraints":"","openQuestion":"","nextStep":""}),
            locked: json!([]),
            grill: grill::default_state_value(),
            model: Value::Null,
            l2: json!({"authGeneration":0,"sentRounds":0,"maxRounds":5,"pendingAttempt":null}),
            analyzed: 0,
            tab_suggestion_write: TabSuggestionWrite::Keep,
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
        let generation_changed = self.generation != self.initial_generation;
        self.initial_generation = self.generation;
        let write = std::mem::replace(&mut self.tab_suggestion_write, TabSuggestionWrite::Keep);
        match write {
            TabSuggestionWrite::Set { sequence, text } if !generation_changed => {
                upsert_tab_suggestion_tx(db, scope, sequence, &text)?;
            }
            TabSuggestionWrite::Clear | TabSuggestionWrite::Set { .. } => {
                clear_tab_suggestion_tx(db, scope)?;
            }
            TabSuggestionWrite::Keep if generation_changed => {
                clear_tab_suggestion_tx(db, scope)?;
            }
            TabSuggestionWrite::Keep => {}
        }
        Ok(())
    }
    pub fn rounds(&self) -> u64 {
        self.l2["sentRounds"].as_u64().unwrap_or_default()
    }
    pub fn manual_stopped(&self) -> bool {
        self.l2["manualStopped"].as_bool().unwrap_or(false)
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
        self.update_supervision_session(scope, max, true, None)?;
        Ok(())
    }
    pub(crate) fn update_supervision_session(
        &mut self,
        scope: &ScopeKey,
        max: u8,
        advance_auth: bool,
        manual_stopped: Option<bool>,
    ) -> Result<Session> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut s = Session::read(&tx, scope)?;
        let manual_changed = manual_stopped.is_some_and(|flag| s.manual_stopped() != flag);
        if advance_auth {
            s.l2["authGeneration"] =
                json!(s.l2["authGeneration"].as_u64().ok_or(Error::Invalid)? + 1);
            s.l2["maxRounds"] = json!(max);
        }
        if let Some(flag) = manual_stopped {
            s.l2["manualStopped"] = json!(flag);
        }
        if advance_auth || manual_changed {
            s.save(&tx, scope)?;
        }
        tx.commit()?;
        Ok(s)
    }
    pub(crate) fn change_session(
        &mut self,
        scope: &ScopeKey,
        p: &Value,
        is_grill: bool,
        cfg: &config::Settings,
        l2_authorized: bool,
    ) -> Result<Value> {
        if is_grill {
            return grill::apply_request(self, scope, p);
        }
        let op = field(p, "op")?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut s = Session::read(&tx, scope)?;
        cas(p, s.revision)?;
        let key = scope.canonical()?;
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
                if !locked
                    .iter()
                    .any(|v| v["message_id"] == m.message_id && v["content_hash"] == m.content_hash)
                {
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
                    || !l2_authorized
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
                let auth_gen = s.l2["authGeneration"].as_u64().ok_or(Error::Invalid)?;
                s.l2["maxRounds"] = json!(cfg.supervision.max_rounds);
                s.l2["pendingAttempt"] = json!({
                    "attemptId": id,
                    "sourceSequence": seq,
                    "draftDigest": digest,
                    "state": "claimed",
                    "claimAuthGeneration": auth_gen,
                    "matchedMessageId": Value::Null,
                });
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
            "dismissTabSuggestion" => {
                s.tab_suggestion_write = TabSuggestionWrite::Clear;
            }
            _ => return Err(Error::Invalid),
        }
        s.save(&tx, scope)?;
        tx.commit()?;
        let mut response = json!({
            "sessionRevision": s.revision,
            "modelOverride": s.model,
            "pendingL2": s.l2["pendingAttempt"],
            "rounds": s.rounds(),
            "grill": s.grill
        });
        if op == "dismissTabSuggestion" {
            response["tabSuggestion"] = Value::Null;
        }
        Ok(response)
    }

    pub(crate) fn clear_tab_suggestion_checked(
        &mut self,
        scope: &ScopeKey,
        session: &Session,
        strategy_revision: i64,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = Session::read(&tx, scope)?;
        if (current.revision, current.generation) != (session.revision, session.generation)
            || card_revision(&tx, scope)? != strategy_revision
        {
            return Err(Error::CasConflict);
        }
        clear_tab_suggestion_tx(&tx, scope)?;
        tx.commit()?;
        Ok(())
    }

    /// `still_valid` runs after the write lock is held and before any write, so policy
    /// changes that land while waiting on `BEGIN IMMEDIATE` roll back with zero rows.
    pub(crate) fn upsert_tab_suggestion_checked(
        &mut self,
        scope: &ScopeKey,
        expected_generation: i64,
        sequence: i64,
        cleaned_text: &str,
        still_valid: impl FnOnce() -> bool,
    ) -> Result<bool> {
        self.upsert_tab_suggestion_with_directions_checked(
            scope,
            expected_generation,
            sequence,
            cleaned_text,
            &[],
            still_valid,
        )
    }

    pub(crate) fn upsert_tab_suggestion_with_directions_checked(
        &mut self,
        scope: &ScopeKey,
        expected_generation: i64,
        sequence: i64,
        cleaned_text: &str,
        directions: &[TabDirection],
        still_valid: impl FnOnce() -> bool,
    ) -> Result<bool> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !still_valid() || Session::read(&tx, scope)?.generation != expected_generation {
            return Ok(false);
        }
        let cursor_sequence: Option<i64> = tx
            .query_row(
                "SELECT sequence FROM sync_cursors WHERE scope_key=?",
                [scope.canonical()?],
                |r| r.get(0),
            )
            .optional()?;
        if cursor_sequence != Some(sequence) {
            return Ok(false);
        }
        upsert_tab_suggestion_with_directions_tx(&tx, scope, sequence, cleaned_text, directions)?;
        tx.commit()?;
        Ok(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct L2PendingAttempt {
    pub attempt_id: String,
    pub source_sequence: i64,
    pub draft_digest: String,
    pub state: String,
    pub current_auth_generation: u64,
    pub claim_auth_generation: Option<u64>,
    pub matched_message_id: Option<String>,
}

pub(crate) fn read_l2_pending_attempt(
    db: &Connection,
    scope: &ScopeKey,
) -> Result<Option<L2PendingAttempt>> {
    let raw: Option<String> = db
        .query_row(
            "SELECT l2_state_json FROM companion_session WHERE scope_key=?",
            [scope.canonical()?],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let l2: Value = serde_json::from_str(&raw)?;
    let current_auth_generation = l2
        .get("authGeneration")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let Some(pending) = l2.get("pendingAttempt").and_then(Value::as_object) else {
        return Ok(None);
    };
    let (Some(attempt_id), Some(source_sequence), Some(draft_digest), Some(state)) = (
        pending.get("attemptId").and_then(Value::as_str),
        pending.get("sourceSequence").and_then(Value::as_i64),
        pending.get("draftDigest").and_then(Value::as_str),
        pending.get("state").and_then(Value::as_str),
    ) else {
        return Ok(None);
    };
    let claim_auth_generation = pending.get("claimAuthGeneration").and_then(Value::as_u64);
    let matched_message_id = pending
        .get("matchedMessageId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(Some(L2PendingAttempt {
        attempt_id: attempt_id.to_owned(),
        source_sequence,
        draft_digest: draft_digest.to_owned(),
        state: state.to_owned(),
        current_auth_generation,
        claim_auth_generation,
        matched_message_id,
    }))
}

/// Atomically records the matched echo `message_id` on `pendingAttempt` inside the
/// caller's `BEGIN IMMEDIATE` transaction without changing `sentRounds`, `state`,
/// or `revision` (`sessionRevision`).
pub(crate) fn bind_l2_matched_message(
    tx: &Connection,
    scope: &ScopeKey,
    attempt_id: &str,
    message_id: &str,
) -> Result<()> {
    let key = scope.canonical()?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT l2_state_json FROM companion_session WHERE scope_key=?",
            [&key],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(());
    };
    let mut l2: Value = serde_json::from_str(&raw)?;
    if l2["pendingAttempt"]["attemptId"].as_str() != Some(attempt_id) {
        return Ok(());
    }
    l2["pendingAttempt"]["matchedMessageId"] = json!(message_id);
    tx.execute(
        "UPDATE companion_session SET l2_state_json=?1 WHERE scope_key=?2",
        params![l2.to_string(), key],
    )?;
    Ok(())
}

pub(crate) fn existing_message(db: &Connection, key: &str, id: &str) -> Result<Option<Message>> {
    message(db, key, id)
}

pub(crate) fn is_forgotten(db: &Connection, scope: &ScopeKey, text: &str) -> Result<bool> {
    let key = scope.canonical()?;
    Ok(forgotten(db, &key, text)? || forgotten_raw(db, &key, text)?)
}

fn raw_forgotten_rules_for_scope(
    db: &Connection,
    scope: &ScopeKey,
) -> Result<Vec<(String, String, usize, String)>> {
    let mut out = Vec::new();
    if scope.environment_id == "local" {
        let mut stmt = db.prepare(
            "SELECT scope_key,term,raw_len,digest FROM forgotten_rules \
             WHERE json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' \
               AND json_extract(scope_key,'$[1]')=?1 \
               AND raw_len>0",
        )?;
        for row in stmt.query_map([&scope.project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (rule_key, term, len, digest) = row?;
            let len = usize::try_from(len).map_err(|_| Error::Invalid)?;
            out.push((rule_key, term, len, digest));
        }
    } else {
        let key = scope.canonical()?;
        let mut stmt = db.prepare(
            "SELECT scope_key,term,raw_len,digest FROM forgotten_rules \
             WHERE scope_key=?1 AND raw_len>0",
        )?;
        for row in stmt.query_map([&key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (rule_key, term, len, digest) = row?;
            let len = usize::try_from(len).map_err(|_| Error::Invalid)?;
            out.push((rule_key, term, len, digest));
        }
    }
    Ok(out)
}

fn matches_raw_rules(text: &str, rules: &[(String, String, usize, String)]) -> bool {
    for (rule_key, _, len, digest) in rules {
        for (start, _) in text.char_indices() {
            let Some(end) = start.checked_add(*len).filter(|e| *e <= text.len()) else {
                break;
            };
            if let Some(word) = text.get(start..end)
                && scope_digest(rule_key, word) == *digest
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn is_forgotten_in_project_exact_and_raw(
    db: &Connection,
    scope: &ScopeKey,
    text: &str,
) -> Result<bool> {
    if text.is_empty() {
        return Ok(false);
    }
    if scope.environment_id != "local" {
        return is_forgotten(db, scope, text);
    }
    if db.query_row(
        "SELECT EXISTS(\
             SELECT 1 FROM forgotten_rules \
             WHERE json_valid(scope_key)=1 \
               AND json_extract(scope_key,'$[0]')='local' \
               AND json_extract(scope_key,'$[1]')=?1 \
               AND term<>'' \
               AND instr(?2,term)>0\
         )",
        params![&scope.project_id, text],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(true);
    }
    let raw_rules = raw_forgotten_rules_for_scope(db, scope)?;
    Ok(matches_raw_rules(text, &raw_rules))
}

pub(crate) fn is_forgotten_in_project_with_vaults(
    db: &Connection,
    scope: &ScopeKey,
    text: &str,
    known_vaults: &[&SessionVault],
) -> Result<bool> {
    if text.is_empty() {
        return Ok(false);
    }
    if scope.environment_id == "local" {
        if db.query_row(
            "SELECT EXISTS(\
                 SELECT 1 FROM forgotten_rules \
                 WHERE json_valid(scope_key)=1 \
                   AND json_extract(scope_key,'$[0]')='local' \
                   AND json_extract(scope_key,'$[1]')=?1 \
                   AND term<>'' \
                   AND instr(?2,term)>0\
             )",
            params![&scope.project_id, text],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(true);
        }
    } else {
        let key = scope.canonical()?;
        if forgotten(db, &key, text)? {
            return Ok(true);
        }
    }
    let raw_rules = raw_forgotten_rules_for_scope(db, scope)?;
    if matches_raw_rules(text, &raw_rules) {
        return Ok(true);
    }
    let placeholders = crate::redact::find_placeholders(text);
    if placeholders.is_empty() || raw_rules.is_empty() {
        return Ok(false);
    }
    let forgotten_kinds: std::collections::HashSet<&str> = raw_rules
        .iter()
        .flat_map(|(_, term, _, _)| {
            crate::redact::find_placeholders(term)
                .into_iter()
                .map(|(_, kind)| kind)
        })
        .collect();
    if forgotten_kinds.is_empty() {
        return Ok(false);
    }
    let mut expanded = text.to_owned();
    let mut expanded_any = false;
    for (tok, kind) in placeholders {
        if !forgotten_kinds.contains(kind) {
            continue;
        }
        let resolved = known_vaults
            .iter()
            .find_map(|v| v.known_token_plaintext(tok));
        match resolved {
            Some(raw) => {
                if matches_raw_rules(raw, &raw_rules) {
                    return Ok(true);
                }
                expanded = expanded.replace(tok, raw);
                expanded_any = true;
            }
            // Orphaned placeholder from another/restarted SessionVault of a forgotten kind: fail-closed.
            None => return Ok(true),
        }
    }
    Ok(expanded_any && matches_raw_rules(&expanded, &raw_rules))
}

pub(crate) fn is_forgotten_in_project_with_store(
    store: &Store,
    scope: &ScopeKey,
    text: &str,
) -> Result<bool> {
    let vaults: Vec<&SessionVault> = store.sessions.values().collect();
    is_forgotten_in_project_with_vaults(&store.db, scope, text, &vaults)
}

pub(crate) fn is_forgotten_in_project(
    db: &Connection,
    scope: &ScopeKey,
    text: &str,
) -> Result<bool> {
    is_forgotten_in_project_with_vaults(db, scope, text, &[])
}

pub(crate) fn upsert_tab_suggestion_tx(
    tx: &Connection,
    scope: &ScopeKey,
    sequence: i64,
    cleaned_text: &str,
) -> Result<()> {
    upsert_tab_suggestion_with_directions_tx(tx, scope, sequence, cleaned_text, &[])
}

pub(crate) fn upsert_tab_suggestion_with_directions_tx(
    tx: &Connection,
    scope: &ScopeKey,
    sequence: i64,
    cleaned_text: &str,
    directions: &[TabDirection],
) -> Result<()> {
    let trimmed = cleaned_text.trim();
    if sequence <= 0 || trimmed.is_empty() {
        return clear_tab_suggestion_tx(tx, scope);
    }
    let key = scope.canonical()?;
    let norm_dirs = normalize_tab_directions(directions.to_vec());
    let payload = if norm_dirs.is_empty() {
        json!({ "text": trimmed }).to_string()
    } else {
        json!({ "text": trimmed, "directions": norm_dirs }).to_string()
    };
    let now = now_epoch_ms();
    tx.execute(
        "INSERT INTO companion_observations(\
            scope_key,kind,fingerprint,hit_count,first_sequence,last_sequence,\
            evidence_ids_json,shown_at_ms,suppressed_until_ms,status\
         ) VALUES(?1,?2,?3,1,?4,?4,?5,?6,0,'internal') \
         ON CONFLICT(scope_key,kind,fingerprint) DO UPDATE SET \
            hit_count=1, first_sequence=excluded.first_sequence, \
            last_sequence=excluded.last_sequence, \
            evidence_ids_json=excluded.evidence_ids_json, \
            shown_at_ms=excluded.shown_at_ms, \
            suppressed_until_ms=0, status='internal'",
        params![
            key,
            TAB_SUGGESTION_KIND,
            TAB_SUGGESTION_FINGERPRINT,
            sequence,
            payload,
            now
        ],
    )?;
    Ok(())
}

pub(crate) fn clear_tab_suggestion_tx(tx: &Connection, scope: &ScopeKey) -> Result<()> {
    tx.execute(
        "DELETE FROM companion_observations \
         WHERE scope_key=?1 AND kind=?2 AND fingerprint=?3",
        params![
            scope.canonical()?,
            TAB_SUGGESTION_KIND,
            TAB_SUGGESTION_FINGERPRINT
        ],
    )?;
    Ok(())
}

pub(crate) fn read_tab_suggestion(
    db: &Connection,
    scope: &ScopeKey,
) -> Result<Option<(i64, String)>> {
    Ok(read_tab_suggestion_full(db, scope)?.map(|(seq, text, _)| (seq, text)))
}

pub(crate) fn read_tab_suggestion_full(
    db: &Connection,
    scope: &ScopeKey,
) -> Result<Option<(i64, String, Vec<TabDirection>)>> {
    let row: Option<(i64, String)> = db
        .query_row(
            "SELECT last_sequence, evidence_ids_json \
             FROM companion_observations \
             WHERE scope_key=?1 AND kind=?2 AND fingerprint=?3 AND status='internal'",
            params![
                scope.canonical()?,
                TAB_SUGGESTION_KIND,
                TAB_SUGGESTION_FINGERPRINT
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((seq, raw)) = row else {
        return Ok(None);
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };
    let Some(text) = parsed
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let directions = parsed
        .get("directions")
        .and_then(|v| serde_json::from_value::<Vec<TabDirection>>(v.clone()).ok())
        .map(normalize_tab_directions)
        .unwrap_or_default();
    Ok(Some((seq, text.to_owned(), directions)))
}

fn decode_observation_row(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<crate::supervision::ObservationRecord> {
    let evidence_raw: String = r.get(5)?;
    let evidence_ids: Vec<String> = serde_json::from_str(&evidence_raw).unwrap_or_default();
    Ok(crate::supervision::ObservationRecord {
        kind: r.get(0)?,
        fingerprint: r.get(1)?,
        hit_count: r.get(2)?,
        first_sequence: r.get(3)?,
        last_sequence: r.get(4)?,
        evidence_ids,
        shown_at_ms: r.get(6)?,
        suppressed_until_ms: r.get(7)?,
        status: r.get(8)?,
    })
}

pub(crate) fn get_observation(
    db: &Connection,
    scope: &ScopeKey,
    kind: &str,
    fingerprint: &str,
) -> Result<Option<crate::supervision::ObservationRecord>> {
    Ok(db
        .query_row(
            "SELECT kind,fingerprint,hit_count,first_sequence,last_sequence,evidence_ids_json,shown_at_ms,suppressed_until_ms,status \
             FROM companion_observations WHERE scope_key=?1 AND kind=?2 AND fingerprint=?3",
            params![scope.canonical()?, kind, fingerprint],
            decode_observation_row,
        )
        .optional()?)
}

pub(crate) fn latest_observation_shown(
    db: &Connection,
    scope: &ScopeKey,
    kind: &str,
) -> Result<Option<(i64, i64)>> {
    Ok(db
        .query_row(
            "SELECT last_sequence, shown_at_ms FROM companion_observations \
             WHERE scope_key=?1 AND kind=?2 AND shown_at_ms>0 \
             ORDER BY shown_at_ms DESC, last_sequence DESC LIMIT 1",
            params![scope.canonical()?, kind],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

pub(crate) fn list_observations(
    db: &Connection,
    scope: &ScopeKey,
    limit: usize,
) -> Result<Vec<crate::supervision::ObservationRecord>> {
    let capped = limit.clamp(1, 128) as i64;
    let mut stmt = db.prepare(
        "SELECT kind,fingerprint,hit_count,first_sequence,last_sequence,evidence_ids_json,shown_at_ms,suppressed_until_ms,status \
         FROM companion_observations \
         WHERE scope_key=?1 AND status<>'internal' AND kind<>'advisor_baseline' \
         ORDER BY last_sequence DESC, shown_at_ms DESC, rowid DESC LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![scope.canonical()?, capped], decode_observation_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[allow(
    clippy::too_many_arguments,
    reason = "fields map directly to companion_observations columns"
)]
fn record_observation_tx(
    tx: &Connection,
    scope: &ScopeKey,
    kind: &str,
    fingerprint: &str,
    sequence: i64,
    evidence_ids: &[String],
    shown_at_ms: i64,
    status: &str,
) -> Result<crate::supervision::ObservationRecord> {
    if kind.trim().is_empty() || fingerprint.trim().is_empty() || status.trim().is_empty() {
        return Err(Error::Invalid);
    }
    let key = scope.canonical()?;
    if let Some(existing) = get_observation(tx, scope, kind, fingerprint)? {
        // Strict idempotency by last_sequence: polling at the same or older sequence
        // MUST NEVER increment hit_count.
        if existing.last_sequence >= sequence {
            return Ok(existing);
        }
        let mut merged = existing.evidence_ids.clone();
        for id in evidence_ids {
            if !merged.contains(id) && merged.len() < 16 {
                merged.push(id.clone());
            }
        }
        let next_hit = existing.hit_count.saturating_add(1);
        let next_shown = existing.shown_at_ms.max(shown_at_ms);
        tx.execute(
            "UPDATE companion_observations \
             SET hit_count=?1, last_sequence=?2, evidence_ids_json=?3, shown_at_ms=?4, status=?5 \
             WHERE scope_key=?6 AND kind=?7 AND fingerprint=?8",
            params![
                next_hit,
                sequence,
                serde_json::to_string(&merged)?,
                next_shown,
                status,
                key,
                kind,
                fingerprint,
            ],
        )?;
        return Ok(crate::supervision::ObservationRecord {
            kind: kind.to_owned(),
            fingerprint: fingerprint.to_owned(),
            hit_count: next_hit,
            first_sequence: existing.first_sequence,
            last_sequence: sequence,
            evidence_ids: merged,
            shown_at_ms: next_shown,
            suppressed_until_ms: existing.suppressed_until_ms,
            status: status.to_owned(),
        });
    }
    let bounded_ids: Vec<String> = evidence_ids.iter().take(16).cloned().collect();
    tx.execute(
        "INSERT INTO companion_observations(\
            scope_key,kind,fingerprint,hit_count,first_sequence,last_sequence,\
            evidence_ids_json,shown_at_ms,suppressed_until_ms,status\
         ) VALUES(?1,?2,?3,1,?4,?4,?5,?6,0,?7)",
        params![
            key,
            kind,
            fingerprint,
            sequence,
            serde_json::to_string(&bounded_ids)?,
            shown_at_ms,
            status,
        ],
    )?;
    Ok(crate::supervision::ObservationRecord {
        kind: kind.to_owned(),
        fingerprint: fingerprint.to_owned(),
        hit_count: 1,
        first_sequence: sequence,
        last_sequence: sequence,
        evidence_ids: bounded_ids,
        shown_at_ms,
        suppressed_until_ms: 0,
        status: status.to_owned(),
    })
}

impl Store {
    /// Idempotently records an observation in `companion_observations` inside `BEGIN IMMEDIATE`.
    /// If `(scope_key, kind, fingerprint)` already has `last_sequence >= sequence`, `hit_count`
    /// is never incremented.
    #[allow(
        clippy::too_many_arguments,
        reason = "fields map directly to companion_observations columns"
    )]
    pub fn record_observation(
        &mut self,
        scope: &ScopeKey,
        kind: &str,
        fingerprint: &str,
        sequence: i64,
        evidence_ids: &[String],
        shown_at_ms: i64,
        status: &str,
    ) -> Result<crate::supervision::ObservationRecord> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let record = record_observation_tx(
            &tx,
            scope,
            kind,
            fingerprint,
            sequence,
            evidence_ids,
            shown_at_ms,
            status,
        )?;
        tx.commit()?;
        Ok(record)
    }

    /// Lists visible observations for the scope (excluding `status='internal'` and `kind='advisor_baseline'`).
    pub fn list_observations(
        &self,
        scope: &ScopeKey,
        limit: usize,
    ) -> Result<Vec<crate::supervision::ObservationRecord>> {
        list_observations(&self.db, scope, limit)
    }

    /// Suppresses a `(kind, fingerprint)` observation until `until_ms`.
    pub fn suppress_observation(
        &mut self,
        scope: &ScopeKey,
        kind: &str,
        fingerprint: &str,
        until_ms: i64,
    ) -> Result<bool> {
        if kind.trim().is_empty() || fingerprint.trim().is_empty() {
            return Err(Error::Invalid);
        }
        let key = scope.canonical()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE companion_observations \
             SET suppressed_until_ms=max(suppressed_until_ms,?1), status='suppressed' \
             WHERE scope_key=?2 AND kind=?3 AND fingerprint=?4",
            params![until_ms, &key, kind, fingerprint],
        )?;
        if updated == 0 {
            tx.execute(
                "INSERT INTO companion_observations(\
                    scope_key,kind,fingerprint,hit_count,first_sequence,last_sequence,\
                    evidence_ids_json,shown_at_ms,suppressed_until_ms,status\
                 ) VALUES(?1,?2,?3,0,0,0,'[]',0,?4,'suppressed')",
                params![&key, kind, fingerprint, until_ms],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tab_direction_unit_tests {
    use super::*;

    #[test]
    fn normalize_filters_truncates_dedups_and_fills_defaults_by_result_index() {
        let long_tag = "标签超长一二三四五六七八九十";
        let long_label = "短标题超长".repeat(12);
        let long_prompt = "详细指令内容".repeat(120);
        let raw = vec![
            TabDirection {
                tag: "   ".into(),
                tone: "invalid".into(),
                label: "   ".into(),
                prompt: "被过滤掉的空标题项".into(),
            },
            TabDirection {
                tag: "  ".into(),
                tone: "purple".into(),
                label: format!("  {long_label}  "),
                prompt: format!("  {long_prompt}  "),
            },
            TabDirection {
                tag: "重复项".into(),
                tone: "blue".into(),
                label: "同提示词重复项".into(),
                prompt: long_prompt,
            },
            TabDirection {
                tag: format!(" {long_tag} "),
                tone: "magenta".into(),
                label: "  补测边界与异常分支  ".into(),
                prompt: "  请顺手补齐边界与异常分支回归验证并汇报结论。  ".into(),
            },
            TabDirection {
                tag: String::new(),
                tone: "blue".into(),
                label: "先对齐关键取舍".into(),
                prompt: "在继续扩写之前先和我确认两个核心方案的权衡点。".into(),
            },
            TabDirection {
                tag: String::new(),
                tone: String::new(),
                label: "借土豆姐视角挑红线".into(),
                prompt: "第四条缺省标签与语调时应回落为土豆姐与 purple 并保留这条硬核建议。".into(),
            },
            TabDirection {
                tag: "第五条".into(),
                tone: "green".into(),
                label: "超出四条上限".into(),
                prompt: "第五条应当被最多保留四条的规则截断丢弃。".into(),
            },
        ];

        let got = normalize_tab_directions(raw);
        assert_eq!(got.len(), 4);
        assert_eq!(got[0].tag, "推进");
        assert_eq!(got[0].tone, "purple");
        assert_eq!(got[0].label.chars().count(), 48);
        assert_eq!(got[0].prompt.chars().count(), 600);

        assert_eq!(got[1].tag.chars().count(), 12);
        assert_eq!(got[1].tone, "amber");
        assert_eq!(got[1].label, "补测边界与异常分支");

        assert_eq!(got[2].tag, "探讨");
        assert_eq!(got[2].tone, "blue");
        assert_eq!(got[2].label, "先对齐关键取舍");

        assert_eq!(got[3].tag, "土豆姐");
        assert_eq!(got[3].tone, "purple");
        assert_eq!(got[3].label, "借土豆姐视角挑红线");
    }

    #[test]
    fn sqlite_tab_suggestion_full_reads_legacy_and_multi_direction_rows() -> Result<()> {
        let store = Store::in_memory(Config::default())?;
        let scope = ScopeKey::new("local", "p-unit", "w-unit", "t-unit")?;

        upsert_tab_suggestion_tx(&store.db, &scope, 3, "  兼容旧版主建议  ")?;
        let raw_json: String = store.db.query_row(
            "SELECT evidence_ids_json FROM companion_observations WHERE kind='tab_suggestion'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(raw_json, json!({"text": "兼容旧版主建议"}).to_string());
        assert_eq!(
            read_tab_suggestion_full(&store.db, &scope)?,
            Some((3, "兼容旧版主建议".into(), Vec::new()))
        );

        let dirs = vec![TabDirection {
            tag: String::new(),
            tone: "invalid".into(),
            label: "跑完回归单测".into(),
            prompt: "请把关联回归单测全部跑通后输出简洁验收结论。".into(),
        }];
        upsert_tab_suggestion_with_directions_tx(&store.db, &scope, 4, "主建议四", &dirs)?;
        assert_eq!(
            read_tab_suggestion(&store.db, &scope)?,
            Some((4, "主建议四".into()))
        );
        let full = read_tab_suggestion_full(&store.db, &scope)?;
        assert_eq!(
            full,
            Some((
                4,
                "主建议四".into(),
                vec![TabDirection {
                    tag: "推进".into(),
                    tone: "green".into(),
                    label: "跑完回归单测".into(),
                    prompt: "请把关联回归单测全部跑通后输出简洁验收结论。".into(),
                }]
            ))
        );
        Ok(())
    }
}
