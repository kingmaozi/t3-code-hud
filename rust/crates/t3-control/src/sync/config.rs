//! Configuration loading, strict fail-closed validation, custom template
//! snapshots, and project subagent merging for `t3-hub sync`.

use super::blocks::{FileSnapshot, assert_no_symlink_path, read_file_snapshot_limited};
pub use super::project_path::{
    LEGACY_PROJECT_SUBAGENTS_DIR, legacy_project_subagents_path, slug_from_project_root,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use t3_core::{T3Error, T3Result};

/// Filename of the global subagents configuration inside `<hub_dir>`.
pub const SUBAGENTS_FILENAME: &str = "subagents.json";
/// Filename of the global orchestration configuration inside `<hub_dir>`.
pub const ORCHESTRATION_CONFIG_FILENAME: &str = "orchestration-config.json";
/// Optional custom orchestrator directive template filename inside `<hub_dir>`.
pub const CUSTOM_DIRECTIVE_FILENAME: &str = "orchestrator-directive.custom.md";
/// Optional custom global subagents table inside `<hub_dir>`.
pub const CUSTOM_SUBAGENTS_TABLE_FILENAME: &str = "subagents-table.custom.md";
/// Optional custom routing skill template filename inside `<hub_dir>`.
pub const CUSTOM_ROUTING_SKILL_FILENAME: &str = "routing-skill.custom.md";

/// Maximum size in bytes for custom template files (64 KiB).
pub const MAX_CUSTOM_TEMPLATE_BYTES: u64 = 64 * 1024;
/// Maximum size in bytes for JSON configuration files (2 MiB).
pub const MAX_CONFIG_JSON_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum characters retained in a normalized `tableSummary` field.
pub const MAX_TABLE_SUMMARY_CHARS: usize = 120;
/// Maximum allowed subagent prompt instruction length.
pub const MAX_SUBAGENT_PROMPT_CHARS: usize = 119_900;

/// Supported provider instance IDs.
pub const VALID_PROVIDERS: [&str; 5] = ["muse", "codex", "pi", "antigravity", "claudeAgent"];
/// Supported subagent roles.
pub const VALID_ROLES: [&str; 6] = [
    "research",
    "implementation",
    "general",
    "design",
    "test",
    "review",
];
/// Supported avatar color names.
pub const VALID_AVATAR_COLORS: [&str; 7] =
    ["teal", "blue", "indigo", "pink", "amber", "cyan", "violet"];

const COMMON_EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];
const ANTIGRAVITY_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];
const CLAUDE_EFFORTS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultrathink"];

/// Effective memory access policy for a subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryPolicy {
    /// Allowed to search and write verified durable memory entries.
    ReadWrite,
    /// Allowed to search memory read-only; writes forbidden.
    ReadOnly,
    /// Memory tools disabled for this role.
    Off,
}

impl MemoryPolicy {
    /// Returns the canonical lowercase policy identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadWrite => "readwrite",
            Self::ReadOnly => "readonly",
            Self::Off => "off",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "readwrite" => Some(Self::ReadWrite),
            "readonly" => Some(Self::ReadOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    fn default_for_id(id: &str) -> Self {
        if matches!(id, "explorer" | "qa" | "code-review") {
            Self::Off
        } else {
            Self::ReadWrite
        }
    }
}

/// Optional fallback model target for a subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackTarget {
    /// Fallback provider instance ID.
    pub provider_instance_id: String,
    /// Fallback model identifier.
    pub model: String,
    /// Fallback reasoning effort level.
    pub effort: String,
}

/// Validated subagent routing specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentSpec {
    /// Stable subagent identifier (also used for `.claude/agents/<id>.md`).
    pub id: String,
    /// Display name (defaults to `id`).
    pub name: String,
    /// Semantic role category (`research`, `implementation`, `design`, `test`, `review`, `general`, or empty).
    pub role: String,
    /// Optional badge label.
    pub tool_badge: String,
    /// Target provider instance ID (`muse`, `codex`, `pi`, `antigravity`, `claudeAgent`).
    pub provider_instance_id: String,
    /// Target model identifier.
    pub model: String,
    /// Target reasoning effort level.
    pub effort: String,
    /// Human-readable description of the role.
    pub description: String,
    /// System prompt instructions injected for this role.
    pub system_prompt: String,
    /// Optional concise summary shown in Markdown routing tables.
    pub table_summary: Option<String>,
    /// Whether this role is active.
    pub enabled: bool,
    /// Whether this role is marked builtin.
    pub builtin: bool,
    /// Whether a project entry overrides a global role with the same `id`.
    pub overrides_global: bool,
    /// Memory access policy (`readwrite`, `readonly`, `off`).
    pub memory_policy: MemoryPolicy,
    /// UI avatar color.
    pub avatar_color: String,
    /// Optional validated fallback target.
    pub fallback_target: Option<FallbackTarget>,
}

