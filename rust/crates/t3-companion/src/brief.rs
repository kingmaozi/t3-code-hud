//! Project-scoped handoff. Readers never create a directory or a database.
use crate::{
    Config, Error, Kind, Polarity, Result, SessionVault,
    workspace::{WorkspaceSummary, clean_value},
};
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};
use t3_core::{SafePathGuard, T3Error, sha256_hex};

const FILE: &str = "PROJECT_BRIEF.json";
const MAX_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CtoMode {
    #[default]
    Milestone,
    Explore,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectBrief {
    pub schema_version: u32,
    #[serde(default)]
    pub cto_mode: CtoMode,
    pub updated_at_ms: i64,
    pub confirmed_rules: Vec<BriefRule>,
    pub open_gaps: Vec<BriefGap>,
    pub advisor_notes: Vec<AdvisorNote>,
    pub workspace_snapshot: Option<BriefWorkspaceSnapshot>,
    #[serde(default)]
    pub last_advisor_project_turns: usize,
    #[serde(default)]
    pub last_advisor_project_sessions: usize,
}
impl Default for ProjectBrief {
    fn default() -> Self {
        Self {
            schema_version: 1,
            cto_mode: CtoMode::default(),
            updated_at_ms: 0,
            confirmed_rules: vec![],
            open_gaps: vec![],
            advisor_notes: vec![],
            workspace_snapshot: None,
            last_advisor_project_turns: 0,
            last_advisor_project_sessions: 0,
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefRule {
    pub id: String,
    pub kind: Kind,
    pub polarity: Polarity,
    pub text: String,
    pub source_thread_id: String,
    pub promoted_at_ms: i64,
}
impl BriefRule {
    fn forbidden(&self) -> bool {
        self.kind == Kind::Prohibition || self.polarity == Polarity::Forbid
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefGap {
    pub id: String,
    pub text: String,
    pub source_thread_id: String,
    pub updated_at_ms: i64,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdvisorNote {
    pub id: String,
    pub trigger: String,
    pub summary: String,
    pub drift_detected: bool,
    pub memory_hygiene_needed: bool,
    pub next_suggestion: Option<String>,
    pub draft_prompt: Option<String>,
    pub created_at_ms: i64,
}
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefWorkspaceSnapshot {
    pub branch: Option<String>,
    pub head_short: Option<String>,
    pub dirty_files: usize,
    pub recent_commits: Vec<String>,
    pub tree: Vec<String>,
    pub plan_title: Option<String>,
    pub plan_completed: usize,
    pub plan_total: usize,
    pub plan_steps: Vec<String>,
    pub sibling_threads: usize,
}

pub fn project_brief_key(project_id: &str) -> Result<String> {
    if project_id.trim().is_empty() {
        return Err(Error::Invalid);
    }
    Ok(sha256_hex(&serde_json::to_vec(&("local", project_id))?))
}
fn directory(hub: &Path, key: &str) -> Result<PathBuf> {
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::Invalid);
    }
    Ok(hub.join("companion").join(key))
}
pub fn read_brief(hub: &Path, key: &str) -> Result<Option<ProjectBrief>> {
    let bytes = SafePathGuard::open_existing_dir_no_follow(&directory(hub, key)?)
        .and_then(|guard| guard.read_regular_limited(FILE, MAX_BYTES));
    let bytes = match bytes {
        Err(T3Error::Io(e)) if e.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let mut brief: ProjectBrief = serde_json::from_slice(&bytes)?;
    brief.normalize()?;
    Ok(Some(brief))
}
pub fn load_brief(hub: &Path, key: &str) -> Result<ProjectBrief> {
    Ok(read_brief(hub, key)?.unwrap_or_default())
}
impl ProjectBrief {
    fn normalize(&mut self) -> Result<()> {
        use std::cmp::Reverse;
        if self.schema_version != 1 {
            return Err(Error::Invalid);
        }
        self.confirmed_rules
            .sort_by_key(|r| (!r.forbidden(), Reverse(r.promoted_at_ms)));
        self.confirmed_rules.truncate(40);
        self.open_gaps.sort_by_key(|g| Reverse(g.updated_at_ms));
        self.open_gaps.truncate(20);
        self.advisor_notes.sort_by_key(|n| Reverse(n.created_at_ms));
        self.advisor_notes.truncate(3);
        for n in &mut self.advisor_notes {
            n.summary = n.summary.chars().take(1500).collect();
        }
        Ok(())
    }
    pub(crate) fn clean(&mut self, vault: &mut SessionVault) -> Result<()> {
        // Check complete strings before truncation, including prior notes after policy changes.
        for rule in &mut self.confirmed_rules {
            rule.text = vault.clean(&rule.text)?;
            rule.source_thread_id = vault.clean(&rule.source_thread_id)?;
            rule.id = vault.clean(&rule.id)?;
        }
        self.open_gaps = serde_json::from_value(clean_value(vault, &self.open_gaps)?)?;
        self.advisor_notes = serde_json::from_value(clean_value(vault, &self.advisor_notes)?)?;
        self.workspace_snapshot =
            serde_json::from_value(clean_value(vault, &self.workspace_snapshot)?)?;
        self.normalize()
    }
    pub(crate) fn persist(
        &mut self,
        hub: &Path,
        key: &str,
        vault: &mut SessionVault,
    ) -> Result<()> {
        self.clean(vault)?;
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Error::Invalid);
        }
        SafePathGuard::open_or_create_dir_no_follow(&directory(hub, key)?)?
            .atomic_write_0600(FILE, &bytes)?;
        Ok(())
    }
}
pub fn save_brief(hub: &Path, key: &str, brief: &ProjectBrief) -> Result<()> {
    let mut owned: ProjectBrief = serde_json::from_value(serde_json::to_value(brief)?)?;
    owned.persist(hub, key, &mut SessionVault::new(Config::default())?)
}

pub fn render_brief_markdown(brief: &ProjectBrief, live: Option<&WorkspaceSummary>) -> String {
    fn section(out: &mut String, title: &str, body: String, budget: usize) {
        out.push_str(&format!("\n## {title}\n"));
        if body.is_empty() {
            out.push_str("暂无\n")
        } else if body.len() > budget {
            out.push_str(&body[..body.floor_char_boundary(budget - 4)]);
            out.push_str("…\n");
        } else {
            out.push_str(&body);
        }
    }
    let mut out = String::from("# 项目交接单\n");
    let rules = brief
        .confirmed_rules
        .iter()
        .map(|r| {
            format!(
                "- {}{}\n",
                if r.forbidden() { "【禁止】" } else { "" },
                r.text
            )
        })
        .collect();
    section(&mut out, "老板核心红线与已确认需求", rules, 2100);
    let mut progress = String::new();
    let mut tree = String::new();
    let mut show = |branch: Option<&str>,
                    head: Option<&str>,
                    dirty: usize,
                    title: Option<&str>,
                    done: usize,
                    total: usize,
                    threads: usize| {
        progress = format!(
            "Git {} @ {}，改动 {dirty} 个文件，同项目其他会话 {threads}\n计划 {}（{done}/{total}）\n",
            branch.unwrap_or("未知"),
            head.unwrap_or("未知"),
            title.unwrap_or("暂无")
        );
    };
    if let Some(w) = live {
        show(
            w.branch.as_deref(),
            w.head_short.as_deref(),
            w.dirty_files,
            w.plan_title.as_deref(),
            w.plan_completed,
            w.plan_total,
            w.sibling_threads,
        );
    }
    if let Some(w) = &brief.workspace_snapshot {
        if live.is_none() {
            show(
                w.branch.as_deref(),
                w.head_short.as_deref(),
                w.dirty_files,
                w.plan_title.as_deref(),
                w.plan_completed,
                w.plan_total,
                w.sibling_threads,
            );
        }
        progress.push_str(&w.plan_steps.join("\n"));
        progress.push('\n');
        progress.push_str(&w.recent_commits.join("\n"));
        tree = w.tree.join("  ");
    }
    section(&mut out, "真实 Git 与计划进度", progress, 1250);
    section(
        &mut out,
        "待补漏项",
        brief
            .open_gaps
            .iter()
            .map(|g| format!("- {}\n", g.text))
            .collect(),
        700,
    );
    section(&mut out, "项目目录地图", tree, 750);
    section(
        &mut out,
        "外援最新诊断",
        brief
            .advisor_notes
            .first()
            .map(|n| {
                format!(
                    "{}\n{}",
                    n.summary,
                    n.next_suggestion.as_deref().unwrap_or_default()
                )
            })
            .unwrap_or_default(),
        1050,
    );
    out
}
