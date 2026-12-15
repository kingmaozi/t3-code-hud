//! Identify handwritten changes using the exact snapshots consumed by the CAS planner.
//! Only marked spans (or a whole, explicitly Hub-owned skill) are eligible for adoption.

use super::blocks::marked_span;
use super::{
    CustomTemplateSnapshot, DiscoveredTarget, FileSnapshot, GLOBAL_SUBAGENTS_END,
    GLOBAL_SUBAGENTS_START, LoadedSyncConfig, MAX_CUSTOM_TEMPLATE_BYTES, ORCHESTRATOR_END,
    ORCHESTRATOR_START, PlannedAction, PlannedTarget, SyncOptions, TargetKind, fs_cas,
    is_hub_managed_skill_content, normalize_custom_directive, normalize_custom_subagents_table,
    read_file_snapshot, render_orchestration_directive, render_routing_skill_markdown,
    render_subagents_table_block, validate_all_managed_blocks, validate_custom_routing_skill,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use t3_core::{T3Error, T3Result, sha256_hex};

const STATE_FILENAME: &str = "sync-state.json";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Block {
    OrchestratorDirective,
    SubagentsTable,
    RoutingSkill,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    targets: BTreeMap<PathBuf, BTreeMap<Block, String>>,
}

pub(super) struct Rendered {
    pub directive: String,
    pub table: String,
    pub skill: String,
}

impl Rendered {
    fn from_config(loaded: &LoadedSyncConfig) -> T3Result<Self> {
        let directive =
            render_orchestration_directive(&loaded.orchestration, loaded.custom_directive.text())?;
        let table = match loaded.custom_subagents_table.text() {
            Some(text) => normalize_custom_subagents_table(text)?,
            None => render_subagents_table_block(&loaded.global_subagents, false)?,
        };
        let skill = render_routing_skill_markdown(
            &loaded.effective_subagents,
            &loaded.orchestration,
            loaded.custom_routing_skill.text(),
        )?;
        Ok(Self {
            directive,
            table,
            skill,
        })
    }

    // Marker spans exclude the newline after the closing marker. A skill owns every byte.
    fn span(&self, block: Block) -> &str {
        match block {
            Block::OrchestratorDirective => self.directive.trim_end(),
            Block::SubagentsTable => self.table.trim_end(),
            Block::RoutingSkill => &self.skill,
        }
    }

    fn adopt(
        &mut self,
        block: Block,
        template: &CustomTemplateSnapshot,
        text: &str,
    ) -> T3Result<PlannedTarget> {
        if text.len() as u64 > MAX_CUSTOM_TEMPLATE_BYTES {
            return Err(T3Error::FileTooLarge {
                path: template.path.clone(),
                actual: text.len() as u64,
                limit: MAX_CUSTOM_TEMPLATE_BYTES,
            });
        }
        match block {
            Block::OrchestratorDirective => self.directive = normalize_custom_directive(text)?,
            Block::SubagentsTable => self.table = normalize_custom_subagents_table(text)?,
            Block::RoutingSkill => {
                validate_custom_routing_skill(text)?;
                self.skill = text.to_owned();
            }
        }
        private_plan(
            template.path.clone(),
            TargetKind::CustomTemplate,
            template.snapshot.clone(),
            text.to_owned(),
        )
    }
}

pub(super) struct Prepared {
    pub rendered: Rendered,
    pub adoptions: Vec<PlannedTarget>,
    pub state: PlannedTarget,
}

fn private_plan(
    path: PathBuf,
    kind: TargetKind,
    before: FileSnapshot,
    content: String,
) -> T3Result<PlannedTarget> {
    fs_cas::validate_output_size(&path, content.len())?;
    let action = if !before.exists {
        PlannedAction::Create {
            content,
            mode: 0o600,
        }
    } else if before.text == content && before.mode.is_none_or(|m| m == 0o600) {
        PlannedAction::Unchanged
    } else {
        PlannedAction::Update {
            content,
            mode: 0o600,
        }
    };
    Ok(PlannedTarget {
        path,
        kind,
        before,
        action,
    })
}

fn blocks_for(kind: TargetKind, before: &FileSnapshot) -> &'static [Block] {
    match kind {
        TargetKind::GlobalAgentsMd | TargetKind::HostRuleFile | TargetKind::AgyRuleFile => {
            &[Block::OrchestratorDirective, Block::SubagentsTable]
        }
        TargetKind::ActiveOrchestrationMode => &[Block::OrchestratorDirective],
        TargetKind::RoutingSkill
            if !before.exists || is_hub_managed_skill_content(&before.text) =>
        {
            &[Block::RoutingSkill]
        }
        _ => &[],
    }
}

