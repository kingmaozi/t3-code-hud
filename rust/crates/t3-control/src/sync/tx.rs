//! Transactional CAS application, post-commit verification, and reverse-order
//! rollback for `t3-hub sync`.

use super::blocks::{
    DEFAULT_MARKDOWN_MODE, FileSnapshot, collect_missing_ancestor_dirs, read_file_snapshot,
};
use super::config::LoadedSyncConfig;
use super::fs_cas::{publish_atomic_with_cas, remove_file_with_cas};
use super::targets::{
    AgyTreeSignature, HOST_SKILL_DIRS, TargetDiscoveryContext, TargetKind, discover_targets,
};
use super::{PlannedAction, PlannedTarget, SyncTargetResult, SyncTargetStatus};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use t3_core::{T3Error, T3Result};

/// Recorded mutation for reverse-order transactional rollback.
pub(super) struct JournalEntry {
    pub path: PathBuf,
    pub before: FileSnapshot,
    pub after: Option<FileSnapshot>,
    pub created_dirs: Vec<PathBuf>,
}

#[allow(
    clippy::too_many_arguments,
    reason = "transactional engine receives preflight state, journal, results, and test hooks without extra allocation wrappers"
)]
pub(super) fn apply_and_verify_transaction<F, G>(
    planned: &[PlannedTarget],
    loaded: &LoadedSyncConfig,
    discovery_ctx: &TargetDiscoveryContext<'_>,
    pre_agy_sig: &AgyTreeSignature,
    journal: &mut Vec<JournalEntry>,
    results: &mut Vec<SyncTargetResult>,
    before_write: &mut F,
    after_publish: &mut G,
) -> T3Result<()>
where
    F: FnMut(&Path, usize) -> T3Result<()>,
    G: FnMut(&Path, usize) -> T3Result<()>,
{
    let mut write_index = 0usize;

    for plan in planned {
        match &plan.action {
            PlannedAction::Unchanged => {
                results.push(SyncTargetResult {
                    path: plan.path.clone(),
                    kind: plan.kind,
                    status: SyncTargetStatus::Unchanged,
                    changed: false,
                    drifted: false,
                    skipped_unmanaged: false,
                    detail: None,
                });
            }
            PlannedAction::SkipUnmanaged(reason) => {
                results.push(SyncTargetResult {
                    path: plan.path.clone(),
                    kind: plan.kind,
                    status: SyncTargetStatus::SkippedUnmanaged,
                    changed: false,
                    drifted: false,
                    skipped_unmanaged: true,
                    detail: Some((*reason).to_owned()),
                });
            }
            PlannedAction::Create { content, mode } | PlannedAction::Update { content, mode } => {
                let is_create = matches!(plan.action, PlannedAction::Create { .. });
                let cur = read_file_snapshot(&plan.path)?;
                if !cur.matches_cas(&plan.before) {
                    return Err(T3Error::Protocol(format!(
                        "CAS conflict before write: {} changed concurrently",
                        plan.path.display()
                    )));
                }
                let current_idx = write_index;
                before_write(&plan.path, current_idx)?;
                write_index += 1;

                let created_dirs = collect_missing_ancestor_dirs(&plan.path)?;
                let required_root = plan.path.parent().and_then(Path::parent).filter(|root| {
                    plan.kind == TargetKind::RoutingSkill
                        && HOST_SKILL_DIRS
                            .iter()
                            .any(|rel| *root == discovery_ctx.home_dir.join(rel))
                });
                let published = match publish_atomic_with_cas(
                    &plan.path,
                    content.as_bytes(),
                    *mode,
                    Some(&plan.before),
                    required_root,
                ) {
                    Ok(snap) => snap,
                    Err(err) => {
                        for dir in created_dirs.iter().rev() {
                            let _ = fs::remove_dir(dir);
                        }
                        return Err(err);
                    }
                };
                // Immediately journal the temp file's authentic (dev, ino, sha256)
                // identity before reading back from the path.
                journal.push(JournalEntry {
                    path: plan.path.clone(),
                    before: plan.before.clone(),
                    after: Some(published.clone()),
                    created_dirs,
                });

                after_publish(&plan.path, current_idx)?;

                let readback = read_file_snapshot(&plan.path).map_err(|err| {
                    T3Error::Protocol(format!(
                        "post-write CAS conflict for {} (external replacement/modification detected; preserving external version): {err}",
                        plan.path.display()
                    ))
                })?;
                if !readback.matches_cas(&published) {
                    return Err(T3Error::Protocol(format!(
                        "post-write CAS conflict for {}: target was replaced or modified externally after publish; preserving external version",
                        plan.path.display()
                    )));
                }
                results.push(SyncTargetResult {
                    path: plan.path.clone(),
                    kind: plan.kind,
                    status: if is_create {
                        SyncTargetStatus::Created
                    } else {
                        SyncTargetStatus::Updated
                    },
                    changed: true,
                    drifted: false,
                    skipped_unmanaged: false,
                    detail: None,
                });
            }
            PlannedAction::Remove => {
                let cur = read_file_snapshot(&plan.path)?;
                if !cur.matches_cas(&plan.before) {
                    return Err(T3Error::Protocol(format!(
                        "CAS conflict before remove: {} changed concurrently",
                        plan.path.display()
                    )));
                }
                let current_idx = write_index;
                before_write(&plan.path, current_idx)?;
                write_index += 1;

                remove_file_with_cas(&plan.path, &plan.before)?;
                journal.push(JournalEntry {
                    path: plan.path.clone(),
                    before: plan.before.clone(),
                    after: None,
                    created_dirs: Vec::new(),
                });

                after_publish(&plan.path, current_idx)?;

                let readback = read_file_snapshot(&plan.path).map_err(|err| {
                    T3Error::Protocol(format!(
                        "post-remove CAS conflict for {} (external recreation detected; preserving external version): {err}",
                        plan.path.display()
                    ))
                })?;
                if readback.exists {
                    return Err(T3Error::Protocol(format!(
                        "post-remove CAS conflict for {}: removed target reappeared externally; preserving external version",
                        plan.path.display()
                    )));
                }
                results.push(SyncTargetResult {
                    path: plan.path.clone(),
                    kind: plan.kind,
                    status: SyncTargetStatus::Removed,
                    changed: true,
                    drifted: false,
                    skipped_unmanaged: false,
                    detail: None,
                });
            }
        }
    }

    verify_post_commit(planned, loaded, discovery_ctx, pre_agy_sig, journal)
}

