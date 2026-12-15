//! Deterministic target discovery across Hub files, host rule documents,
//! AGY instances, Claude subagent files, and routing skills.

use super::blocks::assert_no_symlink_path;
use super::config::{LoadedSyncConfig, validate_subagent_id};
use super::render::ROUTING_SKILL_NAME;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use t3_core::{T3Error, T3Result};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Standard global host rule files relative to `home_dir`.
pub const DEFAULT_GLOBAL_RULE_RELATIVE_PATHS: [&str; 4] = [
    ".codex/AGENTS.md",
    ".pi/agent/AGENTS.md",
    ".config/muse/AGENTS.md",
    ".claude/CLAUDE.md",
];

/// Optional host skill roots. Sync only owns the routing package within an existing root.
pub const HOST_SKILL_DIRS: [&str; 4] = [
    ".claude/skills",
    ".codex/skills",
    ".config/muse/skills",
    ".gemini/config/skills",
];

/// Logical category of a synchronized target file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    /// `<hub_dir>/global-AGENTS.md`
    GlobalAgentsMd,
    /// `<hub_dir>/ACTIVE_ORCHESTRATION_MODE.md`
    ActiveOrchestrationMode,
    /// Standard host rule file (`~/.codex/AGENTS.md`, `~/.pi/agent/AGENTS.md`, etc.)
    HostRuleFile,
    /// Antigravity rule file (`~/.gemini/antigravity/rules/AGENTS.md` or instance `config/rules/AGENTS.md`)
    AgyRuleFile,
    /// Project-level `<project_root>/AGENTS.md` (when project subagents config or file exists)
    ProjectAgentsMd,
    /// `t3-subagent-routing/SKILL.md`
    RoutingSkill,
    /// `~/.claude/agents/<id>.md`
    ClaudeAgent,
    /// A validated template created by explicit adoption.
    CustomTemplate,
    /// Private hashes of the last synchronized managed blocks.
    SyncState,
}

/// A single discovered file target participating in a sync transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredTarget {
    /// Absolute target file path.
    pub path: PathBuf,
    /// Target category governing rendering and ownership protection.
    pub kind: TargetKind,
    /// Subagent ID when `kind == TargetKind::ClaudeAgent`.
    pub subagent_id: Option<String>,
    /// True for stale `.claude/agents/*.md` entries that should be removed if Hub-managed.
    pub remove_if_managed: bool,
}

/// Structural snapshot of discovered AGY directories for post-commit validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyTreeSignature {
    /// Discovered AGY instance directory names (sorted).
    pub instances: Vec<String>,
    /// Directory identities `(path, dev, ino)` observed during discovery.
    pub dir_identities: Vec<(PathBuf, Option<u64>, Option<u64>)>,
}

/// Output of target discovery for a sync run.
#[derive(Debug, Clone)]
pub struct DiscoveredTargets {
    /// Ordered, deduplicated list of targets to check or synchronize.
    pub targets: Vec<DiscoveredTarget>,
    /// AGY tree structural signature captured during preflight discovery.
    pub agy_signature: AgyTreeSignature,
}

/// Inputs required for target discovery.
#[derive(Debug, Clone)]
pub struct TargetDiscoveryContext<'a> {
    /// User home directory.
    pub home_dir: &'a Path,
    /// T3 Hub state/config directory.
    pub hub_dir: &'a Path,
    /// T3 Code userdata directory (`<home_dir>/.t3/userdata` by default).
    pub t3_userdata_dir: &'a Path,
    /// Optional project root.
    pub project_root: Option<&'a Path>,
    /// Optional additional routing skill paths.
    pub extra_skill_paths: &'a [PathBuf],
}

enum EntryProbe {
    Missing,
    RegularFile,
    Directory(fs::Metadata),
}