/// Unified orchestration collaboration mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwarmMode {
    /// Commander-first delegation mode (`ON`).
    On,
    /// Standard direct collaboration mode (`OFF`).
    Off,
}

impl SwarmMode {
    /// Returns `"on"` or `"off"`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

/// Validated `<hub_dir>/orchestration-config.json` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationConfig {
    /// Policy schema version (must be `2`).
    pub policy_version: u32,
    /// Active collaboration mode (`on` or `off`).
    pub swarm_mode: SwarmMode,
    /// Whether top-level sessions strictly delegate by default.
    pub strict_commander_only: bool,
    /// Maximum concurrent delegated agents (`1..=20`).
    pub max_parallel_agents: u32,
    /// Whether parallel workers default to worktree isolation.
    pub auto_worktree_isolation: bool,
}

/// Snapshot of an optional custom template file under `<hub_dir>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomTemplateSnapshot {
    /// Path to the custom template file.
    pub path: PathBuf,
    /// CAS snapshot (`exists == false` when absent).
    pub snapshot: FileSnapshot,
}

impl CustomTemplateSnapshot {
    /// Returns the template text if the template file exists.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        if self.snapshot.exists {
            Some(self.snapshot.text.as_str())
        } else {
            None
        }
    }
}

/// Complete, validated configuration bundle loaded for a single sync run.
#[derive(Debug, Clone)]
pub struct LoadedSyncConfig {
    /// Path to `<hub_dir>/subagents.json`.
    pub global_subagents_path: PathBuf,
    /// CAS snapshot of `<hub_dir>/subagents.json`.
    pub global_subagents_snapshot: FileSnapshot,
    /// Validated global subagent entries.
    pub global_subagents: Vec<SubagentSpec>,
    /// Path to `<hub_dir>/orchestration-config.json`.
    pub orchestration_config_path: PathBuf,
    /// CAS snapshot of `<hub_dir>/orchestration-config.json`.
    pub orchestration_config_snapshot: FileSnapshot,
    /// Validated global orchestration config.
    pub orchestration: OrchestrationConfig,
    /// Optional custom orchestrator directive template snapshot.
    pub custom_directive: CustomTemplateSnapshot,
    /// Optional custom global subagents table snapshot.
    pub custom_subagents_table: CustomTemplateSnapshot,
    /// Optional custom routing skill template snapshot.
    pub custom_routing_skill: CustomTemplateSnapshot,
    /// Path to active project subagents JSON (`<project_root>/.t3/hub/subagents.json`
    /// or legacy `<hub_dir>/project-subagents/<slug>-<hash>.json`) if `project_root` was provided.
    pub project_subagents_path: Option<PathBuf>,
    /// CAS snapshot of the active project subagents JSON path if `project_root` was provided.
    pub project_subagents_snapshot: Option<FileSnapshot>,
    /// Secondary candidate project subagents path + snapshot watched during post-commit CAS.
    pub(super) secondary_project_subagents_snapshot: Option<(PathBuf, FileSnapshot)>,
    /// Whether a project subagents configuration existed on disk (new or legacy path).
    pub has_project_config: bool,
    /// Validated project-scoped subagent entries (empty if absent).
    pub project_subagents: Vec<SubagentSpec>,
    /// Effective enabled subagents after merging global and project overrides.
    pub effective_subagents: Vec<SubagentSpec>,
}

