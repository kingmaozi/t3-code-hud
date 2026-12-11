use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use t3_core::{SafePathGuard, T3Error};

use super::artifact_identity::capture_artifact_identity;
use super::lock::MAX_AGY_PLAN_BYTES;
use super::parse::{metadata_mtime_iso, parse_task_md, symlink_mtime_iso};
use super::types::{BoardArtifact, PlanCandidate, PlanStep, SubagentSummary, verify_dir_in_guard};

fn make_agy_error_candidate(error_code: &str, updated_at: String) -> PlanCandidate {
    PlanCandidate {
        steps: Vec::new(),
        title: String::new(),
        background: String::new(),
        plan_markdown: String::new(),
        plan_status: String::new(),
        plan_read_error: error_code.to_owned(),
        updated_at,
        source: "agy-brain".to_owned(),
        plan_revision: String::new(),
        cleared: false,
        artifacts: Vec::new(),
    }
}

fn update_best_candidate(best: &mut Option<PlanCandidate>, candidate: PlanCandidate) {
    let replace = match best {
        None => true,
        Some(prev) => {
            candidate.freshness_score().unwrap_or(i64::MIN)
                > prev.freshness_score().unwrap_or(i64::MIN)
        }
    };
    if replace {
        *best = Some(candidate);
    }
}

