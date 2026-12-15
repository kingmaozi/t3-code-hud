#[path = "mirror.rs"]
mod mirror;

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use t3_core::{SafePathGuard, T3Error, T3Result};

use super::agy_brain::{infer_steps_from_subagents, read_agy_brain};
use super::lock::MAX_PLAN_BYTES;
use super::parse::{
    compute_progress, is_valid_plan_filename, normalize_step_status, plan_revision, same_project,
    validate_plan_input,
};
use super::sqlite::{
    lookup_thread_workspace_root, read_t3_native_plan, read_t3_subagents,
    read_t3_thread_deliverables, read_thread_native_ids, resolve_current_thread,
};
use super::types::{
    ArtifactScopeResult, BoardArtifact, BoardQuery, BoardSnapshot, LoadedHubPlan, PlanCandidate,
    PlanStep, SubagentSummary, TaskBoardConfig,
};

fn merge_artifacts(agy: Vec<BoardArtifact>, workspace: Vec<BoardArtifact>) -> Vec<BoardArtifact> {
    let mut positions = HashMap::<String, usize>::new();
    let mut merged = Vec::<BoardArtifact>::new();
    // Keep the project-bound identity when both sources describe the same file.
    for item in workspace.into_iter().chain(agy) {
        if let Some(&i) = positions.get(&item.path) {
            let existing = &mut merged[i];
            if existing.summary.is_empty() {
                existing.summary = item.summary;
            }
            if item.updated_at > existing.updated_at {
                existing.updated_at = item.updated_at;
            }
        } else {
            positions.insert(item.path.clone(), merged.len());
            merged.push(item);
        }
    }
    merged.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    merged
}

/// Control-plane Task Board service (`board:get`, `board:update`, `board:clear`).
#[derive(Debug, Clone)]
pub struct TaskBoard {
    config: TaskBoardConfig,
    mirrors: std::sync::Arc<mirror::MirrorQueue>,
}

impl TaskBoard {
    /// Creates a new [`TaskBoard`] from the given configuration.
    #[must_use]
    pub fn new(config: TaskBoardConfig) -> Self {
        Self {
            config,
            mirrors: Default::default(),
        }
    }

    /// Returns a reference to the board configuration.
    #[must_use]
    pub fn config(&self) -> &TaskBoardConfig {
        &self.config
    }

    pub(super) fn now_ms(&self) -> u64 {
        (self.config.clock)()
    }

