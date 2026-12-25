//! High-performance, zero-trust T3 Hub Memory Vault storage and hybrid search engine.
//!
//! 100% compatible with existing `~/.t3/hub/memory/index.sqlite` schema and
//! per-module Markdown files (`projects/<slug>/{constraints,architecture,pitfalls,topics}.md`
//! and `projects/<slug>/_worktrees/<worktree_id>/*.md`).

pub mod anti_pollution;
pub mod embed_client;
pub mod embed_ops;
pub mod embed_presets;
pub mod eval_harness;
mod lexical;
pub mod markdown;
pub mod rpc;
pub mod schema;
pub mod time;
pub mod vault;
pub mod vector_index;

pub use anti_pollution::{
    DEFAULT_MICRO_INDEX_MAX_CHARS, FormattedMicroIndex, LinkAnalysis, analyze_memory_links,
    detect_code_anchor_drifts, extract_code_anchors, extract_memory_links,
    format_project_micro_index, has_polarity_flip, is_auto_evolve_protected, is_pinned_or_core,
    jaccard, lexical_tokens,
};
pub use embed_client::{
    DEFAULT_EMBED_URL, EmbedBatch, EmbedHealth, EmbedProvider, LoopbackEmbedConfig,
    LoopbackEndpoint, LoopbackHttpEmbedClient, NoopEmbedProvider, parse_loopback_url,
};
pub use embed_ops::{build_embed_status, run_embed_switch, run_embed_test, run_embed_trim};
pub use embed_presets::{
    CURATED_EMBED_PRESETS, DEFAULT_EMBED_PORT, EMBED_CONFIG_FILENAME, EMBED_TEST_PROBE_TEXT,
    EmbedPersistedConfig, EmbedPreset, FTS_MODEL_ID, ValidatedModelId, read_embed_config,
    validate_embed_model_id, write_embed_config,
};
pub use markdown::{
    ALL_MODULES, ParsedMarkdownEntry, SyncStats, escape_markdown_body, parse_markdown_entries,
    serialize_entries, serialize_entries_with_extras, unescape_markdown_body_line,
};
pub use schema::{BackupReceipt, HistoryUnknownFields, RecordOwnership, VaultDb, VaultSyncRow};
pub use vault::{
    ConflictCandidate, ConsolidatePair, ConsolidateRequest, ConsolidateResponse,
    DEFAULT_DREAM_COOLDOWN_SECS, DreamPassResult, DreamRunOptions, HealthRequest, MemoryVault,
    MicroIndexCounts, MicroIndexRequest, MicroIndexResponse, PassBApplyRequest, PassBApplyResult,
    PassBKind, PassBProposal, PinToAgentsMdRequest, PinToAgentsMdResponse,
    ProjectMemoryDirResponse, PromoteRequest, PromoteResponse, ReindexRequest, ReindexResponse,
    RollbackResponse, SaveDetailedResponse, SaveOptions, SearchDetailedResponse, SyncResult,
    VaultConfig, WorktreeInfoResponse,
};
pub use vector_index::{
    BucketKey, VectorHit, VectorIndex, cosine_similarity, dot_product_f32_8wide, normalize_f32,
};

use std::path::Path;
use t3_core::{ProjectBinding, T3Result};
use t3_protocol::memory::{CeilingStatus, HealthResponse};

pub use t3_protocol::memory::{CodeAnchorDriftItem, DriftScanReport};

/// Crate version exported for CLI diagnostics.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Lightweight project-bound handle preserved for Phase 0 caller compatibility.
#[derive(Debug, Clone)]
pub struct MemoryVaultHandle {
    binding: ProjectBinding,
}

impl MemoryVaultHandle {
    /// Opens a project-bound handle after verifying the project directory.
    pub fn bind(project_root: impl AsRef<Path>) -> T3Result<Self> {
        let binding = ProjectBinding::bind(project_root)?;
        Ok(Self { binding })
    }

    /// Returns the verified [`ProjectBinding`].
    #[must_use]
    pub fn binding(&self) -> &ProjectBinding {
        &self.binding
    }

    /// Verifies the bound directory has not drifted and returns a baseline health response.
    pub fn verify_health_placeholder(&self) -> T3Result<HealthResponse> {
        self.binding.verify_unchanged()?;
        Ok(HealthResponse {
            ok: true,
            total: 0,
            pinned_count: 0,
            stale_count: 0,
            broken_links: Vec::new(),
            isolated_count: 0,
            ceiling_status: CeilingStatus::Ok,
            broken_count: 0,
            error: None,
        })
    }
}