fn verify_post_commit(
    planned: &[PlannedTarget],
    loaded: &LoadedSyncConfig,
    discovery_ctx: &TargetDiscoveryContext<'_>,
    pre_agy_sig: &AgyTreeSignature,
    journal: &[JournalEntry],
) -> T3Result<()> {
    for entry in journal {
        let cur = read_file_snapshot(&entry.path)?;
        match &entry.after {
            Some(expected) => {
                if !cur.matches_cas(expected) {
                    return Err(T3Error::Protocol(format!(
                        "post-commit CAS conflict on written target: {}",
                        entry.path.display()
                    )));
                }
            }
            None => {
                if cur.exists {
                    return Err(T3Error::Protocol(format!(
                        "post-commit conflict: removed target reappeared: {}",
                        entry.path.display()
                    )));
                }
            }
        }
    }

    for plan in planned {
        if matches!(plan.action, PlannedAction::Unchanged) {
            let cur = read_file_snapshot(&plan.path)?;
            if !cur.matches_cas(&plan.before) {
                return Err(T3Error::Protocol(format!(
                    "post-commit CAS conflict on unchanged target: {}",
                    plan.path.display()
                )));
            }
        }
    }

    verify_snapshot_unchanged(
        &loaded.global_subagents_path,
        &loaded.global_subagents_snapshot,
    )?;
    verify_snapshot_unchanged(
        &loaded.orchestration_config_path,
        &loaded.orchestration_config_snapshot,
    )?;
    for template in [
        &loaded.custom_directive,
        &loaded.custom_subagents_table,
        &loaded.custom_routing_skill,
    ] {
        // The journal above already checked the published identity of newly adopted templates.
        if !planned
            .iter()
            .any(|plan| plan.kind == TargetKind::CustomTemplate && plan.path == template.path)
        {
            verify_snapshot_unchanged(&template.path, &template.snapshot)?;
        }
    }
    if let (Some(path), Some(snap)) = (
        &loaded.project_subagents_path,
        &loaded.project_subagents_snapshot,
    ) {
        verify_snapshot_unchanged(path, snap)?;
    }
    if let Some((path, snap)) = &loaded.secondary_project_subagents_snapshot {
        verify_snapshot_unchanged(path, snap)?;
    }

    let post_discovered = discover_targets(discovery_ctx, loaded)?;
    verify_agy_signature_unchanged(pre_agy_sig, &post_discovered.agy_signature, journal)?;

    Ok(())
}

