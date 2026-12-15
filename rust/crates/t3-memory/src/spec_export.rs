//! Read-only dependency closure and verifiability audit. File contents never
//! leave the checkout; exported source references carry relative paths and hashes.
use super::{
    MemoryVault, graph,
    knowledge::{self, Fact},
};
use crate::schema::{engineering::safe_path, sqlite_err};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use t3_core::{
    SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity, contains_secret, sha256_hex,
};
use t3_protocol::memory::ExportSpecRequest;

fn contracts(guard: &SafePathGuard) -> Vec<Value> {
    let mut paths = BTreeSet::new();
    for dir in [
        "",
        "api",
        "openapi",
        "schemas",
        "schema",
        "migrations",
        "db/migrations",
        "sql/migrations",
        "prisma/migrations",
    ] {
        let Ok(path) = guard.assert_no_symlink_segments(dir, false) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let n = name.to_ascii_lowercase();
            if matches!(
                n.as_str(),
                "cargo.toml"
                    | "package.json"
                    | "openapi.json"
                    | "openapi.yaml"
                    | "openapi.yml"
                    | "swagger.json"
                    | "schema.json"
                    | "schema.sql"
            ) || n.ends_with(".schema.json")
                || (dir.ends_with("migrations") && n.ends_with(".sql"))
                || (matches!(dir, "schemas" | "schema") && n.ends_with(".json"))
            {
                let rel = if dir.is_empty() {
                    name
                } else {
                    format!("{dir}/{name}")
                };
                if safe_path(&rel) && !contains_secret(&rel) {
                    paths.insert(rel);
                }
                if paths.len() > 128 {
                    paths.pop_last();
                }
            }
        }
    }
    paths
        .into_iter()
        .filter_map(|path| {
            let data = guard.read_regular_limited(&path, 2 * 1024 * 1024).ok()?;
            Some(json!({"path":path,"contentSha":sha256_hex(&data)}))
        })
        .collect()
}

fn probe(guard: &SafePathGuard, path: &str, symbol: Option<&str>, sha: Option<&str>) -> bool {
    if !safe_path(path) {
        return false;
    }
    let Ok(bytes) = guard.read_regular_limited(path, 2 * 1024 * 1024) else {
        return false;
    };
    !bytes.is_empty()
        && sha.is_none_or(|s| sha256_hex(&bytes).eq_ignore_ascii_case(s))
        && symbol
            .is_none_or(|s| !s.trim().is_empty() && String::from_utf8_lossy(&bytes).contains(s))
}

pub(super) struct Findings {
    pub reasons: BTreeSet<&'static str>,
    pub oracles: BTreeSet<String>,
}
pub(super) fn inspect(facts: &[Fact], guard: &SafePathGuard) -> BTreeMap<String, Findings> {
    let targets: BTreeSet<_> = facts
        .iter()
        .flat_map(|f| [f.id.as_str(), f.title.trim(), f.module.as_str()])
        .collect();
    let ids: BTreeSet<_> = facts.iter().map(|f| &f.id).collect();
    let conflicts: BTreeSet<_> = facts
        .iter()
        .flat_map(|f| {
            f.edges
                .iter()
                .filter(|(k, _)| k == "contradicts")
                .map(|(_, id)| id)
        })
        .collect();
    facts
        .iter()
        .map(|f| {
            let mut reasons = BTreeSet::new();
            let mut oracles = BTreeSet::new();
            if conflicts.contains(&f.id) || f.edges.iter().any(|(k, _)| k == "contradicts") {
                reasons.insert("conflict");
            }
            if f.edges
                .iter()
                .any(|(k, id)| k != "supersedes" && !ids.contains(id))
                || crate::extract_memory_links(&format!("{}\n{}", f.title, f.statement))
                    .iter()
                    .any(|s| !targets.contains(s.trim_start_matches('#').trim()))
            {
                reasons.insert("broken_link");
            }
            for a in &f.anchors {
                if !probe(
                    guard,
                    &a.path,
                    a.symbol.as_deref(),
                    a.content_sha.as_deref(),
                ) {
                    reasons.insert("drifted");
                } else if a
                    .path
                    .split('/')
                    .any(|s| matches!(s, "tests" | "test" | "__tests__"))
                    || [".test.", ".spec.", "_test.", "test_"]
                        .iter()
                        .any(|s| a.path.contains(s))
                {
                    oracles.insert(a.path.clone());
                }
                if let Some(test) = &a.test_ref {
                    let (path, sym) = test
                        .split_once('#')
                        .map_or((test.as_str(), None), |(p, s)| (p, Some(s)));
                    if probe(guard, path, sym, None) {
                        oracles.insert(test.clone());
                    } else {
                        reasons.insert("drifted");
                        reasons.insert("missing_oracle");
                    }
                }
            }
            if f.evidence_state != "verified" {
                reasons.insert(if f.evidence_state == "drifted" {
                    "drifted"
                } else {
                    "unverified"
                });
            }
            if f.vault_tier == "candidate" {
                reasons.insert("candidate");
            }
            (f.id.clone(), Findings { reasons, oracles })
        })
        .collect()
}