fn probe_entry_no_symlink(path: &Path) -> T3Result<EntryProbe> {
    assert_no_symlink_path(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() {
                return Err(T3Error::SymlinkEscape {
                    path: path.to_path_buf(),
                });
            }
            if ft.is_dir() {
                Ok(EntryProbe::Directory(meta))
            } else if ft.is_file() {
                Ok(EntryProbe::RegularFile)
            } else {
                Err(T3Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsafe special file encountered: {}", path.display()),
                )))
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(EntryProbe::Missing),
        Err(err) => Err(T3Error::Io(err)),
    }
}

fn probe_dir_only(path: &Path, label: &str) -> T3Result<Option<fs::Metadata>> {
    match probe_entry_no_symlink(path)? {
        EntryProbe::Missing => Ok(None),
        EntryProbe::Directory(meta) => {
            // Confirm directory is enumerable (fail-closed on EACCES/EIO).
            let _ = fs::read_dir(path)?;
            Ok(Some(meta))
        }
        EntryProbe::RegularFile => Err(T3Error::Protocol(format!(
            "{label} is not a directory: {}",
            path.display()
        ))),
    }
}

fn probe_regular_file_only(path: &Path, label: &str) -> T3Result<bool> {
    match probe_entry_no_symlink(path)? {
        EntryProbe::Missing => Ok(false),
        EntryProbe::RegularFile => Ok(true),
        EntryProbe::Directory(_) => Err(T3Error::Protocol(format!(
            "{label} is a directory instead of a regular file: {}",
            path.display()
        ))),
    }
}

