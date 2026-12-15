//! Single-source-of-truth host rules & subagent sync engine (`t3-hub sync`).
//!
//! Consolidates `src/hub-subagents.cjs` synchronization into a fail-closed,
//! CAS-verified, transactional engine with reverse-order rollback and pure
//! read-only drift detection (`--check`).

pub mod blocks;
pub mod config;
mod frontmatter;
mod fs_cas;
mod preflight;
mod project_path;
pub mod render;
pub mod targets;
mod tx;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_r2;

pub use blocks::{
    DEFAULT_MARKDOWN_MODE, FileSnapshot, GLOBAL_SUBAGENTS_END, GLOBAL_SUBAGENTS_START,
    MANAGED_BLOCK_PAIRS, MAX_RULE_FILE_BYTES, ORCHESTRATOR_END, ORCHESTRATOR_START,
    PROJECT_SUBAGENTS_END, PROJECT_SUBAGENTS_START, assert_no_symlink_path, compose_managed_block,
    compose_orchestrator_block, read_file_snapshot, safe_remove_file, safe_write_atomic,
    validate_all_managed_blocks,
};
pub use config::{
    CUSTOM_DIRECTIVE_FILENAME, CUSTOM_ROUTING_SKILL_FILENAME, CUSTOM_SUBAGENTS_TABLE_FILENAME,
    CustomTemplateSnapshot, FallbackTarget, LEGACY_PROJECT_SUBAGENTS_DIR, LoadedSyncConfig,
    MAX_CUSTOM_TEMPLATE_BYTES, MemoryPolicy, ORCHESTRATION_CONFIG_FILENAME, OrchestrationConfig,
    SUBAGENTS_FILENAME, SubagentSpec, SwarmMode, legacy_project_subagents_path, load_sync_config,
    merge_effective_subagents, parse_orchestration_config_json, parse_subagents_json,
    slug_from_project_root, validate_subagent_id,
};
pub use render::{
    HUB_AGENT_HTML_MARKER, HUB_AGENT_MARKER, KNOWN_STOP_HEADERS, LEGACY_SUBAGENT_STOP_HEADER,
    ROUTING_SKILL_MARKER, ROUTING_SKILL_NAME, SUBAGENT_STOP_HEADER, is_hub_managed_agent_content,
    is_hub_managed_skill_content, memory_instruction, normalize_custom_directive,
    normalize_custom_subagents_table, options_json_for_subagent, render_active_orchestration_mode,
    render_claude_agent_markdown, render_orchestration_directive, render_routing_skill_markdown,
    render_subagents_table_block, validate_custom_routing_skill, yaml_double_quoted_scalar,
};
pub use targets::{
    AgyTreeSignature, DEFAULT_GLOBAL_RULE_RELATIVE_PATHS, DiscoveredTarget, DiscoveredTargets,
    TargetDiscoveryContext, TargetKind, discover_targets,
};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result};
use tx::{JournalEntry, apply_and_verify_transaction, rollback_journal};

const SYNC_LOCK_FILE: &str = ".t3-sync.lock";

/// Configuration options for [`run_sync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOptions {
    /// User home directory (e.g. `$HOME`).
    pub home_dir: PathBuf,
    /// T3 Hub configuration directory (typically `<home_dir>/.t3/hub`).
    pub hub_dir: PathBuf,
    /// Optional T3 Code userdata directory (defaults to `<home_dir>/.t3/userdata`).
    pub t3_userdata_dir: Option<PathBuf>,
    /// Optional project root directory for `.t3/hub/subagents.json` merge and `<project_root>/AGENTS.md`.
    pub project_root: Option<PathBuf>,
    /// Optional additional routing `SKILL.md` target paths.
    pub extra_skill_paths: Vec<PathBuf>,
    /// Pure read-only drift detection mode (`--check`); never creates or mutates files.
    pub check_only: bool,
    /// Save consistent manual changes to missing custom templates.
    pub adopt_custom: bool,
    /// Explicitly overwrite manual changes to managed content.
    pub force: bool,
}