/// Validates a subagent ID against path-traversal and filename safety rules.
pub fn validate_subagent_id(id: &str) -> T3Result<()> {
    if id.is_empty()
        || id.len() > 128
        || id == "."
        || id == ".."
        || id.contains("..")
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        return Err(T3Error::Protocol(format!("invalid subagent id: {id:?}")));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(T3Error::Protocol(format!(
            "subagent id must start with an ASCII letter or digit: {id:?}"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(T3Error::Protocol(format!(
            "subagent id contains disallowed characters: {id:?}"
        )));
    }
    Ok(())
}

/// Normalizes a `tableSummary` string (collapses whitespace, trims, caps at 120 chars).
#[must_use]
pub fn normalize_table_summary(raw: &str) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (idx, ch) in collapsed.chars().enumerate() {
        if idx >= MAX_TABLE_SUMMARY_CHARS {
            break;
        }
        out.push(ch);
    }
    Some(out)
}

fn allowed_efforts_for_provider(provider: &str) -> &'static [&'static str] {
    match provider {
        "antigravity" => &ANTIGRAVITY_EFFORTS,
        "claudeAgent" => &CLAUDE_EFFORTS,
        _ => &COMMON_EFFORTS,
    }
}

fn validate_provider_model_effort(
    provider: &str,
    model: &str,
    effort: &str,
    ctx: &str,
) -> T3Result<()> {
    if !VALID_PROVIDERS.contains(&provider) {
        return Err(T3Error::Protocol(format!(
            "{ctx}: invalid providerInstanceId {provider:?}"
        )));
    }
    if model.is_empty() {
        return Err(T3Error::Protocol(format!("{ctx}: model must not be empty")));
    }
    if effort.is_empty() {
        return Err(T3Error::Protocol(format!(
            "{ctx}: effort must not be empty"
        )));
    }
    let allowed = allowed_efforts_for_provider(provider);
    if !allowed.contains(&effort) {
        return Err(T3Error::Protocol(format!(
            "{ctx}: invalid effort {effort:?} for provider {provider:?} (allowed: {})",
            allowed.join(", ")
        )));
    }
    Ok(())
}

fn optional_str_field(obj: &Map<String, Value>, key: &str, ctx: &str) -> T3Result<Option<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(T3Error::Protocol(format!(
            "{ctx}: `{key}` must be a string"
        ))),
    }
}

fn optional_bool_field(obj: &Map<String, Value>, key: &str, ctx: &str) -> T3Result<Option<bool>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(T3Error::Protocol(format!(
            "{ctx}: `{key}` must be a boolean"
        ))),
    }
}

fn default_avatar_color(id: &str) -> &'static str {
    match id {
        "worker" => "blue",
        "frontend" => "amber",
        "qa" => "cyan",
        "code-review" => "violet",
        _ => "teal",
    }
}

