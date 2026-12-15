//! Drawer context, plugin host, settings, memory access, embedding, and runtime-hint
//! wire contracts re-exported through [`crate::hud`].

use serde::{Deserialize, Serialize};

const fn is_false(v: &bool) -> bool {
    !*v
}

// ---------------------------------------------------------------------------
// Drawer Context, Plugins & Settings
// ---------------------------------------------------------------------------

/// Request payload for `hub:getContext`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudHubContextRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Summary counters inside `hub:getContext`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudHubContextCounts {
    pub active_plugins: u64,
    pub active_skills: u64,
    pub active_mcps: u64,
    pub active_hooks: u64,
    pub project_memories: u64,
    pub subagents: u64,
}

/// Response returned by `hub:getContext`.
///
/// Optional string identity/context fields (`threadId`, `environmentId`,
/// `localEnvironmentId`, `projectId`, `projectRoot`, `projectSlug`,
/// `projectTitle`, `activeProvider`, `activeModel`) may arrive either omitted
/// (error responses) or explicitly `null` (new/draft sessions in `t3-daemon::context`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudHubContextResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_environment_id: Option<String>,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<HudHubContextCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_project_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Flattened plugin manifest + runtime listing info inside `hubPlugins:list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudPluginInfo {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub version: String,
    pub author: String,
    pub category: String,
    pub official: bool,
    pub description: String,
    pub description_en: String,
    pub icon: String,
    pub repo_url: String,
    pub slots: Vec<String>,
    pub backend: Option<String>,
    pub ui: Option<String>,
    pub capabilities: Vec<String>,
    pub installed: bool,
    pub enabled: bool,
    pub revision: u64,
    pub installed_at: Option<String>,
    pub source: String,
    pub trust_level: String,
    pub plugin_dir: String,
    pub has_ui: bool,
    pub has_backend: bool,
}

/// Response returned by `hubPlugins:list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudPluginsListResponse {
    pub ok: bool,
    pub state_status: String,
    pub plugins_dir: String,
    pub state_file: String,
    pub installed: Vec<HudPluginInfo>,
    pub catalog: Vec<HudPluginInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for `guardian:set`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGuardianSetRequest {
    pub enabled: bool,
}

/// Response returned by `guardian:status` and `guardian:set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudGuardianStatusResponse {
    pub ok: bool,
    pub enabled: bool,
    pub loaded: bool,
    pub label: String,
    pub plist_path: String,
    pub watch_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<String>,
}

/// Official telemetry config settings block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudOfficialTelemetryConfig {
    pub disable_official_telemetry: bool,
    pub sync_shell_profile_telemetry_opt_out: bool,
}

/// Official telemetry live process verification block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudOfficialTelemetryRuntime {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_off: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otel_off: Option<bool>,
    pub restart_required: bool,
}

/// Request payload for `settings:officialTelemetry:update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudOfficialTelemetryUpdateRequest {
    pub disable_official_telemetry: bool,
}

/// Response returned by `settings:officialTelemetry:get` and `:update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudOfficialTelemetryStatusResponse {
    pub ok: bool,
    pub config: HudOfficialTelemetryConfig,
    pub configuration_error: bool,
    pub profile: String,
    pub policy: String,
    pub runtime: HudOfficialTelemetryRuntime,
}

/// Request payload for `hub:update:check`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudUpdateCheckRequest {
    #[serde(default)]
    pub background: bool,
}

/// Response returned by `hub:update:check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudUpdateCheckResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response returned by `hub:update:runtime`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudUpdateRuntimeResponse {
    pub ok: bool,
    pub runtime: String,
    pub version: String,
    pub backend_hash: String,
    pub bridge_hash: Option<String>,
}

/// Single provider resource item (MCP, Skill, or Plugin) in `providerResources:list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudProviderResourceItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub provider: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub readonly: bool,
}

/// Per-provider resource counts inside `providerResources:list`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudProviderResourceCounts {
    pub mcp: usize,
    pub skills: usize,
    pub plugins: usize,
}