fn replayable(v: &Value) -> bool {
    let meaningful = |a: &Value| match a {
        Value::Null => false,
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::String(s) => !s.trim().is_empty(),
        _ => true,
    };
    v.get("trigger")
        .or_else(|| v.get("input"))
        .is_some_and(|v| v.is_object() || v.is_array())
        && v.get("expected")
            .or_else(|| v.get("assertions"))
            .or_else(|| v.get("oracle").filter(|o| o.is_object() || o.is_array()))
            .is_some_and(meaningful)
}

impl MemoryVault {
    pub fn export_spec(&self, req: &ExportSpecRequest) -> T3Result<Value> {
        self.export_spec_with_identity(&self.bind_identity(&req.project_root)?, req)
    }

    pub fn export_spec_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ExportSpecRequest,
    ) -> T3Result<Value> {
        let b = self.bind_from_verified_identity(identity, None)?;
        let facts = {
            let db = self.lock_db()?;
            let tx = db.conn().unchecked_transaction().map_err(sqlite_err)?;
            knowledge::load(
                &tx,
                &b.slug,
                &b.canonical_root,
                &b.worktree_id,
                req.include_candidates,
            )?
        };
        let components = graph::select(&facts, req)?;
        let selected: BTreeSet<_> = components.iter().flatten().copied().collect();
        let guard = SafePathGuard::new(&b.input_root)?;
        identity.verify_unchanged()?;
        let mut findings = inspect(&facts, &guard);
        let mut gaps = Vec::new();
        let mut items = Vec::new();
        let ids: BTreeSet<_> = facts.iter().map(|f| &f.id).collect();
        for f in facts
            .iter()
            .filter(|f| selected.contains(f.subsystem.as_str()))
        {
            let mut check = findings
                .remove(&f.id)
                .ok_or_else(|| T3Error::Other("missing coverage report".into()))?;
            let grade = if !check.reasons.is_empty() {
                "D"
            } else if replayable(&f.payload) {
                "A"
            } else if !check.oracles.is_empty() {
                check.reasons.insert("translate_oracle");
                "B"
            } else {
                check.reasons.insert("missing_assertion");
                "C"
            };
            if grade != "A" {
                gaps.push(json!({"id":f.id,"grade":grade,"reasons":check.reasons}));
            }
            let mut item = json!(f);
            if check.reasons.contains("drifted") {
                item["evidenceState"] = json!("drifted");
            }
            item["grade"] = json!(grade);
            item["testOracles"] = json!(check.oracles);
            item["edges"] = json!(
                f.edges
                    .iter()
                    .filter(|(_, id)| ids.contains(id))
                    .map(|(k, id)| json!({"relType":k,"dstId":id}))
                    .collect::<Vec<_>>()
            );
            items.push(item);
        }
        let sources = contracts(&guard);
        identity.verify_unchanged()?;
        Ok(
            json!({"ok":true,"components":components,"records":items,"contracts":sources,"coverageGaps":gaps}),
        )
    }
}