fn verify_snapshot_unchanged(path: &Path, expected: &FileSnapshot) -> T3Result<()> {
    let current = read_file_snapshot(path)?;
    if !current.matches_cas(expected) {
        return Err(T3Error::Protocol(format!(
            "source configuration changed during sync transaction: {}",
            path.display()
        )));
    }
    Ok(())
}

fn verify_agy_signature_unchanged(
    pre: &AgyTreeSignature,
    post: &AgyTreeSignature,
    journal: &[JournalEntry],
) -> T3Result<()> {
    if pre.instances != post.instances {
        return Err(T3Error::Protocol(
            "AGY provider instances changed during sync transaction".to_owned(),
        ));
    }
    let post_map: BTreeMap<&Path, (Option<u64>, Option<u64>)> = post
        .dir_identities
        .iter()
        .map(|(p, dev, ino)| (p.as_path(), (*dev, *ino)))
        .collect();
    let pre_paths: BTreeSet<&Path> = pre
        .dir_identities
        .iter()
        .map(|(p, _, _)| p.as_path())
        .collect();

    for (path, dev, ino) in &pre.dir_identities {
        match post_map.get(path.as_path()) {
            Some(&(p_dev, p_ino)) if p_dev == *dev && p_ino == *ino => {}
            _ => {
                return Err(T3Error::Protocol(format!(
                    "AGY directory identity changed during sync transaction: {}",
                    path.display()
                )));
            }
        }
    }

    let created_by_tx: BTreeSet<&Path> = journal
        .iter()
        .flat_map(|e| e.created_dirs.iter().map(PathBuf::as_path))
        .collect();
    for (path, _, _) in &post.dir_identities {
        if !pre_paths.contains(path.as_path()) && !created_by_tx.contains(path.as_path()) {
            return Err(T3Error::Protocol(format!(
                "unexpected AGY directory appeared during sync transaction: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

pub(super) fn rollback_journal(journal: &[JournalEntry]) -> Vec<String> {
    let mut failures = Vec::new();
    for entry in journal.iter().rev() {
        if let Err(err) = rollback_single_entry(entry) {
            failures.push(format!("{}: {err}", entry.path.display()));
        }
    }
    failures
}

fn rollback_single_entry(entry: &JournalEntry) -> T3Result<()> {
    let current = read_file_snapshot(&entry.path)?;

    if entry.before.exists {
        if current.matches_cas(&entry.before) && current.mode == entry.before.mode {
            return Ok(());
        }
        let missing_expected = FileSnapshot::missing();
        let expected_current = match &entry.after {
            Some(written) => {
                if !current.matches_cas(written) {
                    return Err(T3Error::Protocol(
                        "file modified externally after write; refusing blind rollback (preserving external version)"
                            .to_owned(),
                    ));
                }
                written
            }
            None => {
                if current.exists {
                    return Err(T3Error::Protocol(
                        "file recreated externally after delete; refusing blind rollback (preserving external version)"
                            .to_owned(),
                    ));
                }
                &missing_expected
            }
        };
        let restore_mode = entry.before.mode.unwrap_or(DEFAULT_MARKDOWN_MODE);
        let _ = publish_atomic_with_cas(
            &entry.path,
            entry.before.text.as_bytes(),
            restore_mode,
            Some(expected_current),
            None,
        )?;
        Ok(())
    } else {
        if !current.exists {
            for dir in entry.created_dirs.iter().rev() {
                let _ = fs::remove_dir(dir);
            }
            return Ok(());
        }
        let Some(ref written) = entry.after else {
            return Err(T3Error::Protocol(
                "missing published identity for created file; refusing blind delete".to_owned(),
            ));
        };
        if !current.matches_cas(written) {
            return Err(T3Error::Protocol(
                "newly created file modified externally; refusing blind delete (preserving external version)"
                    .to_owned(),
            ));
        }
        remove_file_with_cas(&entry.path, written)?;
        for dir in entry.created_dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
        Ok(())
    }
}
