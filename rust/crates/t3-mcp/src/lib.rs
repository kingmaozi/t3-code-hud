//! Zero-trust T3 Hub MCP JSON-RPC 2.0 stdio server, `<5ms` read-only silent
//! memory recall hook engine, and lossless multi-host MCP configuration syncer.

pub mod backend;
pub mod hook;
pub mod host_sync;
pub mod memory_access;
mod memory_access_targets;
pub mod memory_connections;
pub mod runtime_hints;
pub mod server;
pub mod stop_hook;
mod transcript_search;

pub use backend::{
    CodeGraphBackend, CodeGraphHookBackend, MemoryBackend, PlanBackend, SkillBackend,
};
pub use hook::{
    DEDUP_LOCK_TIMEOUT, MAX_SESSION_DEDUP_HASHES, MIN_PRE_INVOCATION_PROMPT_CHARS,
    PRE_INVOCATION_CHAR_BUDGET, SESSION_START_CHAR_BUDGET, fact_hash, run_pre_invocation,
    run_pre_invocation_with_codegraph, run_pre_invocation_with_host, run_session_start,
    run_session_start_with_codegraph, session_dedup_filename, session_dedup_filename_for,
};
pub use host_sync::{
    DEFAULT_SERVER_NAME as DEFAULT_SYNC_SERVER_NAME, HostConfigFormat, MAX_HOST_CONFIG_BYTES,
    McpServerSpec, SyncOutcome, remove_host_config, remove_json_host, remove_toml_host,
    sync_host_config, sync_json_host, sync_toml_host,
};
pub use memory_access::{
    MemoryAccessConfig, MemoryAccessManager, ProviderAccessStatus, SetupSummary,
    write_memory_access,
};
pub use memory_connections::get_memory_connections;
pub use runtime_hints::{
    DEFAULT_ACP_48K_FALLBACK_HINT, DEFAULT_PLAN_UPDATE_HINT, RUNTIME_HINTS_FILENAME,
    RUNTIME_HINTS_MAX_BYTES, RUNTIME_HINTS_MAX_LENGTH, RUNTIME_HINTS_SCOPE, RUNTIME_HINTS_VERSION,
    get_t3_runtime_hints, set_t3_runtime_hints,
};
pub use server::{
    DEFAULT_FRAME_BODY_TIMEOUT, DEFAULT_MEMORY_LIMIT, DEFAULT_PROTOCOL_VERSION,
    DEFAULT_SERVER_NAME, FrameMode, MAX_FRAME_BYTES, MAX_MEMORY_LIMIT, MIN_MEMORY_LIMIT, McpServer,
    MemoryAccessStatus, agent_write_scope, bounded_memory_limit, read_frame,
    read_frame_with_timeout, read_memory_access, tool_definitions, write_frame,
};

use t3_protocol::mcp::ACTIVE_TOOL_NAMES;

/// Crate version exported for CLI diagnostics and `initialize.serverInfo`.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Returns the list of active T3 Hub MCP tool names.
#[must_use]
pub const fn active_tools() -> &'static [&'static str] {
    &ACTIVE_TOOL_NAMES
}