impl SyncOptions {
    /// Creates default write-mode options for the given `home_dir` and `hub_dir`.
    #[must_use]
    pub fn new(home_dir: impl Into<PathBuf>, hub_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            hub_dir: hub_dir.into(),
            t3_userdata_dir: None,
            project_root: None,
            extra_skill_paths: Vec::new(),
            check_only: false,
            adopt_custom: false,
            force: false,
        }
    }

    /// Enables or disables pure read-only drift detection (`--check`).
    #[must_use]
    pub const fn with_check_only(mut self, check_only: bool) -> Self {
        self.check_only = check_only;
        self
    }

    /// Enable adoption of consistent manual changes.
    #[must_use]
    pub const fn with_adopt_custom(mut self, adopt: bool) -> Self {
        self.adopt_custom = adopt;
        self
    }

    /// Explicitly authorize replacement of handwritten managed blocks.
    #[must_use]
    pub const fn with_force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }

    /// Overrides the T3 Code userdata directory.
    #[must_use]
    pub fn with_t3_userdata_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.t3_userdata_dir = Some(dir.into());
        self
    }

    /// Sets an optional project root for project subagent merging and project `AGENTS.md` sync.
    #[must_use]
    pub fn with_project_root(mut self, project_root: impl Into<PathBuf>) -> Self {
        self.project_root = Some(project_root.into());
        self
    }

    /// Adds extra routing skill target paths.
    #[must_use]
    pub fn with_extra_skill_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.extra_skill_paths = paths;
        self
    }

    fn resolved_t3_userdata_dir(&self) -> PathBuf {
        self.t3_userdata_dir
            .clone()
            .unwrap_or_else(|| self.home_dir.join(".t3").join("userdata"))
    }
}

/// Per-target outcome in a [`SyncReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncTargetStatus {
    /// File was missing and newly created.
    Created,
    /// Existing file was updated in place atomically.
    Updated,
    /// Stale Hub-managed file was removed.
    Removed,
    /// File already matched desired content; no write occurred.
    Unchanged,
    /// Read-only `--check` detected a missing, outdated, or stale managed file.
    Drifted,
    /// Existing file is unmanaged by T3 Hub and was preserved untouched.
    SkippedUnmanaged,
}

/// Sync result entry for a single discovered target file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTargetResult {
    /// Target file path.
    pub path: PathBuf,
    /// Logical target category.
    pub kind: TargetKind,
    /// Outcome status.
    pub status: SyncTargetStatus,
    /// Whether bytes on disk were modified (always `false` in `--check` mode).
    pub changed: bool,
    /// Whether this target requires sync (used by `--check`).
    pub drifted: bool,
    /// Whether this target was skipped because it is an unmanaged user file.
    pub skipped_unmanaged: bool,
    /// Optional human-readable explanation (e.g. drift or skip reason).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Aggregate summary returned by [`run_sync`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    /// `true` when the sync or drift check completed without fatal errors.
    pub ok: bool,
    /// Mirrors [`SyncOptions::check_only`].
    pub check_only: bool,
    /// `true` in `--check` mode when any managed target has drifted (CLI exits non-zero).
    pub drifted: bool,
    /// Number of newly created files.
    pub created_count: usize,
    /// Number of updated files.
    pub updated_count: usize,
    /// Number of removed stale managed files.
    pub removed_count: usize,
    /// Number of already up-to-date targets.
    pub unchanged_count: usize,
    /// Number of drifted targets detected in `--check` mode.
    pub drifted_count: usize,
    /// Number of unmanaged user files protected and skipped.
    pub skipped_unmanaged_count: usize,
    /// Always `false` on a committed `Ok(SyncReport)` (errors perform rollback before returning `Err`).
    pub rolled_back: bool,
    /// Any rollback error messages (empty on `Ok`).
    pub rollback_failures: Vec<String>,
    /// Detailed per-target results.
    pub targets: Vec<SyncTargetResult>,
}