fn dir_dev_ino(meta: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    #[cfg(unix)]
    {
        (Some(meta.dev()), Some(meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (None, None)
    }
}

fn record_dir_identity(
    dir_identities: &mut Vec<(PathBuf, Option<u64>, Option<u64>)>,
    path: &Path,
    meta: &fs::Metadata,
) {
    let (dev, ino) = dir_dev_ino(meta);
    dir_identities.push((path.to_path_buf(), dev, ino));
}

fn collect_agy_rules_dir(
    rules_dir: &Path,
    targets: &mut Vec<DiscoveredTarget>,
    seen: &mut BTreeSet<PathBuf>,
    dir_identities: &mut Vec<(PathBuf, Option<u64>, Option<u64>)>,
) -> T3Result<()> {
    let Some(rules_meta) = probe_dir_only(rules_dir, "AGY rules directory")? else {
        return Ok(());
    };
    record_dir_identity(dir_identities, rules_dir, &rules_meta);

    // Match `src/hub-subagents.cjs:1924`: only manage `AGENTS.md`; never touch user `GEMINI.md`.
    let agents_path = rules_dir.join("AGENTS.md");
    let _ = probe_regular_file_only(&agents_path, "AGY AGENTS.md")?;
    if seen.insert(agents_path.clone()) {
        targets.push(DiscoveredTarget {
            path: agents_path,
            kind: TargetKind::AgyRuleFile,
            subagent_id: None,
            remove_if_managed: false,
        });
    }
    Ok(())
}

/// Discovers all sync targets across Hub files, global hosts, AGY instances,
/// Claude agents, routing skills, and optional project rules.
///
/// Encountering any symlink along a target path or AGY instance directory
/// immediately aborts discovery with [`T3Error::SymlinkEscape`].
pub fn discover_targets(
    ctx: &TargetDiscoveryContext<'_>,
    config: &LoadedSyncConfig,
) -> T3Result<DiscoveredTargets> {
    assert_no_symlink_path(ctx.home_dir)?;
    assert_no_symlink_path(ctx.hub_dir)?;
    assert_no_symlink_path(ctx.t3_userdata_dir)?;

    let mut targets: Vec<DiscoveredTarget> = Vec::new();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut agy_instances: Vec<String> = Vec::new();
    let mut dir_identities: Vec<(PathBuf, Option<u64>, Option<u64>)> = Vec::new();

    // 1. Always-present Hub managed files.
    let global_agents = ctx.hub_dir.join("global-AGENTS.md");
    let _ = probe_regular_file_only(&global_agents, "global-AGENTS.md")?;
    if seen.insert(global_agents.clone()) {
        targets.push(DiscoveredTarget {
            path: global_agents,
            kind: TargetKind::GlobalAgentsMd,
            subagent_id: None,
            remove_if_managed: false,
        });
    }

    let active_mode = ctx.hub_dir.join("ACTIVE_ORCHESTRATION_MODE.md");
    let _ = probe_regular_file_only(&active_mode, "ACTIVE_ORCHESTRATION_MODE.md")?;
    if seen.insert(active_mode.clone()) {
        targets.push(DiscoveredTarget {
            path: active_mode,
            kind: TargetKind::ActiveOrchestrationMode,
            subagent_id: None,
            remove_if_managed: false,
        });
    }

    // 2. Standard global host rule files (only when file or parent dir exists).
    for rel in DEFAULT_GLOBAL_RULE_RELATIVE_PATHS {
        let host_path = ctx.home_dir.join(rel);
        let file_exists = probe_regular_file_only(&host_path, "host rule file")?;
        let parent_exists = match host_path.parent() {
            Some(parent) => probe_dir_only(parent, "host rule parent directory")?.is_some(),
            None => false,
        };
        if (file_exists || parent_exists) && seen.insert(host_path.clone()) {
            targets.push(DiscoveredTarget {
                path: host_path,
                kind: TargetKind::HostRuleFile,
                subagent_id: None,
                remove_if_managed: false,
            });
        }
    }

    // 3. Global AGY rules: ~/.gemini/antigravity/rules/AGENTS.md.
    let gemini_agy_dir = ctx.home_dir.join(".gemini").join("antigravity");
    if let Some(gem_meta) = probe_dir_only(&gemini_agy_dir, "AGY global directory")? {
        record_dir_identity(&mut dir_identities, &gemini_agy_dir, &gem_meta);
        collect_agy_rules_dir(
            &gemini_agy_dir.join("rules"),
            &mut targets,
            &mut seen,
            &mut dir_identities,
        )?;
    }

    // 4. Core routing skills + AGY instance rules & skills.
    let mut skill_paths: Vec<PathBuf> = vec![
        ctx.hub_dir
            .join("skills")
            .join(ROUTING_SKILL_NAME)
            .join("SKILL.md"),
        ctx.home_dir
            .join(".agents")
            .join("skills")
            .join(ROUTING_SKILL_NAME)
            .join("SKILL.md"),
    ];

    for rel in HOST_SKILL_DIRS {
        let root = ctx.home_dir.join(rel);
        if probe_dir_only(&root, "host skills directory")?.is_some() {
            skill_paths.push(root.join(ROUTING_SKILL_NAME).join("SKILL.md"));
        }
    }

    let agy_root = ctx.t3_userdata_dir.join("providers").join("antigravity");
    if let Some(root_meta) = probe_dir_only(&agy_root, "AGY providers directory")? {
        record_dir_identity(&mut dir_identities, &agy_root, &root_meta);
        let mut names: Vec<String> = Vec::new();
        for entry in fs::read_dir(&agy_root)? {
            let entry = entry?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();

        for name in names {
            let inst_dir = agy_root.join(&name);
            if name == ".DS_Store" || name == ".localized" {
                let _ = probe_regular_file_only(&inst_dir, "AGY metadata file")?;
                continue;
            }
            if name.starts_with("skills-archived") {
                let _ = probe_dir_only(&inst_dir, "AGY archived skills directory")?;
                continue;
            }
            let Some(inst_meta) = probe_dir_only(&inst_dir, "AGY instance directory")? else {
                continue;
            };
            agy_instances.push(name);
            record_dir_identity(&mut dir_identities, &inst_dir, &inst_meta);

            let cfg_dir = inst_dir.join("config");
            let Some(cfg_meta) = probe_dir_only(&cfg_dir, "AGY instance config directory")? else {
                continue;
            };
            record_dir_identity(&mut dir_identities, &cfg_dir, &cfg_meta);

            collect_agy_rules_dir(
                &cfg_dir.join("rules"),
                &mut targets,
                &mut seen,
                &mut dir_identities,
            )?;

            let skills_dir = cfg_dir.join("skills");
            if let Some(skills_meta) = probe_dir_only(&skills_dir, "AGY skills directory")? {
                record_dir_identity(&mut dir_identities, &skills_dir, &skills_meta);
                let pkg_dir = skills_dir.join(ROUTING_SKILL_NAME);
                if let Some(pkg_meta) = probe_dir_only(&pkg_dir, "AGY routing skill directory")? {
                    record_dir_identity(&mut dir_identities, &pkg_dir, &pkg_meta);
                }
                skill_paths.push(pkg_dir.join("SKILL.md"));
            }
        }
    }

    for extra in ctx.extra_skill_paths {
        assert_no_symlink_path(extra)?;
        skill_paths.push(extra.clone());
    }

    skill_paths.sort();
    for sp in skill_paths {
        let _ = probe_regular_file_only(&sp, "routing SKILL.md")?;
        if seen.insert(sp.clone()) {
            targets.push(DiscoveredTarget {
                path: sp,
                kind: TargetKind::RoutingSkill,
                subagent_id: None,
                remove_if_managed: false,
            });
        }
    }

    // 5. Claude agents directory (~/.claude/agents/*.md).
    let claude_agents_dir = ctx.home_dir.join(".claude").join("agents");
    let claude_dir_exists =
        probe_dir_only(&claude_agents_dir, "Claude agents directory")?.is_some();

    let mut enabled_global: Vec<&super::config::SubagentSpec> = config
        .global_subagents
        .iter()
        .filter(|item| item.enabled)
        .collect();
    enabled_global.sort_by(|a, b| a.id.cmp(&b.id));
    let mut enabled_ids: BTreeSet<String> = BTreeSet::new();

    for item in enabled_global {
        validate_subagent_id(&item.id)?;
        enabled_ids.insert(item.id.clone());
        let agent_path = claude_agents_dir.join(format!("{}.md", item.id));
        let _ = probe_regular_file_only(&agent_path, "Claude agent file")?;
        if seen.insert(agent_path.clone()) {
            targets.push(DiscoveredTarget {
                path: agent_path,
                kind: TargetKind::ClaudeAgent,
                subagent_id: Some(item.id.clone()),
                remove_if_managed: false,
            });
        }
    }

    if claude_dir_exists {
        let mut md_files: Vec<String> = Vec::new();
        for entry in fs::read_dir(&claude_agents_dir)? {
            let entry = entry?;
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname.ends_with(".md") {
                md_files.push(fname);
            }
        }
        md_files.sort();
        for fname in md_files {
            let Some(stem) = fname.strip_suffix(".md") else {
                continue;
            };
            if enabled_ids.contains(stem) {
                continue;
            }
            let stale_path = claude_agents_dir.join(&fname);
            let _ = probe_regular_file_only(&stale_path, "existing Claude agent file")?;
            if seen.insert(stale_path.clone()) {
                targets.push(DiscoveredTarget {
                    path: stale_path,
                    kind: TargetKind::ClaudeAgent,
                    subagent_id: Some(stem.to_owned()),
                    remove_if_managed: true,
                });
            }
        }
    }

    // 6. Optional project-level AGENTS.md:
    //    Always inspect when `project_root` is given and either project subagents
    //    config exists OR `<project_root>/AGENTS.md` already exists on disk (so
    //    stale `t3-hub-project-subagents` blocks are detected by `--check` and
    //    stripped on `sync` without touching unmanaged user prose).
    if let Some(project_root) = ctx.project_root {
        let proj_agents = project_root.join("AGENTS.md");
        let proj_agents_exists = probe_regular_file_only(&proj_agents, "project AGENTS.md")?;
        if (config.has_project_config || proj_agents_exists) && seen.insert(proj_agents.clone()) {
            targets.push(DiscoveredTarget {
                path: proj_agents,
                kind: TargetKind::ProjectAgentsMd,
                subagent_id: None,
                remove_if_managed: false,
            });
        }
    }

    agy_instances.sort();
    dir_identities.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(DiscoveredTargets {
        targets,
        agy_signature: AgyTreeSignature {
            instances: agy_instances,
            dir_identities,
        },
    })
}
