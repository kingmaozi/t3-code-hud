use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use t3_core::{SafePathGuard, T3Error};

use super::artifact::listed_artifact;
use super::artifact_identity::{capture_artifact_identity, meta_dev_ino};
use super::lock::MAX_AGY_PLAN_BYTES;
use super::parse::{metadata_mtime_iso, parse_task_md, symlink_mtime_iso};
use super::types::{BoardArtifact, PlanCandidate, PlanStep, SubagentSummary, verify_dir_in_guard};

const MAX_SESSION_ENTRIES: usize = 200;
const MAX_METADATA_BYTES: u64 = 64 * 1024;

// Enumerate the pinned session itself. Reopening its absolute name here would
// follow a symlink swapped in after directory validation.
#[cfg(unix)]
fn session_names(guard: &SafePathGuard) -> Vec<String> {
    use std::ffi::CStr;
    use std::os::fd::IntoRawFd;

    let Ok((dir, _, _)) = guard.open_verified_dir(Path::new(""), false) else {
        return Vec::new();
    };
    let fd = dir.into_raw_fd();
    // SAFETY: fd is an owned, open directory descriptor. On success DIR owns it.
    let stream = unsafe { libc::fdopendir(fd) };
    if stream.is_null() {
        // SAFETY: fdopendir failed and did not take ownership.
        unsafe { libc::close(fd) };
        return Vec::new();
    }
    let mut names = Vec::new();
    for _ in 0..MAX_SESSION_ENTRIES {
        // SAFETY: stream is live and used exclusively by this loop.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: d_name is NUL-terminated and copied before the next readdir.
        if let Ok(name) = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_str() {
            names.push(name.to_owned());
        }
    }
    // SAFETY: this closes the owned directory stream and its fd once.
    unsafe { libc::closedir(stream) };
    names
}

#[cfg(not(unix))]
fn session_names(guard: &SafePathGuard) -> Vec<String> {
    let Ok(entries) = fs::read_dir(guard.anchor()) else {
        return Vec::new();
    };
    entries
        .take(MAX_SESSION_ENTRIES)
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

fn session_artifacts(
    guard: &SafePathGuard,
    session: &Path,
    anchor: Option<&Path>,
) -> Vec<BoardArtifact> {
    let mut artifacts = Vec::new();
    for file in session_names(guard) {
        let Some(name) = file.strip_suffix(".metadata.json") else {
            continue;
        };
        if name.is_empty() || name == "." || name.contains(['/', '\\', '\0']) || name.contains("..")
        {
            continue;
        }
        let Ok(bytes) = guard.read_regular_limited(&file, MAX_METADATA_BYTES) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if meta["userFacing"].as_bool() != Some(true) {
            continue;
        }
        let Some(mut item) = listed_artifact(guard, session, &session.join(name), anchor) else {
            continue;
        };
        item.summary = meta["summary"].as_str().unwrap_or_default().to_owned();
        if let Some(updated) = ["updatedAt", "updated_at"]
            .into_iter()
            .filter_map(|field| meta[field].as_str())
            .find(|s| !s.is_empty())
        {
            item.updated_at = updated.to_owned();
        }
        artifacts.push(item);
    }
    for name in ["task.md", "implementation_plan.md", "walkthrough.md"] {
        if !artifacts.iter().any(|item| item.name == name)
            && let Some(item) = listed_artifact(guard, session, &session.join(name), anchor)
            && !item.is_directory
        {
            artifacts.push(item);
        }
    }
    artifacts
}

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
            let Ok(session_guard) = SafePathGuard::open_existing_dir_no_follow(&session_full)
            else {
                continue;
            };
            artifacts.extend(session_artifacts(&session_guard, &session_full, anchor_opt));

            for doc in ["task.md", "implementation_plan.md"] {
                let doc_full = session_full.join(doc);
                let file = match session_guard.open_regular_nofollow(doc) {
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

                if size_bytes > MAX_AGY_PLAN_BYTES {
                    update_best_candidate(
                        &mut best_plan,
                        make_agy_error_candidate("too_large", updated_at),
                    );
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

                match capture_artifact_identity(&session_full, &doc_full, anchor_opt) {
                    Ok(chain)
                        if chain.entries.last().is_some_and(|leaf| {
                            (leaf.dev, leaf.ino) == meta_dev_ino(&fstat_meta)
                        }) => {}
                    Ok(_) | Err(T3Error::SymlinkEscape { .. }) => {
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
                    updated_at,
                    source: "agy-brain".to_owned(),
                    plan_revision: String::new(),
                    cleared: false,
                    artifacts: Vec::new(),
                };
                update_best_candidate(&mut best_plan, candidate);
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
