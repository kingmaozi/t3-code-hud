//! Host-bound, read-only workspace evidence. Model paths never reach Git.
use crate::{
    Error, Result, ScopeKey,
    sync::{columns, latest_run_order},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ffi::OsString,
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime},
};
use t3_core::{SafePathGuard, sha256_hex};

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSummary {
    pub branch: Option<String>,
    pub head_short: Option<String>,
    pub dirty_files: usize,
    pub plan_title: Option<String>,
    pub plan_completed: usize,
    pub plan_total: usize,
    pub sibling_threads: usize,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectActivity {
    pub active_sessions: usize,
    pub total_human_turns: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceContext {
    pub tree: Vec<String>,
    pub docs: Vec<(String, String)>,
    pub git: Option<GitSnapshot>,
    // Bodies are separately merged into the bounded diff index.
    #[serde(skip)]
    pub auto_diffs: Map<String, Value>,
    pub plan: Option<PlanSnapshot>,
    pub sibling_threads: Vec<SiblingThread>,
    pub live_activity: Option<LiveActivity>,
    pub bloat_signals: BloatSignals,
    pub test_evidence: TestEvidence,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestEvidence {
    pub has_recent_test_tool: bool,
    pub note: String,
}

fn infer_test_evidence(activity: Option<&LiveActivity>) -> TestEvidence {
    const TEST_MARKERS: [&str; 13] = [
        "cargo test",
        "cargo clippy",
        "npm test",
        "pnpm test",
        "yarn test",
        "node --test",
        "pytest",
        "vitest",
        "jest",
        "go test",
        "rust-gate",
        "verify",
        "unit test",
    ];
    let has_recent_test_tool = activity.is_some_and(|act| {
        act.recent_items.iter().any(|item| {
            let ty = item.item_type.to_ascii_lowercase();
            let label = item.label.to_ascii_lowercase();
            TEST_MARKERS
                .iter()
                .any(|marker| ty.contains(marker) || label.contains(marker))
        })
    });
    let note = if has_recent_test_tool {
        "最近工具活动中观测到测试或验证相关记录，仍需核对真实输出结论。".to_owned()
    } else {
        "最近工具列表中未见显式测试工具记录；但工具列表缺失不能作为“未运行测试”的铁证，禁止据此武断指控未实测。"
            .to_owned()
    };
    TestEvidence {
        has_recent_test_tool,
        note,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveActivity {
    pub active_run_status: Option<String>,
    pub subagents: Vec<LiveSubagent>,
    pub recent_items: Vec<LiveTurnItem>,
}
#[derive(Serialize)]
pub struct LiveSubagent {
    pub title: String,
    pub status: String,
    pub provider: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveTurnItem {
    pub item_type: String,
    pub status: String,
    pub label: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BloatSignals {
    pub oversized_dirty_files: Vec<(String, usize)>,
    pub diff_churn_lines: usize,
    pub wiki_docs: Vec<String>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSnapshot {
    pub branch: Option<String>,
    pub head_short: Option<String>,
    pub status: Vec<String>,
    pub recent_commits: Vec<String>,
    pub diff_stat: String,
}

#[derive(Serialize)]
pub struct PlanSnapshot {
    pub title: String,
    pub completed: usize,
    pub total: usize,
    pub steps: Vec<PlanStep>,
}
#[derive(Serialize)]
pub struct PlanStep {
    pub text: String,
    pub status: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiblingThread {
    pub thread_id: String,
    pub title: String,
    pub updated_at: String,
    pub status: Option<String>,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectScanModule {
    pub path: String,
    pub file_count: usize,
    pub extensions: Vec<String>,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectScanSnapshot {
    pub modules: Vec<ProjectScanModule>,
    pub dirs: Vec<String>,
    pub scanned_files_count: usize,
    pub scanned_dirs_count: usize,
    pub doc_headings: Vec<String>,
    pub recent_commits: Vec<String>,
    pub plan_completed: usize,
    pub plan_total: usize,
    pub truncated: bool,
}

impl ProjectScanSnapshot {
    #[must_use]
    pub fn overall_completion_pct(&self) -> u64 {
        if self.plan_total > 0 {
            ((self.plan_completed as u128 * 100) / (self.plan_total as u128)).min(100) as u64
        } else {
            0
        }
    }

    #[must_use]
    pub fn digest(&self) -> String {
        let mut dirs = self.dirs.clone();
        dirs.sort();
        let mut modules = self.modules.clone();
        for m in &mut modules {
            m.extensions.sort();
        }
        modules.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.file_count.cmp(&b.file_count))
                .then_with(|| a.extensions.cmp(&b.extensions))
        });
        let mut doc_headings = self.doc_headings.clone();
        doc_headings.sort();
        let mut recent_commits = self.recent_commits.clone();
        recent_commits.sort();
        let bytes = serde_json::to_vec(&(
            dirs,
            modules,
            doc_headings,
            recent_commits,
            self.plan_completed,
            self.plan_total,
            self.scanned_files_count,
        ))
        .unwrap_or_default();
        sha256_hex(&bytes)
    }
}

fn is_binary_or_media_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "bmp"
            | "tiff"
            | "avif"
            | "heic"
            | "pdf"
            | "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "zst"
            | "7z"
            | "rar"
            | "mp3"
            | "mp4"
            | "mov"
            | "avi"
            | "mkv"
            | "wav"
            | "flac"
            | "ogg"
            | "webm"
            | "m4a"
            | "wasm"
            | "bin"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "a"
            | "o"
            | "lib"
            | "class"
            | "jar"
            | "pyc"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "eot"
            | "db"
            | "sqlite"
            | "sqlite3"
    )
}

pub struct Workspace<'a> {
    guard: SafePathGuard,
    scope: &'a ScopeKey,
    hub: &'a Path,
    state: &'a Path,
}
impl<'a> Workspace<'a> {
    pub fn local(scope: &'a ScopeKey, root: &Path, hub: &'a Path, state: &'a Path) -> Option<Self> {
        if scope.environment_id != "local" || !root.is_absolute() {
            return None;
        }
        Some(Self {
            guard: SafePathGuard::open_existing_dir_no_follow(root).ok()?,
            scope,
            hub,
            state,
        })
    }
    pub fn root(&self) -> &Path {
        self.guard.anchor()
    }
    pub fn summary(&self) -> WorkspaceSummary {
        self.summary_inner(true)
    }
    pub(crate) fn fleet_diff_hash(&self) -> String {
        if !still_bound(&self.guard) || resolve_git_dir(&self.guard).is_none() {
            return String::new();
        }
        let Some(git) = git_status(&self.guard) else {
            return String::new();
        };
        let bytes = serde_json::to_vec(&(
            git.snapshot.head_short,
            git.snapshot.branch,
            git.snapshot.status,
        ))
        .unwrap_or_default();
        sha256_hex(&bytes)
    }
    pub fn project_scan_snapshot(
        &self,
        plan_completed: usize,
        plan_total: usize,
    ) -> ProjectScanSnapshot {
        const MAX_VISITED_DIRS: usize = 200;
        const MAX_COUNTED_FILES: usize = 800;
        const MAX_SCAN_SNAPSHOT_BYTES: usize = 32 * 1024;

        if !still_bound(&self.guard) {
            return ProjectScanSnapshot {
                plan_completed,
                plan_total,
                ..ProjectScanSnapshot::default()
            };
        }

        let mut queue = VecDeque::new();
        queue.push_back((String::new(), 0usize));

        let mut scanned_dirs_count = 0usize;
        let mut scanned_files_count = 0usize;
        let mut truncated = false;
        let mut dirs = Vec::new();
        let mut module_map: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
        let mut readme_files = Vec::new();
        let mut docs_files = Vec::new();

        'bfs: while let Some((rel, depth)) = queue.pop_front() {
            if !rel.is_empty() {
                if scanned_dirs_count >= MAX_VISITED_DIRS {
                    truncated = true;
                    break;
                }
                scanned_dirs_count += 1;
                dirs.push(clip(&rel, 200).to_owned());
            }
            let Ok(entries) = list(&self.guard, &rel, 1025) else {
                continue;
            };
            if entries.len() > 1024 {
                truncated = true;
            }
            for entry in entries.into_iter().take(1024) {
                let is_dir = entry.ends_with('/');
                let clean_rel = entry.strip_suffix('/').unwrap_or(&entry);
                if clean_rel.is_empty()
                    || is_denied_rel_path(clean_rel)
                    || clean_rel.split('/').any(|part| part.starts_with('.'))
                {
                    continue;
                }
                if is_dir {
                    if depth < 3 {
                        queue.push_back((clean_rel.to_owned(), depth + 1));
                    }
                    continue;
                }

                let file_name = clean_rel.rsplit('/').next().unwrap_or(clean_rel);
                let ext_lower = Path::new(file_name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase);
                if let Some(ref ext) = ext_lower
                    && is_binary_or_media_ext(ext)
                {
                    continue;
                }

                if scanned_files_count >= MAX_COUNTED_FILES {
                    truncated = true;
                    break 'bfs;
                }
                scanned_files_count += 1;

                let parts: Vec<&str> = clean_rel.split('/').collect();
                let dir_parts = &parts[..parts.len().saturating_sub(1)];
                if let Some(&first) = dir_parts.first() {
                    let entry1 = module_map.entry(clip(first, 200).to_owned()).or_default();
                    entry1.0 += 1;
                    if let Some(ref ext) = ext_lower
                        && !ext.is_empty()
                        && ext.len() <= 24
                        && entry1.1.len() < 16
                    {
                        entry1.1.insert(ext.clone());
                    }
                    if let Some(&second) = dir_parts.get(1) {
                        let two = clip(&format!("{first}/{second}"), 200).to_owned();
                        let entry2 = module_map.entry(two).or_default();
                        entry2.0 += 1;
                        if let Some(ref ext) = ext_lower
                            && !ext.is_empty()
                            && ext.len() <= 24
                            && entry2.1.len() < 16
                        {
                            entry2.1.insert(ext.clone());
                        }
                    }
                }

                if depth == 0
                    && (clean_rel.eq_ignore_ascii_case("README.md")
                        || clean_rel.eq_ignore_ascii_case("README.zh-CN.md"))
                {
                    readme_files.push(clean_rel.to_owned());
                } else if depth <= 2
                    && (rel == "docs" || rel.starts_with("docs/"))
                    && clean_rel.to_ascii_lowercase().ends_with(".md")
                    && docs_files.len() < 24
                {
                    docs_files.push(clean_rel.to_owned());
                }
            }
        }

        dirs.sort();
        dirs.dedup();
        dirs.truncate(100);

        let modules: Vec<ProjectScanModule> = module_map
            .into_iter()
            .take(48)
            .map(|(path, (file_count, exts))| ProjectScanModule {
                path,
                file_count,
                extensions: exts.into_iter().collect(),
            })
            .collect();

        readme_files.sort();
        docs_files.sort();
        let mut doc_headings = Vec::new();
        'docs: for doc_path in readme_files.into_iter().chain(docs_files) {
            if doc_headings.len() >= 20 {
                break;
            }
            let Ok(text) = file_text(&self.guard, &doc_path) else {
                continue;
            };
            for line in clip(&text, 32768).lines() {
                let trimmed = line.trim();
                if trimmed.starts_with("# ") || trimmed.starts_with("## ") {
                    doc_headings.push(clip(trimmed, 160).to_owned());
                    if doc_headings.len() >= 20 {
                        break 'docs;
                    }
                }
            }
        }

        let recent_commits = if let Some(mut git) = git_status(&self.guard) {
            git.read_log(&self.guard);
            git.snapshot
                .recent_commits
                .into_iter()
                .take(10)
                .map(|s| clip(&s, 512).to_owned())
                .collect()
        } else {
            Vec::new()
        };

        let mut snapshot = ProjectScanSnapshot {
            modules,
            dirs,
            scanned_files_count,
            scanned_dirs_count,
            doc_headings,
            recent_commits,
            plan_completed,
            plan_total,
            truncated,
        };

        while serde_json::to_vec(&snapshot)
            .map(|b| b.len() > MAX_SCAN_SNAPSHOT_BYTES)
            .unwrap_or(false)
        {
            snapshot.truncated = true;
            if !snapshot.dirs.is_empty() {
                snapshot.dirs.pop();
            } else if !snapshot.modules.is_empty() {
                snapshot.modules.pop();
            } else if !snapshot.doc_headings.is_empty() {
                snapshot.doc_headings.pop();
            } else if !snapshot.recent_commits.is_empty() {
                snapshot.recent_commits.pop();
            } else {
                break;
            }
        }

        snapshot
    }
    pub(crate) fn summary_fresh(&self) -> WorkspaceSummary {
        self.summary_inner(false)
    }
    fn summary_inner(&self, use_git_cache: bool) -> WorkspaceSummary {
        if !still_bound(&self.guard) {
            return WorkspaceSummary::default();
        }
        let git = if use_git_cache {
            git_summary_cached(&self.guard)
        } else {
            git_summary_fresh(&self.guard)
        }
        .unwrap_or_default();
        let plan = self.plan();
        WorkspaceSummary {
            branch: git.branch,
            head_short: git.head_short,
            dirty_files: git.dirty,
            plan_completed: plan.as_ref().map_or(0, |p| p.completed),
            plan_total: plan.as_ref().map_or(0, |p| p.total),
            plan_title: plan.map(|p| p.title),
            sibling_threads: self.sibling_count().unwrap_or_default(),
        }
    }
    pub(crate) fn summary_cache_stamp(&self) -> Option<SummaryCacheStamp> {
        if !still_bound(&self.guard) {
            return None;
        }
        let mut wal_os = OsString::from(self.state.as_os_str());
        wal_os.push("-wal");
        let wal_path = PathBuf::from(wal_os);
        let mut plans = Vec::new();
        if let Ok(guard) = SafePathGuard::open_existing_dir_no_follow(&self.hub.join("task-plans"))
            && let Ok(entries) = fs::read_dir(guard.anchor())
        {
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if !name.ends_with(".json") || is_denied_rel_path(&name) {
                    continue;
                }
                let stamp = file_stamp(&guard.anchor().join(&name));
                plans.push((name, stamp));
            }
            plans.sort_by(|a, b| a.0.cmp(&b.0));
        }
        Some(SummaryCacheStamp {
            root_identity: (self.guard.dev(), self.guard.ino()),
            git: git_stamp(&self.guard),
            state_db: file_stamp(self.state),
            state_wal: file_stamp(&wal_path),
            plans,
        })
    }
    fn tree(&self) -> Result<Vec<String>> {
        let mut tree = Vec::new();
        for entry in list(&self.guard, "", 80)? {
            if tree.len() == 80 {
                break;
            }
            let dir = entry.strip_suffix('/');
            if let Some(dir) = dir {
                tree.push(entry.to_owned());
                if tree.len() < 80 {
                    tree.extend(list(&self.guard, dir, 80 - tree.len()).unwrap_or_default());
                }
            } else {
                tree.push(entry);
            }
        }
        Ok(tree)
    }
    pub(crate) fn brief_snapshot(
        &self,
    ) -> Result<(crate::brief::BriefWorkspaceSnapshot, Vec<String>)> {
        let mut git = git_status(&self.guard).unwrap_or_default();
        git.read_log(&self.guard);
        let plan = self.plan();
        Ok((
            crate::brief::BriefWorkspaceSnapshot {
                branch: git.snapshot.branch,
                head_short: git.snapshot.head_short,
                dirty_files: git.dirty,
                recent_commits: git.snapshot.recent_commits,
                tree: self.tree()?,
                plan_completed: plan.as_ref().map_or(0, |p| p.completed),
                plan_total: plan.as_ref().map_or(0, |p| p.total),
                plan_steps: plan
                    .as_ref()
                    .map(|p| {
                        p.steps
                            .iter()
                            .map(|s| format!("[{}] {}", s.status, s.text))
                            .collect()
                    })
                    .unwrap_or_default(),
                plan_title: plan.map(|p| p.title),
                sibling_threads: self.sibling_count().unwrap_or_default(),
            },
            git.snapshot.status,
        ))
    }
    pub(crate) fn oversized_dirty_files(&self, status: &[String]) -> Vec<(String, usize)> {
        status
            .iter()
            .filter_map(|entry| {
                let (_, path) = entry.split_once(' ')?;
                let lines = file_text(&self.guard, path).ok()?.lines().count();
                (lines > 500).then(|| (path.to_owned(), lines))
            })
            .take(8)
            .collect()
    }
    /// Each document gets space even when AGENTS.md alone exceeds the budget.
    pub(crate) fn advisor_docs(&self, vault: &mut crate::SessionVault) -> Result<String> {
        let wiki = list(&self.guard, "docs/architecture-wiki", 32)
            .unwrap_or_default()
            .into_iter()
            .filter(|path| !path.ends_with('/'))
            .collect::<Vec<_>>();
        let mut out = String::from("wiki_docs\n");
        for path in &wiki {
            let name = vault.clean(path)?;
            if out.len() + name.len() + 1 > 1024 {
                break;
            }
            out.push_str(&name);
            out.push('\n');
        }
        out.push_str("docs\n");
        let core = [
            "AGENTS.md",
            "README.md",
            "README.zh-CN.md",
            "docs/HANDOFF.md",
            "docs/architecture-wiki/INDEX.md",
        ];
        let children = wiki
            .iter()
            .map(String::as_str)
            .filter(|path| path.ends_with(".md") && !path.ends_with("/INDEX.md"))
            .take(3);
        let paths = core.into_iter().chain(children).collect::<Vec<_>>();
        for (i, path) in paths.iter().enumerate() {
            let Ok(text) = file_text(&self.guard, path) else {
                continue;
            };
            let budget = (8192 - out.len()) / (paths.len() - i);
            let header = format!("\n[{}]\n", vault.clean(path)?);
            if header.len() >= budget {
                continue;
            }
            out.push_str(&header);
            // Detect credentials on complete input, including matches spanning a cut.
            out.push_str(clip(&vault.clean(&text)?, budget - header.len()));
        }
        Ok(out)
    }
    pub fn context(&self) -> Result<WorkspaceContext> {
        let tree = self.tree()?;
        let mut auto_diffs = Map::new();
        let git = git_status(&self.guard).map(|g| {
            if let Some(stamp) = git_stamp(&self.guard) {
                store_git_summary_cache(
                    &self.guard,
                    stamp,
                    Some(GitSummary {
                        branch: g.snapshot.branch.clone(),
                        head_short: g.snapshot.head_short.clone(),
                        dirty: g.dirty,
                    }),
                );
            }
            g.details(&self.guard, &mut auto_diffs)
        });
        let oversized_dirty_files = git
            .as_ref()
            .map(|g| self.oversized_dirty_files(&g.status))
            .unwrap_or_default();
        let diff_churn_lines = auto_diffs
            .values()
            .filter_map(Value::as_str)
            .map(|patch| {
                // Inside a hunk, even "+++ " can be an actual added line.
                let mut in_hunk = false;
                patch
                    .lines()
                    .filter(|line| {
                        if line.starts_with("diff --git ") {
                            in_hunk = false;
                        } else if line.starts_with("@@ ") {
                            in_hunk = true;
                        }
                        in_hunk && line.starts_with(['+', '-'])
                    })
                    .count()
            })
            .sum();
        let wiki_docs = list(&self.guard, "docs/architecture-wiki", 12)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|path| {
                path.rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .collect();
        let live_activity = self.live_activity();
        let test_evidence = infer_test_evidence(live_activity.as_ref());
        Ok(WorkspaceContext {
            live_activity,
            bloat_signals: BloatSignals {
                oversized_dirty_files,
                diff_churn_lines,
                wiki_docs,
            },
            test_evidence,
            tree,
            docs: docs(&self.guard),
            git,
            auto_diffs,
            plan: self.plan(),
            sibling_threads: self.siblings().unwrap_or_default(),
        })
    }
    fn plan(&self) -> Option<PlanSnapshot> {
        let guard =
            SafePathGuard::open_existing_dir_no_follow(&self.hub.join("task-plans")).ok()?;
        let mut best = None;
        for entry in fs::read_dir(guard.anchor()).ok()?.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !name.ends_with(".json") || is_denied_rel_path(&name) {
                continue;
            }
            let Ok(bytes) = guard.read_regular_limited(&name, 1 << 20) else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let same_thread = v["threadId"] == self.scope.thread_id;
            if !same_thread {
                continue;
            }
            if !v["steps"].is_array()
                || v.get("environmentId").is_some_and(|id| id != "local")
                || v.get("projectId")
                    .is_some_and(|id| id != &self.scope.project_id)
                || match v["projectRoot"].as_str() {
                    Some(root) if !root.is_empty() => Path::new(root) != self.root(),
                    _ => false,
                }
            {
                continue;
            }
            let updated = v["updatedAt"]
                .as_str()
                .filter(|s| s.is_ascii())
                .and_then(t3_memory::time::parse_iso_to_epoch_ms)
                .or_else(|| v["updatedAt"].as_i64())
                .unwrap_or_default();
            let key = (updated, name);
            if best.as_ref().is_none_or(|(old, _)| key > *old) {
                best = Some((key, v));
            }
        }
        let (_, v) = best?;
        let steps = v["steps"].as_array()?;
        Some(PlanSnapshot {
            title: clip(v["title"].as_str().unwrap_or_default(), 512).into(),
            completed: steps
                .iter()
                .filter(|s| {
                    matches!(
                        s["status"].as_str(),
                        Some("completed" | "complete" | "done" | "finished" | "checked")
                    )
                })
                .count(),
            total: steps.len(),
            steps: steps
                .iter()
                .take(20)
                .filter_map(|s| {
                    Some(PlanStep {
                        text: clip(s["text"].as_str()?, 1024).into(),
                        status: clip(s["status"].as_str().unwrap_or("pending"), 64).into(),
                    })
                })
                .collect(),
        })
    }
    pub(crate) fn live_activity(&self) -> Option<LiveActivity> {
        let db = t3_telemetry::store::open_readonly_sqlite(self.state).ok()??;
        let thread = &self.scope.thread_id;
        let active_run_status = latest_run_order(&db).ok().flatten().and_then(|order| {
            let sql = format!(
                "SELECT status FROM orchestration_v2_projection_runs
                 WHERE thread_id=? ORDER BY {order} LIMIT 1"
            );
            indexed_rows(&db, thread, &sql, |r| r.get(0)).pop()
        });
        let subagents = indexed_rows(
            &db,
            thread,
            "SELECT status, provider, CASE WHEN json_valid(payload_json) THEN
               CASE WHEN json_type(payload_json,'$.title')='text'
               THEN substr(json_extract(payload_json,'$.title'),1,160) END END
             FROM orchestration_v2_projection_subagents WHERE thread_id=?
             ORDER BY started_at DESC, subagent_id DESC LIMIT 8",
            |r| {
                Ok(LiveSubagent {
                    title: clip(&r.get::<_, Option<String>>(2)?.unwrap_or_default(), 160).into(),
                    status: r.get(0)?,
                    provider: r.get(1)?,
                })
            },
        );
        // Extract only string labels. Never fetch work output or a full payload into Rust.
        let recent_items = indexed_rows(
            &db,
            thread,
            "SELECT type, status, CASE WHEN json_valid(payload_json) THEN substr(
               CASE WHEN json_type(payload_json,'$.title')='text' THEN json_extract(payload_json,'$.title')
                    WHEN json_type(payload_json,'$.toolName')='text' THEN json_extract(payload_json,'$.toolName')
                    WHEN json_type(payload_json,'$.summary')='text' THEN json_extract(payload_json,'$.summary')
                    WHEN json_type(payload_json,'$.command')='text' THEN json_extract(payload_json,'$.command')
               END,1,120) END
             FROM orchestration_v2_projection_turn_items WHERE thread_id=?
             ORDER BY ordinal DESC, turn_item_id DESC LIMIT 10",
            |r| {
                let label = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                Ok(LiveTurnItem {
                    item_type: r.get(0)?,
                    status: r.get(1)?,
                    label: clip(label.lines().next().unwrap_or_default(), 120).into(),
                })
            },
        );
        (active_run_status.is_some() || !subagents.is_empty() || !recent_items.is_empty())
            .then_some(LiveActivity {
                active_run_status,
                subagents,
                recent_items,
            })
    }
    fn sibling_count(&self) -> Result<usize> {
        let db =
            t3_telemetry::store::open_readonly_sqlite(self.state)?.ok_or(Error::Unavailable)?;
        let count: i64 = db.query_row(
            "SELECT COUNT(*)
             FROM orchestration_v2_projection_threads t
             WHERE t.project_id=?1 AND t.thread_id<>?2 AND t.deleted_at IS NULL AND t.archived_at IS NULL",
            [&self.scope.project_id, &self.scope.thread_id],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(count).map_err(|_| Error::Invalid)?.min(8))
    }
    fn siblings(&self) -> Result<Vec<SiblingThread>> {
        let db =
            t3_telemetry::store::open_readonly_sqlite(self.state)?.ok_or(Error::Unavailable)?;
        let status=latest_run_order(&db)?.map_or_else(||"NULL".into(),|order|format!(
            "(SELECT status FROM orchestration_v2_projection_runs r WHERE r.thread_id=t.thread_id ORDER BY {order} LIMIT 1)"
        ));
        let mut stmt=db.prepare(&format!(
            "SELECT t.thread_id, coalesce(t.title,''), coalesce(CAST(t.updated_at AS TEXT),''), {status}
            FROM orchestration_v2_projection_threads t
            WHERE t.project_id=?1 AND t.thread_id<>?2 AND t.deleted_at IS NULL AND t.archived_at IS NULL
            ORDER BY t.updated_at DESC, t.thread_id LIMIT 8"
        ))?;
        Ok(stmt
            .query_map([&self.scope.project_id, &self.scope.thread_id], |r| {
                Ok(SiblingThread {
                    thread_id: r.get(0)?,
                    title: clip(&r.get::<_, String>(1)?, 512).into(),
                    updated_at: r.get(2)?,
                    status: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub(crate) fn project_activity(&self) -> ProjectActivity {
        self.project_activity_inner().unwrap_or_default()
    }
    fn project_activity_inner(&self) -> Result<ProjectActivity> {
        if !still_bound(&self.guard) {
            return Ok(ProjectActivity::default());
        }
        let Some(db) = t3_telemetry::store::open_readonly_sqlite(self.state)? else {
            return Ok(ProjectActivity::default());
        };
        let thread_cols = columns(&db, "orchestration_v2_projection_threads")?;
        if !thread_cols.contains("thread_id") || !thread_cols.contains("project_id") {
            return Ok(ProjectActivity::default());
        }
        let mut thread_where = String::from("t.project_id=?1");
        if thread_cols.contains("deleted_at") {
            thread_where.push_str(" AND t.deleted_at IS NULL");
        }
        if thread_cols.contains("archived_at") {
            thread_where.push_str(" AND t.archived_at IS NULL");
        }
        let active_sessions: i64 = db.query_row(
            &format!(
                "SELECT COUNT(*) FROM orchestration_v2_projection_threads t WHERE {thread_where}"
            ),
            [&self.scope.project_id],
            |r| r.get(0),
        )?;
        let active_sessions = usize::try_from(active_sessions).map_err(|_| Error::Invalid)?;
        let msg_cols = columns(&db, "orchestration_v2_projection_messages")?;
        if !msg_cols.contains("thread_id") || !msg_cols.contains("role") {
            return Ok(ProjectActivity {
                active_sessions,
                total_human_turns: 0,
            });
        }
        let mut msg_where = String::from("m.role='user'");
        if msg_cols.contains("streaming") {
            msg_where.push_str(" AND COALESCE(m.streaming,0)=0");
        }
        if msg_cols.contains("deleted_at") {
            msg_where.push_str(" AND m.deleted_at IS NULL");
        }
        if msg_cols.contains("payload_json") {
            msg_where.push_str(
                " AND json_valid(m.payload_json)
                  AND json_type(m.payload_json)='object'
                  AND COALESCE(json_extract(m.payload_json,'$.streaming'),0)=0
                  AND COALESCE(json_extract(m.payload_json,'$.createdBy'),'user')='user'
                  AND COALESCE(json_extract(m.payload_json,'$.companionAuto'),0) NOT IN (1,'true')
                  AND COALESCE(json_extract(m.payload_json,'$.source'),'')<>'companion_auto'
                  AND COALESCE(json_extract(m.payload_json,'$.actor'),'')<>'companion_auto'
                  AND COALESCE(json_type(m.payload_json,'$.delegatedCompletion'),'null') IN ('null','false')
                  AND COALESCE(json_extract(m.payload_json,'$.deleted'),0)=0
                  AND COALESCE(json_extract(m.payload_json,'$.revoked'),0)=0
                  AND COALESCE(json_type(m.payload_json,'$.deletedAt'),'null')='null'",
            );
        }
        let total_human_turns: i64 = db.query_row(
            &format!(
                "SELECT COUNT(*)
                 FROM orchestration_v2_projection_messages m
                 INNER JOIN orchestration_v2_projection_threads t ON t.thread_id=m.thread_id
                 WHERE {thread_where} AND {msg_where}"
            ),
            [&self.scope.project_id],
            |r| r.get(0),
        )?;
        Ok(ProjectActivity {
            active_sessions,
            total_human_turns: usize::try_from(total_human_turns).map_err(|_| Error::Invalid)?,
        })
    }
}

// An older projection may lack a column or a thread index. Skip that source
// independently instead of scanning a potentially very large host table.
fn indexed_rows<T>(
    db: &rusqlite::Connection,
    thread: &str,
    sql: &str,
    decode: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Vec<T> {
    let plan = db.query_row(&format!("EXPLAIN QUERY PLAN {sql}"), [thread], |r| {
        r.get::<_, String>(3)
    });
    if !plan.is_ok_and(|detail| detail.starts_with("SEARCH ")) {
        return vec![];
    }
    db.prepare(sql)
        .and_then(|mut stmt| stmt.query_map([thread], decode)?.collect())
        .unwrap_or_default()
}

pub fn is_denied_rel_path(path: &str) -> bool {
    path.len() > 512
        || path.contains("..")
        || path.contains(['~', '\\', ':'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|part| {
            let s = part.to_ascii_lowercase();
            matches!(
                s.as_str(),
                "" | "."
                    | ".."
                    | ".git"
                    | "node_modules"
                    | "target"
                    | "dist"
                    | "build"
                    | ".next"
                    | ".nuxt"
                    | ".venv"
                    | "venv"
                    | "__pycache__"
                    | ".cache"
                    | ".turbo"
                    | ".env"
                    | ".npmrc"
                    | ".netrc"
                    | ".pypirc"
            ) || [".env.", "credentials", "secrets"]
                .iter()
                .any(|p| s.starts_with(p))
                || ["id_rsa", "id_ed25519", ".sqlite-", ".db-"]
                    .iter()
                    .any(|p| s.contains(p))
                || [
                    ".pem",
                    ".key",
                    ".p12",
                    ".pfx",
                    ".jks",
                    ".keystore",
                    ".sqlite",
                    ".db",
                ]
                .iter()
                .any(|p| s.ends_with(p))
                || s.contains("secret")
                    && [".json", ".yaml", ".yml", ".toml"]
                        .iter()
                        .any(|p| s.ends_with(p))
        })
}
fn clip(s: &str, n: usize) -> &str {
    &s[..s.floor_char_boundary(n.min(s.len()))]
}

fn file_text(guard: &SafePathGuard, rel: &str) -> Result<String> {
    if is_denied_rel_path(rel) {
        return Err(Error::Invalid);
    }
    let bytes = guard
        .read_regular_limited(rel, 2 << 20)
        .map_err(|_| Error::Invalid)?;
    if bytes.contains(&0) {
        return Err(Error::Invalid);
    }
    String::from_utf8(bytes).map_err(|_| Error::Invalid)
}
pub(crate) fn slice(text: &str, offset: usize, max_bytes: usize) -> Result<(String, bool)> {
    if offset > text.len() {
        return Err(Error::Invalid);
    }
    let tail = &text[text.ceil_char_boundary(offset)..];
    let chunk = clip(tail, max_bytes);
    Ok((chunk.into(), chunk.len() < tail.len()))
}
pub fn read_project_file(
    project_root: &Path,
    rel_path: &str,
    offset: usize,
    max_bytes: usize,
) -> Result<(String, bool)> {
    let guard = SafePathGuard::open_existing_dir_no_follow(project_root)?;
    slice(&file_text(&guard, rel_path)?, offset, max_bytes)
}
pub fn list_project_dir(project_root: &Path, rel_path: &str, limit: usize) -> Result<Vec<String>> {
    let guard = SafePathGuard::open_existing_dir_no_follow(project_root)?;
    list(&guard, rel_path, limit)
}
// std::fs::read_dir and Command::current_dir take paths rather than dirfds.
// Recheck their absolute pathname against the pinned guard before and after use.
fn still_bound(guard: &SafePathGuard) -> bool {
    SafePathGuard::open_existing_dir_no_follow(guard.anchor())
        .is_ok_and(|current| (current.dev(), current.ino()) == (guard.dev(), guard.ino()))
}
fn list(guard: &SafePathGuard, rel: &str, limit: usize) -> Result<Vec<String>> {
    if !still_bound(guard) || (!rel.is_empty() && is_denied_rel_path(rel)) {
        return Err(Error::Invalid);
    }
    let dir = Path::new(rel);
    let (_pin, dev, ino) = guard
        .open_verified_dir(dir, false)
        .map_err(|_| Error::Invalid)?;
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(guard.anchor().join(dir))?.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let mut path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if is_denied_rel_path(&path) {
            continue;
        }
        // Revalidate each returned name through the pinned root, even if a
        // directory was replaced during enumeration.
        if guard.open_verified_dir(Path::new(&path), false).is_ok() {
            path.push('/');
        } else if guard.open_regular_nofollow(&path).is_err() {
            continue;
        }
        names.insert(path);
        if names.len() > limit {
            names.pop_last();
        }
    }
    let (_, after_dev, after_ino) = guard.open_verified_dir(dir, false)?;
    if !still_bound(guard) || (dev, ino) != (after_dev, after_ino) {
        return Err(Error::Invalid);
    }
    Ok(names.into_iter().collect())
}

fn docs(guard: &SafePathGuard) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut remaining = 4096;
    for name in [
        "AGENTS.md",
        "CLAUDE.md",
        "README.md",
        "README.zh-CN.md",
        "docs/HANDOFF.md",
        "docs/architecture-wiki/INDEX.md",
        "package.json",
        "Cargo.toml",
    ] {
        if remaining <= name.len() {
            break;
        }
        let Ok(mut text) = file_text(guard, name) else {
            continue;
        };
        if name == "package.json" {
            let Ok(Value::Object(mut obj)) = serde_json::from_str(&text) else {
                continue;
            };
            obj.retain(|key, _| matches!(key.as_str(), "name" | "version" | "scripts"));
            text = Value::Object(obj).to_string();
        } else if name == "Cargo.toml" {
            text = cargo_summary(&text);
        }
        let excerpt = clip(&text, remaining - name.len());
        if !excerpt.is_empty() {
            remaining -= name.len() + excerpt.len();
            out.push((name.into(), excerpt.into()));
        }
    }
    out
}
// Only include simple manifest declarations. Do not copy dependency or tool sections.
fn cargo_summary(text: &str) -> String {
    let mut section = "";
    let mut lines = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
            if matches!(section, "[workspace]" | "[package]" | "[workspace.package]") {
                lines.push(line);
            }
        } else if let Some((key, _)) = line.split_once('=') {
            let keep = match section {
                "[workspace]" => matches!(key.trim(), "members" | "resolver" | "default-members"),
                "[package]" | "[workspace.package]" => matches!(
                    key.trim(),
                    "name"
                        | "version"
                        | "edition"
                        | "rust-version"
                        | "version.workspace"
                        | "edition.workspace"
                ),
                _ => false,
            };
            if keep {
                lines.push(line);
            }
        }
    }
    lines.join("\n")
}

const SUMMARY_TIMEOUT: Duration = Duration::from_millis(1500);
const DIFF_TIMEOUT: Duration = Duration::from_secs(2);
const DIFF_LIMIT: usize = 16 << 10;
const GIT_SUMMARY_CACHE_TTL: Duration = Duration::from_secs(3);
const GIT_SUMMARY_CACHE_MAX_ENTRIES: usize = 64;

type FileStamp = (u64, u64, Option<SystemTime>);

#[derive(Clone, PartialEq, Eq)]
struct GitStamp {
    git_entry: Option<FileStamp>,
    head: Option<FileStamp>,
    head_ref: Option<FileStamp>,
    index: Option<FileStamp>,
    logs_head: Option<FileStamp>,
    root_dir: Option<FileStamp>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SummaryCacheStamp {
    root_identity: (u64, u64),
    git: Option<GitStamp>,
    state_db: Option<FileStamp>,
    state_wal: Option<FileStamp>,
    plans: Vec<(String, Option<FileStamp>)>,
}

#[derive(Clone, Default)]
struct GitSummary {
    branch: Option<String>,
    head_short: Option<String>,
    dirty: usize,
}

type GitCacheKey = (u64, u64, PathBuf);

struct GitCacheEntry {
    cached_at: Instant,
    stamp: GitStamp,
    summary: Option<GitSummary>,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    Some((meta.ino(), meta.len(), meta.modified().ok()))
}

fn resolve_git_dir(guard: &SafePathGuard) -> Option<PathBuf> {
    if !still_bound(guard) || guard.assert_no_symlink_segments(".git", false).is_err() {
        return None;
    }
    if guard.open_verified_dir(Path::new(".git"), false).is_ok() {
        return Some(guard.anchor().join(".git"));
    }
    if guard.open_regular_nofollow(".git").is_ok() {
        let bytes = guard.read_regular_limited(".git", 4096).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let raw = text.lines().next()?.trim().strip_prefix("gitdir:")?.trim();
        if raw.is_empty() {
            return None;
        }
        let target = Path::new(raw);
        let resolved = if target.is_absolute() {
            target.to_path_buf()
        } else {
            guard.anchor().join(target)
        };
        return Some(resolved);
    }
    None
}

fn head_ref_stamp(git_dir: &Path) -> Option<FileStamp> {
    let head_path = git_dir.join("HEAD");
    let mut file = fs::File::open(&head_path).ok()?;
    let mut buf = [0u8; 256];
    let n = file.read(&mut buf).ok()?;
    let line = std::str::from_utf8(&buf[..n]).ok()?.lines().next()?.trim();
    let rel = line.strip_prefix("ref:")?.trim();
    if rel.is_empty() || rel.contains("..") || Path::new(rel).is_absolute() {
        return None;
    }
    file_stamp(&git_dir.join(rel))
}

fn git_stamp(guard: &SafePathGuard) -> Option<GitStamp> {
    let git_dir = resolve_git_dir(guard)?;
    Some(GitStamp {
        git_entry: file_stamp(&guard.anchor().join(".git")),
        head: file_stamp(&git_dir.join("HEAD")),
        head_ref: head_ref_stamp(&git_dir),
        index: file_stamp(&git_dir.join("index")),
        logs_head: file_stamp(&git_dir.join("logs").join("HEAD")),
        root_dir: file_stamp(guard.anchor()),
    })
}

fn git_summary_cache() -> &'static Mutex<HashMap<GitCacheKey, GitCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<GitCacheKey, GitCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_git_summary_cache(guard: &SafePathGuard, stamp: GitStamp, summary: Option<GitSummary>) {
    let key = (guard.dev(), guard.ino(), guard.anchor().to_path_buf());
    if let Ok(mut cache) = git_summary_cache().lock() {
        if cache.len() >= GIT_SUMMARY_CACHE_MAX_ENTRIES && !cache.contains_key(&key) {
            cache.retain(|_, v| v.cached_at.elapsed() < GIT_SUMMARY_CACHE_TTL);
            if cache.len() >= GIT_SUMMARY_CACHE_MAX_ENTRIES
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, v)| v.cached_at)
                    .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            key,
            GitCacheEntry {
                cached_at: Instant::now(),
                stamp,
                summary,
            },
        );
    }
}

fn git_summary_fresh(guard: &SafePathGuard) -> Option<GitSummary> {
    let summary = git_status(guard).map(|g| GitSummary {
        branch: g.snapshot.branch,
        head_short: g.snapshot.head_short,
        dirty: g.dirty,
    });
    if let Some(stamp) = git_stamp(guard) {
        store_git_summary_cache(guard, stamp, summary.clone());
    }
    summary
}

fn git_summary_cached(guard: &SafePathGuard) -> Option<GitSummary> {
    let stamp = git_stamp(guard)?;
    let key = (guard.dev(), guard.ino(), guard.anchor().to_path_buf());
    if let Ok(cache) = git_summary_cache().lock()
        && let Some(entry) = cache.get(&key)
        && entry.cached_at.elapsed() < GIT_SUMMARY_CACHE_TTL
        && entry.stamp == stamp
    {
        return entry.summary.clone();
    }
    git_summary_fresh(guard)
}

fn drain(mut pipe: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.by_ref().take(limit as u64).read_to_end(&mut bytes)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(bytes)
}
fn run_git(
    root: &SafePathGuard,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if !still_bound(root) || root.assert_no_symlink_segments(".git", false).is_err() {
        return None;
    }
    let start = Instant::now();
    let mut child = Command::new("git")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .current_dir(root.anchor())
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--literal-pathspecs",
            "--git-dir=.git",
            "--work-tree=.",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotepath=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "color.ui=false",
            "-c",
            "log.showSignature=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let result = (|| {
        let stdout = child.stdout.take()?;
        let stderr = child.stderr.take()?;
        let out = thread::Builder::new()
            .spawn(move || drain(stdout, max_bytes))
            .ok()?;
        let err = thread::Builder::new()
            .spawn(move || drain(stderr, 4096))
            .ok()?;
        while start.elapsed() < timeout {
            if out.is_finished()
                && err.is_finished()
                && let Some(status) = child.try_wait().ok()?
            {
                err.join().ok()?.ok()?;
                return status.success().then(|| out.join().ok()?.ok()).flatten();
            }
            thread::sleep(Duration::from_millis(4));
        }
        None
    })();
    if result.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result.filter(|_| still_bound(root) && root.assert_no_symlink_segments(".git", false).is_ok())
}

#[derive(Default)]
struct GitStatus {
    snapshot: GitSnapshot,
    dirty: usize,
    tracked: Vec<String>,
}
fn git_status(guard: &SafePathGuard) -> Option<GitStatus> {
    // Never implicitly discover a repository in a parent directory. Linked
    // worktrees use a regular .git file instead of a directory.
    if guard.open_verified_dir(Path::new(".git"), false).is_err()
        && guard.open_regular_nofollow(".git").is_err()
    {
        return None;
    }
    let started = Instant::now();
    // Git status can execute repository-defined clean filters even for a read.
    let keys = run_git(
        guard,
        &["config", "--name-only", "--list", "-z"],
        SUMMARY_TIMEOUT,
        65536,
    )?;
    if keys.len() == 65536
        || keys.split(|b| *b == 0).any(|k| {
            k.starts_with(b"filter.") && (k.ends_with(b".clean") || k.ends_with(b".process"))
        })
    {
        return None;
    }
    let bytes = run_git(
        guard,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-renames",
            "--ignore-submodules=all",
            "--untracked-files=all",
            "-z",
        ],
        SUMMARY_TIMEOUT.checked_sub(started.elapsed())?,
        1 << 20,
    )?;
    let mut git = GitStatus::default();
    for record in bytes.split_inclusive(|b| *b == 0) {
        let Some(line) = record
            .strip_suffix(&[0])
            .and_then(|b| std::str::from_utf8(b).ok())
        else {
            continue;
        };
        if let Some(branch) = line.strip_prefix("# branch.head ") {
            git.snapshot.branch = Some(clip(branch, 256).into());
            continue;
        }
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            git.snapshot.head_short = oid
                .get(..7)
                .filter(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_owned);
            continue;
        }
        let (status, path) = if let Some(path) = line.strip_prefix("? ") {
            ("??", path)
        } else {
            let n = match line.as_bytes().first() {
                Some(b'1') => 9,
                Some(b'u') => 11,
                _ => continue,
            };
            let parts: Vec<_> = line.splitn(n, ' ').collect();
            if parts.len() != n || parts[3..6].contains(&"120000") {
                continue;
            }
            (parts[1], parts[n - 1])
        };
        if is_denied_rel_path(path) {
            continue;
        }
        if guard.open_regular_nofollow(path).is_err()
            && !(status.contains('D') && guard.assert_no_symlink_segments(path, true).is_ok())
        {
            continue;
        }
        git.dirty += 1;
        if git.snapshot.status.len() < 60 {
            git.snapshot.status.push(format!("{status} {path}"));
        }
        if status != "??" && git.tracked.len() < 32 {
            git.tracked.push(path.into());
        }
    }
    Some(git)
}
impl GitStatus {
    fn read_log(&mut self, root: &SafePathGuard) {
        let head = self.snapshot.head_short.is_some();
        if head
            && let Some(log) = run_git(
                root,
                &[
                    "log",
                    "-n",
                    "8",
                    "--oneline",
                    "--no-decorate",
                    "--no-show-signature",
                ],
                SUMMARY_TIMEOUT,
                32768,
            )
            && let Ok(log) = String::from_utf8(log)
        {
            self.snapshot.recent_commits =
                log.lines().take(8).map(|s| clip(s, 512).into()).collect();
        }
    }
    fn details(mut self, root: &SafePathGuard, diffs: &mut Map<String, Value>) -> GitSnapshot {
        self.read_log(root);
        let head = self.snapshot.head_short.is_some();
        if self.tracked.is_empty() {
            return self.snapshot;
        }
        // Limit both the stat and patches to vetted literal paths. Disable
        // external drivers, text conversion, rename detection and submodules.
        let start = Instant::now();
        let modes: &[&str] = if head { &["HEAD"] } else { &["--cached", ""] };
        let diff = |mode: &str, stat: bool, paths: &[&str], limit: usize| {
            let mut args = vec![
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=all",
            ];
            if stat {
                args.push("--stat");
            }
            if !mode.is_empty() {
                args.push(mode);
            }
            args.push("--");
            args.extend_from_slice(paths);
            run_git(
                root,
                &args,
                DIFF_TIMEOUT.checked_sub(start.elapsed())?,
                limit,
            )
        };
        let paths = self.tracked.iter().map(String::as_str).collect::<Vec<_>>();
        for mode in modes {
            if let Some(stat) =
                diff(mode, true, &paths, 8192).and_then(|b| String::from_utf8(b).ok())
            {
                self.snapshot.diff_stat.push_str(&stat);
            }
        }
        for path in self.tracked {
            let mut patch = String::new();
            for mode in modes {
                let Some(bytes) = diff(mode, false, &[&path], DIFF_LIMIT + 4) else {
                    patch.clear();
                    break;
                };
                let text = match std::str::from_utf8(&bytes) {
                    Ok(s) => Some(s),
                    Err(e) if e.error_len().is_none() && bytes.len() > DIFF_LIMIT => {
                        std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()
                    }
                    Err(_) => None,
                };
                let Some(s) = text.filter(|s| {
                    !s.contains('\0') && !s.lines().any(|l| l.starts_with("Binary files "))
                }) else {
                    patch = "[skipped: binary or non-UTF-8]".into();
                    break;
                };
                patch.push_str(clip(s, DIFF_LIMIT - patch.len()));
                if patch.len() >= DIFF_LIMIT {
                    break;
                }
            }
            if !patch.is_empty() {
                diffs.insert(path, Value::String(patch));
            }
        }
        self.snapshot
    }
}