impl Block {
    fn template(self, loaded: &LoadedSyncConfig) -> &CustomTemplateSnapshot {
        match self {
            Self::OrchestratorDirective => &loaded.custom_directive,
            Self::SubagentsTable => &loaded.custom_subagents_table,
            Self::RoutingSkill => &loaded.custom_routing_skill,
        }
    }

    fn extract(self, text: &str) -> T3Result<Option<&str>> {
        match self {
            Self::OrchestratorDirective => marked_span(text, ORCHESTRATOR_START, ORCHESTRATOR_END),
            Self::SubagentsTable => marked_span(text, GLOBAL_SUBAGENTS_START, GLOBAL_SUBAGENTS_END),
            Self::RoutingSkill => Ok(Some(text)),
        }
    }
}

type Edits<'a> = BTreeMap<Block, Vec<(&'a Path, &'a str)>>;

fn check_conflicts(edits: &Edits<'_>, adopt: bool) -> T3Result<()> {
    let mut conflicts = Vec::new();
    for (&block, candidates) in edits {
        let divergent = candidates.windows(2).any(|pair| pair[0].1 != pair[1].1);
        if !adopt || divergent {
            for (path, _) in candidates {
                conflicts.push(
                    serde_json::json!({"path": path.to_string_lossy(), "block": block, "divergent": divergent}),
                );
            }
        }
    }
    if !conflicts.is_empty() {
        let hint = if adopt {
            "Conflicting manual edits. Reconcile the listed files before --adopt-custom, or use --force to overwrite."
        } else {
            "Use --adopt-custom to save manual edits as *.custom.md or --force to overwrite."
        };
        return Err(T3Error::Other(serde_json::json!({
            "ok": false, "error": "managed_block_conflict", "conflicts": conflicts, "hint": hint,
        }).to_string()));
    }

    Ok(())
}

pub(super) fn prepare(
    opts: &SyncOptions,
    loaded: &LoadedSyncConfig,
    targets: &[DiscoveredTarget],
    snapshots: &[FileSnapshot],
) -> T3Result<Prepared> {
    let state_path = opts.hub_dir.join(STATE_FILENAME);
    let before_state = read_file_snapshot(&state_path)?;
    let mut state: State = if before_state.exists {
        serde_json::from_str(&before_state.text)
            .map_err(|e| T3Error::Protocol(format!("invalid {STATE_FILENAME}: {e}")))?
    } else {
        State::default()
    };

    let mut rendered = Rendered::from_config(loaded)?;
    let mut edits = Edits::new();
    let mut tracked = Vec::new();
    for (target, before) in targets.iter().zip(snapshots) {
        let path = target.path.as_path();
        if path == state_path
            || [
                Block::OrchestratorDirective,
                Block::SubagentsTable,
                Block::RoutingSkill,
            ]
            .iter()
            .any(|block| path == block.template(loaded).path)
        {
            return Err(T3Error::Protocol(format!(
                "target aliases sync metadata: {}",
                path.display()
            )));
        }
        let blocks = blocks_for(target.kind, before);
        if blocks.is_empty() {
            continue;
        }
        if target.kind != TargetKind::RoutingSkill {
            validate_all_managed_blocks(&before.text)?;
        }
        tracked.push((path, blocks));
        for &block in blocks {
            if opts.check_only
                || opts.force
                || !before.exists
                || block.template(loaded).snapshot.exists
            {
                continue;
            }
            let Some(current) = block.extract(&before.text)? else {
                continue;
            };
            let last = state
                .targets
                .get(path)
                .and_then(|hashes| hashes.get(&block));
            if current != rendered.span(block)
                && !last.is_some_and(|hash| *hash == sha256_hex(current.as_bytes()))
            {
                edits.entry(block).or_default().push((path, current));
            }
        }
    }

    check_conflicts(&edits, opts.adopt_custom)?;
    let mut adoptions = Vec::new();
    for (block, candidates) in edits {
        let Some((_, text)) = candidates.first() else {
            continue;
        };
        adoptions.push(rendered.adopt(block, block.template(loaded), text)?);
    }

    // Preserve the last known hashes of temporarily absent hosts and optional --extra-skill paths.
    for (path, blocks) in tracked {
        let hashes = state.targets.entry(path.to_owned()).or_default();
        for &block in blocks {
            hashes.insert(block, sha256_hex(rendered.span(block).as_bytes()));
        }
    }
    let json = serde_json::to_string_pretty(&state)
        .map_err(|e| T3Error::Protocol(format!("cannot encode {STATE_FILENAME}: {e}")))?;
    let state = private_plan(state_path, TargetKind::SyncState, before_state, json)?;
    Ok(Prepared {
        rendered,
        adoptions,
        state,
    })
}