pub(super) enum PlannedAction {
    Create { content: String, mode: u32 },
    Update { content: String, mode: u32 },
    Remove,
    Unchanged,
    SkipUnmanaged(&'static str),
}

pub(super) struct PlannedTarget {
    pub path: PathBuf,
    pub kind: TargetKind,
    pub before: FileSnapshot,
    pub action: PlannedAction,
}

/// Executes a full single-source-of-truth sync (or pure read-only drift check
/// when `opts.check_only == true`).
///
/// - **Fail-closed**: missing/corrupt global configs, malformed custom templates,
///   half-pair/nested managed block markers, or any symlink along a target path
///   abort before any byte is written.
/// - **Transactional CAS + Rollback**: every write verifies pre-write CAS
///   `(exists, dev, ino, sha256)`, publishes via `O_EXCL 0600` + `fsync` + mode
///   preservation + `renameat`, verifies post-commit state, and rolls back all
///   prior mutations in reverse order on any error.
/// - **Read-only `--check`**: acquires no write lock and creates no files or
///   directories; returns `SyncReport { drifted: true, .. }` whenever any
///   managed target would be created, updated, or removed.
pub fn run_sync(opts: &SyncOptions) -> T3Result<SyncReport> {
    run_sync_with_hooks(opts, |_path, _write_idx| Ok(()), |_path, _write_idx| Ok(()))
}

#[cfg(test)]
pub(crate) fn run_sync_with_hook<F>(opts: &SyncOptions, before_write: F) -> T3Result<SyncReport>
where
    F: FnMut(&Path, usize) -> T3Result<()>,
{
    run_sync_with_hooks(opts, before_write, |_path, _write_idx| Ok(()))
}

pub(crate) fn run_sync_with_hooks<F, G>(
    opts: &SyncOptions,
    mut before_write: F,
    mut after_publish: G,
) -> T3Result<SyncReport>
where
    F: FnMut(&Path, usize) -> T3Result<()>,
    G: FnMut(&Path, usize) -> T3Result<()>,
{
    if opts.adopt_custom && opts.force {
        return Err(T3Error::Protocol(
            "--adopt-custom and --force are mutually exclusive".to_owned(),
        ));
    }
    assert_no_symlink_path(&opts.home_dir)?;
    assert_no_symlink_path(&opts.hub_dir)?;
    let t3_userdata_dir = opts.resolved_t3_userdata_dir();
    assert_no_symlink_path(&t3_userdata_dir)?;
    if let Some(ref proj) = opts.project_root {
        assert_no_symlink_path(proj)?;
    }

    // Acquire exclusive kernel lock only in write mode so `--check` remains strictly read-only.
    let _sync_lock = if opts.check_only {
        None
    } else {
        let hub_guard = SafePathGuard::open_existing_dir_no_follow(&opts.hub_dir)?;
        Some(FlockGuard::lock_exclusive_in_guard(
            &hub_guard,
            Path::new(SYNC_LOCK_FILE),
        )?)
    };

    // Phase 1: Load and strictly validate configuration & optional templates.
    let loaded = load_sync_config(&opts.hub_dir, opts.project_root.as_deref())?;
    let project_table_block = if loaded.has_project_config {
        Some(render_subagents_table_block(
            &loaded.project_subagents,
            true,
        )?)
    } else {
        None
    };
    let mut claude_agent_texts: BTreeMap<String, String> = BTreeMap::new();
    for item in loaded.global_subagents.iter().filter(|it| it.enabled) {
        claude_agent_texts.insert(item.id.clone(), render_claude_agent_markdown(item));
    }

    // Phase 2: Discover all targets and capture preflight CAS snapshots.
    let discovery_ctx = TargetDiscoveryContext {
        home_dir: &opts.home_dir,
        hub_dir: &opts.hub_dir,
        t3_userdata_dir: &t3_userdata_dir,
        project_root: opts.project_root.as_deref(),
        extra_skill_paths: &opts.extra_skill_paths,
    };
    let discovered = discover_targets(&discovery_ctx, &loaded)?;

    let snapshots = discovered
        .targets
        .iter()
        .map(|target| read_file_snapshot(&target.path))
        .collect::<T3Result<Vec<_>>>()?;
    let prepared = preflight::prepare(opts, &loaded, &discovered.targets, &snapshots)?;
    let active_mode_text = render_active_orchestration_mode(&prepared.rendered.directive);
    let mut planned = prepared.adoptions;
    for (target, before) in discovered.targets.iter().zip(snapshots) {
        let action = plan_target_action(
            target,
            &before,
            &prepared.rendered,
            &active_mode_text,
            project_table_block.as_deref(),
            &claude_agent_texts,
        )?;
        if let PlannedAction::Create { ref content, .. }
        | PlannedAction::Update { ref content, .. } = action
        {
            fs_cas::validate_output_size(&target.path, content.len())?;
        }
        planned.push(PlannedTarget {
            path: target.path.clone(),
            kind: target.kind,
            before,
            action,
        });
    }

    if opts.check_only {
        return Ok(build_check_report(&planned));
    }

    // Publish state last, under the same CAS and rollback journal as adopted templates and hosts.
    planned.push(prepared.state);

    // Phase 3 & 4: Transactional apply + post-commit verification with reverse rollback.
    let mut journal: Vec<JournalEntry> = Vec::new();
    let mut results: Vec<SyncTargetResult> = Vec::with_capacity(planned.len());

    let commit_res = apply_and_verify_transaction(
        &planned,
        &loaded,
        &discovery_ctx,
        &discovered.agy_signature,
        &mut journal,
        &mut results,
        &mut before_write,
        &mut after_publish,
    );

    if let Err(cause) = commit_res {
        let rollback_failures = rollback_journal(&journal);
        if rollback_failures.is_empty() {
            return Err(T3Error::Other(format!(
                "sync transaction failed (all writes rolled back cleanly): {cause}"
            )));
        }
        return Err(T3Error::Other(format!(
            "sync transaction failed with rollback errors [{}]; cause: {cause}",
            rollback_failures.join("; ")
        )));
    }

    results.retain(|item| item.kind != TargetKind::SyncState);
    Ok(build_write_report(results))
}

fn plan_target_action(
    target: &DiscoveredTarget,
    before: &FileSnapshot,
    rendered: &preflight::Rendered,
    active_mode_text: &str,
    project_table_block: Option<&str>,
    claude_agent_texts: &BTreeMap<String, String>,
) -> T3Result<PlannedAction> {
    match target.kind {
        TargetKind::CustomTemplate | TargetKind::SyncState => Err(T3Error::Protocol(
            "internal sync file discovered as a host target".to_owned(),
        )),
        TargetKind::GlobalAgentsMd | TargetKind::HostRuleFile | TargetKind::AgyRuleFile => {
            let after_orch = compose_orchestrator_block(
                &before.text,
                Some(&rendered.directive),
                &KNOWN_STOP_HEADERS,
            )?
            .unwrap_or_else(|| before.text.clone());
            let final_text = compose_managed_block(
                &after_orch,
                Some(&rendered.table),
                GLOBAL_SUBAGENTS_START,
                GLOBAL_SUBAGENTS_END,
            )?
            .unwrap_or(after_orch);
            Ok(plan_replace_action(before, final_text))
        }
        TargetKind::ActiveOrchestrationMode => {
            Ok(plan_replace_action(before, active_mode_text.to_owned()))
        }
        TargetKind::ProjectAgentsMd => {
            if !before.exists && project_table_block.is_none() {
                return Ok(PlannedAction::Unchanged);
            }
            let final_text = compose_managed_block(
                &before.text,
                project_table_block,
                PROJECT_SUBAGENTS_START,
                PROJECT_SUBAGENTS_END,
            )?
            .unwrap_or_else(|| before.text.clone());
            Ok(plan_replace_action(before, final_text))
        }
        TargetKind::RoutingSkill => {
            if !before.exists {
                return Ok(PlannedAction::Create {
                    content: rendered.skill.clone(),
                    mode: DEFAULT_MARKDOWN_MODE,
                });
            }
            if !is_hub_managed_skill_content(&before.text) {
                return Ok(PlannedAction::SkipUnmanaged("unmanaged-user-skill"));
            }
            Ok(plan_replace_action(before, rendered.skill.clone()))
        }
        TargetKind::ClaudeAgent => {
            if target.remove_if_managed {
                if !before.exists {
                    return Ok(PlannedAction::Unchanged);
                }
                if !is_hub_managed_agent_content(&before.text) {
                    return Ok(PlannedAction::SkipUnmanaged("unmanaged-user-agent"));
                }
                return Ok(PlannedAction::Remove);
            }
            let Some(ref id) = target.subagent_id else {
                return Err(T3Error::Protocol(format!(
                    "missing subagent id for Claude agent target: {}",
                    target.path.display()
                )));
            };
            let Some(desired) = claude_agent_texts.get(id) else {
                return Ok(PlannedAction::Unchanged);
            };
            if !before.exists {
                return Ok(PlannedAction::Create {
                    content: desired.clone(),
                    mode: DEFAULT_MARKDOWN_MODE,
                });
            }
            if !is_hub_managed_agent_content(&before.text) {
                return Ok(PlannedAction::SkipUnmanaged("unmanaged-user-agent"));
            }
            Ok(plan_replace_action(before, desired.clone()))
        }
    }
}

fn plan_replace_action(before: &FileSnapshot, desired: String) -> PlannedAction {
    if !before.exists {
        PlannedAction::Create {
            content: desired,
            mode: DEFAULT_MARKDOWN_MODE,
        }
    } else if before.text == desired {
        PlannedAction::Unchanged
    } else {
        PlannedAction::Update {
            content: desired,
            mode: before.mode.unwrap_or(DEFAULT_MARKDOWN_MODE),
        }
    }
}

fn build_check_report(planned: &[PlannedTarget]) -> SyncReport {
    let mut targets = Vec::with_capacity(planned.len());
    let mut unchanged_count = 0usize;
    let mut drifted_count = 0usize;
    let mut skipped_unmanaged_count = 0usize;

    for plan in planned {
        let (status, drifted, skipped, detail) = match &plan.action {
            PlannedAction::Create { .. } => {
                drifted_count += 1;
                (
                    SyncTargetStatus::Drifted,
                    true,
                    false,
                    Some("missing".to_owned()),
                )
            }
            PlannedAction::Update { .. } => {
                drifted_count += 1;
                (
                    SyncTargetStatus::Drifted,
                    true,
                    false,
                    Some("outdated".to_owned()),
                )
            }
            PlannedAction::Remove => {
                drifted_count += 1;
                (
                    SyncTargetStatus::Drifted,
                    true,
                    false,
                    Some("stale-managed-file".to_owned()),
                )
            }
            PlannedAction::Unchanged => {
                unchanged_count += 1;
                (SyncTargetStatus::Unchanged, false, false, None)
            }
            PlannedAction::SkipUnmanaged(reason) => {
                skipped_unmanaged_count += 1;
                (
                    SyncTargetStatus::SkippedUnmanaged,
                    false,
                    true,
                    Some((*reason).to_owned()),
                )
            }
        };
        targets.push(SyncTargetResult {
            path: plan.path.clone(),
            kind: plan.kind,
            status,
            changed: false,
            drifted,
            skipped_unmanaged: skipped,
            detail,
        });
    }

    SyncReport {
        ok: true,
        check_only: true,
        drifted: drifted_count > 0,
        created_count: 0,
        updated_count: 0,
        removed_count: 0,
        unchanged_count,
        drifted_count,
        skipped_unmanaged_count,
        rolled_back: false,
        rollback_failures: Vec::new(),
        targets,
    }
}

fn build_write_report(targets: Vec<SyncTargetResult>) -> SyncReport {
    let mut created_count = 0usize;
    let mut updated_count = 0usize;
    let mut removed_count = 0usize;
    let mut unchanged_count = 0usize;
    let mut skipped_unmanaged_count = 0usize;

    for item in &targets {
        match item.status {
            SyncTargetStatus::Created => created_count += 1,
            SyncTargetStatus::Updated => updated_count += 1,
            SyncTargetStatus::Removed => removed_count += 1,
            SyncTargetStatus::Unchanged => unchanged_count += 1,
            SyncTargetStatus::SkippedUnmanaged => skipped_unmanaged_count += 1,
            SyncTargetStatus::Drifted => {}
        }
    }

    SyncReport {
        ok: true,
        check_only: false,
        drifted: false,
        created_count,
        updated_count,
        removed_count,
        unchanged_count,
        drifted_count: 0,
        skipped_unmanaged_count,
        rolled_back: false,
        rollback_failures: Vec::new(),
        targets,
    }
}
