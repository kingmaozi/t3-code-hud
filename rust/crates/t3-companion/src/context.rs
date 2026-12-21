//! Only the host decides which private layers enter an inference.
use crate::{
    store::v3::{Session, card},
    *,
};
use serde_json::{Value, json};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Manual,
    Supervision,
    Execution,
}
fn boundary(s: &str, n: usize, tail: bool) -> usize {
    let mut n = if tail {
        s.ceil_char_boundary(n)
    } else {
        s.floor_char_boundary(n)
    };
    let from = s.ceil_char_boundary(n.saturating_sub(64));
    let to = s.ceil_char_boundary((n + 1).min(s.len()));
    if let Some(i) = s[from..to].rfind("{{") {
        let start = from + i;
        if let Some(j) = s[start..]
            .find("}}")
            .filter(|j| *j < 64 && start + j + 2 > n)
        {
            n = if tail { start + j + 2 } else { start };
        }
    }
    n
}
pub(crate) fn clip(s: &str, max: usize, head: usize) -> String {
    if s.len() <= max {
        return s.into();
    }
    if max < 3 {
        return String::new();
    }
    let h = (max - 3) * head / 100;
    let a = boundary(s, h, false);
    let b = boundary(s, s.len() - (max - 3 - h), true);
    format!("{}…{}", &s[..a], &s[b..])
}
fn history(db: &mut Store, scope: &ScopeKey) -> Result<Value> {
    let pairs = if scope.environment_id == "local" {
        db.db
            .prepare(
                "SELECT user_text,assistant_text FROM companion_exchanges \
                 WHERE json_valid(scope_key)=1 \
                   AND json_extract(scope_key,'$[0]')='local' \
                   AND json_extract(scope_key,'$[1]')=?1 \
                   AND trim(user_text)<>'' AND trim(assistant_text)<>'' \
                 ORDER BY id DESC LIMIT 10",
            )?
            .query_map([&scope.project_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        db.db
            .prepare(
                "SELECT user_text,assistant_text FROM companion_exchanges \
                 WHERE scope_key=?1 \
                   AND trim(user_text)<>'' AND trim(assistant_text)<>'' \
                 ORDER BY id DESC LIMIT 10",
            )?
            .query_map([scope.canonical()?], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut filtered = Vec::with_capacity(pairs.len());
    for (user, answer) in pairs.into_iter().rev() {
        if store::v3::is_forgotten_in_project_with_store(db, scope, &user)?
            || store::v3::is_forgotten_in_project_with_store(db, scope, &answer)?
        {
            continue;
        }
        filtered.push((user, answer));
    }
    let mut cleaned_pairs = Vec::with_capacity(filtered.len());
    {
        let vault = db.session(scope)?;
        for (user, answer) in filtered {
            cleaned_pairs.push((vault.clean(&user)?, vault.clean(&answer)?));
        }
    }
    let mut rows = vec![];
    for (user, answer) in cleaned_pairs {
        if store::v3::is_forgotten_in_project_with_store(db, scope, &user)?
            || store::v3::is_forgotten_in_project_with_store(db, scope, &answer)?
        {
            continue;
        }
        for (role, text) in [("user", user), ("assistant", answer)] {
            rows.push(json!({"role":role,"text":text}));
        }
    }
    let mut limit = 32768;
    while serde_json::to_vec(&rows)?.len() > 32768 {
        limit = limit * 3 / 4;
        for row in &mut rows {
            row["text"] = json!(clip(row["text"].as_str().ok_or(Error::Invalid)?, limit, 40));
        }
    }
    Ok(Value::Array(rows))
}
pub(crate) fn attach(
    data: &mut Value,
    db: &mut Store,
    scope: &ScopeKey,
    purpose: Purpose,
    intent: Option<&str>,
) -> Result<()> {
    if purpose == Purpose::Execution {
        return Ok(());
    }
    let session = Session::read(&db.db, scope)?;
    data["strategy"] = card(&db.db, scope)?;
    data["lockedConstraints"] = session.locked;
    data["workingState"] = session.working;
    if purpose == Purpose::Manual {
        let grill = grill::normalize_value(&session.grill)?;
        data["grillState"] = json!({
            "step": grill["step"],
            "grillRevision": grill["grillRevision"],
            "reframe": grill["reframe"],
            "currentQuestion": grill["currentQuestion"],
            "decisions": grill["decisions"],
            "spec": grill["spec"],
        });
        if let Some(intent) = intent {
            data["intent"] = json!(intent);
        }
        let h = history(db, scope)?;
        if h.as_array().is_some_and(|a| !a.is_empty()) {
            data["chatHistory"] = h;
        }
    }
    Ok(())
}