    pub(super) fn ensure_plans_guard(&self, create: bool) -> T3Result<SafePathGuard> {
        let dir = &self.config.hub_plans_dir;
        if create && !dir.exists() {
            fs::create_dir_all(dir)?;
        }
        if dir.exists() {
            let meta = fs::symlink_metadata(dir)?;
            if meta.file_type().is_symlink() {
                return Err(T3Error::SymlinkEscape { path: dir.clone() });
            }
            SafePathGuard::new(dir)
        } else {
            // Ensure parent exists or return empty guard error handled by caller.
            Err(T3Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "plans store does not exist",
            )))
        }
    }

    pub(super) fn list_hub_plans(&self, guard: &SafePathGuard) -> T3Result<Vec<LoadedHubPlan>> {
        let mut out = Vec::new();
        let entries = fs::read_dir(guard.anchor())?;
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !is_valid_plan_filename(&file_name) {
                continue;
            }
            let Ok(bytes) =
                guard.read_regular_limited(Path::new(&file_name), MAX_PLAN_BYTES as u64)
            else {
                continue;
            };
            let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if !data.get("steps").is_some_and(Value::is_array) {
                continue;
            }
            let thread_id = data
                .get("threadId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let project_root = data
                .get("projectRoot")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let updated_at = data
                .get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            out.push(LoadedHubPlan {
                file_name,
                data,
                thread_id,
                project_root,
                updated_at,
            });
        }
        Ok(out)
    }

    pub(super) fn match_hub_plans<'a>(
        plans: &'a [LoadedHubPlan],
        thread_id: Option<&str>,
        project_root: Option<&str>,
    ) -> Vec<&'a LoadedHubPlan> {
        let tid = thread_id.unwrap_or("");
        let root = project_root.unwrap_or("");
        if !tid.is_empty() {
            if tid == "__NEW__" {
                plans
                    .iter()
                    .filter(|p| {
                        p.thread_id == tid
                            && if !root.is_empty() {
                                same_project(&p.project_root, root)
                            } else {
                                p.project_root.is_empty()
                            }
                    })
                    .collect()
            } else {
                plans
                    .iter()
                    .filter(|p| {
                        p.thread_id == tid
                            && if !root.is_empty() {
                                !p.project_root.is_empty() && same_project(&p.project_root, root)
                            } else {
                                p.project_root.is_empty()
                            }
                    })
                    .collect()
            }
        } else if !root.is_empty() {
            plans
                .iter()
                .filter(|p| same_project(&p.project_root, root) && p.thread_id.is_empty())
                .collect()
        } else {
            plans.iter().collect()
        }
    }

    pub(super) fn build_hub_candidate(
        matched: &[&LoadedHubPlan],
        thread_id: Option<&str>,
        project_root: Option<&str>,
    ) -> Option<PlanCandidate> {
        if matched.is_empty() {
            return None;
        }
        let mut sorted: Vec<&LoadedHubPlan> = matched.to_vec();
        sorted.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.file_name.cmp(&b.file_name))
        });
        let best = sorted[0];
        let scoped: Vec<&LoadedHubPlan> = if thread_id.is_some_and(|t| !t.is_empty())
            || project_root.is_some_and(|r| !r.is_empty())
        {
            sorted
        } else {
            let best_tid = (!best.thread_id.is_empty()).then_some(best.thread_id.as_str());
            let best_root = (!best.project_root.is_empty()).then_some(best.project_root.as_str());
            sorted
                .into_iter()
                .filter(|p| {
                    let t_ok = match best_tid {
                        Some(t) => p.thread_id == t,
                        None => p.thread_id.is_empty(),
                    };
                    let r_ok = match best_root {
                        Some(r) => same_project(&p.project_root, r),
                        None => p.project_root.is_empty(),
                    };
                    t_ok && r_ok
                })
                .collect()
        };

        let rev_pairs: Vec<(String, Value)> = scoped
            .iter()
            .map(|p| (p.file_name.clone(), p.data.clone()))
            .collect();
        let rev = plan_revision(&rev_pairs);

        let steps = best
            .data
            .get("steps")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, s)| PlanStep {
                        id: s
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|v| !v.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("step-{}", i + 1)),
                        text: s
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        status: normalize_step_status(
                            s.get("status").and_then(Value::as_str).unwrap_or("pending"),
                        ),
                        note: s
                            .get("note")
                            .and_then(Value::as_str)
                            .filter(|v| !v.trim().is_empty())
                            .map(ToOwned::to_owned),
                        duration_ms: s.get("durationMs").and_then(Value::as_u64),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let title = best
            .data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let background = best
            .data
            .get("background")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .or_else(|| best.data.get("title").and_then(Value::as_str))
            .unwrap_or("")
            .to_owned();

        Some(PlanCandidate {
            steps,
            title,
            background,
            plan_markdown: String::new(),
            plan_status: String::new(),
            plan_read_error: String::new(),
            updated_at: best.updated_at.clone(),
            source: "hub-mcp".to_owned(),
            plan_revision: rev,
            cleared: false,
            artifacts: Vec::new(),
        })
    }

    fn read_hub_candidate(
        &self,
        thread_id: Option<&str>,
        project_root: Option<&str>,
    ) -> T3Result<Option<PlanCandidate>> {
        let guard = match self.ensure_plans_guard(false) {
            Ok(g) => g,
            Err(T3Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let plans = self.list_hub_plans(&guard)?;
        let matched = Self::match_hub_plans(&plans, thread_id, project_root);
        let candidate = Self::build_hub_candidate(&matched, thread_id, project_root);
        if let (Some(tid), Some(root), Some(plan)) = (thread_id, project_root, &candidate)
            && plan.freshness_score().is_some()
        {
            self.queue_mirror(tid, root, None);
        }
        Ok(candidate)
    }

    fn open_t3_db_readonly(&self) -> Option<Connection> {
        if !self.config.t3_db_path.is_file() {
            return None;
        }
        Connection::open_with_flags(
            &self.config.t3_db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()
    }

    /// Verifies that `thread_id` belongs to `project_root` in T3 `statev2.sqlite`.
    #[must_use]
    pub fn verify_artifact_scope(
        &self,
        project_root: &str,
        thread_id: &str,
    ) -> ArtifactScopeResult {
        if thread_id.is_empty()
            || thread_id == "__NEW__"
            || project_root.is_empty()
            || !Path::new(project_root).is_absolute()
        {
            return ArtifactScopeResult {
                ok: false,
                reason: Some("unknown"),
            };
        }
        let Some(conn) = self.open_t3_db_readonly() else {
            return ArtifactScopeResult {
                ok: false,
                reason: Some("unknown"),
            };
        };
        let Some(bound) = lookup_thread_workspace_root(&conn, thread_id) else {
            return ArtifactScopeResult {
                ok: false,
                reason: Some("unknown"),
            };
        };
        if same_project(&bound, project_root) {
            ArtifactScopeResult {
                ok: true,
                reason: None,
            }
        } else {
            ArtifactScopeResult {
                ok: false,
                reason: Some("mismatch"),
            }
        }
    }

    /// Reads the unified task board snapshot (`board:get`).
    pub fn board_get(&self, query: &BoardQuery) -> T3Result<BoardSnapshot> {
        validate_plan_input(
            query.thread_id.as_deref(),
            query.project_root.as_deref().filter(|s| !s.is_empty()),
        )?;
        let requested_tid = query.thread_id.as_deref().unwrap_or("");
        let requested_root = query.project_root.as_deref().unwrap_or("");
        let is_new_draft = requested_tid == "__NEW__";
        let treat_as_new = is_new_draft || (query.strict_thread_match && requested_tid.is_empty());
        let project_only = !requested_root.is_empty() && requested_tid.is_empty();
        let now_iso = crate::format_iso_utc(self.now_ms());

        if treat_as_new {
            let hub = self.read_hub_candidate(
                Some("__NEW__"),
                (!requested_root.is_empty()).then_some(requested_root),
            )?;
            let steps = hub.as_ref().map(|h| h.steps.clone()).unwrap_or_default();
            let progress = compute_progress(&steps);
            let progress_known = !steps.is_empty();
            return Ok(BoardSnapshot {
                thread_id: "__NEW__".to_owned(),
                project_root: requested_root.to_owned(),
                title: String::new(),
                background: hub
                    .as_ref()
                    .map(|h| h.background.clone())
                    .unwrap_or_default(),
                steps,
                plan_markdown: String::new(),
                plan_status: String::new(),
                plan_read_error: String::new(),
                progress_known,
                empty_plan_reason: (!progress_known).then(|| "no_explicit_plan".to_owned()),
                subagents: Vec::new(),
                artifacts: Vec::new(),
                artifact_scope_error: None,
                source: hub
                    .as_ref()
                    .map(|h| h.source.clone())
                    .unwrap_or_else(|| "t3-native".to_owned()),
                plan_revision: hub
                    .as_ref()
                    .map(|h| h.plan_revision.clone())
                    .unwrap_or_default(),
                progress,
                updated_at: hub
                    .as_ref()
                    .filter(|h| !h.updated_at.is_empty())
                    .map(|h| h.updated_at.clone())
                    .unwrap_or(now_iso),
            });
        }

        let db = if project_only {
            None
        } else {
            self.open_t3_db_readonly()
        };

        let mut bound = db
            .as_ref()
            .filter(|_| !requested_tid.is_empty())
            .and_then(|conn| lookup_thread_workspace_root(conn, requested_tid));
        // Scoped native reads require proven ownership in statev2.sqlite.
        if !requested_tid.is_empty() && !requested_root.is_empty() {
            let matches_project = bound
                .as_deref()
                .is_some_and(|b| !b.trim().is_empty() && same_project(b, requested_root));
            if !matches_project {
                let scoped_hub =
                    self.read_hub_candidate(Some(requested_tid), Some(requested_root))?;
                let steps = scoped_hub
                    .as_ref()
                    .map(|h| h.steps.clone())
                    .unwrap_or_default();
                let progress = compute_progress(&steps);
                let progress_known = !steps.is_empty();
                return Ok(BoardSnapshot {
                    thread_id: String::new(),
                    project_root: requested_root.to_owned(),
                    title: String::new(),
                    background: scoped_hub
                        .as_ref()
                        .map(|h| h.background.clone())
                        .unwrap_or_default(),
                    steps,
                    plan_markdown: String::new(),
                    plan_status: String::new(),
                    plan_read_error: String::new(),
                    progress_known,
                    empty_plan_reason: (!progress_known).then(|| "scope_unverified".to_owned()),
                    subagents: Vec::new(),
                    artifacts: Vec::new(),
                    artifact_scope_error: Some(if bound.is_some() {
                        "mismatch".to_owned()
                    } else {
                        "unknown".to_owned()
                    }),
                    source: scoped_hub
                        .as_ref()
                        .map(|h| h.source.clone())
                        .unwrap_or_else(|| "t3-native".to_owned()),
                    plan_revision: scoped_hub
                        .as_ref()
                        .map(|h| h.plan_revision.clone())
                        .unwrap_or_default(),
                    progress,
                    updated_at: scoped_hub
                        .as_ref()
                        .filter(|h| !h.updated_at.is_empty())
                        .map(|h| h.updated_at.clone())
                        .unwrap_or(now_iso),
                });
            }
        }

        let (resolved_tid, resolved_title) = if let Some(conn) = db.as_ref() {
            resolve_current_thread(conn, requested_tid, requested_root)
        } else {
            (requested_tid.to_owned(), String::new())
        };
        let tid = if !resolved_tid.is_empty() {
            resolved_tid
        } else {
            requested_tid.to_owned()
        };

        if requested_tid.is_empty()
            && !tid.is_empty()
            && tid != "__NEW__"
            && let Some(conn) = db.as_ref()
        {
            bound = lookup_thread_workspace_root(conn, &tid);
        }
        let effective_root = if requested_root.is_empty() {
            bound
                .as_deref()
                .filter(|root| validate_plan_input(None, Some(root)).is_ok())
                .unwrap_or_default()
        } else {
            requested_root
        };
        let mut t3_plan: Option<PlanCandidate> = None;
        let mut subagents: Vec<SubagentSummary> = Vec::new();
        let mut candidate_ids: Vec<String> = Vec::new();
        if let Some(conn) = db.as_ref()
            && !tid.is_empty()
        {
            t3_plan = read_t3_native_plan(
                conn,
                &tid,
                (!effective_root.is_empty()).then_some(effective_root),
            );
            subagents = read_t3_subagents(conn, &tid, self.now_ms());
            candidate_ids = read_thread_native_ids(conn, &tid);
        } else if !tid.is_empty() {
            candidate_ids.push(tid.clone());
        }
        if !tid.is_empty() && !candidate_ids.iter().any(|id| id == &tid) {
            candidate_ids.push(tid.clone());
        }

        let scope_tid = if !requested_tid.is_empty() {
            requested_tid
        } else {
            tid.as_str()
        };
        let artifact_scope = self.verify_artifact_scope(effective_root, scope_tid);
        let mut agy = if artifact_scope.ok {
            read_agy_brain(
                &self.config.agy_brain_dirs,
                &candidate_ids,
                &self.config.home_dir,
            )
        } else {
            None
        };

        let hub_tid = if !tid.is_empty() {
            Some(tid.as_str())
        } else if !requested_tid.is_empty() {
            Some(requested_tid)
        } else {
            None
        };
        let hub_root = (!effective_root.is_empty()).then_some(effective_root);
        let hub = self.read_hub_candidate(hub_tid, hub_root)?;
        let hub_rev = hub
            .as_ref()
            .map(|h| h.plan_revision.clone())
            .unwrap_or_default();

        // same_project can intentionally equate linked worktrees for plans.
        // Never rebase a relative file change into a different checkout.
        let workspace = if artifact_scope.ok
            && bound.as_deref().map(Path::new) == Some(Path::new(effective_root))
            && let Some(conn) = db.as_ref()
        {
            read_t3_thread_deliverables(
                conn,
                &tid,
                Path::new(effective_root),
                &self.config.home_dir,
            )
        } else {
            Vec::new()
        };
        let artifacts = merge_artifacts(
            agy.as_mut()
                .map(|a| std::mem::take(&mut a.artifacts))
                .unwrap_or_default(),
            workspace,
        );

        let mut candidates: Vec<PlanCandidate> = [hub, t3_plan, agy]
            .into_iter()
            .flatten()
            .filter(|c| c.freshness_score().is_some())
            .collect();
        candidates.sort_by(|a, b| {
            b.freshness_score()
                .unwrap_or(i64::MIN)
                .cmp(&a.freshness_score().unwrap_or(i64::MIN))
                .then_with(|| b.cleared.cmp(&a.cleared))
        });

        let has_explicit_candidate = !candidates.is_empty();
        let winner = if let Some(first) = candidates.into_iter().next() {
            first
        } else if !subagents.is_empty() && !query.exclude_subagent_inference {
            infer_steps_from_subagents(&subagents)
        } else {
            PlanCandidate {
                steps: Vec::new(),
                title: String::new(),
                background: String::new(),
                plan_markdown: String::new(),
                plan_status: String::new(),
                plan_read_error: String::new(),
                updated_at: String::new(),
                source: "t3-native".to_owned(),
                plan_revision: String::new(),
                cleared: false,
                artifacts: Vec::new(),
            }
        };

        let progress = compute_progress(&winner.steps);
        let progress_known = !winner.steps.is_empty();
        let empty_plan_reason = if !has_explicit_candidate || winner.cleared {
            Some("no_explicit_plan".to_owned())
        } else {
            None
        };
        let artifact_scope_error = if !artifact_scope.ok && !candidate_ids.is_empty() {
            artifact_scope.reason.map(ToOwned::to_owned)
        } else {
            None
        };

        Ok(BoardSnapshot {
            thread_id: tid,
            project_root: effective_root.to_owned(),
            title: if winner.cleared || winner.title.is_empty() {
                resolved_title
            } else {
                winner.title
            },
            background: if winner.cleared {
                String::new()
            } else {
                winner.background
            },
            steps: winner.steps,
            plan_markdown: winner.plan_markdown,
            plan_status: winner.plan_status,
            plan_read_error: winner.plan_read_error,
            progress_known,
            empty_plan_reason,
            subagents,
            artifacts,
            artifact_scope_error,
            source: winner.source,
            plan_revision: hub_rev,
            progress,
            updated_at: if winner.updated_at.is_empty() {
                now_iso
            } else {
                winner.updated_at
            },
        })
    }
}