/// Grouped provider resources row inside `providerResources:list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudProviderResourceGroup {
    pub id: String,
    pub label: String,
    pub mcp: Vec<HudProviderResourceItem>,
    pub skills: Vec<HudProviderResourceItem>,
    pub plugins: Vec<HudProviderResourceItem>,
    pub counts: HudProviderResourceCounts,
}

/// Response returned by `providerResources:list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudProviderResourcesListResponse {
    pub ok: bool,
    pub providers: Vec<HudProviderResourceGroup>,
}

// ---------------------------------------------------------------------------
// Memory Access, Embedding & Runtime Hints
// ---------------------------------------------------------------------------

/// Per-instance host onboarding status inside memory access/setup responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudProviderAccessStatus {
    pub instance_id: String,
    pub display_name: String,
    pub driver: String,
    pub host: String,
    pub status: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub runtime: String,
    pub custom_config_dir: bool,
}

/// Aggregated host onboarding summary inside memory access/setup responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudMemorySetupSummary {
    pub configured: usize,
    pub missing: usize,
    pub conflict: usize,
    pub unsupported: usize,
    pub unknown: usize,
    pub pending: usize,
    pub providers: Vec<HudProviderAccessStatus>,
    pub runtime: String,
    pub checked_at: String,
}

/// Request payload for `memory:agentAccess:set`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudMemoryAccessSetRequest {
    pub enabled: bool,
}

/// Response returned by `memory:agentAccess:get` and `memory:agentAccess:set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudMemoryAccessStatus {
    pub ok: bool,
    pub enabled: Option<bool>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub registered: Vec<String>,
    #[serde(default)]
    pub pending: Vec<String>,
    #[serde(default)]
    pub hosts: Vec<HudProviderAccessStatus>,
    #[serde(default)]
    pub connections: Vec<HudProviderAccessStatus>,
    pub setup_summary: HudMemorySetupSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response returned by `memory:setup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudMemorySetupResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub registered: Vec<String>,
    #[serde(default)]
    pub pending: Vec<String>,
    #[serde(default)]
    pub hosts: Vec<HudProviderAccessStatus>,
    #[serde(default)]
    pub connections: Vec<HudProviderAccessStatus>,
    pub setup_summary: HudMemorySetupSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Curated local embedding preset descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudEmbedPreset {
    pub id: String,
    pub model_id: String,
    pub label: String,
    pub dim: usize,
    pub est_ram_mb: u32,
    pub ceiling_mb: u32,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_recommended: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommend_badge: Option<String>,
}

/// Response returned by `embed:status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudEmbedStatusResponse {
    pub ok: bool,
    pub ready: bool,
    pub running: bool,
    pub mode: String,
    pub url: String,
    pub port: u16,
    pub model_id: Option<String>,
    pub active_model_id: Option<String>,
    pub configured_model_id: Option<String>,
    pub custom_model_id: Option<String>,
    pub use_mirror: bool,
    pub dim: Option<usize>,
    pub presets: Vec<HudEmbedPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_stats: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switching: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_job: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_active_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_limit_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_trimmed_count: Option<u64>,
}

/// Default hint strings nested under `memory:runtimeHints:get` / `:set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudRuntimeHintsDefaults {
    pub plan_update_hint: String,
    pub acp48k_fallback_hint: String,
}

/// Request payload for `memory:runtimeHints:set`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HudRuntimeHintsSetRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_update_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp48k_fallback_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<bool>,
}

/// Response returned by `memory:runtimeHints:get` and `memory:runtimeHints:set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HudRuntimeHintsResponse {
    pub ok: bool,
    pub trusted: bool,
    pub version: u64,
    pub enabled: bool,
    pub scope: String,
    pub plan_update_hint: String,
    pub acp48k_fallback_hint: String,
    pub updated_at: Option<String>,
    pub persisted: bool,
    pub is_default: bool,
    pub fallback: bool,
    pub corrupted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub max_length: u64,
    pub defaults: HudRuntimeHintsDefaults,
}