pub(super) fn read_agy_brain(
    brain_roots: &[PathBuf],
    candidate_ids: &[String],
    home_dir: &Path,
) -> Option<PlanCandidate> {
    if brain_roots.is_empty() || candidate_ids.is_empty() {
        return None;
    }

    let mut best_plan: Option<PlanCandidate> = None;
    let mut artifacts: Vec<BoardArtifact> = Vec::new();

    for root in brain_roots {
        // Anchor strictly from verified `home_dir` (when `root` is under `home_dir`)
        // or directly from a verified non-symlink `root`, walking every segment with
        // `O_DIRECTORY | O_NOFOLLOW` so symlinked brain or session dirs are never followed.
        let (anchor_guard, rel_root, anchor_opt): (SafePathGuard, PathBuf, Option<&Path>) =
            if let Ok(rel) = root.strip_prefix(home_dir) {
                let Ok(home_guard) = SafePathGuard::new(home_dir) else {
                    continue;
                };
                if !verify_dir_in_guard(&home_guard, rel) {
                    continue;
                }
                (home_guard, rel.to_path_buf(), Some(home_dir))
            } else {
                let Ok(meta) = fs::symlink_metadata(root) else {
                    continue;
                };
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    continue;
                }
                let Ok(root_guard) = SafePathGuard::new(root) else {
                    continue;
                };
                (root_guard, PathBuf::new(), None)
            };

        for id in candidate_ids {
            if id.is_empty()
                || id == "."
                || id == ".."
                || id.contains('/')
                || id.contains('\\')
                || id.contains('\0')
            {
                continue;
            }
            let session_rel = rel_root.join(id);
            if !verify_dir_in_guard(&anchor_guard, &session_rel) {
                continue;
            }
            let session_full = root.join(id);

            for doc in ["task.md", "implementation_plan.md"] {
                let doc_rel = session_rel.join(doc);
                let doc_full = session_full.join(doc);
                let file = match anchor_guard.open_regular_nofollow(&doc_rel) {
                    Ok(f) => f,
                    Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(T3Error::SymlinkEscape { .. }) => {
                        let mtime = symlink_mtime_iso(&doc_full);
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unsafe_path", mtime),
                        );
                        continue;
                    }
                    Err(_) => {
                        let mtime = symlink_mtime_iso(&doc_full);
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unreadable", mtime),
                        );
                        continue;
                    }
                };

                let Ok(fstat_meta) = file.metadata() else {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("unreadable", String::new()),
                    );
                    continue;
                };
                let updated_at = metadata_mtime_iso(&fstat_meta);
                let size_bytes = fstat_meta.len();
                let identity = capture_artifact_identity(&session_full, &doc_full, anchor_opt);

                if size_bytes > MAX_AGY_PLAN_BYTES {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("too_large", updated_at.clone()),
                    );
                    if let Ok(id_chain) = identity {
                        artifacts.push(BoardArtifact {
                            name: doc.to_owned(),
                            path: doc_full.to_string_lossy().into_owned(),
                            summary: String::new(),
                            updated_at,
                            size_bytes: Some(size_bytes),
                            is_directory: false,
                            ext: ".md".to_owned(),
                            access_identity: Some(id_chain),
                        });
                    }
                    continue;
                }

                let mut bytes = Vec::new();
                if file
                    .take(MAX_AGY_PLAN_BYTES.saturating_add(1))
                    .read_to_end(&mut bytes)
                    .is_err()
                {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("unreadable", updated_at),
                    );
                    continue;
                }
                if bytes.len() as u64 > MAX_AGY_PLAN_BYTES {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("too_large", updated_at),
                    );
                    continue;
                }

                let id_chain = match identity {
                    Ok(chain) => chain,
                    Err(T3Error::SymlinkEscape { .. }) => {
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unsafe_path", updated_at),
                        );
                        continue;
                    }
                    Err(_) => {
                        update_best_candidate(
                            &mut best_plan,
                            make_agy_error_candidate("unreadable", updated_at),
                        );
                        continue;
                    }
                };

                let Ok(text) = String::from_utf8(bytes) else {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("unreadable", updated_at),
                    );
                    continue;
                };

                let steps = if doc == "task.md" {
                    parse_task_md(&text)
                } else {
                    Vec::new()
                };
                let heading = text
                    .lines()
                    .find_map(|l| l.trim().strip_prefix("# ").map(|h| h.trim().to_owned()))
                    .unwrap_or_default();
                let candidate = PlanCandidate {
                    plan_markdown: if steps.is_empty() {
                        text
                    } else {
                        String::new()
                    },
                    steps,
                    title: String::new(),
                    background: heading,
                    plan_status: String::new(),
                    plan_read_error: String::new(),
                    updated_at: updated_at.clone(),
                    source: "agy-brain".to_owned(),
                    plan_revision: String::new(),
                    cleared: false,
                    artifacts: Vec::new(),
                };
                update_best_candidate(&mut best_plan, candidate);

                artifacts.push(BoardArtifact {
                    name: doc.to_owned(),
                    path: doc_full.to_string_lossy().into_owned(),
                    summary: String::new(),
                    updated_at,
                    size_bytes: Some(size_bytes),
                    is_directory: false,
                    ext: ".md".to_owned(),
                    access_identity: Some(id_chain),
                });
            }
        }
    }

    if best_plan.is_none() && artifacts.is_empty() {
        return None;
    }

    let mut result = best_plan.unwrap_or_else(|| PlanCandidate {
        steps: Vec::new(),
        title: String::new(),
        background: String::new(),
        plan_markdown: String::new(),
        plan_status: String::new(),
        plan_read_error: String::new(),
        updated_at: String::new(),
        source: "agy-brain".to_owned(),
        plan_revision: String::new(),
        cleared: false,
        artifacts: Vec::new(),
    });
    result.artifacts = artifacts;
    Some(result)
}

pub(super) fn infer_steps_from_subagents(subagents: &[SubagentSummary]) -> PlanCandidate {
    let mut sorted = subagents.to_vec();
    sorted.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let mut latest = String::new();
    for s in &sorted {
        if s.updated_at > latest {
            latest = s.updated_at.clone();
        }
    }
    let steps = sorted
        .iter()
        .enumerate()
        .map(|(i, s)| PlanStep {
            id: format!("sub-{}", i + 1),
            text: if !s.title.is_empty() {
                s.title.clone()
            } else {
                s.thread_id.clone()
            },
            status: s.status,
            note: None,
            duration_ms: None,
        })
        .collect();
    PlanCandidate {
        steps,
        title: String::new(),
        background: String::new(),
        plan_markdown: String::new(),
        plan_status: String::new(),
        plan_read_error: String::new(),
        updated_at: latest,
        source: "subagents-inferred".to_owned(),
        plan_revision: String::new(),
        cleared: false,
        artifacts: Vec::new(),
    }
}
