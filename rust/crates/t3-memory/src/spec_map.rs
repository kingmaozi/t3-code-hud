//! Stable, one-way project documentation. Shared and private projections have
//! separate roots. Neither MAP nor wiki is ever parsed as an input module.
use super::{
    MemoryVault,
    knowledge::{self, Fact},
};
use rusqlite::Connection;
use std::{collections::BTreeMap, path::Path};
use t3_core::{T3Result, normalize_space};
const MAX_MAP_BYTES: usize = 4096; // conservative byte-token upper bound
const MAX_MAP_CHARS: usize = 3200;

#[derive(Default)]
struct Summary {
    counts: BTreeMap<String, [usize; 3]>,
    redlines: Vec<String>,
}
impl Summary {
    fn add(&mut self, subsystem: &str, kind: &str, protected: bool, title: &str) {
        if !crate::schema::engineering::valid_name(subsystem)
            || t3_core::contains_secret(subsystem)
            || t3_core::contains_secret(title)
        {
            return;
        }
        let n = self.counts.entry(subsystem.to_owned()).or_default();
        n[match kind {
            "contract" => 0,
            "regression" => 1,
            _ => 2,
        }] += 1;
        if self.redlines.len() < 12 && (protected || kind == "contract") {
            let clean = normalize_space(title);
            self.redlines.push(clean.chars().take(96).collect());
        }
    }
    fn render(self) -> String {
        let mut map = String::from("# MAP.md\n## L0\n");
        let mut lines = 2;
        for title in self.redlines {
            let line = format!("- {title}\n");
            if map.len() + line.len() > 1500 {
                break;
            }
            map.push_str(&line);
            lines += 1;
        }
        map.push_str("## Subsystems\n| Subsystem | Contract | Regression | Decision | Wiki |\n|---|---:|---:|---:|---|\n");
        lines += 3;
        let mut chars = map.chars().count();
        for (s, [c, r, d]) in self.counts {
            let line = format!("| {s} | {c} | {r} | {d} | wiki/{s}.md |\n");
            chars += line.chars().count();
            if lines >= 150 || map.len() + line.len() > MAX_MAP_BYTES || chars > MAX_MAP_CHARS {
                break;
            }
            map.push_str(&line);
            lines += 1;
        }
        map
    }
}

/// Render the same prefix from a narrow read-only query. Do not hydrate bodies,
/// revision history, or edges at SessionStart, or trust user-edited projections.
pub(super) fn prefix(
    c: &Connection,
    clause: &str,
    args: &[rusqlite::types::Value],
) -> T3Result<String> {
    let mut summary = Summary::default();
    let source = crate::schema::read_source(c)?;
    let mut q=c.prepare_cached(&format!("SELECT subsystem,record_type,protected,title FROM {source} WHERE {clause} ORDER BY protected DESC,subsystem,record_type,title,id")).map_err(crate::schema::sqlite_err)?;
    let mut rows = q
        .query(rusqlite::params_from_iter(args))
        .map_err(crate::schema::sqlite_err)?;
    while let Some(row) = rows.next().map_err(crate::schema::sqlite_err)? {
        let field = |i| row.get::<_, String>(i).map_err(crate::schema::sqlite_err);
        summary.add(
            &field(0)?,
            &field(1)?,
            row.get(2).map_err(crate::schema::sqlite_err)?,
            &field(3)?,
        );
    }
    Ok(summary.render())
}

impl MemoryVault {
    pub(super) fn project_map(
        &self,
        c: &Connection,
        slug: &str,
        root: &Path,
        wid: &str,
    ) -> T3Result<()> {
        let mut facts = knowledge::load(c, slug, root, wid, false)?;
        let mut dir = Path::new("projects").join(slug);
        if !wid.is_empty() {
            dir = dir.join("_worktrees").join(wid);
            facts.retain(|f| f.worktree == wid);
        }
        let mut wiki: BTreeMap<&str, Vec<&Fact>> = BTreeMap::new();
        for f in &facts {
            wiki.entry(&f.subsystem).or_default().push(f);
        }
        let write = |path: &Path, body: &str| -> T3Result<()> {
            if self
                .vault_guard
                .read_regular_limited(path, body.len() as u64)
                .ok()
                .as_deref()
                != Some(body.as_bytes())
            {
                self.vault_guard.atomic_write_0600(path, body.as_bytes())?;
            }
            Ok(())
        };
        let mut summary = Summary::default();
        for f in &facts {
            summary.add(&f.subsystem, &f.record_type, f.protected, &f.title);
        }
        let map = summary.render();
        let manifest = dir.join("wiki/.generated.json");
        let old = self
            .vault_guard
            .read_regular_limited(&manifest, 1024 * 1024)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok())
            .unwrap_or_default();
        for s in old {
            if crate::schema::engineering::valid_name(&s) && !wiki.contains_key(s.as_str()) {
                let p = dir.join(format!("wiki/{s}.md"));
                if self
                    .vault_guard
                    .read_regular_limited(&p, 16 * 1024 * 1024)
                    .is_ok_and(|b| b.starts_with(b"<!-- t3-generated -->"))
                {
                    self.vault_guard.remove_file_safe(p)?;
                }
            }
        }
        for (s, items) in &wiki {
            let mut body = format!("<!-- t3-generated -->\n# {s}\n");
            for group in ["Contract", "Regression", "Decision"] {
                body.push_str(&format!("\n## {group}\n"));
                for f in items
                    .iter()
                    .filter(|f| f.record_type.eq_ignore_ascii_case(group))
                {
                    body.push_str(&format!(
                        "\n### [{}] {}\n\n{}\n",
                        f.evidence_state,
                        normalize_space(&f.title),
                        f.statement
                    ));
                    for a in &f.anchors {
                        body.push_str(&format!("\n- `{}`", a.path));
                        for extra in [&a.symbol, &a.test_ref, &a.content_sha, &a.commit]
                            .into_iter()
                            .flatten()
                        {
                            body.push_str(&format!(" `{extra}`"))
                        }
                    }
                    body.push('\n');
                }
            }
            write(&dir.join(format!("wiki/{s}.md")), &body)?;
        }
        write(
            &manifest,
            &serde_json::json!(wiki.keys().collect::<Vec<_>>()).to_string(),
        )?;
        write(&dir.join("MAP.md"), &map)
    }
}