// Scan individual strings before JSON escaping can hide delimiters from Magpie.
pub(crate) fn clean_value(vault: &mut crate::SessionVault, data: impl Serialize) -> Result<Value> {
    fn visit(vault: &mut crate::SessionVault, value: &mut Value) -> Result<()> {
        match value {
            Value::String(s) => *s = vault.clean(s)?,
            Value::Array(a) => {
                for item in a {
                    visit(vault, item)?;
                }
            }
            Value::Object(o) => {
                for item in o.values_mut() {
                    visit(vault, item)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut value = serde_json::to_value(data)?;
    visit(vault, &mut value)?;
    Ok(value)
}

#[test]
fn project_activity_excludes_companion_auto_across_sessions() -> Result<()> {
    let root = std::env::temp_dir()
        .canonicalize()?
        .join(format!("companion-activity-{}", std::process::id()));
    fs::create_dir(&root)?;
    let state = root.join("projection.sqlite");
    rusqlite::Connection::open(&state)?.execute_batch(
        r#"CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT,project_id TEXT) STRICT;
           INSERT INTO orchestration_v2_projection_threads VALUES ('a','p'),('b','p');
           CREATE TABLE orchestration_v2_projection_messages(thread_id TEXT,role TEXT,payload_json TEXT) STRICT;
           INSERT INTO orchestration_v2_projection_messages VALUES
             ('a','user','{"text":"human"}'),
             ('b','user','{"text":"human","createdBy":"user","companionAuto":false}'),
             ('a','user','{"text":"auto","companionAuto":true}'),
             ('b','user','{"companionAuto":"true"}'),
             ('b','user','{"companionAuto":1}'),
             ('b','user','{"source":"companion_auto"}'),
             ('b','user','{"actor":"companion_auto"}'),
             ('b','user','{"createdBy":"companion"}');"#,
    )?;
    let scope = ScopeKey::new("local", "p", "w", "a")?;
    let activity = Workspace::local(&scope, &root, &root, &state)
        .ok_or(Error::Invalid)?
        .project_activity_inner()?;
    fs::remove_file(state)?;
    fs::remove_dir(root)?;
    assert_eq!(activity.active_sessions, 2);
    assert_eq!(activity.total_human_turns, 2);
    Ok(())
}