fn parse_fallback_target(obj: &Map<String, Value>, ctx: &str) -> T3Result<Option<FallbackTarget>> {
    let Some(val) = obj.get("fallbackTarget") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(fb) = val.as_object() else {
        return Err(T3Error::Protocol(format!(
            "{ctx}: `fallbackTarget` must be a JSON object"
        )));
    };
    let provider = optional_str_field(fb, "providerInstanceId", ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();
    let model = optional_str_field(fb, "model", ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();
    let effort = optional_str_field(fb, "effort", ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();
    let fb_ctx = format!("{ctx}.fallbackTarget");
    validate_provider_model_effort(&provider, &model, &effort, &fb_ctx)?;
    Ok(Some(FallbackTarget {
        provider_instance_id: provider,
        model,
        effort,
    }))
}

fn parse_subagent_item(val: &Value, is_project: bool, index: usize) -> T3Result<SubagentSpec> {
    let scope = if is_project { "project" } else { "global" };
    let ctx = format!("{scope} subagents[{index}]");
    let Some(obj) = val.as_object() else {
        return Err(T3Error::Protocol(format!(
            "{ctx}: entry must be a JSON object"
        )));
    };

    let raw_id = optional_str_field(obj, "id", &ctx)?;
    let raw_name = optional_str_field(obj, "name", &ctx)?;
    let id = raw_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| raw_name.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .ok_or_else(|| T3Error::Protocol(format!("{ctx}: missing required `id` or `name`")))?
        .to_owned();
    validate_subagent_id(&id)?;

    let name = raw_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_owned();

    let role = optional_str_field(obj, "role", &ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();
    if !role.is_empty() && !VALID_ROLES.contains(&role.as_str()) {
        return Err(T3Error::Protocol(format!(
            "{ctx} ({id}): invalid role {role:?}"
        )));
    }

    let tool_badge = optional_str_field(obj, "toolBadge", &ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();

    let provider_instance_id = optional_str_field(obj, "providerInstanceId", &ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();
    let model = optional_str_field(obj, "model", &ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();
    let effort = optional_str_field(obj, "effort", &ctx)?
        .unwrap_or_default()
        .trim()
        .to_owned();
    let item_ctx = format!("{ctx} ({id})");
    validate_provider_model_effort(&provider_instance_id, &model, &effort, &item_ctx)?;

    let description = optional_str_field(obj, "description", &item_ctx)?.unwrap_or_default();
    let system_prompt = optional_str_field(obj, "systemPrompt", &item_ctx)?.unwrap_or_default();
    if system_prompt.chars().count() > MAX_SUBAGENT_PROMPT_CHARS {
        return Err(T3Error::Protocol(format!(
            "{item_ctx}: systemPrompt exceeds maximum allowed length"
        )));
    }
    let table_summary = optional_str_field(obj, "tableSummary", &item_ctx)?
        .as_deref()
        .and_then(normalize_table_summary);

    let enabled = optional_bool_field(obj, "enabled", &item_ctx)?.unwrap_or(true);
    let builtin = optional_bool_field(obj, "builtin", &item_ctx)?.unwrap_or(false);
    let overrides_global =
        optional_bool_field(obj, "overridesGlobal", &item_ctx)?.unwrap_or(is_project);

    let memory_policy = match optional_str_field(obj, "memoryPolicy", &item_ctx)? {
        Some(raw) => MemoryPolicy::parse(raw.trim()).ok_or_else(|| {
            T3Error::Protocol(format!("{item_ctx}: invalid memoryPolicy {raw:?}"))
        })?,
        None => MemoryPolicy::default_for_id(&id),
    };

    let avatar_color = match optional_str_field(obj, "avatarColor", &item_ctx)? {
        Some(raw) => {
            let trimmed = raw.trim();
            if !VALID_AVATAR_COLORS.contains(&trimmed) {
                return Err(T3Error::Protocol(format!(
                    "{item_ctx}: invalid avatarColor {trimmed:?}"
                )));
            }
            trimmed.to_owned()
        }
        None => default_avatar_color(&id).to_owned(),
    };

    let fallback_target = parse_fallback_target(obj, &item_ctx)?;

    Ok(SubagentSpec {
        id,
        name,
        role,
        tool_badge,
        provider_instance_id,
        model,
        effort,
        description,
        system_prompt,
        table_summary,
        enabled,
        builtin,
        overrides_global,
        memory_policy,
        avatar_color,
        fallback_target,
    })
}

/// Parses and strictly validates a `subagents.json` document.
///
/// Accepts either a top-level JSON array or a JSON object containing an `items`
/// or `subagents` array. Rejects malformed JSON, invalid entries, and duplicate IDs.
pub fn parse_subagents_json(raw: &str, is_project: bool) -> T3Result<Vec<SubagentSpec>> {
    let parsed: Value = serde_json::from_str(raw).map_err(|err| {
        T3Error::Protocol(format!(
            "failed to parse {} subagents.json: {err}",
            if is_project { "project" } else { "global" }
        ))
    })?;

    let arr = if let Some(items) = parsed.as_array() {
        items
    } else if let Some(obj) = parsed.as_object() {
        obj.get("items")
            .and_then(Value::as_array)
            .or_else(|| obj.get("subagents").and_then(Value::as_array))
            .ok_or_else(|| {
                T3Error::Protocol(
                    "subagents.json object must contain an `items` or `subagents` array".to_owned(),
                )
            })?
    } else {
        return Err(T3Error::Protocol(
            "subagents.json root must be a JSON array or object".to_owned(),
        ));
    };

    let mut seen_ids = BTreeSet::new();
    let mut specs = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let spec = parse_subagent_item(item, is_project, idx)?;
        if !seen_ids.insert(spec.id.clone()) {
            return Err(T3Error::Protocol(format!(
                "duplicate subagent id in subagents.json: {}",
                spec.id
            )));
        }
        specs.push(spec);
    }
    Ok(specs)
}

/// Parses and strictly validates `<hub_dir>/orchestration-config.json`.
///
/// Fail-closed: requires a JSON object with `policyVersion == 2`, `swarmMode` in
/// `{"on", "off"}`, and no retired non-`"off"` `orchestratorMode`.
pub fn parse_orchestration_config_json(raw: &str) -> T3Result<OrchestrationConfig> {
    let parsed: Value = serde_json::from_str(raw).map_err(|err| {
        T3Error::Protocol(format!("failed to parse orchestration-config.json: {err}"))
    })?;
    let Some(obj) = parsed.as_object() else {
        return Err(T3Error::Protocol(
            "orchestration-config.json root must be a JSON object".to_owned(),
        ));
    };

    let policy_version = match obj.get("policyVersion").and_then(Value::as_u64) {
        Some(2) => 2,
        Some(other) => {
            return Err(T3Error::Protocol(format!(
                "orchestration-config.json requires policyVersion == 2 (found {other})"
            )));
        }
        None => {
            return Err(T3Error::Protocol(
                "orchestration-config.json missing valid integer policyVersion == 2".to_owned(),
            ));
        }
    };

    if let Some(orch_val) = obj.get("orchestratorMode")
        && !orch_val.is_null()
    {
        let Some(orch_str) = orch_val.as_str() else {
            return Err(T3Error::Protocol(
                "orchestration-config.json `orchestratorMode` must be a string".to_owned(),
            ));
        };
        if !orch_str.eq_ignore_ascii_case("off") {
            return Err(T3Error::Protocol(format!(
                "retired orchestratorMode {orch_str:?} is not supported under policyVersion 2"
            )));
        }
    }

    let swarm_mode = match obj.get("swarmMode").and_then(Value::as_str) {
        Some(s) if s.eq_ignore_ascii_case("on") => SwarmMode::On,
        Some(s) if s.eq_ignore_ascii_case("off") => SwarmMode::Off,
        Some(other) => {
            return Err(T3Error::Protocol(format!(
                "orchestration-config.json invalid swarmMode {other:?} (expected \"on\" or \"off\")"
            )));
        }
        None => {
            return Err(T3Error::Protocol(
                "orchestration-config.json missing required string `swarmMode`".to_owned(),
            ));
        }
    };

    let strict_commander_only =
        optional_bool_field(obj, "strictCommanderOnly", "orchestration-config.json")?
            .unwrap_or(swarm_mode == SwarmMode::On);

    let max_parallel_agents = match obj.get("maxParallelAgents") {
        None | Some(Value::Null) => 6,
        Some(val) => {
            let Some(n) = val.as_u64() else {
                return Err(T3Error::Protocol(
                    "orchestration-config.json `maxParallelAgents` must be an integer in 1..=20"
                        .to_owned(),
                ));
            };
            if !(1..=20).contains(&n) {
                return Err(T3Error::Protocol(format!(
                    "orchestration-config.json `maxParallelAgents` out of range (1..=20): {n}"
                )));
            }
            n as u32
        }
    };

    let auto_worktree_isolation =
        optional_bool_field(obj, "autoWorktreeIsolation", "orchestration-config.json")?
            .unwrap_or(true);

    Ok(OrchestrationConfig {
        policy_version,
        swarm_mode,
        strict_commander_only,
        max_parallel_agents,
        auto_worktree_isolation,
    })
}

/// Merges global and project subagent specifications into the sorted effective
/// enabled set (matching `buildEffective` in `src/hub-subagents.cjs`).
#[must_use]
pub fn merge_effective_subagents(
    global_items: &[SubagentSpec],
    project_items: &[SubagentSpec],
) -> Vec<SubagentSpec> {
    let mut effective: BTreeMap<String, SubagentSpec> = BTreeMap::new();
    for g in global_items.iter().filter(|item| item.enabled) {
        effective.entry(g.id.clone()).or_insert_with(|| g.clone());
    }

    for p in project_items.iter().filter(|item| item.enabled) {
        if effective.contains_key(&p.id) {
            if p.overrides_global {
                effective.insert(p.id.clone(), p.clone());
            }
        } else {
            let collides_with_disabled_global = global_items.iter().any(|g| g.id == p.id);
            if collides_with_disabled_global && !p.overrides_global {
                continue;
            }
            effective.insert(p.id.clone(), p.clone());
        }
    }

    for p in project_items.iter().filter(|item| !item.enabled) {
        if p.overrides_global {
            effective.remove(&p.id);
        }
    }

    effective.into_values().collect()
}

fn load_custom_template(hub_dir: &Path, filename: &str) -> T3Result<CustomTemplateSnapshot> {
    let path = hub_dir.join(filename);
    let snapshot = read_file_snapshot_limited(&path, MAX_CUSTOM_TEMPLATE_BYTES)?;
    Ok(CustomTemplateSnapshot { path, snapshot })
}

/// Loads and strictly validates all configuration and optional templates for a
/// sync run.
///
/// Global `<hub_dir>/subagents.json` and `<hub_dir>/orchestration-config.json`
/// are strictly fail-closed: missing or malformed files always return `Err` and
/// never fall back to built-in defaults.
pub fn load_sync_config(hub_dir: &Path, project_root: Option<&Path>) -> T3Result<LoadedSyncConfig> {
    assert_no_symlink_path(hub_dir)?;

    let global_subagents_path = hub_dir.join(SUBAGENTS_FILENAME);
    let global_subagents_snapshot =
        read_file_snapshot_limited(&global_subagents_path, MAX_CONFIG_JSON_BYTES)?;
    if !global_subagents_snapshot.exists {
        return Err(T3Error::Protocol(format!(
            "missing required global subagents configuration: {}",
            global_subagents_path.display()
        )));
    }
    let global_subagents = parse_subagents_json(&global_subagents_snapshot.text, false)?;

    let orchestration_config_path = hub_dir.join(ORCHESTRATION_CONFIG_FILENAME);
    let orchestration_config_snapshot =
        read_file_snapshot_limited(&orchestration_config_path, MAX_CONFIG_JSON_BYTES)?;
    if !orchestration_config_snapshot.exists {
        return Err(T3Error::Protocol(format!(
            "missing required global orchestration configuration: {}",
            orchestration_config_path.display()
        )));
    }
    let orchestration = parse_orchestration_config_json(&orchestration_config_snapshot.text)?;

    let custom_directive = load_custom_template(hub_dir, CUSTOM_DIRECTIVE_FILENAME)?;
    let custom_subagents_table = load_custom_template(hub_dir, CUSTOM_SUBAGENTS_TABLE_FILENAME)?;
    let custom_routing_skill = load_custom_template(hub_dir, CUSTOM_ROUTING_SKILL_FILENAME)?;

    let (
        project_subagents_path,
        project_subagents_snapshot,
        secondary_project_subagents_snapshot,
        has_project_config,
        project_subagents,
    ) = if let Some(root) = project_root {
        assert_no_symlink_path(root)?;
        let new_path = root.join(".t3").join("hub").join(SUBAGENTS_FILENAME);
        let new_snap = read_file_snapshot_limited(&new_path, MAX_CONFIG_JSON_BYTES)?;
        if new_snap.exists {
            let items = parse_subagents_json(&new_snap.text, true)?;
            (Some(new_path), Some(new_snap), None, true, items)
        } else {
            let legacy_path = legacy_project_subagents_path(hub_dir, root)?;
            let legacy_snap = read_file_snapshot_limited(&legacy_path, MAX_CONFIG_JSON_BYTES)?;
            if legacy_snap.exists {
                let items = parse_subagents_json(&legacy_snap.text, true)?;
                (
                    Some(legacy_path),
                    Some(legacy_snap),
                    Some((new_path, new_snap)),
                    true,
                    items,
                )
            } else {
                (
                    Some(new_path),
                    Some(new_snap),
                    Some((legacy_path, legacy_snap)),
                    false,
                    Vec::new(),
                )
            }
        }
    } else {
        (None, None, None, false, Vec::new())
    };

    let effective_subagents = merge_effective_subagents(&global_subagents, &project_subagents);

    Ok(LoadedSyncConfig {
        global_subagents_path,
        global_subagents_snapshot,
        global_subagents,
        orchestration_config_path,
        orchestration_config_snapshot,
        orchestration,
        custom_directive,
        custom_subagents_table,
        custom_routing_skill,
        project_subagents_path,
        project_subagents_snapshot,
        secondary_project_subagents_snapshot,
        has_project_config,
        project_subagents,
        effective_subagents,
    })
}
