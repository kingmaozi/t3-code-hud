//! Core [`MemoryVault`] facade unifying SQLite WAL persistence, Markdown
//! reconciliation, in-memory SIMD vector search, anti-pollution guards, and
//! strict project/linked-worktree isolation.

#[path = "vault_ops.rs"]
mod ops;

pub use ops::{
    PinToAgentsMdRequest, PinToAgentsMdResponse, ProjectMemoryDirResponse, PromoteRequest,
    PromoteResponse, WorktreeInfoResponse,
};

use crate::anti_pollution::{
    DEFAULT_MICRO_INDEX_MAX_CHARS, analyze_memory_links, detect_code_anchor_drifts,
    extract_memory_links, format_project_micro_index, has_polarity_flip, is_auto_evolve_protected,
    is_pinned_or_core, jaccard, lexical_tokens,
};
use crate::embed_client::{EmbedHealth, EmbedProvider, NoopEmbedProvider};
use crate::markdown::{
    ALL_MODULES, SyncStats, has_any_markdown_changed, module_file_for, project_dir_for,
    record_file_sync_state, rewrite_project_modules, sync_project_markdown_under_lock,
};
use crate::schema::{
    MEMORY_SELECT_COLS, MEMORY_SELECT_COLS_M, RecordOwnership, VaultDb, cleanup_orphan_vectors,
    delete_meta, delete_record_by_id, delete_record_by_id_scoped, delete_vector, get_meta,
    get_records_by_ids, get_scoped_record_by_id, inspect_record_ownership, is_global_identifier,
    list_meta_by_prefix, parse_scope_strict, put_meta, put_vector, put_vector_if_current,
    query_data_version, row_to_record, slug_has_rows, sqlite_err, upsert_record,
};
use crate::time::{
    generate_mem_id, generate_revision_id, now_epoch_ms, now_iso, parse_iso_to_epoch_ms,
};
use crate::vector_index::{
    LEGACY_GEMMA_ALIASES, LEGACY_GEMMA_DIM, LEGACY_GEMMA_MODEL_ID, VectorIndex, cosine_similarity,
    dot_product_f32_8wide, normalize_f32,
};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, types::Value as SqlValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};
use t3_core::{
    FlockGuard, SECRET_ERROR, SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity,
    canonical_project_path, contains_secret, content_hash_for, infer_scope_from_kind_and_tags,
    kind_to_module, module_default_kind, module_header, normalize_project_root, scope_hash_for,
    slug_from_project_root,
};
pub use t3_protocol::memory::ConsolidateRequest;
use t3_protocol::memory::{
    CeilingStatus, DeleteRequest, DeleteResponse, HealthResponse, MemoryModule, MemoryRecord,
    MemoryRevision, MemoryScope, ModuleCounts, OverviewResponse, ProjectSummary, RollbackRequest,
    RollbackResponse as ProtocolRollbackResponse, SaveRequest, SaveResponse, ScopeFilter,
    SearchRequest, SearchResponse, VectorStats, VectorStatsResponse,
};

const EMBED_HEALTH_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_HISTORY_REVISIONS: usize = 10;
const MAX_META_BYTES: u64 = 1024 * 1024;
const REINDEX_BATCH_SIZE: usize = 16;
const PENDING_PROJECTION_PREFIX: &str = "pending_projection:";
const DREAM_LOCK_CORRUPT_STALE_SECS: u64 = 5;
const LEGACY_DREAM_JOURNALS: [&str; 2] = ["_state/dream-tx-journal.json", "_state/dream-tx.json"];

/// Configuration for opening a [`MemoryVault`].
#[derive(Debug, Clone)]
pub struct VaultConfig {
    /// Root directory of the memory vault (e.g., `~/.t3/hub/memory` or an isolated test dir).
    pub vault_dir: PathBuf,
    /// Additional roots forbidden as project roots (e.g., home dir, hub dir).
    pub forbidden_roots: Vec<PathBuf>,
    /// Fallback embedding model ID when provider health does not report one.
    pub default_embed_model_id: Option<String>,
}

impl VaultConfig {
    /// Creates a [`VaultConfig`] rooted at `vault_dir`.
    #[must_use]
    pub fn new(vault_dir: impl Into<PathBuf>) -> Self {
        Self {
            vault_dir: vault_dir.into(),
            forbidden_roots: Vec::new(),
            default_embed_model_id: None,
        }
    }
}

/// Extra options for [`MemoryVault::save_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveOptions {
    /// Enable automatic near-duplicate merge & same-topic evolution (default `true`).
    pub auto_evolve: bool,
}

impl Default for SaveOptions {
    fn default() -> Self {
        Self { auto_evolve: true }
    }
}

/// Extended search result including optional code-anchor drift warnings keyed by memory ID.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchDetailedResponse {
    /// Protocol-compatible search response payload.
    #[serde(flatten)]
    pub response: SearchResponse,
    /// Map of `memory_id -> drift_warning` populated when `check_code_anchors == Some(true)`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub drift_warnings: HashMap<String, String>,
}

/// Candidate conflicting memory returned when `SaveRequest::conflict_guard == Some(true)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictCandidate {
    /// Conflicting existing memory ID.
    pub id: String,
    /// Conflicting existing memory title.
    pub title: String,
    /// Module of the conflicting memory.
    pub module: MemoryModule,
    /// Leading content excerpt (`<= 160` chars).
    pub excerpt: String,
}

/// Extended save response carrying structured `conflictGuard` diagnostics and
/// Markdown outbox publication status alongside the protocol [`SaveResponse`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveDetailedResponse {
    /// Protocol-compatible save response payload.
    #[serde(flatten)]
    pub response: SaveResponse,
    /// `true` when `conflict_guard == Some(true)` blocked automatic merge/evolution.
    #[serde(default)]
    pub conflict: bool,
    /// Whether the record was actually written (`false` on conflict or error).
    #[serde(default)]
    pub saved: bool,
    /// Primary conflicting existing memory ID when `conflict == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_id: Option<String>,
    /// Machine-readable conflict reason (`polarity-flip-conflict`, `near-duplicate-conflict`, `similar-memory-conflict`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_reason: Option<String>,
    /// Up to 5 conflicting candidates when `conflict == true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<ConflictCandidate>,
    /// `true` when SQLite committed but Markdown/INDEX publication is still pending in the outbox.
    #[serde(default)]
    pub markdown_pending: bool,
}

/// Rollback response including the status of its committed Markdown projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<MemoryRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub markdown_pending: bool,
}

/// Candidate merge pair discovered during consolidation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolidatePair {
    /// Surviving memory ID.
    pub id: String,
    /// Duplicate memory ID merged into `id`.
    pub merge_id: String,
    /// Optional cosine similarity between vectors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cosine: Option<f64>,
    /// Jaccard similarity of titles.
    pub title_sim: f64,
    /// Jaccard similarity of `title + content`.
    pub lexical_sim: f64,
}

/// Response payload for [`MemoryVault::consolidate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolidateResponse {
    /// Operation success flag.
    pub ok: bool,
    /// Whether the request ran in dry-run mode.
    pub dry_run: bool,
    /// Number of duplicate pairs merged.
    pub merged_count: usize,
    /// Exact duplicate pairs retained due to history-cap or concurrent edit conflict.
    #[serde(default)]
    pub retained_exact_duplicates: usize,
    /// Duplicate pairs retained because at least one record is referenced via `[[...]]` or `supersedes_id`.
    #[serde(default)]
    pub retained_referenced_duplicates: usize,
    /// Candidate pairs (populated on dry-run or non-empty scan).
    #[serde(default)]
    pub pairs: Vec<ConsolidatePair>,
    /// Surviving updated records after merge.
    #[serde(default)]
    pub items: Vec<MemoryRecord>,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for [`MemoryVault::health`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Stale threshold in days (default 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_days: Option<u64>,
    /// Active memory ceiling (default 250).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling: Option<u64>,
    /// Optional explicit current time in epoch ms (for deterministic testing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_epoch_ms: Option<i64>,
}

/// Request payload for [`MemoryVault::build_micro_index`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroIndexRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Maximum output characters (default 450, min 80).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
    /// Maximum SQL rows scanned per scope (default 100, clamped to 20..=200).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// When `true`, include only project-shared records (exclude worktree-private records).
    #[serde(default)]
    pub shared_only: bool,
}

/// Module breakdown returned inside [`MicroIndexResponse`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroIndexCounts {
    /// Total visible memories counted.
    pub total: u64,
    /// Count in `constraints`.
    pub constraints: u64,
    /// Count in `architecture`.
    pub architecture: u64,
    /// Count in `pitfalls`.
    pub pitfalls: u64,
    /// Count in `topics`.
    pub topics: u64,
}

/// Response payload for [`MemoryVault::build_micro_index`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MicroIndexResponse {
    /// Operation success flag.
    pub ok: bool,
    /// `true` when no visible memories exist for the project.
    pub empty: bool,
    /// Resolved project slug.
    pub project_slug: String,
    /// Formatted micro-index text (`<= max_chars`).
    pub text: String,
    /// Included L0 record IDs.
    pub pinned_ids: Vec<String>,
    /// Included L1 record IDs.
    pub recent_ids: Vec<String>,
    /// Per-module counts.
    pub counts: MicroIndexCounts,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Request payload for [`MemoryVault::reindex_vectors`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexRequest {
    /// Bound project root path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Optional project slug assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Optional target model ID override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_model_id: Option<String>,
}

/// Response payload for [`MemoryVault::reindex_vectors`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReindexResponse {
    /// Operation success flag (`false` if embedding provider failed or partial failure occurred).
    pub ok: bool,
    /// Number of visible memories that needed embedding.
    pub queued: usize,
    /// Number of memories actually embedded and stored.
    pub indexed: usize,
    /// Number of queued memories that failed to embed or persist.
    #[serde(default)]
    pub failed_count: usize,
    /// `true` when the embedding provider is offline/unavailable (lexical fallback mode).
    #[serde(default)]
    pub degraded: bool,
    /// `true` if another reindex was already running.
    pub already_reindexing: bool,
    /// Active embedding model identifier used.
    pub model_id: String,
    /// Error message when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response payload for [`MemoryVault::sync_from_markdown_if_changed`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    /// Operation success flag.
    pub ok: bool,
    /// `true` if any Markdown file changed and triggered a write-locked sync.
    pub synced: bool,
    /// Number of changed Markdown files processed.
    pub changed_files: usize,
    /// Number of records inserted or updated in SQLite.
    pub upserted: usize,
    /// Number of records deleted from SQLite.
    pub deleted: usize,
}

#[derive(Debug, Clone)]
struct BoundProject {
    identity: VerifiedProjectIdentity,
    slug: String,
    canonical_root: PathBuf,
    canonical_root_str: String,
    input_root: PathBuf,
    worktree_id: String,
    branch_name: String,
    is_linked_worktree: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingProjection {
    slug: String,
    project_root: String,
    modules: Vec<MemoryModule>,
    worktree_id: String,
    #[serde(default)]
    deleted_worktree_hints: Vec<String>,
    updated_at: String,
}

/// Ordered cooperative write locks (`_state/vault.lock` acquired first, then
/// `_state/dream-tx.lock`; dropped in reverse LIFO order).
struct VaultWriteLocks {
    _dream_tx_lock: FlockGuard,
    _vault_lock: FlockGuard,
}

#[derive(Debug, Default)]
struct CachedHealth {
    fetched_at: Option<Instant>,
    health: Option<EmbedHealth>,
}

struct ReindexFlagGuard<'a>(&'a AtomicBool);

impl Drop for ReindexFlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// High-performance, zero-trust, strictly project-only T3 Hub Memory Vault.
pub struct MemoryVault {
    vault_dir: PathBuf,
    lock_path: PathBuf,
    vault_guard: SafePathGuard,
    forbidden_roots: Vec<PathBuf>,
    default_embed_model_id: String,
    read_only: bool,
    db: Mutex<VaultDb>,
    vector_index: RwLock<VectorIndex>,
    loaded_data_version: AtomicI64,
    embed_provider: Arc<dyn EmbedProvider>,
    health_cache: Mutex<CachedHealth>,
    reindexing: AtomicBool,
}

impl MemoryVault {
    /// Opens a [`MemoryVault`] backed by `vault_dir` and `embed_provider`.
    pub fn open(
        vault_dir: impl AsRef<Path>,
        embed_provider: Arc<dyn EmbedProvider>,
    ) -> T3Result<Self> {
        Self::open_with_config(VaultConfig::new(vault_dir.as_ref()), embed_provider)
    }

    /// Opens a [`MemoryVault`] in offline/lexical-only mode using [`NoopEmbedProvider`].
    pub fn open_offline(vault_dir: impl AsRef<Path>) -> T3Result<Self> {
        Self::open(vault_dir, Arc::new(NoopEmbedProvider))
    }

    /// Opens a [`MemoryVault`] with full [`VaultConfig`] customization.
    pub fn open_with_config(
        config: VaultConfig,
        embed_provider: Arc<dyn EmbedProvider>,
    ) -> T3Result<Self> {
        if let Ok(meta) = fs::symlink_metadata(&config.vault_dir)
            && meta.file_type().is_symlink()
        {
            return Err(T3Error::SymlinkEscape {
                path: config.vault_dir,
            });
        }
        fs::create_dir_all(&config.vault_dir)?;
        let vault_guard = SafePathGuard::new(&config.vault_dir)?;
        let vault_dir = vault_guard.anchor().to_path_buf();

        #[cfg(unix)]
        {
            let _ = vault_guard.open_verified_dir(Path::new("projects"), true)?;
            let _ = vault_guard.open_verified_dir(Path::new("_state"), true)?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(vault_dir.join("projects"))?;
            fs::create_dir_all(vault_dir.join("_state"))?;
        }

        let db = VaultDb::open_in_guard(&vault_guard, Path::new("index.sqlite"))?;

        // Clean up orphan vectors on startup and bulk-load pre-normalized vectors into memory.
        cleanup_orphan_vectors(db.conn())?;
        let vector_index = VectorIndex::load_from_db(db.conn())?;
        let data_version = query_data_version(db.conn())?;

        let mut forbidden_roots: Vec<PathBuf> = config
            .forbidden_roots
            .into_iter()
            .map(|p| normalize_project_root(&p))
            .collect();
        forbidden_roots.push(vault_dir.clone());

        let lock_path = vault_dir.join("_state").join("vault.lock");
        let default_embed_model_id = config
            .default_embed_model_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "local".to_owned());

        let vault = Self {
            vault_dir,
            lock_path,
            vault_guard,
            forbidden_roots,
            default_embed_model_id,
            read_only: false,
            db: Mutex::new(db),
            vector_index: RwLock::new(vector_index),
            loaded_data_version: AtomicI64::new(data_version),
            embed_provider,
            health_cache: Mutex::new(CachedHealth::default()),
            reindexing: AtomicBool::new(false),
        };

        // Recover any pending transactional outbox projections left by an interrupted write
        // so deleted SQLite entries can never resurrect from stale Markdown files.
        vault.recover_all_pending_projections()?;
        Ok(vault)
    }

    /// Opens an existing [`MemoryVault`] in strict 100% read-only mode (for Silent Hook
    /// or pure-read callers): opens SQLite with `SQLITE_OPEN_READ_ONLY`, executes zero DDL,
    /// zero migrations, zero orphan cleanup, and never creates directories or lock files.
    pub fn open_readonly(
        config: VaultConfig,
        embed_provider: Arc<dyn EmbedProvider>,
    ) -> T3Result<Self> {
        let meta = fs::symlink_metadata(&config.vault_dir)?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape {
                path: config.vault_dir,
            });
        }
        if !meta.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(format!(
                "vault path is not a directory: {}",
                config.vault_dir.display()
            )));
        }

        let vault_guard = SafePathGuard::new(&config.vault_dir)?;
        let vault_dir = vault_guard.anchor().to_path_buf();
        let db = VaultDb::open_readonly_in_guard(&vault_guard, Path::new("index.sqlite"))?;
        let vector_index = VectorIndex::load_from_db(db.conn())?;
        let data_version = query_data_version(db.conn())?;

        let mut forbidden_roots: Vec<PathBuf> = config
            .forbidden_roots
            .into_iter()
            .map(|p| normalize_project_root(&p))
            .collect();
        forbidden_roots.push(vault_dir.clone());

        let lock_path = vault_dir.join("_state").join("vault.lock");
        let default_embed_model_id = config
            .default_embed_model_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "local".to_owned());

        Ok(Self {
            vault_dir,
            lock_path,
            vault_guard,
            forbidden_roots,
            default_embed_model_id,
            read_only: true,
            db: Mutex::new(db),
            vector_index: RwLock::new(vector_index),
            loaded_data_version: AtomicI64::new(data_version),
            embed_provider,
            health_cache: Mutex::new(CachedHealth::default()),
            reindexing: AtomicBool::new(false),
        })
    }

    /// Convenience constructor opening an existing vault read-only with [`NoopEmbedProvider`].
    pub fn open_readonly_offline(vault_dir: impl AsRef<Path>) -> T3Result<Self> {
        Self::open_readonly(
            VaultConfig::new(vault_dir.as_ref()),
            Arc::new(NoopEmbedProvider),
        )
    }

    /// Returns `true` if this vault was opened in strict read-only mode.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Returns the canonical vault directory path.
    #[must_use]
    pub fn vault_dir(&self) -> &Path {
        &self.vault_dir
    }

    /// Returns the OS kernel flock file path used to serialize writes.
    #[must_use]
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Invalidates the cached embedding health probe result.
    pub fn invalidate_embed_health_cache(&self) {
        if let Ok(mut guard) = self.health_cache.lock() {
            guard.fetched_at = None;
            guard.health = None;
        }
    }

    /// Returns the total number of pre-normalized vectors loaded in memory.
    #[must_use]
    pub fn indexed_vector_count(&self) -> usize {
        self.vector_index
            .read()
            .map_or(0, |idx| idx.total_vectors())
    }

    fn require_writable(&self) -> T3Result<()> {
        if self.read_only {
            return Err(T3Error::Other(
                "memory vault is opened in read-only mode".to_owned(),
            ));
        }
        Ok(())
    }

    fn lock_db(&self) -> T3Result<std::sync::MutexGuard<'_, VaultDb>> {
        self.db
            .lock()
            .map_err(|_| T3Error::Other("vault database mutex poisoned".to_owned()))
    }

    /// Checks `PRAGMA data_version` and reloads the in-memory [`VectorIndex`]
    /// whenever another process or connection has modified `index.sqlite`.
    fn refresh_vector_index_if_stale(&self, conn: &Connection) -> T3Result<bool> {
        let cur = query_data_version(conn)?;
        let prev = self.loaded_data_version.load(Ordering::Acquire);
        if cur == prev {
            return Ok(false);
        }
        let fresh = VectorIndex::load_from_db(conn)?;
        if let Ok(mut idx) = self.vector_index.write() {
            *idx = fresh;
            self.loaded_data_version.store(cur, Ordering::Release);
            return Ok(true);
        }
        Err(T3Error::Other("vector index lock poisoned".to_owned()))
    }

    /// Acquires `_state/vault.lock` and `_state/dream-tx.lock` in fixed order
    /// via `FlockGuard::lock_exclusive_in_guard`, rejects active Node lock owners,
    /// and blocks writes when any pending legacy Dream transaction journal exists.
    fn acquire_write_locks(&self) -> T3Result<VaultWriteLocks> {
        self.require_writable()?;
        #[cfg(unix)]
        {
            let _ = self
                .vault_guard
                .open_verified_dir(Path::new("_state"), true)?;
        }

        let vault_lock =
            FlockGuard::lock_exclusive_in_guard(&self.vault_guard, Path::new("_state/vault.lock"))?;
        let dream_tx_lock = FlockGuard::lock_exclusive_in_guard(
            &self.vault_guard,
            Path::new("_state/dream-tx.lock"),
        )?;

        self.assert_no_active_node_dream_lock()?;
        self.assert_no_pending_legacy_journal()?;

        Ok(VaultWriteLocks {
            _dream_tx_lock: dream_tx_lock,
            _vault_lock: vault_lock,
        })
    }

    fn assert_no_active_node_dream_lock(&self) -> T3Result<()> {
        let rel = Path::new("_state/dream-tx.lock");
        let full = self.vault_dir.join(rel);
        let bytes = match self.vault_guard.read_regular_limited(rel, 64 * 1024) {
            Ok(b) => b,
            Err(T3Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }

        match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(map)) => {
                let pid_opt = map
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&p| p > 0);
                let token_ok = map
                    .get("token")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                if let (Some(pid), true) = (pid_opt, token_ok) {
                    if pid != std::process::id() && pid_is_alive(pid) {
                        return Err(T3Error::LockBusy { path: full });
                    }
                    return Ok(());
                }
                // Corrupt non-empty lock metadata: honor Node's 5-second stale window.
                if is_recent_file(&full, Duration::from_secs(DREAM_LOCK_CORRUPT_STALE_SECS)) {
                    return Err(T3Error::LockBusy { path: full });
                }
                Ok(())
            }
            _ => {
                if is_recent_file(&full, Duration::from_secs(DREAM_LOCK_CORRUPT_STALE_SECS)) {
                    return Err(T3Error::LockBusy { path: full });
                }
                Ok(())
            }
        }
    }

    fn assert_no_pending_legacy_journal(&self) -> T3Result<()> {
        for rel_str in LEGACY_DREAM_JOURNALS {
            let rel = Path::new(rel_str);
            let resolved = self.vault_guard.assert_no_symlink_segments(rel, true)?;
            match fs::symlink_metadata(&resolved) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(T3Error::SymlinkEscape { path: resolved });
                    }
                    return Err(T3Error::Other(
                        "pending legacy memory transaction requires review".to_owned(),
                    ));
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(T3Error::Io(err)),
            }
        }
        Ok(())
    }

    fn get_embed_health(&self) -> EmbedHealth {
        if let Ok(guard) = self.health_cache.lock()
            && let Some(at) = guard.fetched_at
            && at.elapsed() < EMBED_HEALTH_CACHE_TTL
        {
            return guard.health.clone().unwrap_or(EmbedHealth {
                model_id: None,
                dim: None,
            });
        }
        let fresh = self.embed_provider.health();
        if let Ok(mut guard) = self.health_cache.lock() {
            guard.fetched_at = Some(Instant::now());
            guard.health = fresh.clone();
        }
        fresh.unwrap_or(EmbedHealth {
            model_id: None,
            dim: None,
        })
    }

    fn active_embed_model_id(&self) -> String {
        self.get_embed_health()
            .model_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.default_embed_model_id.clone())
    }

    fn resolve_stored_model_id(&self, batch_model_id: Option<&str>) -> String {
        batch_model_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.active_embed_model_id())
    }

    /// Binds and validates `project_root` into a reusable, inode-pinned
    /// [`VerifiedProjectIdentity`] that callers (`t3-mcp`, `t3-cli`) can pass
    /// to `*_with_identity` methods without secondary path re-parsing drift.
    pub fn bind_identity(
        &self,
        project_root: impl AsRef<Path>,
    ) -> T3Result<VerifiedProjectIdentity> {
        let root_path = project_root.as_ref();
        if root_path.as_os_str().is_empty() || !root_path.is_absolute() {
            return Err(T3Error::InvalidProjectScope(
                "valid absolute projectRoot required".to_owned(),
            ));
        }
        let identity = VerifiedProjectIdentity::bind(root_path).map_err(|err| match err {
            T3Error::InvalidProjectScope(_) | T3Error::SymlinkEscape { .. } => err,
            other => T3Error::InvalidProjectScope(format!(
                "valid absolute projectRoot required: {other}"
            )),
        })?;
        let canonical = identity.canonical_project_path();
        if canonical.parent().is_none()
            || self
                .forbidden_roots
                .iter()
                .any(|f| f.as_path() == canonical)
        {
            return Err(T3Error::InvalidProjectScope(
                "valid absolute projectRoot required".to_owned(),
            ));
        }
        Ok(identity)
    }

    /// Re-verifies a pre-bound [`VerifiedProjectIdentity`] and derives the
    /// project's vault slug and worktree scope without re-parsing path strings.
    fn bind_from_verified_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<BoundProject> {
        if let Some(slug) = project_slug
            && is_global_identifier(slug)
        {
            return Err(T3Error::InvalidProjectScope(
                "global memory is unavailable".to_owned(),
            ));
        }
        identity.verify_unchanged()?;

        let canonical_root = identity.canonical_project_path().to_path_buf();
        if canonical_root.parent().is_none() || self.forbidden_roots.contains(&canonical_root) {
            return Err(T3Error::InvalidProjectScope(
                "valid absolute projectRoot required".to_owned(),
            ));
        }

        let slug = self.resolve_vault_slug(&canonical_root)?;
        if let Some(requested_slug) = project_slug.map(str::trim).filter(|s| !s.is_empty())
            && requested_slug != slug
        {
            return Err(T3Error::InvalidProjectScope(
                "project memory identity mismatch".to_owned(),
            ));
        }

        let wt_ctx = identity.worktree();
        let canonical_root_str = canonical_root.to_string_lossy().into_owned();
        Ok(BoundProject {
            identity: identity.clone(),
            slug,
            canonical_root,
            canonical_root_str,
            input_root: identity.canonical_root().to_path_buf(),
            worktree_id: wt_ctx.worktree_id.clone(),
            branch_name: wt_ctx.branch_name.clone(),
            is_linked_worktree: wt_ctx.is_linked_worktree,
        })
    }

    /// Strictly rejects `_global` / `global`, missing or non-absolute `project_root`,
    /// symlinks, and forbidden roots, returning the bound project & worktree context.
    fn resolve_bound_project(
        &self,
        project_root: Option<&str>,
        project_slug: Option<&str>,
    ) -> T3Result<BoundProject> {
        if let Some(slug) = project_slug
            && is_global_identifier(slug)
        {
            return Err(T3Error::InvalidProjectScope(
                "global memory is unavailable".to_owned(),
            ));
        }

        let raw_root = project_root
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                T3Error::InvalidProjectScope("valid absolute projectRoot required".to_owned())
            })?;

        let identity = self.bind_identity(Path::new(raw_root))?;
        self.bind_from_verified_identity(&identity, project_slug)
    }

    fn resolve_vault_slug(&self, canonical_root: &Path) -> T3Result<String> {
        let base_raw = slug_from_project_root(canonical_root);
        let base = {
            let low = base_raw.to_ascii_lowercase();
            if low == "_global" || low == "global" {
                format!("{base_raw}-project")
            } else {
                base_raw
            }
        };
        let hash = scope_hash_for(canonical_root);
        let hash6: String = hash.chars().take(6).collect();
        let candidates = [
            base.clone(),
            format!("{base}-{hash6}"),
            format!("{base}-{hash}"),
        ];

        let mut available: Option<String> = None;
        for slug in candidates {
            let dir = project_dir_for(&self.vault_dir, &slug);
            match fs::symlink_metadata(&dir) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                        return Err(T3Error::InvalidProjectScope(
                            "unsafe project memory directory".to_owned(),
                        ));
                    }
                    let meta_json = self.read_project_meta(&slug);
                    if project_meta_matches_root(meta_json.as_ref(), canonical_root) {
                        return Ok(slug);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    let has_rows = {
                        let db = self.lock_db()?;
                        slug_has_rows(db.conn(), &slug)?
                    };
                    if !has_rows && available.is_none() {
                        available = Some(slug);
                    }
                }
                Err(err) => return Err(T3Error::Io(err)),
            }
        }

        available.ok_or_else(|| {
            T3Error::InvalidProjectScope("project memory identity conflict".to_owned())
        })
    }

    fn read_project_meta(&self, slug: &str) -> Option<Value> {
        let dir = project_dir_for(&self.vault_dir, slug);
        for name in ["_meta.json", "meta.json"] {
            let path = dir.join(name);
            if let Ok(bytes) = self.vault_guard.read_regular_limited(&path, MAX_META_BYTES)
                && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
                && val.is_object()
            {
                return Some(val);
            }
        }
        None
    }

    fn ensure_project_vault_under_lock(
        &self,
        conn: &Connection,
        slug: &str,
        canonical_root: &Path,
        canonical_root_str: &str,
    ) -> T3Result<()> {
        let dir = project_dir_for(&self.vault_dir, slug);
        match fs::symlink_metadata(&dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(T3Error::InvalidProjectScope(
                        "unsafe project memory directory".to_owned(),
                    ));
                }
                let existing_meta = self.read_project_meta(slug);
                if !project_meta_matches_root(existing_meta.as_ref(), canonical_root) {
                    return Err(T3Error::InvalidProjectScope(
                        "project memory identity changed".to_owned(),
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                #[cfg(unix)]
                {
                    let rel = Path::new("projects").join(slug);
                    let _ = self.vault_guard.open_verified_dir(&rel, true)?;
                }
                #[cfg(not(unix))]
                {
                    fs::create_dir_all(&dir)?;
                }
            }
            Err(err) => return Err(T3Error::Io(err)),
        }

        let meta_path = dir.join("_meta.json");
        let now = now_iso();
        let title = canonical_root
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(slug)
            .to_owned();

        let meta_obj = match self.read_project_meta(slug) {
            Some(Value::Object(mut map)) => {
                map.insert("slug".to_owned(), Value::String(slug.to_owned()));
                if !map.contains_key("title") {
                    map.insert("title".to_owned(), Value::String(title));
                }
                if !map.contains_key("projectRoot") {
                    map.insert(
                        "projectRoot".to_owned(),
                        Value::String(canonical_root_str.to_owned()),
                    );
                    map.insert(
                        "scopeHash".to_owned(),
                        Value::String(scope_hash_for(canonical_root)),
                    );
                }
                if !map.contains_key("updatedAt") {
                    map.insert("updatedAt".to_owned(), Value::String(now));
                }
                Value::Object(map)
            }
            _ => {
                let mut map = Map::new();
                map.insert("slug".to_owned(), Value::String(slug.to_owned()));
                map.insert("title".to_owned(), Value::String(title));
                map.insert(
                    "projectRoot".to_owned(),
                    Value::String(canonical_root_str.to_owned()),
                );
                map.insert(
                    "scopeHash".to_owned(),
                    Value::String(scope_hash_for(canonical_root)),
                );
                map.insert("createdAt".to_owned(), Value::String(now.clone()));
                map.insert("updatedAt".to_owned(), Value::String(now));
                Value::Object(map)
            }
        };

        let mut encoded = serde_json::to_string_pretty(&meta_obj)
            .map_err(|e| T3Error::Other(format!("failed to encode _meta.json: {e}")))?;
        encoded.push('\n');
        self.vault_guard
            .atomic_write_0600(&meta_path, encoded.as_bytes())?;

        for module in ALL_MODULES {
            let f = module_file_for(&self.vault_dir, slug, module);
            if !f.exists() {
                let header = module_header(module.as_str()).unwrap_or("# 记忆");
                let text = format!("{header}\n\n");
                self.vault_guard.atomic_write_0600(&f, text.as_bytes())?;
                record_file_sync_state(conn, &self.vault_guard, &f)?;
            }
        }
        Ok(())
    }

    fn touch_project_meta(&self, slug: &str, timestamp: &str) -> T3Result<()> {
        let Some(Value::Object(mut map)) = self.read_project_meta(slug) else {
            return Ok(());
        };
        map.insert("updatedAt".to_owned(), Value::String(timestamp.to_owned()));
        let mut encoded = serde_json::to_string_pretty(&Value::Object(map))
            .map_err(|e| T3Error::Other(format!("failed to encode _meta.json: {e}")))?;
        encoded.push('\n');
        let path = project_dir_for(&self.vault_dir, slug).join("_meta.json");
        self.vault_guard
            .atomic_write_0600(&path, encoded.as_bytes())?;
        Ok(())
    }

    fn sync_project_index_file_under_lock(
        &self,
        conn: &Connection,
        slug: &str,
        canonical_root: &Path,
    ) -> T3Result<()> {
        if is_global_identifier(slug) {
            return Err(T3Error::InvalidProjectScope(
                "project memory scope required".to_owned(),
            ));
        }

        let rel_dir = Path::new("projects").join(slug);
        #[cfg(unix)]
        {
            let _ = self.vault_guard.open_verified_dir(&rel_dir, true)?;
        }
        let rel_index = rel_dir.join("INDEX.md");
        let index_abs = self.vault_dir.join(&rel_index);
        if index_abs.starts_with(canonical_root) {
            return Err(T3Error::InvalidProjectScope(
                "index path inside project repository".to_owned(),
            ));
        }

        let sql = format!(
            "SELECT {MEMORY_SELECT_COLS} FROM memories
             WHERE project_slug = ?1
               AND LOWER(TRIM(project_slug)) NOT IN ('_global', 'global')
               AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '')
             ORDER BY updated_at DESC, id ASC
             LIMIT 100"
        );
        let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
        let iter = stmt
            .query_map(params![slug], row_to_record)
            .map_err(sqlite_err)?;
        let mut clean_items = Vec::new();
        for row in iter {
            let rec = row.map_err(sqlite_err)?;
            if !row_project_matches(rec.project_root.as_deref(), canonical_root) {
                continue;
            }
            if contains_secret(&rec.title) || rec.tags.iter().any(|t| contains_secret(t)) {
                continue;
            }
            clean_items.push(rec);
        }

        let content = if clean_items.is_empty() {
            "# Project Memory Index\n".to_owned()
        } else {
            let formatted = format_project_micro_index(&clean_items, DEFAULT_MICRO_INDEX_MAX_CHARS);
            if formatted.text.is_empty() {
                "# Project Memory Index\n".to_owned()
            } else {
                format!("{}\n", formatted.text)
            }
        };

        self.vault_guard
            .atomic_write_0600(&rel_index, content.as_bytes())?;
        Ok(())
    }

    /// Writes or merges a transactional outbox marker `pending_projection:<slug>`
    /// inside the caller's active `BEGIN IMMEDIATE` SQLite transaction.
    fn record_pending_projection_in_tx(
        conn: &Connection,
        new_proj: &PendingProjection,
    ) -> T3Result<()> {
        let key = format!("{PENDING_PROJECTION_PREFIX}{}", new_proj.slug);
        let merged = if let Some(existing_raw) = get_meta(conn, &key)?
            && let Ok(mut prev) = serde_json::from_str::<PendingProjection>(&existing_raw)
        {
            for &m in &new_proj.modules {
                if !prev.modules.contains(&m) {
                    prev.modules.push(m);
                }
            }
            for h in &new_proj.deleted_worktree_hints {
                if !h.is_empty() && !prev.deleted_worktree_hints.contains(h) {
                    prev.deleted_worktree_hints.push(h.clone());
                }
            }
            if !new_proj.worktree_id.is_empty() {
                if !prev.worktree_id.is_empty() && prev.worktree_id != new_proj.worktree_id {
                    let old_wid = prev.worktree_id.clone();
                    if !prev.deleted_worktree_hints.contains(&old_wid) {
                        prev.deleted_worktree_hints.push(old_wid);
                    }
                }
                prev.worktree_id = new_proj.worktree_id.clone();
            }
            if !new_proj.project_root.is_empty() {
                prev.project_root = new_proj.project_root.clone();
            }
            prev.updated_at = new_proj.updated_at.clone();
            prev
        } else {
            new_proj.clone()
        };

        let encoded = serde_json::to_string(&merged)
            .map_err(|e| T3Error::Other(format!("failed to encode pending projection: {e}")))?;
        put_meta(conn, &key, &encoded)
    }

    /// Idempotently flushes a pending outbox projection from committed SQLite
    /// state to Markdown files, `vault_sync`, `INDEX.md`, and `_meta.json`, then
    /// clears `pending_projection:<slug>` only after every write succeeds.
    fn flush_pending_projection_under_lock(
        &self,
        conn: &Connection,
        proj: &PendingProjection,
    ) -> T3Result<()> {
        let canonical_root = PathBuf::from(&proj.project_root);
        self.ensure_project_vault_under_lock(
            conn,
            &proj.slug,
            &canonical_root,
            &proj.project_root,
        )?;
        let mods = if proj.modules.is_empty() {
            ALL_MODULES.to_vec()
        } else {
            proj.modules.clone()
        };
        rewrite_project_modules(
            conn,
            &self.vault_guard,
            &self.vault_dir,
            &proj.slug,
            &mods,
            Some(&proj.worktree_id),
            &proj.deleted_worktree_hints,
        )?;
        self.sync_project_index_file_under_lock(conn, &proj.slug, &canonical_root)?;
        self.touch_project_meta(&proj.slug, &proj.updated_at)?;

        let key = format!("{PENDING_PROJECTION_PREFIX}{}", proj.slug);
        delete_meta(conn, &key)?;
        Ok(())
    }

    fn flush_pending_projection_for_slug_under_lock(
        &self,
        conn: &Connection,
        slug: &str,
    ) -> T3Result<bool> {
        let key = format!("{PENDING_PROJECTION_PREFIX}{slug}");
        let Some(raw) = get_meta(conn, &key)? else {
            return Ok(false);
        };
        let proj: PendingProjection = serde_json::from_str(&raw).map_err(|e| {
            T3Error::Other(format!("corrupt pending projection outbox for {slug}: {e}"))
        })?;
        self.flush_pending_projection_under_lock(conn, &proj)?;
        Ok(true)
    }

    fn recover_all_pending_projections(&self) -> T3Result<()> {
        let pending_entries = {
            let db = self.lock_db()?;
            list_meta_by_prefix(db.conn(), PENDING_PROJECTION_PREFIX)?
        };
        if pending_entries.is_empty() {
            return Ok(());
        }
        let _locks = self.acquire_write_locks()?;
        let db = self.lock_db()?;
        let fresh_entries = list_meta_by_prefix(db.conn(), PENDING_PROJECTION_PREFIX)?;
        for (_key, raw) in fresh_entries {
            let proj: PendingProjection = serde_json::from_str(&raw).map_err(|e| {
                T3Error::Other(format!("corrupt pending projection outbox entry: {e}"))
            })?;
            self.flush_pending_projection_under_lock(db.conn(), &proj)?;
        }
        Ok(())
    }

    fn publish_projection_after_commit(
        &self,
        conn: &Connection,
        proj: &PendingProjection,
    ) -> T3Result<()> {
        self.flush_pending_projection_under_lock(conn, proj)
            .map_err(|err| {
                T3Error::Other(format!(
                    "sqlite committed, markdown pending publication for {}: {err}",
                    proj.slug
                ))
            })
    }

    fn apply_vector_invalidations(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(mut idx) = self.vector_index.write() {
            for id in ids {
                idx.remove(id);
            }
        }
    }

    /// Incrementally reconciles Markdown files into SQLite for the bound project.
    ///
    /// Performs a pure read-only pre-check (`pending_projection` + content hash);
    /// when nothing changed and no outbox projection is pending, **zero write locks**
    /// are acquired and **zero SQLite write statements** are executed.
    pub fn sync_from_markdown_if_changed(
        &self,
        project_root: impl AsRef<Path>,
        project_slug: Option<&str>,
    ) -> T3Result<SyncResult> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), project_slug)?;
        self.sync_from_markdown_bound(&bound)
    }

    /// Incrementally reconciles Markdown files using a pre-verified [`VerifiedProjectIdentity`].
    pub fn sync_from_markdown_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<SyncResult> {
        let bound = self.bind_from_verified_identity(identity, project_slug)?;
        self.sync_from_markdown_bound(&bound)
    }

    fn sync_from_markdown_bound(&self, bound: &BoundProject) -> T3Result<SyncResult> {
        self.require_writable()?;
        // Fast read-only pre-check: 0 FlockGuard write lock when nothing changed!
        let (has_pending_outbox, changed) = {
            let db = self.lock_db()?;
            assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            let outbox_key = format!("{PENDING_PROJECTION_PREFIX}{}", bound.slug);
            let pending = get_meta(db.conn(), &outbox_key)?.is_some();
            let md_changed = if pending {
                false
            } else {
                has_any_markdown_changed(
                    db.conn(),
                    &self.vault_guard,
                    &self.vault_dir,
                    &bound.slug,
                    &bound.worktree_id,
                )?
            };
            (pending, md_changed)
        };

        if !has_pending_outbox && !changed {
            return Ok(SyncResult {
                ok: true,
                synced: false,
                changed_files: 0,
                upserted: 0,
                deleted: 0,
            });
        }

        // Only acquire exclusive write locks when a pending projection or Markdown change was detected.
        let _locks = self.acquire_write_locks()?;
        let stats = self.sync_under_lock(bound)?;
        Ok(SyncResult {
            ok: true,
            synced: stats.synced,
            changed_files: stats.changed_files,
            upserted: stats.upserted,
            deleted: stats.deleted,
        })
    }

    fn sync_under_lock(&self, bound: &BoundProject) -> T3Result<SyncStats> {
        let stats = {
            let db = self.lock_db()?;
            assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            // Flush any pending outbox projection SQLite -> Markdown FIRST so deleted
            // SQLite rows can never resurrect from stale Markdown files.
            let _ = self.flush_pending_projection_for_slug_under_lock(db.conn(), &bound.slug)?;

            let still_changed = has_any_markdown_changed(
                db.conn(),
                &self.vault_guard,
                &self.vault_dir,
                &bound.slug,
                &bound.worktree_id,
            )?;
            if !still_changed {
                return Ok(SyncStats::default());
            }
            let stats = sync_project_markdown_under_lock(
                db.conn(),
                &self.vault_guard,
                &self.vault_dir,
                &bound.slug,
                &bound.canonical_root_str,
                &bound.worktree_id,
            )?;
            if stats.synced {
                self.sync_project_index_file_under_lock(
                    db.conn(),
                    &bound.slug,
                    &bound.canonical_root,
                )?;
            }
            stats
        };
        self.apply_vector_invalidations(&stats.invalidated_vector_ids);
        Ok(stats)
    }

    /// Searches or lists project memories using FTS5 BM25 + CJK LIKE fallback +
    /// in-memory SIMD semantic RRF fusion.
    ///
    /// - `track_hits` defaults to `false` (preventing zombie recall inflation).
    /// - `track_read == Some(true)` on a single exact-ID hit updates **only SQLite**
    ///   `hit_count` / `last_recalled_at` and **never rewrites Markdown**.
    pub fn search(&self, req: &SearchRequest) -> T3Result<SearchResponse> {
        Ok(self.search_detailed(req)?.response)
    }

    /// Searches or lists project memories using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchResponse> {
        Ok(self.search_detailed_with_identity(identity, req)?.response)
    }

    /// Runs [`Self::search`] and additionally returns code-anchor drift warnings
    /// when `req.check_code_anchors == Some(true)`.
    pub fn search_detailed(&self, req: &SearchRequest) -> T3Result<SearchDetailedResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, self.read_only)
    }

    /// Runs [`Self::search_detailed`] using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_detailed_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchDetailedResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, self.read_only)
    }

    /// 100% read-only search (zero Markdown sync, zero write locks, zero SQLite writes)
    /// suitable for Silent Hook injection and read-only vaults.
    pub fn search_readonly(&self, req: &SearchRequest) -> T3Result<SearchResponse> {
        Ok(self.search_detailed_readonly(req)?.response)
    }

    /// 100% read-only detailed search (zero Markdown sync, zero write locks, zero SQLite writes).
    pub fn search_detailed_readonly(
        &self,
        req: &SearchRequest,
    ) -> T3Result<SearchDetailedResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, true)
    }

    /// 100% read-only search using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_readonly_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchResponse> {
        Ok(self
            .search_detailed_readonly_with_identity(identity, req)?
            .response)
    }

    /// 100% read-only detailed search using a pre-verified [`VerifiedProjectIdentity`].
    pub fn search_detailed_readonly_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> T3Result<SearchDetailedResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.search_detailed_bound(&bound, req, true)
    }

    fn search_detailed_bound(
        &self,
        bound: &BoundProject,
        req: &SearchRequest,
        strictly_readonly: bool,
    ) -> T3Result<SearchDetailedResponse> {
        if !strictly_readonly {
            // Reconcile Markdown if changed (0 write locks when unchanged).
            let _ = self.sync_from_markdown_bound(bound)?;
        }

        let limit = req
            .limit
            .filter(|&l| l > 0)
            .map_or(50usize, |l| (l as usize).min(500));
        let scope_filter = req
            .effective_scope_filter()
            .map_err(T3Error::InvalidProjectScope)?;
        let module_filter = req
            .module
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(str::to_ascii_lowercase);
        let id_filter = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let query = req.query.as_deref().map(str::trim).unwrap_or("");
        let min_cosine = req.min_cosine.filter(|v| v.is_finite());

        let mut hits: Vec<MemoryRecord> = {
            let db = self.lock_db()?;
            // Auto-refresh in-memory VectorIndex if another process wrote to index.sqlite.
            let _ = self.refresh_vector_index_if_stale(db.conn())?;

            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            if owners.is_empty() {
                Vec::new()
            } else if query.is_empty() {
                let mut rows = query_filtered_rows(
                    db.conn(),
                    bound,
                    &owners,
                    scope_filter,
                    module_filter.as_deref(),
                    id_filter.as_deref(),
                    limit,
                )?;
                for rec in &mut rows {
                    rec.score = Some(0.0);
                }
                rows
            } else {
                // 1. Lexical ranking: FTS5 BM25 + CJK LIKE fallback.
                let mut lex_map: HashMap<String, (MemoryRecord, usize)> = HashMap::new();
                let mut lex_rank = 0usize;

                let cand_limit = limit.saturating_mul(4).clamp(40, 200);
                let filter_ctx = SearchFilterCtx {
                    bound,
                    owners: &owners,
                    scope_filter,
                    module_filter: module_filter.as_deref(),
                    id_filter: id_filter.as_deref(),
                    cand_limit,
                };
                let query_tokens = extract_query_tokens(query);
                if !query_tokens.is_empty() {
                    let fts_query = query_tokens
                        .iter()
                        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let fts_rows = query_fts_candidates(db.conn(), &fts_query, &filter_ctx)?;
                    for rec in fts_rows {
                        if !lex_map.contains_key(&rec.id) {
                            lex_rank += 1;
                            lex_map.insert(rec.id.clone(), (rec, lex_rank));
                        }
                    }
                }

                // FTS5 `unicode61` indexes ASCII tokens natively; run LIKE fallback for
                // CJK terms always, and for ASCII tokens only when FTS5 returned fewer
                // than `limit` candidates (e.g. substring queries).
                let include_ascii_like = lex_map.len() < limit;
                let like_terms = build_cjk_like_terms(query, &query_tokens, include_ascii_like);
                for term in like_terms {
                    let like_rows = query_like_candidates(db.conn(), &term, &filter_ctx)?;
                    for rec in like_rows {
                        if !lex_map.contains_key(&rec.id) {
                            lex_rank += 1;
                            lex_map.insert(rec.id.clone(), (rec, lex_rank));
                        }
                    }
                }

                // 2. In-memory SIMD semantic search with pre-ranking worktree visibility filter.
                let mut vec_map: HashMap<String, (MemoryRecord, usize, f64)> = HashMap::new();
                let query_embed = self
                    .embed_provider
                    .embed(&[query.to_owned()], Some("query"))
                    .ok()
                    .and_then(|batch| {
                        let mid = batch.model_id;
                        batch.vectors.into_iter().next().map(|v| (v, mid))
                    });

                if let Some((qv, query_model_id)) = query_embed {
                    let active_model = self.resolve_stored_model_id(query_model_id.as_deref());
                    let scan_limit = (limit.saturating_mul(4)).max(200);
                    let sim_hits = self
                        .vector_index
                        .read()
                        .map(|idx| {
                            idx.top_k_filtered(
                                &bound.slug,
                                &active_model,
                                &qv,
                                scan_limit,
                                None,
                                (scope_filter, &bound.worktree_id),
                            )
                        })
                        .unwrap_or_default();

                    let hit_ids: Vec<String> = sim_hits.iter().map(|h| h.id.clone()).collect();
                    let mut fetched = get_records_by_ids(
                        db.conn(),
                        &hit_ids,
                        &bound.slug,
                        &owners,
                        scope_filter,
                        &bound.worktree_id,
                    )?;
                    let mut vec_rank = 0usize;
                    for hit in sim_hits {
                        let Some(rec) = fetched.remove(&hit.id) else {
                            continue;
                        };
                        if !record_matches_filters(
                            &rec,
                            bound,
                            scope_filter,
                            module_filter.as_deref(),
                            id_filter.as_deref(),
                        ) {
                            continue;
                        }
                        vec_rank += 1;
                        vec_map.insert(rec.id.clone(), (rec, vec_rank, f64::from(hit.score)));
                    }
                }

                // 3. RRF Fusion.
                struct FusionEntry {
                    record: MemoryRecord,
                    lex_rank: Option<usize>,
                    vec_rank: Option<usize>,
                    vec_sim: Option<f64>,
                }

                let mut union: HashMap<String, FusionEntry> = HashMap::new();
                for (id, (rec, lr)) in lex_map {
                    union.insert(
                        id,
                        FusionEntry {
                            record: rec,
                            lex_rank: Some(lr),
                            vec_rank: None,
                            vec_sim: None,
                        },
                    );
                }
                for (id, (rec, vr, vs)) in vec_map {
                    if let Some(entry) = union.get_mut(&id) {
                        entry.vec_rank = Some(vr);
                        entry.vec_sim = Some(vs);
                    } else {
                        union.insert(
                            id,
                            FusionEntry {
                                record: rec,
                                lex_rank: None,
                                vec_rank: Some(vr),
                                vec_sim: Some(vs),
                            },
                        );
                    }
                }

                let mut scored: Vec<MemoryRecord> = union
                    .into_values()
                    .filter(|u| {
                        if let Some(min_c) = min_cosine
                            && u.lex_rank.is_none()
                            && u.vec_sim.is_none_or(|sim| !sim.is_finite() || sim < min_c)
                        {
                            return false;
                        }
                        true
                    })
                    .map(|mut u| {
                        let lex_part = u.lex_rank.map_or(0.0, |r| 1.0 / (60.0 + r as f64));
                        let vec_part = u.vec_rank.map_or(0.0, |r| 1.2 / (60.0 + r as f64));
                        let boost =
                            1.0 + 0.05 * ((1.0 + u.record.hit_count as f64).log2()).min(5.0);
                        u.record.score = Some((lex_part + vec_part) * boost);
                        u.record
                    })
                    .collect();

                scored.sort_by(|a, b| {
                    let sa = a.score.unwrap_or(0.0);
                    let sb = b.score.unwrap_or(0.0);
                    sb.total_cmp(&sa)
                        .then_with(|| b.updated_at.cmp(&a.updated_at))
                        .then_with(|| a.id.cmp(&b.id))
                });
                scored.truncate(limit);
                scored
            }
        };

        // Recall stats: `track_hits` defaults to FALSE; strictly skipped in read-only mode.
        if !strictly_readonly {
            let wants_track_hits = req.track_hits == Some(true) && !hits.is_empty();
            let wants_track_read =
                req.track_read == Some(true) && id_filter.is_some() && hits.len() == 1;
            if wants_track_hits || wants_track_read {
                let db = self.lock_db()?;
                bump_recall_stats_sqlite_only(db.conn(), &mut hits)?;
            }
        }

        let drift_warnings = if req.check_code_anchors == Some(true) && !hits.is_empty() {
            detect_code_anchor_drifts(&hits, &bound.input_root)
        } else {
            HashMap::new()
        };

        Ok(SearchDetailedResponse {
            response: SearchResponse {
                ok: true,
                project_slug: Some(bound.slug.clone()),
                items: hits,
                error: None,
            },
            drift_warnings,
        })
    }

    /// Saves, deduplicates, evolves, updates, or supersedes a project memory record.
    pub fn save(&self, req: &SaveRequest) -> T3Result<SaveResponse> {
        Ok(self.save_detailed(req, SaveOptions::default())?.response)
    }

    /// Saves a project memory record using a pre-verified [`VerifiedProjectIdentity`].
    pub fn save_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SaveRequest,
    ) -> T3Result<SaveResponse> {
        Ok(self
            .save_detailed_with_identity(identity, req, SaveOptions::default())?
            .response)
    }

    /// Saves a project memory record with explicit [`SaveOptions`].
    pub fn save_with_options(
        &self,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveResponse> {
        Ok(self.save_detailed(req, options)?.response)
    }

    /// Saves a project memory record using a pre-verified [`VerifiedProjectIdentity`] and [`SaveOptions`].
    pub fn save_with_identity_and_options(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveResponse> {
        Ok(self
            .save_detailed_with_identity(identity, req, options)?
            .response)
    }

    /// Saves a project memory record returning structured `conflictGuard` and outbox metadata.
    pub fn save_detailed(
        &self,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveDetailedResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.save_bound(&bound, req, options)
    }

    /// Saves a project memory record using a pre-verified [`VerifiedProjectIdentity`],
    /// returning structured `conflictGuard` and outbox metadata.
    pub fn save_detailed_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveDetailedResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.save_bound(&bound, req, options)
    }

    fn save_bound(
        &self,
        bound: &BoundProject,
        req: &SaveRequest,
        options: SaveOptions,
    ) -> T3Result<SaveDetailedResponse> {
        self.require_writable()?;
        let title = req.title.trim().to_owned();
        let content = req.content.trim().to_owned();
        if title.is_empty() {
            return Ok(save_detailed_err("title required"));
        }
        if content.is_empty() {
            return Ok(save_detailed_err("content required"));
        }

        // Hard SECRET_PATTERN gate before acquiring any write lock or calling embedder.
        if contains_secret(&title)
            || contains_secret(&content)
            || req.tags.iter().any(|t| contains_secret(t))
            || req.kind.as_deref().is_some_and(contains_secret)
            || req.agent.as_deref().is_some_and(contains_secret)
            || req.branch_name.as_deref().is_some_and(contains_secret)
        {
            return Err(T3Error::SecretDetected {
                context: SECRET_ERROR.to_owned(),
            });
        }

        if let Some(req_wid) = req.worktree_id.as_deref()
            && req_wid != bound.worktree_id
        {
            return Err(T3Error::InvalidProjectScope(
                "memory belongs to another worktree".to_owned(),
            ));
        }

        let explicit_id = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let supersedes_id = req
            .supersedes_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let target_id = explicit_id.or(supersedes_id);

        let inferred_scope =
            match infer_scope_from_kind_and_tags(req.kind.as_deref().unwrap_or(""), &req.tags) {
                "worktree" => MemoryScope::Worktree,
                _ => MemoryScope::Shared,
            };
        let mut save_scope = req.scope.unwrap_or(inferred_scope);
        if save_scope == MemoryScope::Worktree && bound.worktree_id.is_empty() {
            if req.scope == Some(MemoryScope::Worktree) {
                return Err(T3Error::InvalidProjectScope(
                    "select a linked worktree for worktree memory".to_owned(),
                ));
            }
            save_scope = MemoryScope::Shared;
        }
        let save_wid = if save_scope == MemoryScope::Worktree {
            bound.worktree_id.clone()
        } else {
            String::new()
        };
        let save_branch = req
            .branch_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| bound.branch_name.clone());
        if contains_secret(&save_branch) {
            return Err(T3Error::SecretDetected {
                context: SECRET_ERROR.to_owned(),
            });
        }

        let module = req.module.unwrap_or_else(|| {
            req.kind
                .as_deref()
                .map(|k| crate::schema::parse_module(kind_to_module(k)))
                .unwrap_or(MemoryModule::Constraints)
        });
        let kind = req
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                module_default_kind(module.as_str())
                    .unwrap_or("constraint")
                    .to_owned()
            });
        let agent = req
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("user")
            .to_owned();

        let effective_auto_evolve = req.auto_evolve.unwrap_or(options.auto_evolve);
        let conflict_guard = req.conflict_guard == Some(true);

        // Pre-compute incoming embedding (and resolved model ID) BEFORE acquiring
        // `_state/vault.lock` + `dream-tx.lock` and BEFORE `BEGIN IMMEDIATE`, so
        // loopback HTTP latency never blocks other writers.
        let incoming_embed_text = embedding_text(&title, &content);
        let precomputed = self.embed_document(&incoming_embed_text);

        let _locks = self.acquire_write_locks()?;
        let _ = self.sync_under_lock(bound)?;

        let now = now_iso();
        let ch = content_hash_for(&content);
        let base_incoming = MemoryRecord {
            id: generate_mem_id(),
            project_slug: bound.slug.clone(),
            project_root: Some(bound.canonical_root_str.clone()),
            module,
            kind,
            title,
            content,
            agent,
            tags: req.tags.clone(),
            content_hash: Some(ch.clone()),
            created_at: now.clone(),
            updated_at: now,
            scope: save_scope,
            worktree_id: save_wid,
            branch_name: save_branch,
            version: 1,
            hit_count: 0,
            last_recalled_at: None,
            supersedes_id: None,
            history: Vec::new(),
            score: Some(0.0),
        };

        enum VectorUpdate {
            Unchanged,
            Invalidate,
            Precomputed(Vec<f32>, String),
            Reembed,
        }

        struct CommittedSave {
            item: MemoryRecord,
            action: String,
            evolved_from_version: Option<u32>,
            vector_update: VectorUpdate,
            projection: PendingProjection,
        }

        enum SaveTxOutcome {
            EarlyReturn(Box<SaveDetailedResponse>),
            Committed(Box<CommittedSave>),
        }

        let mut db = self.lock_db()?;
        let _ = self.refresh_vector_index_if_stale(db.conn())?;

        // Merge target read, ownership/protection/scope checks, duplicate/conflict check,
        // upsert, vector update, and transactional outbox marker in one transaction.
        let tx = db
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite_err)?;

        let tx_res: T3Result<SaveTxOutcome> = (|| -> T3Result<SaveTxOutcome> {
            bound.identity.verify_unchanged()?;
            let _owners = assert_project_rows_bound(
                &tx,
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            let mut incoming = base_incoming.clone();
            let mut existing: Option<MemoryRecord> = None;
            let mut action = "created".to_owned();
            let mut reason: Option<&'static str> = None;

            if let Some(tid) = target_id {
                if let Some(own) = inspect_record_ownership(&tx, tid)? {
                    assert_record_ownership_for_bound(&own, bound)?;
                }
                let row = get_scoped_record_by_id(&tx, tid, &bound.slug, &bound.worktree_id)?;
                if row.is_none() && supersedes_id.is_some() {
                    return Ok(SaveTxOutcome::EarlyReturn(Box::new(save_detailed_err(
                        format!("memory not found: {tid}"),
                    ))));
                }
                if let Some(found) = row {
                    // Pin Shield: when reject_protected_supersedes == Some(true) (Agent write path),
                    // block BOTH `supersedes_id` AND in-place `id` edits on pinned/core records!
                    if req.reject_protected_supersedes == Some(true)
                        && is_auto_evolve_protected(&found)
                    {
                        return Ok(SaveTxOutcome::EarlyReturn(Box::new(save_detailed_err(
                            "protected memory requires a human edit",
                        ))));
                    }
                    if supersedes_id.is_some() {
                        if let Some(explicit_sc) = req.scope
                            && explicit_sc != found.scope
                        {
                            return Ok(SaveTxOutcome::EarlyReturn(Box::new(save_detailed_err(
                                "supersedesId cannot change memory scope",
                            ))));
                        }
                        incoming.scope = found.scope;
                        incoming.worktree_id = found.worktree_id.clone();
                        if incoming.branch_name.is_empty() {
                            incoming.branch_name = found.branch_name.clone();
                        }
                    } else if req.scope.is_none() {
                        // Preserve existing record scope & worktree_id when `scope` is omitted.
                        incoming.scope = found.scope;
                        incoming.worktree_id = found.worktree_id.clone();
                        if incoming.branch_name.is_empty() {
                            incoming.branch_name = found.branch_name.clone();
                        }
                    }
                    existing = Some(found);
                }
                incoming.id = tid.to_owned();
                if supersedes_id.is_some() && explicit_id.is_none() {
                    action = "superseded".to_owned();
                    reason = Some("superseded");
                } else {
                    action = "updated".to_owned();
                    reason = Some("manual-edit");
                }
            } else {
                // Exact content_hash dedup inside same (slug, module, scope, worktree_id).
                if let Some(mut dup) = find_exact_hash_duplicate(
                    &tx,
                    &bound.slug,
                    module,
                    incoming.scope,
                    &incoming.worktree_id,
                    &ch,
                )? {
                    dup.score = Some(0.0);
                    return Ok(SaveTxOutcome::EarlyReturn(Box::new(SaveDetailedResponse {
                        response: SaveResponse {
                            ok: true,
                            action: Some("deduplicated".to_owned()),
                            deduplicated: Some(true),
                            evolved_from_version: None,
                            item: Some(dup),
                            error: None,
                        },
                        conflict: false,
                        saved: false,
                        existing_id: None,
                        conflict_reason: None,
                        candidates: Vec::new(),
                        markdown_pending: false,
                    })));
                }

                if effective_auto_evolve || conflict_guard {
                    let all_scope_candidates = load_scope_candidates(
                        &tx,
                        &bound.slug,
                        incoming.scope,
                        &incoming.worktree_id,
                    )?;
                    // When conflict_guard is enabled, check ALL candidates (including pinned/core)
                    // so agents cannot bypass conflict detection against protected rules;
                    // when auto-evolving without conflict_guard, Pin Shield excludes protected rows.
                    let candidates: Vec<MemoryRecord> = if conflict_guard {
                        all_scope_candidates
                    } else {
                        all_scope_candidates
                            .into_iter()
                            .filter(|item| !is_auto_evolve_protected(item))
                            .collect()
                    };

                    if !candidates.is_empty() {
                        let inc_unit_and_model = precomputed
                            .as_ref()
                            .and_then(|(v, mid)| normalize_f32(v).map(|u| (u, mid.as_str())));
                        let inc_title_toks = lexical_tokens(&incoming.title);
                        let inc_body_toks =
                            lexical_tokens(&format!("{} {}", incoming.title, incoming.content));
                        let vec_guard = self.vector_index.read().ok();

                        struct RankedCand {
                            item: MemoryRecord,
                            cosine: Option<f64>,
                            title_sim: f64,
                            lexical_sim: f64,
                            polarity_flipped: bool,
                        }

                        let new_pair = format!("{}\n{}", incoming.title, incoming.content);
                        let mut ranked: Vec<RankedCand> = Vec::with_capacity(candidates.len());
                        for cand in candidates {
                            let cos = if let (Some((u_inc, active_model)), Some(vidx)) =
                                (inc_unit_and_model.as_ref(), vec_guard.as_ref())
                            {
                                vidx.get_unit_vector(&cand.id).and_then(|(bkey, u_cand)| {
                                    if model_compatible(&bkey.model_id, active_model, bkey.dim)
                                        && u_cand.len() == u_inc.len()
                                    {
                                        let d = f64::from(dot_product_f32_8wide(u_inc, u_cand));
                                        d.is_finite().then_some(d)
                                    } else {
                                        None
                                    }
                                })
                            } else {
                                None
                            };
                            let title_sim = jaccard(&inc_title_toks, &lexical_tokens(&cand.title));
                            let lexical_sim = jaccard(
                                &inc_body_toks,
                                &lexical_tokens(&format!("{} {}", cand.title, cand.content)),
                            );
                            let old_pair = format!("{}\n{}", cand.title, cand.content);
                            let polarity_flipped = has_polarity_flip(&old_pair, &new_pair);
                            ranked.push(RankedCand {
                                item: cand,
                                cosine: cos,
                                title_sim,
                                lexical_sim,
                                polarity_flipped,
                            });
                        }
                        drop(vec_guard);

                        ranked.sort_by(|a, b| {
                            let sa = a.cosine.unwrap_or(a.lexical_sim);
                            let sb = b.cosine.unwrap_or(b.lexical_sim);
                            sb.total_cmp(&sa)
                        });

                        let is_conflict_match = |c: &RankedCand| -> bool {
                            is_near_duplicate(c.cosine, c.lexical_sim)
                                || (c.item.module == module
                                    && is_same_topic(c.cosine, c.title_sim, c.lexical_sim))
                                || (conflict_guard
                                    && c.polarity_flipped
                                    && c.item.module == module
                                    && (c.title_sim >= 0.45
                                        || c.lexical_sim >= 0.30
                                        || c.cosine.is_some_and(|cos| cos >= 0.72)))
                        };

                        let matched = ranked
                            .iter()
                            .find(|c| is_near_duplicate(c.cosine, c.lexical_sim))
                            .or_else(|| {
                                ranked.iter().find(|c| {
                                    c.item.module == module
                                        && is_same_topic(c.cosine, c.title_sim, c.lexical_sim)
                                })
                            })
                            .or_else(|| {
                                if conflict_guard {
                                    ranked.iter().find(|c| is_conflict_match(c))
                                } else {
                                    None
                                }
                            });

                        if let Some(m) = matched {
                            if conflict_guard {
                                let conflict_reason = if m.polarity_flipped {
                                    "polarity-flip-conflict"
                                } else if is_near_duplicate(m.cosine, m.lexical_sim) {
                                    "near-duplicate-conflict"
                                } else {
                                    "similar-memory-conflict"
                                };
                                let mut cands: Vec<ConflictCandidate> = Vec::new();
                                cands.push(ConflictCandidate {
                                    id: m.item.id.clone(),
                                    title: m.item.title.clone(),
                                    module: m.item.module,
                                    excerpt: m.item.content.chars().take(160).collect(),
                                });
                                for other in &ranked {
                                    if other.item.id != m.item.id && is_conflict_match(other) {
                                        cands.push(ConflictCandidate {
                                            id: other.item.id.clone(),
                                            title: other.item.title.clone(),
                                            module: other.item.module,
                                            excerpt: other.item.content.chars().take(160).collect(),
                                        });
                                        if cands.len() >= 5 {
                                            break;
                                        }
                                    }
                                }
                                let existing_id = m.item.id.clone();
                                return Ok(SaveTxOutcome::EarlyReturn(Box::new(
                                    SaveDetailedResponse {
                                        response: SaveResponse {
                                            ok: false,
                                            action: Some("conflict".to_owned()),
                                            deduplicated: Some(false),
                                            evolved_from_version: None,
                                            item: Some(m.item.clone()),
                                            error: Some(format!(
                                                "conflict: {conflict_reason} (existingId={existing_id})"
                                            )),
                                        },
                                        conflict: true,
                                        saved: false,
                                        existing_id: Some(existing_id),
                                        conflict_reason: Some(conflict_reason.to_owned()),
                                        candidates: cands,
                                        markdown_pending: false,
                                    },
                                )));
                            }

                            if effective_auto_evolve {
                                let near_dup = is_near_duplicate(m.cosine, m.lexical_sim);
                                if near_dup && !m.polarity_flipped {
                                    action = "merged".to_owned();
                                    reason = Some("auto-merge");
                                } else {
                                    action = "evolved".to_owned();
                                    reason = Some("auto-evolve");
                                }
                                existing = Some(m.item.clone());
                            }
                        }
                    }
                }
            }

            let mut item = incoming.clone();
            let mut evolved_from_version: Option<u32> = None;

            if let Some(ref ex) = existing {
                item.id = ex.id.clone();
                item.created_at = ex.created_at.clone();
                item.version = ex.version.max(1);
                item.hit_count = ex.hit_count;
                item.last_recalled_at = ex.last_recalled_at.clone();
                item.supersedes_id = ex.supersedes_id.clone();
                item.history = ex.history.clone();

                if action == "merged" {
                    item.module = ex.module;
                    item.kind = ex.kind.clone();
                    item.title = ex.title.clone();
                    item.tags = merge_unique_tags(&ex.tags, &incoming.tags);
                    if incoming.content.chars().count() <= ex.content.chars().count() {
                        item.content = ex.content.clone();
                    }
                }

                let changed = ex.title != item.title || ex.content != item.content;
                if !changed
                    && action != "merged"
                    && item.module == ex.module
                    && item.kind == ex.kind
                    && item.tags == ex.tags
                    && item.agent == ex.agent
                    && item.scope == ex.scope
                    && item.worktree_id == ex.worktree_id
                {
                    let mut dedup_item = ex.clone();
                    dedup_item.score = Some(0.0);
                    return Ok(SaveTxOutcome::EarlyReturn(Box::new(SaveDetailedResponse {
                        response: SaveResponse {
                            ok: true,
                            action: Some("deduplicated".to_owned()),
                            deduplicated: Some(true),
                            evolved_from_version: None,
                            item: Some(dedup_item),
                            error: None,
                        },
                        conflict: false,
                        saved: false,
                        existing_id: None,
                        conflict_reason: None,
                        candidates: Vec::new(),
                        markdown_pending: false,
                    })));
                }

                if (changed && req.record_history != Some(false))
                    || action == "superseded"
                    || action == "evolved"
                {
                    evolved_from_version = Some(ex.version.max(1));
                    item.version = ex.version.max(1).saturating_add(1);
                    item.history = archive_revision(ex, reason);
                }
                if let Some(sid) = supersedes_id {
                    item.supersedes_id = Some(sid.to_owned());
                }
            }

            item.content_hash = Some(content_hash_for(&item.content));
            item.project_root = Some(bound.canonical_root_str.clone());

            let final_embed_text = embedding_text(&item.title, &item.content);
            let text_changed = existing
                .as_ref()
                .is_none_or(|ex| embedding_text(&ex.title, &ex.content) != final_embed_text);

            let mut affected_mods = vec![item.module];
            if let Some(ref ex) = existing
                && ex.module != item.module
            {
                affected_mods.push(ex.module);
            }
            let mut deleted_wt_hints = Vec::new();
            if let Some(ref ex) = existing
                && ex.scope == MemoryScope::Worktree
                && item.scope != MemoryScope::Worktree
                && !ex.worktree_id.is_empty()
            {
                deleted_wt_hints.push(ex.worktree_id.clone());
            }
            let projection = PendingProjection {
                slug: bound.slug.clone(),
                project_root: bound.canonical_root_str.clone(),
                modules: affected_mods,
                worktree_id: bound.worktree_id.clone(),
                deleted_worktree_hints: deleted_wt_hints,
                updated_at: item.updated_at.clone(),
            };

            upsert_record(&tx, &item)?;
            let vector_update = if text_changed {
                delete_vector(&tx, &item.id)?;
                if final_embed_text != incoming_embed_text {
                    VectorUpdate::Reembed
                } else if let Some((vector, model)) = precomputed {
                    put_vector(&tx, &item.id, &model, &vector, &item.updated_at)?;
                    VectorUpdate::Precomputed(vector, model)
                } else {
                    VectorUpdate::Invalidate
                }
            } else {
                VectorUpdate::Unchanged
            };
            Self::record_pending_projection_in_tx(&tx, &projection)?;

            Ok(SaveTxOutcome::Committed(Box::new(CommittedSave {
                item,
                action,
                evolved_from_version,
                vector_update,
                projection,
            })))
        })();

        let CommittedSave {
            mut item,
            action,
            evolved_from_version,
            vector_update,
            projection,
        } = match tx_res? {
            SaveTxOutcome::EarlyReturn(response) => return Ok(*response),
            SaveTxOutcome::Committed(committed) => *committed,
        };
        tx.commit().map_err(sqlite_err)?;

        if let Ok(mut idx) = self.vector_index.write() {
            match &vector_update {
                VectorUpdate::Precomputed(vector, model) => {
                    idx.remove(&item.id);
                    idx.upsert_scoped(
                        &bound.slug,
                        model,
                        &item.id,
                        item.scope,
                        &item.worktree_id,
                        vector,
                    );
                }
                VectorUpdate::Invalidate | VectorUpdate::Reembed => {
                    idx.remove(&item.id);
                }
                VectorUpdate::Unchanged => {
                    // A metadata-only update can still change the scope of the cached vector.
                    if let Some((key, unit)) = idx.get_unit_vector(&item.id) {
                        let slug = key.project_slug.clone();
                        let model = key.model_id.clone();
                        let unit = unit.to_vec();
                        idx.upsert_normalized_scoped(
                            slug,
                            model,
                            item.id.clone(),
                            item.scope,
                            item.worktree_id.clone(),
                            &unit,
                        );
                    }
                }
            }
        }

        let publish_warning = self
            .publish_projection_after_commit(db.conn(), &projection)
            .err()
            .map(|err| err.to_string());
        let markdown_pending = publish_warning.is_some();
        drop(db);
        drop(_locks);

        if matches!(vector_update, VectorUpdate::Reembed) {
            self.refresh_committed_embedding(&item);
        }

        item.score = Some(0.0);
        let is_merged = action == "merged";
        Ok(SaveDetailedResponse {
            response: SaveResponse {
                ok: true,
                action: Some(action),
                deduplicated: Some(is_merged),
                evolved_from_version,
                item: Some(item),
                error: publish_warning,
            },
            conflict: false,
            saved: true,
            existing_id: None,
            conflict_reason: None,
            candidates: Vec::new(),
            markdown_pending,
        })
    }

    fn embed_document(&self, text: &str) -> Option<(Vec<f32>, String)> {
        let batch = self
            .embed_provider
            .embed(&[text.to_owned()], Some("document"))
            .ok()?;
        let vector = batch.vectors.into_iter().next()?;
        let model = self.resolve_stored_model_id(batch.model_id.as_deref());
        Some((vector, model))
    }

    fn refresh_committed_embedding(&self, item: &MemoryRecord) {
        let text = embedding_text(&item.title, &item.content);
        if let Some((vector, model)) = self.embed_document(&text)
            && let Ok(mut db) = self.lock_db()
            && let Ok(Some((scope, worktree_id))) =
                put_vector_if_current(db.conn_mut(), item, &model, &vector, &now_iso())
            && let Ok(mut idx) = self.vector_index.write()
        {
            idx.upsert_scoped(
                &item.project_slug,
                model,
                &item.id,
                scope,
                worktree_id,
                &vector,
            );
        }
    }

    /// Rolls a memory record back to a historical revision from `history`.
    pub fn rollback(&self, req: &RollbackRequest) -> T3Result<RollbackResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.rollback_bound(&bound, req)
    }

    /// Rolls a memory record back using a pre-verified [`VerifiedProjectIdentity`].
    pub fn rollback_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &RollbackRequest,
    ) -> T3Result<ProtocolRollbackResponse> {
        let result = self.rollback_detailed_with_identity(identity, req)?;
        Ok(ProtocolRollbackResponse {
            ok: result.ok,
            action: result.action,
            restored_from_version: result.restored_from_version,
            restored_from_revision_id: result.restored_from_revision_id,
            item: result.item,
            error: result.error,
        })
    }

    /// Rolls back using a verified identity and returns Markdown projection status.
    pub fn rollback_detailed_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &RollbackRequest,
    ) -> T3Result<RollbackResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.rollback_bound(&bound, req)
    }

    fn rollback_bound(
        &self,
        bound: &BoundProject,
        req: &RollbackRequest,
    ) -> T3Result<RollbackResponse> {
        self.require_writable()?;
        let id = req.id.trim();
        if id.is_empty() {
            return Ok(rollback_err("id required"));
        }

        let _locks = self.acquire_write_locks()?;
        let _ = self.sync_under_lock(bound)?;

        let mut db = self.lock_db()?;
        let tx = db
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite_err)?;

        let tx_outcome =
            (|| -> T3Result<Result<(MemoryRecord, MemoryRevision, PendingProjection), String>> {
                bound.identity.verify_unchanged()?;
                let _owners = assert_project_rows_bound(
                    &tx,
                    &bound.slug,
                    &bound.worktree_id,
                    &bound.canonical_root,
                )?;

                if let Some(own) = inspect_record_ownership(&tx, id)? {
                    assert_record_ownership_for_bound(&own, bound)?;
                }
                let Some(current) =
                    get_scoped_record_by_id(&tx, id, &bound.slug, &bound.worktree_id)?
                else {
                    return Ok(Err(format!("memory not found: {id}")));
                };
                if req.reject_protected_rollback == Some(true) && is_auto_evolve_protected(&current)
                {
                    return Ok(Err("protected memory requires a human edit".to_owned()));
                }

                let matches: Vec<&MemoryRevision> = if let Some(rev_id) = req.revision_id.as_deref()
                {
                    current
                        .history
                        .iter()
                        .filter(|entry| entry.revision_id == rev_id)
                        .collect()
                } else if let Some(target_ver) = req.target_version {
                    current
                        .history
                        .iter()
                        .filter(|entry| entry.version == target_ver)
                        .collect()
                } else {
                    current.history.last().into_iter().collect()
                };

                if matches.len() > 1 {
                    return Ok(Err(
                        "ambiguous history version; revisionId required".to_owned()
                    ));
                }
                let Some(&target) = matches.first() else {
                    return Ok(Err("history version not found".to_owned()));
                };
                if contains_secret(&target.title)
                    || contains_secret(&target.content)
                    || contains_secret(&target.agent)
                    || contains_secret(&current.branch_name)
                {
                    return Err(T3Error::SecretDetected {
                        context: SECRET_ERROR.to_owned(),
                    });
                }

                let mut updated = current.clone();
                updated.title = target.title.clone();
                updated.content = target.content.clone();
                updated.agent = target.agent.clone();
                updated.version = current.version.max(1).saturating_add(1);
                updated.updated_at = now_iso();
                updated.content_hash = Some(content_hash_for(&updated.content));
                updated.history = archive_revision(&current, Some("rollback"));

                let projection = PendingProjection {
                    slug: bound.slug.clone(),
                    project_root: bound.canonical_root_str.clone(),
                    modules: vec![updated.module],
                    worktree_id: bound.worktree_id.clone(),
                    deleted_worktree_hints: Vec::new(),
                    updated_at: updated.updated_at.clone(),
                };

                upsert_record(&tx, &updated)?;
                delete_vector(&tx, &updated.id)?;
                Self::record_pending_projection_in_tx(&tx, &projection)?;
                Ok(Ok((updated, target.clone(), projection)))
            })();

        let (item, target, projection) = match tx_outcome? {
            Ok(triple) => triple,
            Err(domain_err) => return Ok(rollback_err(domain_err)),
        };
        tx.commit().map_err(sqlite_err)?;

        self.apply_vector_invalidations(std::slice::from_ref(&item.id));
        let publish_warning = self
            .publish_projection_after_commit(db.conn(), &projection)
            .err()
            .map(|err| err.to_string());
        let markdown_pending = publish_warning.is_some();
        drop(db);
        drop(_locks);

        self.refresh_committed_embedding(&item);

        Ok(RollbackResponse {
            ok: true,
            action: Some("rolled-back".to_owned()),
            restored_from_version: Some(target.version),
            restored_from_revision_id: Some(target.revision_id),
            item: Some(item),
            error: publish_warning,
            markdown_pending,
        })
    }

    /// Deletes a visible memory record by ID from SQLite, `VectorIndex`, and Markdown.
    pub fn delete(&self, req: &DeleteRequest) -> T3Result<DeleteResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.delete_bound(&bound, req)
    }

    /// Deletes a visible memory record using a pre-verified [`VerifiedProjectIdentity`].
    pub fn delete_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &DeleteRequest,
    ) -> T3Result<DeleteResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.delete_bound(&bound, req)
    }

    fn delete_bound(&self, bound: &BoundProject, req: &DeleteRequest) -> T3Result<DeleteResponse> {
        self.require_writable()?;
        let id = req.id.trim();
        if id.is_empty() {
            return Ok(DeleteResponse {
                ok: false,
                deleted: None,
                error: Some("id required".to_owned()),
            });
        }

        let _locks = self.acquire_write_locks()?;
        let _ = self.sync_under_lock(bound)?;

        let db = self.lock_db()?;
        db.conn()
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(sqlite_err)?;

        let tx_res = (|| -> T3Result<Option<PendingProjection>> {
            bound.identity.verify_unchanged()?;
            let _owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            if let Some(own) = inspect_record_ownership(db.conn(), id)? {
                if is_global_identifier(&own.project_slug)
                    || own
                        .memory_scope
                        .as_deref()
                        .is_some_and(is_global_identifier)
                {
                    return Err(T3Error::InvalidProjectScope(
                        "global memory is unavailable".to_owned(),
                    ));
                }
                if own.project_slug != bound.slug
                    || !row_project_matches(own.project_root.as_deref(), &bound.canonical_root)
                {
                    return Ok(None);
                }
                let parsed_scope = parse_scope_strict(own.memory_scope.as_deref())?;
                if parsed_scope == MemoryScope::Worktree && own.worktree_id != bound.worktree_id {
                    return Ok(None);
                }
            } else {
                return Ok(None);
            }

            let Some(row) =
                get_scoped_record_by_id(db.conn(), id, &bound.slug, &bound.worktree_id)?
            else {
                return Ok(None);
            };

            let deleted =
                delete_record_by_id_scoped(db.conn(), id, &bound.slug, &bound.worktree_id)?;
            if !deleted {
                return Ok(None);
            }

            let wid_hints = if row.scope == MemoryScope::Worktree && !row.worktree_id.is_empty() {
                vec![row.worktree_id]
            } else {
                Vec::new()
            };
            let projection = PendingProjection {
                slug: bound.slug.clone(),
                project_root: bound.canonical_root_str.clone(),
                modules: vec![row.module],
                worktree_id: bound.worktree_id.clone(),
                deleted_worktree_hints: wid_hints,
                updated_at: now_iso(),
            };
            Self::record_pending_projection_in_tx(db.conn(), &projection)?;
            Ok(Some(projection))
        })();

        let projection = match tx_res {
            Ok(Some(proj)) => {
                db.conn().execute_batch("COMMIT").map_err(sqlite_err)?;
                proj
            }
            Ok(None) => {
                let _ = db.conn().execute_batch("ROLLBACK");
                return Ok(DeleteResponse {
                    ok: true,
                    deleted: Some(false),
                    error: None,
                });
            }
            Err(err) => {
                let _ = db.conn().execute_batch("ROLLBACK");
                return Err(err);
            }
        };

        // Remove from VectorIndex ONLY AFTER SQLite COMMIT succeeded!
        if let Ok(mut idx) = self.vector_index.write() {
            idx.remove(id);
        }

        self.publish_projection_after_commit(db.conn(), &projection)?;

        Ok(DeleteResponse {
            ok: true,
            deleted: Some(true),
            error: None,
        })
    }

    /// Consolidates overlapping or exact-duplicate memories within the bound project,
    /// strictly honoring `dry_run` (100% pure read-only), `effective_scope_filter()`,
    /// worktree isolation, `[[...]]` / `supersedes_id` reference retention, pinned/core
    /// shields, polarity safety, and in-transaction re-verification.
    pub fn consolidate(&self, req: &ConsolidateRequest) -> T3Result<ConsolidateResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.consolidate_bound(&bound, req)
    }

    /// Consolidates memories using a pre-verified [`VerifiedProjectIdentity`].
    pub fn consolidate_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ConsolidateRequest,
    ) -> T3Result<ConsolidateResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.consolidate_bound(&bound, req)
    }

    fn consolidate_bound(
        &self,
        bound: &BoundProject,
        req: &ConsolidateRequest,
    ) -> T3Result<ConsolidateResponse> {
        let dry_run = req.dry_run.unwrap_or(false);
        let exact_only = req.exact_only.unwrap_or(false);
        let scope_filter = req
            .effective_scope_filter()
            .map_err(T3Error::InvalidProjectScope)?;

        // When dry_run == true: 100% pure read-only path (0 write locks, 0 SQLite writes,
        // 0 Markdown sync/rewrites)!
        let _locks = if dry_run {
            None
        } else {
            let locks = self.acquire_write_locks()?;
            let _ = self.sync_under_lock(bound)?;
            Some(locks)
        };

        let db = self.lock_db()?;
        let _ = self.refresh_vector_index_if_stale(db.conn())?;

        let owners = assert_project_rows_bound(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &bound.canonical_root,
        )?;
        if owners.is_empty() {
            return Ok(ConsolidateResponse {
                ok: true,
                dry_run,
                merged_count: 0,
                retained_exact_duplicates: 0,
                retained_referenced_duplicates: 0,
                pairs: Vec::new(),
                items: Vec::new(),
                error: None,
            });
        }

        let all_visible = load_visible_records_ordered(
            db.conn(),
            &bound.slug,
            &bound.worktree_id,
            &owners,
            "created_at ASC, id ASC",
        )?;
        let referenced_ids = referenced_memory_ids_from_records(&all_visible);

        // Strictly apply `effective_scope_filter()` and exclude pinned/core/secret protected rows.
        let items: Vec<MemoryRecord> = all_visible
            .into_iter()
            .filter(|r| record_matches_scope_filter(r, scope_filter, &bound.worktree_id))
            .filter(|r| !is_auto_evolve_protected(r))
            .collect();

        let originals: HashMap<String, MemoryRecord> =
            items.iter().cloned().map(|r| (r.id.clone(), r)).collect();

        let active_model = self.active_embed_model_id();
        let mut cached_vecs: HashMap<String, Vec<f32>> = HashMap::new();
        if let Ok(idx) = self.vector_index.read() {
            for item in &items {
                if let Some((bkey, unit)) = idx.get_unit_vector(&item.id)
                    && model_compatible(&bkey.model_id, &active_model, bkey.dim)
                {
                    cached_vecs.insert(item.id.clone(), unit.to_vec());
                }
            }
        }

        let mut retained_exact_pairs: HashSet<(String, String)> = HashSet::new();
        let mut retained_referenced_pairs: HashSet<(String, String)> = HashSet::new();

        let pair_key = |a: &str, b: &str| -> (String, String) {
            if a <= b {
                (a.to_owned(), b.to_owned())
            } else {
                (b.to_owned(), a.to_owned())
            }
        };

        let check_overlap = |a: &MemoryRecord,
                             b: &MemoryRecord,
                             sim: (Option<f64>, f64, f64),
                             refs: &HashSet<String>,
                             ret_exact: &mut HashSet<(String, String)>,
                             ret_refs: &mut HashSet<(String, String)>|
         -> bool {
            let (cos, title_sim, lex_sim) = sim;
            if !exact_only {
                let high_sim =
                    cos.is_some_and(|c| c >= 0.82) || title_sim >= 0.75 || lex_sim >= 0.60;
                if !high_sim {
                    return false;
                }
                let ta = format!("{}\n{}", a.title, a.content);
                let tb = format!("{}\n{}", b.title, b.content);
                if has_polarity_flip(&ta, &tb) {
                    return false;
                }
                if refs.contains(&a.id) || refs.contains(&b.id) {
                    ret_refs.insert(pair_key(&a.id, &b.id));
                    return false;
                }
                return true;
            }
            if a.project_root != b.project_root
                || a.module != b.module
                || a.kind != b.kind
                || a.branch_name != b.branch_name
                || a.supersedes_id != b.supersedes_id
                || normalize_crlf(&a.title) != normalize_crlf(&b.title)
                || normalize_crlf(&a.content) != normalize_crlf(&b.content)
            {
                return false;
            }
            if refs.contains(&a.id) || refs.contains(&b.id) {
                ret_refs.insert(pair_key(&a.id, &b.id));
                return false;
            }
            if a.history.len() + b.history.len() + 2 > MAX_HISTORY_REVISIONS {
                ret_exact.insert(pair_key(&a.id, &b.id));
                return false;
            }
            true
        };

        let mut pairs = Vec::new();
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                let a = &items[i];
                let b = &items[j];
                // Strict scope + worktree isolation: never merge across worktrees!
                if a.scope != b.scope || a.worktree_id != b.worktree_id {
                    continue;
                }
                let sim = compute_pair_similarity(a, b, &cached_vecs);
                if check_overlap(
                    a,
                    b,
                    sim,
                    &referenced_ids,
                    &mut retained_exact_pairs,
                    &mut retained_referenced_pairs,
                ) {
                    pairs.push(ConsolidatePair {
                        id: a.id.clone(),
                        merge_id: b.id.clone(),
                        cosine: sim.0,
                        title_sim: sim.1,
                        lexical_sim: sim.2,
                    });
                }
            }
        }

        if dry_run || pairs.is_empty() {
            return Ok(ConsolidateResponse {
                ok: true,
                dry_run,
                merged_count: 0,
                retained_exact_duplicates: retained_exact_pairs.len(),
                retained_referenced_duplicates: retained_referenced_pairs.len(),
                pairs,
                items: Vec::new(),
                error: None,
            });
        }

        let mut active: HashMap<String, MemoryRecord> = items
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();
        let mut changed: HashMap<String, MemoryRecord> = HashMap::new();
        let mut affected_mods: Vec<MemoryModule> = Vec::new();
        let mut deleted_ids: Vec<String> = Vec::new();
        let mut updated_vecs: Vec<(String, MemoryScope, String, Vec<f32>)> = Vec::new();
        let mut merged_count = 0usize;
        let mut projection_opt: Option<PendingProjection> = None;

        db.conn()
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(sqlite_err)?;
        let tx_res = (|| -> T3Result<()> {
            bound.identity.verify_unchanged()?;
            let live_owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            let live_visible = load_visible_records_ordered(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &live_owners,
                "created_at ASC, id ASC",
            )?;
            let live_refs = referenced_memory_ids_from_records(&live_visible);

            let row_still_matches =
                |conn: &Connection, snap: &MemoryRecord, already_changed: bool| -> T3Result<bool> {
                    let Some(live) =
                        get_scoped_record_by_id(conn, &snap.id, &bound.slug, &bound.worktree_id)?
                    else {
                        return Ok(false);
                    };
                    if !record_matches_scope_filter(&live, scope_filter, &bound.worktree_id)
                        || is_auto_evolve_protected(&live)
                        || is_auto_evolve_protected(snap)
                    {
                        return Ok(false);
                    }
                    if already_changed {
                        return Ok(true);
                    }
                    if let Some(orig) = originals.get(&snap.id) {
                        return Ok(live.version == orig.version
                            && live.updated_at == orig.updated_at
                            && live.content_hash == orig.content_hash
                            && live.tags == orig.tags
                            && live.scope == orig.scope
                            && live.worktree_id == orig.worktree_id);
                    }
                    Ok(false)
                };

            for pair in &pairs {
                let (Some(keep), Some(remove)) = (
                    active.get(&pair.id).cloned(),
                    active.get(&pair.merge_id).cloned(),
                ) else {
                    continue;
                };
                if keep.scope != remove.scope || keep.worktree_id != remove.worktree_id {
                    continue;
                }
                if live_refs.contains(&keep.id) || live_refs.contains(&remove.id) {
                    retained_referenced_pairs.insert(pair_key(&keep.id, &remove.id));
                    continue;
                }
                if !row_still_matches(db.conn(), &keep, changed.contains_key(&keep.id))?
                    || !row_still_matches(db.conn(), &remove, changed.contains_key(&remove.id))?
                {
                    if exact_only {
                        retained_exact_pairs.insert(pair_key(&keep.id, &remove.id));
                    }
                    continue;
                }
                let sim = compute_pair_similarity(&keep, &remove, &cached_vecs);
                if !check_overlap(
                    &keep,
                    &remove,
                    sim,
                    &live_refs,
                    &mut retained_exact_pairs,
                    &mut retained_referenced_pairs,
                ) {
                    continue;
                }

                let near_dup = is_near_duplicate(sim.0, sim.2);
                let source = if near_dup {
                    if remove.content.chars().count() > keep.content.chars().count() {
                        &remove
                    } else {
                        &keep
                    }
                } else if remove.updated_at >= keep.updated_at {
                    &remove
                } else {
                    &keep
                };

                let mut combined_history =
                    Vec::with_capacity(keep.history.len() + remove.history.len() + 2);
                combined_history.extend(keep.history.clone());
                combined_history.extend(remove.history.clone());
                combined_history.push(make_revision_snapshot(&remove, Some("consolidated")));
                combined_history.push(make_revision_snapshot(&keep, Some("consolidated")));

                let prev_max_ver = combined_history
                    .iter()
                    .map(|h| h.version)
                    .max()
                    .unwrap_or(1)
                    .max(keep.version.max(1))
                    .max(remove.version.max(1));

                let start = combined_history.len().saturating_sub(MAX_HISTORY_REVISIONS);
                let mut last_ver = 0u32;
                let history: Vec<MemoryRevision> = combined_history[start..]
                    .iter()
                    .cloned()
                    .map(|mut entry| {
                        last_ver = (last_ver + 1).max(entry.version.max(1));
                        entry.version = last_ver;
                        entry
                    })
                    .collect();

                let last_recalled_at = match (&keep.last_recalled_at, &remove.last_recalled_at) {
                    (Some(a), Some(b)) => Some(if a >= b { a.clone() } else { b.clone() }),
                    (Some(a), None) => Some(a.clone()),
                    (None, Some(b)) => Some(b.clone()),
                    (None, None) => None,
                };

                let merged = MemoryRecord {
                    id: keep.id.clone(),
                    project_slug: keep.project_slug.clone(),
                    project_root: keep.project_root.clone(),
                    module: keep.module,
                    kind: keep.kind.clone(),
                    title: source.title.clone(),
                    content: source.content.clone(),
                    agent: source.agent.clone(),
                    tags: merge_unique_tags(&keep.tags, &remove.tags),
                    content_hash: Some(content_hash_for(&source.content)),
                    created_at: keep.created_at.clone(),
                    updated_at: now_iso(),
                    scope: keep.scope,
                    worktree_id: keep.worktree_id.clone(),
                    branch_name: keep.branch_name.clone(),
                    version: prev_max_ver.max(last_ver).saturating_add(1),
                    hit_count: keep.hit_count.saturating_add(remove.hit_count),
                    last_recalled_at,
                    supersedes_id: keep.supersedes_id.clone(),
                    history,
                    score: None,
                };

                let source_vec = cached_vecs.get(&source.id).cloned();
                upsert_record(db.conn(), &merged)?;
                delete_record_by_id(db.conn(), &remove.id)?;
                delete_vector(db.conn(), &keep.id)?;
                if let Some(ref sv) = source_vec {
                    put_vector(db.conn(), &keep.id, &active_model, sv, &merged.updated_at)?;
                    cached_vecs.insert(keep.id.clone(), sv.clone());
                    updated_vecs.push((
                        keep.id.clone(),
                        merged.scope,
                        merged.worktree_id.clone(),
                        sv.clone(),
                    ));
                } else {
                    cached_vecs.remove(&keep.id);
                    deleted_ids.push(keep.id.clone());
                }
                cached_vecs.remove(&remove.id);
                deleted_ids.push(remove.id.clone());

                affected_mods.push(keep.module);
                affected_mods.push(remove.module);
                active.insert(keep.id.clone(), merged.clone());
                active.remove(&remove.id);
                changed.remove(&remove.id);
                changed.insert(keep.id.clone(), merged);
                merged_count += 1;
            }

            if merged_count > 0 {
                let wid_hints = if !bound.worktree_id.is_empty() {
                    vec![bound.worktree_id.clone()]
                } else {
                    Vec::new()
                };
                let proj = PendingProjection {
                    slug: bound.slug.clone(),
                    project_root: bound.canonical_root_str.clone(),
                    modules: affected_mods.clone(),
                    worktree_id: bound.worktree_id.clone(),
                    deleted_worktree_hints: wid_hints,
                    updated_at: now_iso(),
                };
                Self::record_pending_projection_in_tx(db.conn(), &proj)?;
                projection_opt = Some(proj);
            }
            Ok(())
        })();

        match tx_res {
            Ok(()) => {
                db.conn().execute_batch("COMMIT").map_err(sqlite_err)?;
            }
            Err(err) => {
                let _ = db.conn().execute_batch("ROLLBACK");
                return Err(err);
            }
        }

        // Update in-memory VectorIndex ONLY AFTER SQLite COMMIT succeeded!
        if let Ok(mut idx) = self.vector_index.write() {
            for id in &deleted_ids {
                idx.remove(id);
            }
            for (id, scope, wid, vec) in &updated_vecs {
                idx.upsert_scoped(&bound.slug, &active_model, id, *scope, wid, vec);
            }
        }

        if let Some(proj) = projection_opt {
            self.publish_projection_after_commit(db.conn(), &proj)?;
        }

        Ok(ConsolidateResponse {
            ok: true,
            dry_run: false,
            merged_count,
            retained_exact_duplicates: retained_exact_pairs.len(),
            retained_referenced_duplicates: retained_referenced_pairs.len(),
            pairs,
            items: changed.into_values().collect(),
            error: None,
        })
    }

    /// Computes project health diagnostics (pinned, stale, broken `[[...]]` links,
    /// isolated count, and ceiling watermark status).
    pub fn health(&self, req: &HealthRequest) -> T3Result<HealthResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.health_bound(&bound, req)
    }

    /// Computes project health diagnostics using a pre-verified [`VerifiedProjectIdentity`].
    pub fn health_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &HealthRequest,
    ) -> T3Result<HealthResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.health_bound(&bound, req)
    }

    fn health_bound(&self, bound: &BoundProject, req: &HealthRequest) -> T3Result<HealthResponse> {
        let stale_days = req.stale_days.unwrap_or(60);
        let ceiling = req.ceiling.unwrap_or(250);
        let now_ms = req.now_epoch_ms.unwrap_or_else(now_epoch_ms);
        let stale_ms = i64::try_from(stale_days.saturating_mul(86_400_000)).unwrap_or(i64::MAX);

        let rows = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                Vec::new()
            } else {
                load_visible_records_ordered(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    "updated_at DESC, id ASC",
                )?
            }
        };

        let total = rows.len() as u64;
        let mut pinned_count = 0u64;
        let mut stale_count = 0u64;

        for rec in &rows {
            if is_pinned_or_core(rec) {
                pinned_count += 1;
            }
            let ts_str = if !rec.updated_at.is_empty() {
                rec.updated_at.as_str()
            } else {
                rec.created_at.as_str()
            };
            if let Some(ts_ms) = parse_iso_to_epoch_ms(ts_str)
                && now_ms.saturating_sub(ts_ms) > stale_ms
            {
                stale_count += 1;
            }
        }

        let links = analyze_memory_links(&rows);
        let broken_count = links.broken_links.len() as u64;
        let warn_threshold = (ceiling as f64) * 0.8;
        let ceiling_status = if total > ceiling {
            CeilingStatus::Over
        } else if (total as f64) > warn_threshold {
            CeilingStatus::Warn
        } else {
            CeilingStatus::Ok
        };

        Ok(HealthResponse {
            ok: true,
            total,
            pinned_count,
            stale_count,
            broken_links: links.broken_links,
            isolated_count: links.isolated_count,
            ceiling_status,
            broken_count,
            error: None,
        })
    }

    /// Returns a strictly project-scoped vault overview mirroring `getOverview`.
    pub fn overview(
        &self,
        project_root: impl AsRef<Path>,
        project_slug: Option<&str>,
    ) -> T3Result<OverviewResponse> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), project_slug)?;
        self.overview_bound(&bound)
    }

    /// Returns a strictly project-scoped vault overview using a pre-verified [`VerifiedProjectIdentity`].
    pub fn overview_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<OverviewResponse> {
        let bound = self.bind_from_verified_identity(identity, project_slug)?;
        self.overview_bound(&bound)
    }

    fn overview_bound(&self, bound: &BoundProject) -> T3Result<OverviewResponse> {
        let (total_memories, by_module, latest_updated, worktree_memory_count, vector_count) = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                (0u64, ModuleCounts::default(), None, 0u64, 0u64)
            } else {
                let rows = load_visible_records_ordered(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    "updated_at DESC, id ASC",
                )?;
                let mut counts = ModuleCounts::default();
                let mut wt_count = 0u64;
                let mut max_updated: Option<String> = None;
                for rec in &rows {
                    match rec.module {
                        MemoryModule::Constraints => counts.constraints += 1,
                        MemoryModule::Architecture => counts.architecture += 1,
                        MemoryModule::Pitfalls => counts.pitfalls += 1,
                        MemoryModule::Topics => counts.topics += 1,
                    }
                    if rec.scope == MemoryScope::Worktree {
                        wt_count += 1;
                    }
                    if !rec.updated_at.is_empty()
                        && max_updated
                            .as_ref()
                            .is_none_or(|cur| rec.updated_at.as_str() > cur.as_str())
                    {
                        max_updated = Some(rec.updated_at.clone());
                    }
                }
                let vec_cnt = count_visible_vectors(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    None,
                    None,
                )?;
                (rows.len() as u64, counts, max_updated, wt_count, vec_cnt)
            }
        };

        let meta = self.read_project_meta(&bound.slug);
        let title = meta
            .as_ref()
            .and_then(|v| v.get("title"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                bound
                    .canonical_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&bound.slug)
                    .to_owned()
            });
        let meta_updated = meta
            .as_ref()
            .and_then(|v| v.get("updatedAt"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let health = self.health_bound(bound, &HealthRequest::default())?;

        Ok(OverviewResponse {
            ok: true,
            current_project_slug: Some(bound.slug.clone()),
            total_memories,
            projects: vec![ProjectSummary {
                slug: bound.slug.clone(),
                title,
                project_root: Some(bound.canonical_root_str.clone()),
                total: total_memories,
                by_module,
                updated_at: latest_updated.or(meta_updated),
            }],
            vector_count,
            worktree_memory_count,
            health: Some(health),
            error: None,
        })
    }

    /// Returns vector synchronization metrics mirroring `getVectorStats`.
    pub fn vector_stats(
        &self,
        project_root: impl AsRef<Path>,
        project_slug: Option<&str>,
    ) -> T3Result<VectorStatsResponse> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), project_slug)?;
        self.vector_stats_bound(&bound)
    }

    /// Returns vector synchronization metrics using a pre-verified [`VerifiedProjectIdentity`].
    pub fn vector_stats_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<VectorStatsResponse> {
        let bound = self.bind_from_verified_identity(identity, project_slug)?;
        self.vector_stats_bound(&bound)
    }

    fn vector_stats_bound(&self, bound: &BoundProject) -> T3Result<VectorStatsResponse> {
        let health = self.get_embed_health();
        let active_model_id = health
            .model_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.default_embed_model_id.clone());
        let active_dim = health.dim;

        let (total_memories, synced_vectors) = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                (0u64, 0u64)
            } else {
                let total =
                    count_visible_memories(db.conn(), &bound.slug, &bound.worktree_id, &owners)?;
                let synced = count_visible_vectors(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    Some(&active_model_id),
                    active_dim,
                )?;
                (total, synced)
            }
        };

        Ok(VectorStatsResponse {
            ok: true,
            vector_stats: Some(VectorStats {
                total_memories,
                synced_vectors,
                active_model_id,
                reindexing: self.reindexing.load(Ordering::SeqCst),
            }),
            error: None,
        })
    }

    /// Builds a compact `<= 450`-character project micro-index for hook injection.
    pub fn build_micro_index(&self, req: &MicroIndexRequest) -> T3Result<MicroIndexResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.build_micro_index_bound(&bound, req)
    }

    /// Builds a compact project micro-index using a pre-verified [`VerifiedProjectIdentity`].
    pub fn build_micro_index_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &MicroIndexRequest,
    ) -> T3Result<MicroIndexResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.build_micro_index_bound(&bound, req)
    }

    fn build_micro_index_bound(
        &self,
        bound: &BoundProject,
        req: &MicroIndexRequest,
    ) -> T3Result<MicroIndexResponse> {
        let max_chars = req.max_chars.unwrap_or(DEFAULT_MICRO_INDEX_MAX_CHARS);
        let sql_limit = req.limit.unwrap_or(100).clamp(20, 200);

        let (items, counts) = {
            let db = self.lock_db()?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                return Ok(MicroIndexResponse {
                    ok: true,
                    empty: true,
                    project_slug: bound.slug.clone(),
                    text: String::new(),
                    pinned_ids: Vec::new(),
                    recent_ids: Vec::new(),
                    counts: MicroIndexCounts::default(),
                    error: None,
                });
            }

            let scope = if req.shared_only {
                ScopeFilter::Shared
            } else {
                ScopeFilter::Auto
            };
            let all_rows =
                query_filtered_rows(db.conn(), bound, &owners, scope, None, None, sql_limit)?;
            let mut counts = MicroIndexCounts::default();
            let mut clean_items = Vec::with_capacity(all_rows.len());
            for row in all_rows {
                match row.module {
                    MemoryModule::Constraints => counts.constraints += 1,
                    MemoryModule::Architecture => counts.architecture += 1,
                    MemoryModule::Pitfalls => counts.pitfalls += 1,
                    MemoryModule::Topics => counts.topics += 1,
                }
                counts.total += 1;
                if contains_secret(&row.title) || row.tags.iter().any(|t| contains_secret(t)) {
                    continue;
                }
                clean_items.push(row);
            }
            (clean_items, counts)
        };

        if items.is_empty() {
            return Ok(MicroIndexResponse {
                ok: true,
                empty: true,
                project_slug: bound.slug.clone(),
                text: String::new(),
                pinned_ids: Vec::new(),
                recent_ids: Vec::new(),
                counts,
                error: None,
            });
        }

        let formatted = format_project_micro_index(&items, max_chars);
        let empty = formatted.text.is_empty();
        Ok(MicroIndexResponse {
            ok: true,
            empty,
            project_slug: bound.slug.clone(),
            text: formatted.text,
            pinned_ids: formatted.pinned_ids,
            recent_ids: formatted.recent_ids,
            counts,
            error: None,
        })
    }

    /// Reindexes missing or stale vectors for the bound project in chunks of 16,
    /// persisting conditionally inside `BEGIN IMMEDIATE` transactions (verifying
    /// `(id, content_hash, project_slug)` still match), tagging with the actual
    /// response `model_id`, updating [`VectorIndex`] only after commit, and never
    /// returning silent `ok: true` on embedding or DB failure.
    pub fn reindex_vectors(&self, req: &ReindexRequest) -> T3Result<ReindexResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.reindex_vectors_bound(&bound, req)
    }

    /// Reindexes vectors using a pre-verified [`VerifiedProjectIdentity`].
    pub fn reindex_vectors_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ReindexRequest,
    ) -> T3Result<ReindexResponse> {
        let bound = self.bind_from_verified_identity(identity, req.project_slug.as_deref())?;
        self.reindex_vectors_bound(&bound, req)
    }

    fn reindex_vectors_bound(
        &self,
        bound: &BoundProject,
        req: &ReindexRequest,
    ) -> T3Result<ReindexResponse> {
        self.require_writable()?;
        // Always refresh cached health on explicit reindex / model switch.
        self.invalidate_embed_health_cache();
        let raw_health = self.embed_provider.health();
        if let Ok(mut guard) = self.health_cache.lock() {
            guard.fetched_at = Some(Instant::now());
            guard.health = raw_health.clone();
        }
        let provider_offline = raw_health.is_none();
        let health = raw_health.unwrap_or(EmbedHealth {
            model_id: None,
            dim: None,
        });
        let target_model_id = req
            .target_model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| health.model_id.filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| self.default_embed_model_id.clone());
        let active_dim = health.dim;

        if self
            .reindexing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(ReindexResponse {
                ok: true,
                queued: 0,
                indexed: 0,
                failed_count: 0,
                degraded: false,
                already_reindexing: true,
                model_id: target_model_id,
                error: None,
            });
        }
        let _guard = ReindexFlagGuard(&self.reindexing);

        struct ReindexCandidate {
            id: String,
            content_hash: String,
            embed_text: String,
        }

        let to_embed: Vec<ReindexCandidate> = {
            let db = self.lock_db()?;
            cleanup_orphan_vectors(db.conn())?;
            let owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            if owners.is_empty() {
                Vec::new()
            } else {
                let rows = load_visible_records_ordered(
                    db.conn(),
                    &bound.slug,
                    &bound.worktree_id,
                    &owners,
                    "updated_at DESC, id ASC",
                )?;
                let mut stmt = db
                    .conn()
                    .prepare_cached("SELECT model_id, dim FROM memory_vectors WHERE id = ?1")
                    .map_err(sqlite_err)?;
                let mut needed = Vec::new();
                for rec in rows {
                    let cur: Option<(String, i64)> = stmt
                        .query_row(params![rec.id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()
                        .map_err(sqlite_err)?;
                    if needs_reindex(cur.as_ref(), &target_model_id, active_dim) {
                        let ch = rec
                            .content_hash
                            .unwrap_or_else(|| content_hash_for(&rec.content));
                        needed.push(ReindexCandidate {
                            id: rec.id,
                            content_hash: ch,
                            embed_text: embedding_text(&rec.title, &rec.content),
                        });
                    }
                }
                needed
            }
        };

        let queued = to_embed.len();
        let mut indexed = 0usize;
        let mut failed_count = 0usize;
        let mut effective_model_id = target_model_id.clone();
        let mut first_error: Option<String> = None;

        for (chunk_idx, chunk) in to_embed.chunks(REINDEX_BATCH_SIZE).enumerate() {
            let texts: Vec<String> = chunk.iter().map(|c| c.embed_text.clone()).collect();
            let batch = match self.embed_provider.embed(&texts, Some("document")) {
                Ok(b) => b,
                Err(err) => {
                    let remaining = queued.saturating_sub(chunk_idx * REINDEX_BATCH_SIZE);
                    failed_count = failed_count.saturating_add(remaining);
                    first_error = Some(err.to_string());
                    break;
                }
            };
            if batch.vectors.len() != chunk.len() {
                let remaining = queued.saturating_sub(chunk_idx * REINDEX_BATCH_SIZE);
                failed_count = failed_count.saturating_add(remaining);
                first_error = Some(format!(
                    "embedding batch size mismatch: expected {}, got {}",
                    chunk.len(),
                    batch.vectors.len()
                ));
                break;
            }
            let batch_model = batch
                .model_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| target_model_id.clone());
            effective_model_id = batch_model.clone();

            let db = self.lock_db()?;
            let ts = now_iso();
            let mut committed_updates: Vec<(String, MemoryScope, String, Vec<f32>)> =
                Vec::with_capacity(chunk.len());

            db.conn()
                .execute_batch("BEGIN IMMEDIATE")
                .map_err(sqlite_err)?;
            let tx_res = (|| -> T3Result<()> {
                let mut check_stmt = db
                    .conn()
                    .prepare_cached(
                        "SELECT project_slug, content_hash, title, content, memory_scope, worktree_id
                         FROM memories
                         WHERE id = ?1
                           AND LOWER(TRIM(project_slug)) NOT IN ('_global', 'global')",
                    )
                    .map_err(sqlite_err)?;

                for (cand, vec) in chunk.iter().zip(batch.vectors) {
                    let live: Option<(String, String, String, String, Option<String>, String)> =
                        check_stmt
                            .query_row(params![cand.id], |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                                ))
                            })
                            .optional()
                            .map_err(sqlite_err)?;

                    let Some((
                        live_slug,
                        live_hash,
                        live_title,
                        live_content,
                        live_scope_raw,
                        live_wid,
                    )) = live
                    else {
                        continue;
                    };
                    // Conditional writeback: verify `(id, content_hash, project_slug)` still match!
                    if live_slug != bound.slug
                        || live_hash != cand.content_hash
                        || embedding_text(&live_title, &live_content) != cand.embed_text
                    {
                        continue;
                    }
                    let Ok(live_scope) = parse_scope_strict(live_scope_raw.as_deref()) else {
                        continue;
                    };
                    put_vector(db.conn(), &cand.id, &batch_model, &vec, &ts)?;
                    committed_updates.push((cand.id.clone(), live_scope, live_wid, vec));
                }
                Ok(())
            })();

            match tx_res {
                Ok(()) => {
                    db.conn().execute_batch("COMMIT").map_err(sqlite_err)?;
                }
                Err(err) => {
                    let _ = db.conn().execute_batch("ROLLBACK");
                    return Err(err);
                }
            }

            // Update VectorIndex ONLY AFTER SQLite COMMIT succeeded!
            if let Ok(mut idx) = self.vector_index.write() {
                for (id, scope, wid, vec) in committed_updates {
                    idx.upsert_scoped(&bound.slug, &batch_model, &id, scope, &wid, &vec);
                    indexed += 1;
                }
            } else {
                indexed += committed_updates.len();
            }
        }

        let ok = failed_count == 0 && first_error.is_none();
        Ok(ReindexResponse {
            ok,
            queued,
            indexed,
            failed_count,
            degraded: !ok && provider_offline,
            already_reindexing: false,
            model_id: effective_model_id,
            error: first_error,
        })
    }

    /// Returns whether the bound workspace is a linked Git worktree (diagnostic helper).
    pub fn is_linked_worktree(&self, project_root: impl AsRef<Path>) -> T3Result<bool> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), None)?;
        Ok(bound.is_linked_worktree)
    }
}

fn save_detailed_err(msg: impl Into<String>) -> SaveDetailedResponse {
    SaveDetailedResponse {
        response: SaveResponse {
            ok: false,
            action: None,
            deduplicated: None,
            evolved_from_version: None,
            item: None,
            error: Some(msg.into()),
        },
        conflict: false,
        saved: false,
        existing_id: None,
        conflict_reason: None,
        candidates: Vec::new(),
        markdown_pending: false,
    }
}

fn rollback_err(msg: impl Into<String>) -> RollbackResponse {
    RollbackResponse {
        ok: false,
        action: None,
        restored_from_version: None,
        restored_from_revision_id: None,
        item: None,
        error: Some(msg.into()),
        markdown_pending: false,
    }
}

fn assert_record_ownership_for_bound(own: &RecordOwnership, bound: &BoundProject) -> T3Result<()> {
    if is_global_identifier(&own.project_slug)
        || own
            .memory_scope
            .as_deref()
            .is_some_and(is_global_identifier)
    {
        return Err(T3Error::InvalidProjectScope(
            "global memory is unavailable".to_owned(),
        ));
    }
    let scope = parse_scope_strict(own.memory_scope.as_deref())?;
    if own.project_slug != bound.slug
        || !row_project_matches(own.project_root.as_deref(), &bound.canonical_root)
    {
        return Err(T3Error::InvalidProjectScope(
            "memory belongs to another project or worktree".to_owned(),
        ));
    }
    if scope == MemoryScope::Worktree && own.worktree_id != bound.worktree_id {
        return Err(T3Error::InvalidProjectScope(
            "memory belongs to another project or worktree".to_owned(),
        ));
    }
    Ok(())
}

fn record_matches_scope_filter(
    rec: &MemoryRecord,
    scope_filter: ScopeFilter,
    active_worktree_id: &str,
) -> bool {
    match scope_filter {
        ScopeFilter::Shared => rec.scope == MemoryScope::Shared,
        ScopeFilter::Worktree => {
            rec.scope == MemoryScope::Worktree && rec.worktree_id == active_worktree_id
        }
        ScopeFilter::Auto | ScopeFilter::All => {
            rec.scope == MemoryScope::Shared
                || (rec.scope == MemoryScope::Worktree && rec.worktree_id == active_worktree_id)
        }
    }
}

/// Computes the set of memory IDs referenced by any visible record via `[[id]]`,
/// `[[#id]]`, `[[title]]`, or `supersedes_id` so consolidation never drops a
/// referenced target (mirroring `referencedDreamIds` in `src/memory-vault.cjs`).
fn referenced_memory_ids_from_records(records: &[MemoryRecord]) -> HashSet<String> {
    let mut targets: HashSet<String> = HashSet::new();
    for rec in records {
        let combined = format!("{}\n{}", rec.title, rec.content);
        for link in extract_memory_links(&combined) {
            let trimmed = link.trim();
            if !trimmed.is_empty() {
                targets.insert(trimmed.to_owned());
                if let Some(no_hash) = trimmed.strip_prefix('#') {
                    targets.insert(no_hash.trim().to_owned());
                }
            }
        }
        if let Some(ref sid) = rec.supersedes_id
            && !sid.trim().is_empty()
        {
            targets.insert(sid.trim().to_owned());
        }
    }

    let mut referenced = HashSet::new();
    for rec in records {
        let id = rec.id.trim();
        let hash_id = format!("#{id}");
        let title = rec.title.trim();
        if targets.contains(id)
            || targets.contains(&hash_id)
            || (!title.is_empty() && targets.contains(title))
        {
            referenced.insert(rec.id.clone());
        }
    }
    referenced
}

fn is_recent_file(path: &Path, window: Duration) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return true;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age < window,
        Err(_) => true,
    }
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    // Only invoked in the rare cross-runtime case where `_state/dream-tx.lock`
    // contains a non-empty Node JSON owner with a different PID.
    // Mirrors `memory-vault.cjs:1063`: EPERM means alive, only ESRCH ("no such process") means dead.
    match std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
    {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            !stderr.contains("no such process")
        }
        Err(_) => true,
    }
}

#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    true
}

fn embedding_text(title: &str, content: &str) -> String {
    let combined = format!("{title}\n{content}");
    combined.chars().take(8000).collect()
}

fn normalize_crlf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

fn make_revision_snapshot(item: &MemoryRecord, reason: Option<&str>) -> MemoryRevision {
    MemoryRevision {
        revision_id: generate_revision_id(),
        version: item.version.max(1),
        title: item.title.clone(),
        content: item.content.clone(),
        updated_at: item.updated_at.clone(),
        agent: item.agent.clone(),
        reason: reason.map(str::to_owned),
    }
}

fn archive_revision(item: &MemoryRecord, reason: Option<&str>) -> Vec<MemoryRevision> {
    let mut history = item.history.clone();
    history.push(make_revision_snapshot(item, reason));
    if history.len() > MAX_HISTORY_REVISIONS {
        let excess = history.len() - MAX_HISTORY_REVISIONS;
        history.drain(..excess);
    }
    history
}

fn merge_unique_tags(a: &[String], b: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let mut seen = HashSet::new();
    for tag in a.iter().chain(b.iter()) {
        if seen.insert(tag.as_str()) {
            out.push(tag.clone());
        }
    }
    out
}

fn is_near_duplicate(cosine: Option<f64>, lexical_sim: f64) -> bool {
    cosine.is_some_and(|c| c >= 0.92) || lexical_sim >= 0.85
}

fn is_same_topic(cosine: Option<f64>, title_sim: f64, lexical_sim: f64) -> bool {
    cosine.is_some_and(|c| (0.84..0.92).contains(&c)) || (title_sim >= 0.78 && lexical_sim >= 0.45)
}

fn model_compatible(stored_model: &str, active_model: &str, dim: usize) -> bool {
    if active_model == LEGACY_GEMMA_MODEL_ID {
        return LEGACY_GEMMA_ALIASES.contains(&stored_model) && dim == LEGACY_GEMMA_DIM;
    }
    stored_model == active_model
}

fn needs_reindex(
    current: Option<&(String, i64)>,
    active_model_id: &str,
    active_dim: Option<usize>,
) -> bool {
    let Some((v_model, v_dim)) = current else {
        return true;
    };
    let Ok(dim_usize) = usize::try_from(*v_dim) else {
        return true;
    };
    if active_model_id == LEGACY_GEMMA_MODEL_ID {
        return !(LEGACY_GEMMA_ALIASES.contains(&v_model.as_str())
            && dim_usize == LEGACY_GEMMA_DIM);
    }
    if v_model != active_model_id {
        return true;
    }
    if let Some(expected_dim) = active_dim
        && expected_dim > 0
        && dim_usize != expected_dim
    {
        return true;
    }
    false
}

fn compute_pair_similarity(
    a: &MemoryRecord,
    b: &MemoryRecord,
    vectors: &HashMap<String, Vec<f32>>,
) -> (Option<f64>, f64, f64) {
    let cos = match (vectors.get(&a.id), vectors.get(&b.id)) {
        (Some(va), Some(vb)) if va.len() == vb.len() => cosine_similarity(va, vb),
        _ => None,
    };
    let title_sim = jaccard(&lexical_tokens(&a.title), &lexical_tokens(&b.title));
    let lexical_sim = jaccard(
        &lexical_tokens(&format!("{} {}", a.title, a.content)),
        &lexical_tokens(&format!("{} {}", b.title, b.content)),
    );
    (cos, title_sim, lexical_sim)
}

fn project_meta_matches_root(meta: Option<&Value>, canonical_root: &Path) -> bool {
    let Some(Value::Object(map)) = meta else {
        return false;
    };
    if let Some(Value::String(pr)) = map.get("projectRoot")
        && Path::new(pr).is_absolute()
    {
        let p = Path::new(pr);
        let resolved = canonical_project_path(p).unwrap_or_else(|_| normalize_project_root(p));
        return resolved == canonical_root;
    }
    if let Some(Value::String(sh)) = map.get("scopeHash") {
        return *sh == scope_hash_for(canonical_root);
    }
    false
}

fn row_project_matches(project_root: Option<&str>, expected_canonical: &Path) -> bool {
    let Some(pr) = project_root else {
        return false;
    };
    let p = Path::new(pr);
    if !p.is_absolute() {
        return false;
    }
    let resolved = canonical_project_path(p).unwrap_or_else(|_| normalize_project_root(p));
    resolved == expected_canonical
}

fn assert_project_rows_bound(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    expected_canonical: &Path,
) -> T3Result<Vec<String>> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT DISTINCT project_root FROM memories
             WHERE project_slug = ?1
               AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = ''
                    OR (memory_scope = 'worktree' AND worktree_id = ?2))",
        )
        .map_err(sqlite_err)?;
    let rows = stmt
        .query_map(params![slug, worktree_id], |r| {
            r.get::<_, Option<String>>(0)
        })
        .map_err(sqlite_err)?;

    let mut owners = Vec::new();
    for r in rows {
        let pr = r.map_err(sqlite_err)?;
        if !row_project_matches(pr.as_deref(), expected_canonical) {
            return Err(T3Error::InvalidProjectScope(
                "项目记忆归属无法确认，已暂停访问；原有数据保留".to_owned(),
            ));
        }
        if let Some(s) = pr {
            owners.push(s);
        }
    }
    Ok(owners)
}

fn record_matches_filters(
    rec: &MemoryRecord,
    bound: &BoundProject,
    scope_filter: ScopeFilter,
    module_filter: Option<&str>,
    id_filter: Option<&str>,
) -> bool {
    if rec.project_slug != bound.slug {
        return false;
    }
    if !row_project_matches(rec.project_root.as_deref(), &bound.canonical_root) {
        return false;
    }
    if let Some(id) = id_filter
        && rec.id != id
    {
        return false;
    }
    if let Some(mod_name) = module_filter
        && rec.module.as_str() != mod_name
    {
        return false;
    }
    match scope_filter {
        ScopeFilter::Shared => rec.scope == MemoryScope::Shared,
        ScopeFilter::Worktree => {
            rec.scope == MemoryScope::Worktree && rec.worktree_id == bound.worktree_id
        }
        ScopeFilter::Auto | ScopeFilter::All => {
            rec.scope == MemoryScope::Shared
                || (rec.scope == MemoryScope::Worktree && rec.worktree_id == bound.worktree_id)
        }
    }
}

fn build_filter_clause(
    alias: &str,
    bound: &BoundProject,
    owners: &[String],
    scope_filter: ScopeFilter,
    module_filter: Option<&str>,
    id_filter: Option<&str>,
) -> (String, Vec<SqlValue>) {
    let p = if alias.is_empty() {
        String::new()
    } else {
        format!("{alias}.")
    };
    let mut conds = Vec::new();
    let mut vals: Vec<SqlValue> = Vec::new();

    conds.push(format!("{p}project_slug = ?"));
    vals.push(SqlValue::Text(bound.slug.clone()));

    conds.push(format!(
        "LOWER(COALESCE({p}memory_scope, 'shared')) != 'global'"
    ));

    let placeholders = vec!["?"; owners.len()].join(",");
    conds.push(format!("{p}project_root IN ({placeholders})"));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }

    match scope_filter {
        ScopeFilter::Shared => {
            conds.push(format!(
                "({p}memory_scope = 'shared' OR {p}memory_scope IS NULL OR {p}memory_scope = '')"
            ));
        }
        ScopeFilter::Worktree => {
            conds.push(format!(
                "({p}memory_scope = 'worktree' AND {p}worktree_id = ?)"
            ));
            vals.push(SqlValue::Text(bound.worktree_id.clone()));
        }
        ScopeFilter::Auto | ScopeFilter::All => {
            conds.push(format!(
                "({p}memory_scope = 'shared' OR {p}memory_scope IS NULL OR {p}memory_scope = '' OR ({p}memory_scope = 'worktree' AND {p}worktree_id = ?))"
            ));
            vals.push(SqlValue::Text(bound.worktree_id.clone()));
        }
    }

    if let Some(m) = module_filter {
        conds.push(format!("{p}module = ?"));
        vals.push(SqlValue::Text(m.to_owned()));
    }
    if let Some(id) = id_filter {
        conds.push(format!("{p}id = ?"));
        vals.push(SqlValue::Text(id.to_owned()));
    }

    (conds.join(" AND "), vals)
}

fn query_filtered_rows(
    conn: &Connection,
    bound: &BoundProject,
    owners: &[String],
    scope_filter: ScopeFilter,
    module_filter: Option<&str>,
    id_filter: Option<&str>,
    limit: usize,
) -> T3Result<Vec<MemoryRecord>> {
    let (where_sql, mut vals) =
        build_filter_clause("", bound, owners, scope_filter, module_filter, id_filter);
    vals.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(500)));
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories WHERE {where_sql} ORDER BY updated_at DESC, created_at DESC LIMIT ?"
    );
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals), row_to_record)
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sqlite_err)?);
    }
    Ok(out)
}

struct SearchFilterCtx<'a> {
    bound: &'a BoundProject,
    owners: &'a [String],
    scope_filter: ScopeFilter,
    module_filter: Option<&'a str>,
    id_filter: Option<&'a str>,
    cand_limit: usize,
}

fn is_fts_syntax_error(err: &rusqlite::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("fts5: syntax error")
        || msg.contains("malformed match expression")
        || msg.contains("unterminated string")
        || msg.contains("fts5: unknown special query")
        || msg.contains("no such column:")
}

fn query_fts_candidates(
    conn: &Connection,
    fts_query: &str,
    ctx: &SearchFilterCtx<'_>,
) -> T3Result<Vec<MemoryRecord>> {
    let (where_sql, filter_vals) = build_filter_clause(
        "m",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    let mut vals = Vec::with_capacity(filter_vals.len() + 2);
    vals.push(SqlValue::Text(fts_query.to_owned()));
    vals.extend(filter_vals);
    vals.push(SqlValue::Integer(
        i64::try_from(ctx.cand_limit).unwrap_or(200),
    ));

    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS_M}, bm25(memories_fts) AS _rank
         FROM memories_fts
         JOIN memories m ON m.id = memories_fts.id
         WHERE memories_fts MATCH ? AND {where_sql}
         ORDER BY _rank ASC
         LIMIT ?"
    );
    let mut stmt = match conn.prepare_cached(&sql) {
        Ok(s) => s,
        Err(err) if is_fts_syntax_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(sqlite_err(err)),
    };
    let rows = match stmt.query_map(rusqlite::params_from_iter(vals), row_to_record) {
        Ok(r) => r,
        Err(err) if is_fts_syntax_error(&err) => return Ok(Vec::new()),
        Err(err) => return Err(sqlite_err(err)),
    };
    let mut out = Vec::new();
    for r in rows {
        match r {
            Ok(rec) => out.push(rec),
            Err(err) if out.is_empty() && is_fts_syntax_error(&err) => return Ok(Vec::new()),
            Err(err) => return Err(sqlite_err(err)),
        }
    }
    Ok(out)
}

fn query_like_candidates(
    conn: &Connection,
    term: &str,
    ctx: &SearchFilterCtx<'_>,
) -> T3Result<Vec<MemoryRecord>> {
    let (where_sql, mut vals) = build_filter_clause(
        "",
        ctx.bound,
        ctx.owners,
        ctx.scope_filter,
        ctx.module_filter,
        ctx.id_filter,
    );
    let pat = format!("%{}%", escape_like(term));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat.clone()));
    vals.push(SqlValue::Text(pat));
    vals.push(SqlValue::Integer(
        i64::try_from(ctx.cand_limit).unwrap_or(200),
    ));

    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories
         WHERE {where_sql}
           AND (title LIKE ? ESCAPE '\\' OR content LIKE ? ESCAPE '\\' OR tags_json LIKE ? ESCAPE '\\')
         ORDER BY updated_at DESC
         LIMIT ?"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals), row_to_record)
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sqlite_err)?);
    }
    Ok(out)
}

fn escape_like(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn extract_query_tokens(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in query.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn build_cjk_like_terms(query: &str, tokens: &[String], include_ascii: bool) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_term = |t: String| {
        if !t.is_empty() && out.len() < 40 && seen.insert(t.clone()) {
            out.push(t);
        }
    };

    for tok in tokens {
        if include_ascii || !tok.is_ascii() {
            push_term(tok.clone());
        }
    }

    // Extract contiguous Han runs and emit 2-char and 3-char substrings.
    let mut run: Vec<char> = Vec::new();
    let flush_run = |chars: &mut Vec<char>, push: &mut dyn FnMut(String)| {
        if chars.len() >= 2 {
            for w in chars.windows(2) {
                push(w.iter().collect());
            }
            if chars.len() >= 3 {
                for w in chars.windows(3) {
                    push(w.iter().collect());
                }
            }
        }
        chars.clear();
    };
    for ch in query.chars() {
        if matches!(ch as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF) {
            run.push(ch);
        } else {
            flush_run(&mut run, &mut push_term);
        }
    }
    flush_run(&mut run, &mut push_term);

    let q_chars = query.chars().count();
    if (2..=40).contains(&q_chars) {
        push_term(query.to_owned());
    }
    out
}

/// Updates ONLY SQLite `hit_count` and `last_recalled_at` (never touches Markdown!).
fn bump_recall_stats_sqlite_only(conn: &Connection, hits: &mut [MemoryRecord]) -> T3Result<()> {
    if hits.is_empty() {
        return Ok(());
    }
    let ts = now_iso();
    conn.execute_batch("BEGIN IMMEDIATE").map_err(sqlite_err)?;
    let res = (|| -> T3Result<()> {
        let mut stmt = conn
            .prepare_cached(
                "UPDATE memories SET hit_count = hit_count + 1, last_recalled_at = ?1 WHERE id = ?2",
            )
            .map_err(sqlite_err)?;
        for item in hits.iter_mut() {
            stmt.execute(params![ts, item.id]).map_err(sqlite_err)?;
            item.hit_count = item.hit_count.saturating_add(1);
            item.last_recalled_at = Some(ts.clone());
        }
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT").map_err(sqlite_err)?;
            Ok(())
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

fn find_exact_hash_duplicate(
    conn: &Connection,
    slug: &str,
    module: MemoryModule,
    scope: MemoryScope,
    worktree_id: &str,
    content_hash: &str,
) -> T3Result<Option<MemoryRecord>> {
    match scope {
        MemoryScope::Worktree => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1 AND module = ?2 AND content_hash = ?3
                   AND memory_scope = 'worktree' AND worktree_id = ?4
                 LIMIT 1"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            stmt.query_row(
                params![slug, module.as_str(), content_hash, worktree_id],
                row_to_record,
            )
            .optional()
            .map_err(sqlite_err)
        }
        MemoryScope::Shared => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1 AND module = ?2 AND content_hash = ?3
                   AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '')
                 LIMIT 1"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            stmt.query_row(params![slug, module.as_str(), content_hash], row_to_record)
                .optional()
                .map_err(sqlite_err)
        }
    }
}

fn load_scope_candidates(
    conn: &Connection,
    slug: &str,
    scope: MemoryScope,
    worktree_id: &str,
) -> T3Result<Vec<MemoryRecord>> {
    let mut out = Vec::new();
    match scope {
        MemoryScope::Worktree => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1 AND memory_scope = 'worktree' AND worktree_id = ?2
                 ORDER BY updated_at DESC, id ASC"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![slug, worktree_id], row_to_record)
                .map_err(sqlite_err)?;
            for r in rows {
                out.push(r.map_err(sqlite_err)?);
            }
        }
        MemoryScope::Shared => {
            let sql = format!(
                "SELECT {MEMORY_SELECT_COLS} FROM memories
                 WHERE project_slug = ?1
                   AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = '')
                 ORDER BY updated_at DESC, id ASC"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![slug], row_to_record)
                .map_err(sqlite_err)?;
            for r in rows {
                out.push(r.map_err(sqlite_err)?);
            }
        }
    }
    Ok(out)
}

fn load_visible_records_ordered(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    owners: &[String],
    order_by: &str,
) -> T3Result<Vec<MemoryRecord>> {
    let placeholders = vec!["?"; owners.len()].join(",");
    let sql = format!(
        "SELECT {MEMORY_SELECT_COLS} FROM memories
         WHERE project_slug = ?
           AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = ''
                OR (memory_scope = 'worktree' AND worktree_id = ?))
           AND project_root IN ({placeholders})
         ORDER BY {order_by}"
    );
    let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 2);
    vals.push(SqlValue::Text(slug.to_owned()));
    vals.push(SqlValue::Text(worktree_id.to_owned()));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals), row_to_record)
        .map_err(sqlite_err)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(sqlite_err)?);
    }
    Ok(out)
}

fn count_visible_memories(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    owners: &[String],
) -> T3Result<u64> {
    let placeholders = vec!["?"; owners.len()].join(",");
    let sql = format!(
        "SELECT COUNT(*) FROM memories
         WHERE project_slug = ?
           AND (memory_scope = 'shared' OR memory_scope IS NULL OR memory_scope = ''
                OR (memory_scope = 'worktree' AND worktree_id = ?))
           AND project_root IN ({placeholders})"
    );
    let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 2);
    vals.push(SqlValue::Text(slug.to_owned()));
    vals.push(SqlValue::Text(worktree_id.to_owned()));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }
    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let count: i64 = stmt
        .query_row(rusqlite::params_from_iter(vals), |r| r.get(0))
        .map_err(sqlite_err)?;
    Ok(u64::try_from(count).unwrap_or(0))
}

fn count_visible_vectors(
    conn: &Connection,
    slug: &str,
    worktree_id: &str,
    owners: &[String],
    model_id: Option<&str>,
    dim: Option<usize>,
) -> T3Result<u64> {
    let placeholders = vec!["?"; owners.len()].join(",");
    let mut sql = format!(
        "SELECT COUNT(*) FROM memory_vectors v
         JOIN memories m ON m.id = v.id
         WHERE m.project_slug = ?
           AND (m.memory_scope = 'shared' OR m.memory_scope IS NULL OR m.memory_scope = ''
                OR (m.memory_scope = 'worktree' AND m.worktree_id = ?))
           AND m.project_root IN ({placeholders})"
    );
    let mut vals: Vec<SqlValue> = Vec::with_capacity(owners.len() + 4);
    vals.push(SqlValue::Text(slug.to_owned()));
    vals.push(SqlValue::Text(worktree_id.to_owned()));
    for o in owners {
        vals.push(SqlValue::Text(o.clone()));
    }

    if let Some(mid) = model_id {
        if mid == LEGACY_GEMMA_MODEL_ID {
            sql.push_str(
                " AND v.model_id IN ('mlx-community/embeddinggemma-2-8bit','local','powercontext-legacy') AND v.dim = 768",
            );
        } else if let Some(d) = dim.filter(|&x| x > 0) {
            sql.push_str(" AND v.model_id = ? AND v.dim = ?");
            vals.push(SqlValue::Text(mid.to_owned()));
            vals.push(SqlValue::Integer(i64::try_from(d).unwrap_or(0)));
        } else {
            sql.push_str(" AND v.model_id = ?");
            vals.push(SqlValue::Text(mid.to_owned()));
        }
    }

    let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
    let count: i64 = stmt
        .query_row(rusqlite::params_from_iter(vals), |r| r.get(0))
        .map_err(sqlite_err)?;
    Ok(u64::try_from(count).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed_client::EmbedBatch;
    use std::sync::atomic::AtomicUsize;

    struct TestEnv {
        root: PathBuf,
        vault_dir: PathBuf,
        primary_repo: PathBuf,
        worktree_a: PathBuf,
        worktree_b: PathBuf,
    }

    impl TestEnv {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("t3-mem-vault-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let vault_dir = root.join("vault");
            let primary_repo = root.join("my-app");
            let primary_git = primary_repo.join(".git");
            let wt_a_gitdir = primary_git.join("worktrees/feat-a");
            let wt_b_gitdir = primary_git.join("worktrees/feat-b");
            let worktree_a = root.join("wt-feat-a");
            let worktree_b = root.join("wt-feat-b");

            fs::create_dir_all(&vault_dir).unwrap();
            fs::create_dir_all(&wt_a_gitdir).unwrap();
            fs::create_dir_all(&wt_b_gitdir).unwrap();
            fs::create_dir_all(&worktree_a).unwrap();
            fs::create_dir_all(&worktree_b).unwrap();

            fs::write(primary_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            fs::write(wt_a_gitdir.join("HEAD"), "ref: refs/heads/feat/a\n").unwrap();
            fs::write(wt_a_gitdir.join("commondir"), "../..\n").unwrap();
            fs::write(
                wt_a_gitdir.join("gitdir"),
                format!("{}\n", worktree_a.join(".git").display()),
            )
            .unwrap();
            fs::write(
                worktree_a.join(".git"),
                format!("gitdir: {}\n", wt_a_gitdir.display()),
            )
            .unwrap();

            fs::write(wt_b_gitdir.join("HEAD"), "ref: refs/heads/feat/b\n").unwrap();
            fs::write(wt_b_gitdir.join("commondir"), "../..\n").unwrap();
            fs::write(
                wt_b_gitdir.join("gitdir"),
                format!("{}\n", worktree_b.join(".git").display()),
            )
            .unwrap();
            fs::write(
                worktree_b.join(".git"),
                format!("gitdir: {}\n", wt_b_gitdir.display()),
            )
            .unwrap();

            Self {
                root,
                vault_dir,
                primary_repo,
                worktree_a,
                worktree_b,
            }
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct MockEmbedProvider {
        model_id: String,
        dim: usize,
    }

    impl MockEmbedProvider {
        fn new(model_id: &str, dim: usize) -> Arc<Self> {
            Arc::new(Self {
                model_id: model_id.to_owned(),
                dim,
            })
        }

        fn embed_one(&self, text: &str) -> Vec<f32> {
            let mut vec = vec![0.0_f32; self.dim];
            let tokens = lexical_tokens(text);
            for tok in tokens {
                let mut h: u64 = 14695981039346656037;
                for b in tok.as_bytes() {
                    h ^= u64::from(*b);
                    h = h.wrapping_mul(1099511628211);
                }
                let bucket = (h as usize) % self.dim;
                vec[bucket] += 1.0;
            }
            if !vec.iter().any(|&v| v != 0.0) {
                vec[0] = 1.0;
            }
            vec
        }
    }

    impl EmbedProvider for MockEmbedProvider {
        fn embed(&self, texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
            Ok(EmbedBatch {
                vectors: texts.iter().map(|t| self.embed_one(t)).collect(),
                model_id: Some(self.model_id.clone()),
            })
        }

        fn health(&self) -> Option<EmbedHealth> {
            Some(EmbedHealth {
                model_id: Some(self.model_id.clone()),
                dim: Some(self.dim),
            })
        }
    }

    fn base_save(project_root: &Path, title: &str, content: &str) -> SaveRequest {
        SaveRequest {
            project_root: Some(project_root.to_string_lossy().into_owned()),
            project_slug: None,
            id: None,
            supersedes_id: None,
            module: Some(MemoryModule::Constraints),
            kind: Some("constraint".to_owned()),
            title: title.to_owned(),
            content: content.to_owned(),
            agent: Some("neon".to_owned()),
            tags: Vec::new(),
            scope: None,
            worktree_id: None,
            branch_name: None,
            record_history: None,
            reject_protected_supersedes: None,
            conflict_guard: None,
            auto_evolve: None,
        }
    }

    #[test]
    fn strictly_rejects_global_and_missing_project_root() {
        let env = TestEnv::new("project-only");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        // Missing project_root
        let err = vault.search(&SearchRequest::default()).unwrap_err();
        assert!(matches!(err, T3Error::InvalidProjectScope(_)));

        // _global slug
        let err_global = vault
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                project_slug: Some("_global".to_owned()),
                ..SearchRequest::default()
            })
            .unwrap_err();
        assert!(matches!(err_global, T3Error::InvalidProjectScope(_)));

        // global slug (case-insensitive)
        let mut save_global = base_save(&env.primary_repo, "Title", "Content");
        save_global.project_slug = Some("GLOBAL".to_owned());
        let err_save = vault.save(&save_global).unwrap_err();
        assert!(matches!(err_save, T3Error::InvalidProjectScope(_)));
    }

    #[test]
    fn blocks_secret_writes_with_secret_detected_error() {
        let env = TestEnv::new("secret");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        let req = base_save(
            &env.primary_repo,
            "Deploy key",
            "Use api_key=sk-1234567890abcdef for production",
        );
        let err = vault.save(&req).unwrap_err();
        assert!(matches!(err, T3Error::SecretDetected { .. }));

        let listed = vault
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert!(listed.items.is_empty());
    }

    #[test]
    fn enforces_linked_worktree_isolation_and_shared_visibility() {
        let env = TestEnv::new("wt-iso");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        // Shared memory written from primary repo.
        let shared = vault
            .save(&base_save(
                &env.primary_repo,
                "Shared WAL Rule",
                "Always enable SQLite WAL mode.",
            ))
            .unwrap();
        assert!(shared.ok);

        // Worktree-private memory written from worktree A.
        let mut wt_a_req = base_save(
            &env.worktree_a,
            "WIP Debug A",
            "Investigating worktree A private state.",
        );
        wt_a_req.scope = Some(MemoryScope::Worktree);
        wt_a_req.module = Some(MemoryModule::Topics);
        let wt_a = vault.save(&wt_a_req).unwrap();
        assert!(wt_a.ok);
        let wt_a_item = wt_a.item.unwrap();
        assert_eq!(wt_a_item.scope, MemoryScope::Worktree);

        // Verify worktree A sees both shared + wt_a; worktree B sees ONLY shared!
        let from_a = vault
            .search(&SearchRequest {
                project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(from_a.items.len(), 2);

        let from_b = vault
            .search(&SearchRequest {
                project_root: Some(env.worktree_b.to_string_lossy().into_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(from_b.items.len(), 1);
        assert_eq!(from_b.items[0].title, "Shared WAL Rule");

        // Worktree B cannot supersede worktree A's private record.
        let mut cross_sup = base_save(&env.worktree_b, "Hijack", "Cross worktree attempt");
        cross_sup.supersedes_id = Some(wt_a_item.id.clone());
        let err = vault.save(&cross_sup).unwrap_err();
        assert!(matches!(err, T3Error::InvalidProjectScope(_)));

        // Worktree private Markdown file lives under _worktrees/<worktree_id>/topics.md.
        let wt_md = crate::markdown::worktree_module_file_for(
            vault.vault_dir(),
            &wt_a_item.project_slug,
            &wt_a_item.worktree_id,
            MemoryModule::Topics,
        );
        assert!(wt_md.is_file());
    }

    #[test]
    fn anti_pollution_polarity_flip_blocks_merge_and_triggers_evolution_and_rollback() {
        let env = TestEnv::new("polarity");
        let embed = MockEmbedProvider::new("mock-embed-v1", 64);
        let vault = MemoryVault::open(&env.vault_dir, embed).unwrap();

        let first = vault
            .save(&base_save(
                &env.primary_repo,
                "SQLite 日志模式",
                "使用 SQLite DELETE 日志模式运行所有本地测试",
            ))
            .unwrap();
        assert_eq!(first.action.as_deref(), Some("created"));
        let first_id = first.item.unwrap().id;

        // Opposite polarity ("改用" / "不要") on near-identical topic MUST evolve instead of merge!
        let flipped = vault
            .save(&base_save(
                &env.primary_repo,
                "SQLite 日志模式",
                "不要使用 SQLite DELETE 日志模式，改用 SQLite WAL 日志模式运行所有本地测试",
            ))
            .unwrap();
        assert!(flipped.ok);
        assert_eq!(flipped.action.as_deref(), Some("evolved"));
        assert_eq!(flipped.evolved_from_version, Some(1));
        let evolved_item = flipped.item.unwrap();
        assert_eq!(evolved_item.id, first_id);
        assert_eq!(evolved_item.version, 2);
        assert_eq!(evolved_item.history.len(), 1);
        assert!(evolved_item.content.contains("改用 SQLite WAL"));

        // Rollback to version 1 restores original rule and archives v2.
        let rb = vault
            .rollback(&RollbackRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                project_slug: None,
                id: first_id,
                revision_id: None,
                target_version: Some(1),
                reject_protected_rollback: Some(true),
            })
            .unwrap();
        assert!(rb.ok);
        assert_eq!(rb.action.as_deref(), Some("rolled-back"));
        assert_eq!(rb.restored_from_version, Some(1));
        let restored = rb.item.unwrap();
        assert_eq!(restored.version, 3);
        assert!(restored.content.contains("DELETE"));
        assert_eq!(restored.history.len(), 2);
    }

    #[test]
    fn supersedes_chain_caps_history_at_10_and_protects_pinned_core() {
        let env = TestEnv::new("history-cap");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        let mut pinned_req = base_save(
            &env.primary_repo,
            "Never Restart T3",
            "Use hot reload instead of restarting T3.",
        );
        pinned_req.tags = vec!["pinned".to_owned()];
        let pinned = vault.save(&pinned_req).unwrap().item.unwrap();

        // Agent supersede with reject_protected_supersedes=true MUST be rejected.
        let mut sup_pinned = base_save(&env.primary_repo, "Override", "Allow restart");
        sup_pinned.supersedes_id = Some(pinned.id);
        sup_pinned.reject_protected_supersedes = Some(true);
        let rejected = vault.save(&sup_pinned).unwrap();
        assert!(!rejected.ok);
        assert_eq!(
            rejected.error.as_deref(),
            Some("protected memory requires a human edit")
        );

        // Normal record superseded 12 times caps history at 10 entries.
        let mut cur = vault
            .save(&base_save(&env.primary_repo, "Rule v1", "Initial body 0"))
            .unwrap()
            .item
            .unwrap();
        for step in 1..=12 {
            let mut sup = base_save(
                &env.primary_repo,
                &format!("Rule v{}", step + 1),
                &format!("Updated body {step}"),
            );
            sup.supersedes_id = Some(cur.id.clone());
            cur = vault.save(&sup).unwrap().item.unwrap();
        }
        assert_eq!(cur.version, 13);
        assert_eq!(cur.history.len(), 10);
        assert_eq!(cur.history[0].version, 3);
        assert_eq!(cur.history[9].version, 12);
    }

    #[test]
    fn sync_zero_write_lock_when_unchanged_and_bidirectional_markdown_consistency() {
        let env = TestEnv::new("md-sync");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        let saved = vault
            .save(&base_save(
                &env.primary_repo,
                "Initial Rule",
                "Original SQLite content.",
            ))
            .unwrap()
            .item
            .unwrap();
        let slug = saved.project_slug.clone();
        let md_path = module_file_for(vault.vault_dir(), &slug, MemoryModule::Constraints);
        let original_md = fs::read_to_string(&md_path).unwrap();
        let original_mtime = fs::metadata(&md_path).unwrap().modified().unwrap();
        assert!(original_md.contains("Initial Rule"));

        // PROOF of ZERO write lock on unchanged read/sync:
        // Hold exclusive OS flock on vault.lock while calling sync & search!
        {
            let _held_lock = FlockGuard::try_lock_exclusive(vault.lock_path()).unwrap();
            let sync_noop = vault
                .sync_from_markdown_if_changed(&env.primary_repo, None)
                .unwrap();
            assert!(!sync_noop.synced);
            assert_eq!(sync_noop.changed_files, 0);

            // `track_hits` defaults to false; `track_read` updates ONLY SQLite, NEVER Markdown!
            let read_res = vault
                .search(&SearchRequest {
                    project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                    id: Some(saved.id.clone()),
                    track_read: Some(true),
                    ..SearchRequest::default()
                })
                .unwrap();
            assert_eq!(read_res.items.len(), 1);
            assert_eq!(read_res.items[0].hit_count, 1);
            assert!(read_res.items[0].last_recalled_at.is_some());

            // Verify Markdown file was NOT rewritten by track_read.
            assert_eq!(fs::read_to_string(&md_path).unwrap(), original_md);
            assert_eq!(
                fs::metadata(&md_path).unwrap().modified().unwrap(),
                original_mtime
            );
        }

        // Now manually edit the Markdown file (append a brand-new manual entry without ID).
        let manual_append = format!(
            "{original_md}\n## Manual Added Pitfall\n\nAdded directly in Markdown editor.\n"
        );
        fs::write(&md_path, manual_append).unwrap();

        let sync_res = vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .unwrap();
        assert!(sync_res.synced);
        assert_eq!(sync_res.changed_files, 1);
        assert_eq!(sync_res.upserted, 1);

        // Search finds the manually added entry AND preserves hit_count=1 on the first entry!
        let all = vault
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(all.items.len(), 2);
        let first_after = all.items.iter().find(|r| r.id == saved.id).unwrap();
        assert_eq!(first_after.hit_count, 1);
        let manual_item = all
            .items
            .iter()
            .find(|r| r.title == "Manual Added Pitfall")
            .unwrap();
        assert!(manual_item.id.starts_with("mem_"));

        // Verify Markdown now has the deterministic `<!-- mem:... -->` persisted back.
        let rewritten_md = fs::read_to_string(&md_path).unwrap();
        assert!(rewritten_md.contains(&manual_item.id));
    }

    #[test]
    fn hybrid_search_overview_vector_stats_micro_index_and_consolidate_work_end_to_end() {
        let env = TestEnv::new("e2e");
        let embed = MockEmbedProvider::new("mock-embed-v1", 64);
        let vault = MemoryVault::open(&env.vault_dir, embed).unwrap();

        let mut r1 = base_save(
            &env.primary_repo,
            "SQLite WAL 持久化连接",
            "使用持久连接和 prepare_cached 避免高频开关库，参考 src/schema.rs 与 [[向量索引架构]]。",
        );
        r1.tags = vec!["pinned".to_owned()];
        let s1 = vault.save(&r1).unwrap().item.unwrap();

        let mut r2 = base_save(
            &env.primary_repo,
            "向量索引架构",
            "内存常驻预归一化 f32 连续缓冲区支持 SIMD 点积检索。",
        );
        r2.module = Some(MemoryModule::Architecture);
        r2.kind = Some("decision".to_owned());
        let _s2 = vault.save(&r2).unwrap().item.unwrap();

        // Hybrid CJK + semantic search.
        let search_res = vault
            .search_detailed(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                query: Some("预归一化 向量检索".to_owned()),
                check_code_anchors: Some(true),
                ..SearchRequest::default()
            })
            .unwrap();
        assert!(search_res.response.ok);
        assert!(!search_res.response.items.is_empty());
        assert_eq!(search_res.response.items[0].title, "向量索引架构");
        // Default track_hits is false -> hit_count stays 0.
        assert_eq!(search_res.response.items[0].hit_count, 0);

        // Code anchor drift detected for missing `src/schema.rs` in temp repo.
        let search_s1 = vault
            .search_detailed(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                id: Some(s1.id.clone()),
                check_code_anchors: Some(true),
                ..SearchRequest::default()
            })
            .unwrap();
        assert!(search_s1.drift_warnings.contains_key(&s1.id));

        // Overview + VectorStats + MicroIndex.
        let ov = vault.overview(&env.primary_repo, None).unwrap();
        assert!(ov.ok);
        assert_eq!(ov.total_memories, 2);
        assert_eq!(ov.vector_count, 2);

        let vs = vault.vector_stats(&env.primary_repo, None).unwrap();
        let stats = vs.vector_stats.unwrap();
        assert_eq!(stats.total_memories, 2);
        assert_eq!(stats.synced_vectors, 2);
        assert_eq!(stats.active_model_id, "mock-embed-v1");

        let micro = vault
            .build_micro_index(&MicroIndexRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                ..MicroIndexRequest::default()
            })
            .unwrap();
        assert!(micro.ok && !micro.empty);
        assert!(micro.text.chars().count() <= 450);
        assert_eq!(micro.counts.total, 2);

        // Reindex after deleting vectors from DB restores full coverage.
        let reindex = vault
            .reindex_vectors(&ReindexRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                target_model_id: Some("mock-embed-v2".to_owned()),
                ..ReindexRequest::default()
            })
            .unwrap();
        assert!(reindex.ok);
        assert_eq!(reindex.queued, 2);
        assert_eq!(reindex.indexed, 2);

        // Save two unprotected duplicates with auto_evolve disabled, then consolidate them.
        let mut d1 = base_save(
            &env.primary_repo,
            "缓存排查记录",
            "检查本地缓存键是否包含模型维度与工作树 ID",
        );
        d1.module = Some(MemoryModule::Pitfalls);
        let mut d2 = base_save(
            &env.primary_repo,
            "缓存排查记录",
            "检查本地缓存键是否包含模型维度与工作树 ID 以及项目前缀说明",
        );
        d2.module = Some(MemoryModule::Pitfalls);
        vault
            .save_with_options(&d1, SaveOptions { auto_evolve: false })
            .unwrap();
        vault
            .save_with_options(&d2, SaveOptions { auto_evolve: false })
            .unwrap();

        let cons = vault
            .consolidate(&ConsolidateRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                dry_run: Some(false),
                exact_only: Some(false),
                ..ConsolidateRequest::default()
            })
            .unwrap();
        assert!(cons.ok);
        assert_eq!(cons.merged_count, 1);

        // Delete works cleanly.
        let del = vault
            .delete(&DeleteRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                project_slug: None,
                id: s1.id,
            })
            .unwrap();
        assert_eq!(del.deleted, Some(true));
    }

    #[test]
    fn loads_preexisting_js_vectors_and_preserves_worktree_scope_on_inplace_edit() {
        let env = TestEnv::new("js-compat");
        let embed: Arc<dyn EmbedProvider> = MockEmbedProvider::new("mock-embed-v1", 4);

        // First open to create vault, then write a worktree record and verify in-place edit preserves scope.
        {
            let vault = MemoryVault::open(&env.vault_dir, Arc::clone(&embed)).unwrap();
            let mut wt_req = base_save(&env.worktree_a, "WT Note", "Initial private note");
            wt_req.scope = Some(MemoryScope::Worktree);
            let saved = vault.save(&wt_req).unwrap().item.unwrap();
            assert_eq!(saved.scope, MemoryScope::Worktree);

            let mut edit_req = base_save(&env.worktree_a, "WT Note", "Edited private note");
            edit_req.id = Some(saved.id.clone());
            edit_req.scope = None; // Omitted scope must preserve Worktree!
            let edited = vault.save(&edit_req).unwrap().item.unwrap();
            assert_eq!(edited.scope, MemoryScope::Worktree);
            assert_eq!(edited.worktree_id, saved.worktree_id);
        }

        // Reopen vault from disk: VectorIndex must bulk-load persisted little-endian f32 BLOBs.
        let reopened = MemoryVault::open(&env.vault_dir, embed).unwrap();
        assert_eq!(reopened.indexed_vector_count(), 1);

        // Manually delete the entry from worktree Markdown and verify sync removes it from SQLite & VectorIndex.
        let listed = reopened
            .search(&SearchRequest {
                project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(listed.items.len(), 1);
        let item = &listed.items[0];
        let wt_md = crate::markdown::worktree_module_file_for(
            reopened.vault_dir(),
            &item.project_slug,
            &item.worktree_id,
            item.module,
        );
        fs::write(&wt_md, "# 📌 项目铁律与约束\n\n").unwrap();

        let sync = reopened
            .sync_from_markdown_if_changed(&env.worktree_a, None)
            .unwrap();
        assert!(sync.synced);
        assert_eq!(sync.deleted, 1);
        assert_eq!(reopened.indexed_vector_count(), 0);
    }

    #[test]
    fn p1_3_verified_identity_entries_work_and_detect_directory_swap_drift() {
        let env = TestEnv::new("p1-3-id");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        let identity = vault.bind_identity(&env.primary_repo).unwrap();
        let saved = vault
            .save_with_identity(
                &identity,
                &base_save(
                    &env.primary_repo,
                    "Bound Rule",
                    "Saved via VerifiedProjectIdentity",
                ),
            )
            .unwrap();
        assert!(saved.ok);
        let id = saved.item.unwrap().id;

        let found = vault
            .search_with_identity(
                &identity,
                &SearchRequest {
                    id: Some(id),
                    ..SearchRequest::default()
                },
            )
            .unwrap();
        assert_eq!(found.items.len(), 1);
        assert_eq!(found.items[0].title, "Bound Rule");

        // Swap primary_repo directory to a brand-new inode -> verify_unchanged MUST fail!
        let backup = env.root.join("my-app-moved");
        fs::rename(&env.primary_repo, &backup).unwrap();
        fs::create_dir_all(&env.primary_repo).unwrap();

        let drifted = vault.search_with_identity(&identity, &SearchRequest::default());
        assert!(
            matches!(drifted, Err(T3Error::InvalidProjectScope(_))),
            "expected inode drift rejection, got {drifted:?}"
        );
    }

    #[test]
    fn p1_5_id_mutations_reject_global_rows_in_sql_and_logic() {
        let env = TestEnv::new("p1-5-global");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        // Seed one valid project record first so project exists.
        let valid = vault
            .save(&base_save(&env.primary_repo, "Valid", "Valid content"))
            .unwrap()
            .item
            .unwrap();

        // Manually inject a forbidden global row into SQLite.
        {
            let db = vault.lock_db().unwrap();
            db.conn()
                .execute(
                    "INSERT INTO memories(id, project_slug, project_root, module, kind, title, content, agent, tags_json, content_hash, created_at, updated_at, memory_scope, worktree_id)
                     VALUES ('mem_global_forbidden', ?1, ?2, 'constraints', 'constraint', 'G', 'Secret global', 'user', '[]', 'hg', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', 'global', '')",
                    params![valid.project_slug, valid.project_root],
                )
                .unwrap();
        }

        // save by id targeting global row MUST fail.
        let mut edit_global = base_save(&env.primary_repo, "Hijack", "Hijack global");
        edit_global.id = Some("mem_global_forbidden".to_owned());
        assert!(matches!(
            vault.save(&edit_global),
            Err(T3Error::InvalidProjectScope(_))
        ));

        // delete targeting global row MUST fail and leave row untouched.
        assert!(matches!(
            vault.delete(&DeleteRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                project_slug: None,
                id: "mem_global_forbidden".to_owned(),
            }),
            Err(T3Error::InvalidProjectScope(_))
        ));

        // rollback targeting global row MUST fail.
        assert!(matches!(
            vault.rollback(&RollbackRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                project_slug: None,
                id: "mem_global_forbidden".to_owned(),
                revision_id: None,
                target_version: None,
                reject_protected_rollback: None,
            }),
            Err(T3Error::InvalidProjectScope(_))
        ));
    }

    #[test]
    fn p1_6_pin_shield_blocks_id_edit_and_conflict_guard_and_auto_evolve_work() {
        let env = TestEnv::new("p1-6-shield");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        let mut pinned_req = base_save(
            &env.primary_repo,
            "Never Drop WAL",
            "Always keep SQLite WAL mode enabled in production.",
        );
        pinned_req.tags = vec!["core".to_owned()];
        let pinned = vault.save(&pinned_req).unwrap().item.unwrap();

        // 1. Pin Shield MUST block agent `req.id` in-place edit when reject_protected_supersedes == Some(true).
        let mut agent_id_edit = base_save(
            &env.primary_repo,
            "Disable WAL",
            "Turn off WAL mode everywhere.",
        );
        agent_id_edit.id = Some(pinned.id);
        agent_id_edit.reject_protected_supersedes = Some(true);
        let rejected = vault.save(&agent_id_edit).unwrap();
        assert!(!rejected.ok);
        assert_eq!(
            rejected.error.as_deref(),
            Some("protected memory requires a human edit")
        );

        // Human edit (reject_protected_supersedes: None) still succeeds.
        agent_id_edit.reject_protected_supersedes = None;
        let human_edit = vault.save(&agent_id_edit).unwrap();
        assert!(human_edit.ok);

        // 2. conflict_guard == Some(true) blocks automatic merge/evolution and returns structured conflict info.
        let mut base = base_save(
            &env.primary_repo,
            "SQLite 连接池规范",
            "允许在多线程后台任务中复用持久 SQLite 连接池执行读写查询",
        );
        base.tags = Vec::new();
        let created = vault.save(&base).unwrap().item.unwrap();

        let mut conflicting = base_save(
            &env.primary_repo,
            "SQLite 连接池规范",
            "禁止在多线程后台任务中复用持久 SQLite 连接池执行读写查询",
        );
        conflicting.conflict_guard = Some(true);
        let detailed = vault
            .save_detailed(&conflicting, SaveOptions::default())
            .unwrap();
        assert!(!detailed.response.ok);
        assert!(detailed.conflict);
        assert!(!detailed.saved);
        assert_eq!(detailed.existing_id.as_deref(), Some(created.id.as_str()));
        assert_eq!(
            detailed.conflict_reason.as_deref(),
            Some("polarity-flip-conflict")
        );
        assert!(!detailed.candidates.is_empty());

        // 3. req.auto_evolve == Some(false) disables auto-evolution even through default `vault.save()`.
        let mut no_evolve = base_save(
            &env.primary_repo,
            "SQLite 连接池规范",
            "允许在多线程后台任务中复用持久 SQLite 连接池执行读写查询并开启缓存",
        );
        no_evolve.auto_evolve = Some(false);
        let separate = vault.save(&no_evolve).unwrap();
        assert!(separate.ok);
        assert_eq!(separate.action.as_deref(), Some("created"));
        assert_ne!(separate.item.unwrap().id, created.id);
    }

    #[test]
    fn p1_7_consolidate_dry_run_is_pure_readonly_respects_scope_filter_and_retains_referenced() {
        let env = TestEnv::new("p1-7-cons");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        // Create two identical Shared records, plus a third record referencing one via [[id]].
        let mut s1 = base_save(
            &env.worktree_a,
            "Exact Dup Shared",
            "Identical body text for exact consolidation.",
        );
        s1.auto_evolve = Some(false);
        let r1 = vault.save(&s1).unwrap().item.unwrap();

        // Bypass exact content_hash dedup by inserting a second exact duplicate row directly in SQLite.
        let r2_id = "mem_exact_dup_shared_0002";
        {
            let db = vault.lock_db().unwrap();
            let mut r2 = r1;
            r2.id = r2_id.to_owned();
            upsert_record(db.conn(), &r2).unwrap();
        }

        // Create two overlapping Worktree-private records in worktree_a.
        let mut w1 = base_save(
            &env.worktree_a,
            "Worktree Private Cache",
            "Worktree private cache note for feat-a branch.",
        );
        w1.scope = Some(MemoryScope::Worktree);
        w1.auto_evolve = Some(false);
        vault.save(&w1).unwrap();

        let mut w2 = base_save(
            &env.worktree_a,
            "Worktree Private Cache",
            "Worktree private cache note for feat-a branch extended explanation.",
        );
        w2.scope = Some(MemoryScope::Worktree);
        w2.auto_evolve = Some(false);
        vault.save(&w2).unwrap();

        // 1. dry_run == Some(true) MUST succeed with ZERO write locks even while holding BOTH locks!
        {
            let _vlock = FlockGuard::try_lock_exclusive(vault.lock_path()).unwrap();
            let _dlock =
                FlockGuard::try_lock_exclusive(env.vault_dir.join("_state/dream-tx.lock")).unwrap();
            let dry = vault
                .consolidate(&ConsolidateRequest {
                    project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                    scope_filter: Some(ScopeFilter::Shared),
                    dry_run: Some(true),
                    exact_only: Some(true),
                    ..ConsolidateRequest::default()
                })
                .unwrap();
            assert!(dry.ok);
            assert!(dry.dry_run);
            assert_eq!(dry.merged_count, 0);
            assert_eq!(dry.pairs.len(), 1);
        }

        // 2. Add a record referencing `r2_id` via `[[...]]`: exact_only MUST retain the pair!
        let mut ref_rec = base_save(
            &env.worktree_a,
            "Referencing Note",
            &format!("Depends on [[{r2_id}]] for auditability."),
        );
        ref_rec.auto_evolve = Some(false);
        vault.save(&ref_rec).unwrap();

        let retained = vault
            .consolidate(&ConsolidateRequest {
                project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                scope_filter: Some(ScopeFilter::Shared),
                dry_run: Some(false),
                exact_only: Some(true),
                ..ConsolidateRequest::default()
            })
            .unwrap();
        assert!(retained.ok);
        assert_eq!(retained.merged_count, 0);
        assert_eq!(retained.retained_referenced_duplicates, 1);

        // 3. Consolidating with ScopeFilter::Shared MUST NOT touch Worktree duplicates!
        let wt_before = vault
            .search(&SearchRequest {
                project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                scope_filter: Some(ScopeFilter::Worktree),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(wt_before.items.len(), 2);

        let shared_only = vault
            .consolidate(&ConsolidateRequest {
                project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                scope_filter: Some(ScopeFilter::Shared),
                dry_run: Some(false),
                exact_only: Some(false),
                ..ConsolidateRequest::default()
            })
            .unwrap();
        assert!(shared_only.ok);

        let wt_after = vault
            .search(&SearchRequest {
                project_root: Some(env.worktree_a.to_string_lossy().into_owned()),
                scope_filter: Some(ScopeFilter::Worktree),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(
            wt_after.items.len(),
            2,
            "ScopeFilter::Shared consolidation must never merge Worktree records"
        );
    }

    #[test]
    fn p1_9_legacy_dream_journal_and_active_node_lock_block_writes() {
        let env = TestEnv::new("p1-9-locks");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        // 1. Planting `_state/dream-tx.json` blocks writes with clear error.
        let journal = env.vault_dir.join("_state/dream-tx.json");
        fs::write(&journal, r#"{"version":2,"kind":"dream"}"#).unwrap();

        let err = vault
            .save(&base_save(&env.primary_repo, "Blocked", "Should fail"))
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("pending legacy memory transaction requires review"),
            "unexpected error: {err}"
        );
        fs::remove_file(&journal).unwrap();

        // 2. Planting `_state/dream-tx-journal.json` also blocks writes.
        let legacy_journal = env.vault_dir.join("_state/dream-tx-journal.json");
        fs::write(&legacy_journal, r#"{"version":2}"#).unwrap();
        assert!(
            vault
                .save(&base_save(&env.primary_repo, "Blocked 2", "Should fail"))
                .is_err()
        );
        fs::remove_file(&legacy_journal).unwrap();

        // 3. Planting Node-style live PID JSON in `_state/dream-tx.lock` (using parent PID) blocks writes with LockBusy!
        let dream_lock = env.vault_dir.join("_state/dream-tx.lock");
        let other_live_pid = 1_u32; // PID 1 is always alive on Unix (launchd / init)
        assert_ne!(other_live_pid, std::process::id());
        fs::write(
            &dream_lock,
            format!(
                r#"{{"pid":{other_live_pid},"token":"node-tok-1","createdAt":"2026-12-09T00:00:00.000Z"}}"#
            ),
        )
        .unwrap();
        let busy = vault
            .save(&base_save(&env.primary_repo, "Busy", "Node holds lock"))
            .unwrap_err();
        assert!(
            matches!(busy, T3Error::LockBusy { .. }),
            "expected LockBusy, got {busy:?}"
        );

        // Clearing lock restores normal writes.
        fs::write(&dream_lock, b"").unwrap();
        assert!(
            vault
                .save(&base_save(&env.primary_repo, "Now OK", "Write succeeds"))
                .unwrap()
                .ok
        );
    }

    #[test]
    fn p1_10_outbox_recovers_unpublished_delete_without_resurrection_and_writes_index_md() {
        let env = TestEnv::new("p1-10-outbox");
        let slug: String;
        let deleted_id: String;

        {
            let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();
            let s1 = vault
                .save(&base_save(
                    &env.primary_repo,
                    "Survivor Rule",
                    "Keep this rule in INDEX.md",
                ))
                .unwrap()
                .item
                .unwrap();
            let s2 = vault
                .save(&base_save(
                    &env.primary_repo,
                    "To Delete",
                    "Must never resurrect from stale Markdown",
                ))
                .unwrap()
                .item
                .unwrap();
            slug = s1.project_slug;
            deleted_id = s2.id;

            // Verify INDEX.md was automatically created and contains Survivor Rule.
            let index_path = project_dir_for(vault.vault_dir(), &slug).join("INDEX.md");
            assert!(index_path.is_file());
            let idx_text = fs::read_to_string(&index_path).unwrap();
            assert!(idx_text.contains("Survivor Rule"));

            // Simulate a crash right after SQLite COMMIT of a deletion (before Markdown rewrite):
            // 1. Delete s2 from SQLite + record pending_projection:<slug> in meta.
            // 2. Leave constraints.md STILL containing s2!
            let db = vault.lock_db().unwrap();
            delete_record_by_id(db.conn(), &deleted_id).unwrap();
            let proj = PendingProjection {
                slug: slug.clone(),
                project_root: fs::canonicalize(&env.primary_repo)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                modules: vec![MemoryModule::Constraints],
                worktree_id: String::new(),
                deleted_worktree_hints: Vec::new(),
                updated_at: now_iso(),
            };
            MemoryVault::record_pending_projection_in_tx(db.conn(), &proj).unwrap();
            let md_before = fs::read_to_string(module_file_for(
                vault.vault_dir(),
                &slug,
                MemoryModule::Constraints,
            ))
            .unwrap();
            assert!(md_before.contains(&deleted_id));
        }

        // Reopening vault MUST flush pending_projection FIRST, updating Markdown and NEVER resurrecting s2!
        let recovered = MemoryVault::open_offline(&env.vault_dir).unwrap();
        let after = recovered
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(after.items.len(), 1);
        assert_eq!(after.items[0].title, "Survivor Rule");

        let md_after = fs::read_to_string(module_file_for(
            recovered.vault_dir(),
            &slug,
            MemoryModule::Constraints,
        ))
        .unwrap();
        assert!(!md_after.contains(&deleted_id));
        let db = recovered.lock_db().unwrap();
        assert!(
            get_meta(db.conn(), &format!("{PENDING_PROJECTION_PREFIX}{slug}"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn p1_11_markdown_full_field_secret_blocks_delta_delete_and_same_mtime_sync_works() {
        let env = TestEnv::new("p1-11-md");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        let saved = vault
            .save(&base_save(
                &env.primary_repo,
                "Existing Safe Rule",
                "Safe body content.",
            ))
            .unwrap()
            .item
            .unwrap();
        let md_path = module_file_for(
            vault.vault_dir(),
            &saved.project_slug,
            MemoryModule::Constraints,
        );

        // 1. Secret hidden inside `tags` in Markdown MUST fail sync and MUST NOT delete existing SQLite row!
        let bad_md = format!(
            "# 📌 项目铁律与约束\n\n## Forged Tag Secret\n<!-- mem:{{\"id\":\"{}\",\"kind\":\"constraint\",\"agent\":\"user\",\"tags\":[\"api_key=sk-1234567890abcdef\"],\"scope\":\"shared\"}} -->\nClean body\n",
            saved.id
        );
        fs::write(&md_path, bad_md).unwrap();
        let err = vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .unwrap_err();
        assert!(matches!(err, T3Error::SecretDetected { .. }));

        // Restore valid file and verify original row was NEVER deleted.
        let clean_md = format!(
            "# 📌 项目铁律与约束\n\n## Existing Safe Rule\n<!-- mem:{{\"id\":\"{}\",\"kind\":\"constraint\",\"agent\":\"user\",\"tags\":[],\"scope\":\"shared\"}} -->\nSafe body content.\n",
            saved.id
        );
        fs::write(&md_path, &clean_md).unwrap();
        let _ = vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .unwrap();

        // 2. Touching mtime WITHOUT changing content acquires ZERO write locks and returns synced=false.
        let orig_mtime = fs::metadata(&md_path).unwrap().modified().unwrap();
        let later = orig_mtime + Duration::from_secs(5);
        fs::File::options()
            .write(true)
            .open(&md_path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        {
            let _held = FlockGuard::try_lock_exclusive(vault.lock_path()).unwrap();
            let touched = vault
                .sync_from_markdown_if_changed(&env.primary_repo, None)
                .unwrap();
            assert!(!touched.synced);
        }

        // 3. Same-mtime replacement (overwrite content, restore exact recorded mtime) MUST still sync!
        let synced_mtime = fs::metadata(&md_path).unwrap().modified().unwrap();
        let updated_md = clean_md.replace("Safe body content.", "Updated body text!");
        fs::write(&md_path, updated_md).unwrap();
        fs::File::options()
            .write(true)
            .open(&md_path)
            .unwrap()
            .set_modified(synced_mtime)
            .unwrap();

        let synced = vault
            .sync_from_markdown_if_changed(&env.primary_repo, None)
            .unwrap();
        assert!(synced.synced);
        assert_eq!(synced.upserted, 1);

        let after = vault
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                id: Some(saved.id),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(after.items[0].content, "Updated body text!");
    }

    #[test]
    fn p1_13_14_15_cross_process_data_version_refresh_actual_model_tag_and_reindex_errors() {
        struct DivergentModelEmbed {
            health_model: Mutex<String>,
            actual_model: String,
        }

        impl EmbedProvider for DivergentModelEmbed {
            fn embed(&self, texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
                Ok(EmbedBatch {
                    vectors: texts
                        .iter()
                        .map(|t| {
                            if t.contains("quantum") {
                                vec![1.0, 0.0, 0.0, 0.0]
                            } else {
                                vec![0.0, 1.0, 0.0, 0.0]
                            }
                        })
                        .collect(),
                    model_id: Some(self.actual_model.clone()),
                })
            }

            fn health(&self) -> Option<EmbedHealth> {
                let m = self.health_model.lock().ok()?.clone();
                Some(EmbedHealth {
                    model_id: Some(m),
                    dim: Some(4),
                })
            }
        }

        let env = TestEnv::new("p1-14-dv");
        let embed = Arc::new(DivergentModelEmbed {
            health_model: Mutex::new("health-reported-model".to_owned()),
            actual_model: "actual-response-model".to_owned(),
        });

        let vault_a = MemoryVault::open(&env.vault_dir, embed.clone()).unwrap();
        let vault_b = MemoryVault::open(&env.vault_dir, embed).unwrap();

        // Save via vault_b (simulating another process writing to index.sqlite).
        let saved = vault_b
            .save(&base_save(
                &env.primary_repo,
                "Quantum Cache",
                "Special quantum semantic entry",
            ))
            .unwrap()
            .item
            .unwrap();

        // 1. Actual response model_id MUST be persisted in memory_vectors (not health-reported fallback).
        {
            let db = vault_b.lock_db().unwrap();
            let stored_model: String = db
                .conn()
                .query_row(
                    "SELECT model_id FROM memory_vectors WHERE id = ?1",
                    params![saved.id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(stored_model, "actual-response-model");
        }

        // 2. vault_a started with 0 vectors; searching on vault_a detects PRAGMA data_version bump
        //    and reloads VectorIndex automatically so semantic search succeeds!
        assert_eq!(vault_a.indexed_vector_count(), 0);
        let found = vault_a
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                query: Some("quantum".to_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(found.items.len(), 1);
        assert_eq!(found.items[0].id, saved.id);
        assert_eq!(vault_a.indexed_vector_count(), 1);

        // 3. Reindex with offline/failing provider MUST NOT return silent ok: true!
        let offline_vault = MemoryVault::open_offline(&env.vault_dir).unwrap();
        let reindex = offline_vault
            .reindex_vectors(&ReindexRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                target_model_id: Some("offline-target-model".to_owned()),
                ..ReindexRequest::default()
            })
            .unwrap();
        assert!(!reindex.ok);
        assert!(reindex.degraded);
        assert_eq!(reindex.queued, 1);
        assert_eq!(reindex.failed_count, 1);
        assert!(reindex.error.is_some());
    }

    #[test]
    fn p1_20_open_readonly_and_search_readonly_create_zero_files_and_perform_zero_writes() {
        let env = TestEnv::new("p1-20-ro");
        let saved_id: String;
        {
            let rw = MemoryVault::open_offline(&env.vault_dir).unwrap();
            saved_id = rw
                .save(&base_save(
                    &env.primary_repo,
                    "Readonly Target",
                    "Visible in silent hook readonly mode.",
                ))
                .unwrap()
                .item
                .unwrap()
                .id;
        }

        // Remove `_state` directory completely to prove `open_readonly` + `search_readonly`
        // NEVER recreate `_state` or any lock file!
        let state_dir = env.vault_dir.join("_state");
        fs::remove_dir_all(&state_dir).unwrap();
        assert!(!state_dir.exists());

        let ro = MemoryVault::open_readonly_offline(&env.vault_dir).unwrap();
        assert!(ro.is_read_only());
        assert!(!state_dir.exists());

        // Even with track_hits=true and track_read=true, search_readonly executes ZERO SQLite writes!
        let res = ro
            .search_readonly(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                id: Some(saved_id),
                track_hits: Some(true),
                track_read: Some(true),
                ..SearchRequest::default()
            })
            .unwrap();
        assert!(res.ok);
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].hit_count, 0);
        assert!(!state_dir.exists());

        // Micro-index and consolidate(dry_run=true) also work 100% read-only.
        let micro = ro
            .build_micro_index(&MicroIndexRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                ..MicroIndexRequest::default()
            })
            .unwrap();
        assert!(micro.ok && !micro.empty);
        assert!(!state_dir.exists());

        let dry = ro
            .consolidate(&ConsolidateRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                dry_run: Some(true),
                ..ConsolidateRequest::default()
            })
            .unwrap();
        assert!(dry.ok && dry.dry_run);
        assert!(!state_dir.exists());

        // Any write call on a read-only vault MUST fail without creating `_state`.
        assert!(
            ro.save(&base_save(&env.primary_repo, "Nope", "Readonly"))
                .is_err()
        );
        assert!(!state_dir.exists());
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn required_item(item: Option<MemoryRecord>) -> std::io::Result<MemoryRecord> {
        item.ok_or_else(|| std::io::Error::other("expected committed memory record"))
    }

    struct ObservedEmbed<F> {
        vault_dir: PathBuf,
        vault: Arc<Mutex<std::sync::Weak<MemoryVault>>>,
        inner: Arc<MockEmbedProvider>,
        after_compute: F,
    }

    impl<F> EmbedProvider for ObservedEmbed<F>
    where
        F: Fn(&str) -> T3Result<()> + Send + Sync,
    {
        fn embed(&self, texts: &[String], input_type: Option<&str>) -> T3Result<EmbedBatch> {
            {
                let _vault_lock =
                    FlockGuard::try_lock_exclusive(self.vault_dir.join("_state/vault.lock"))?;
                let _dream_lock =
                    FlockGuard::try_lock_exclusive(self.vault_dir.join("_state/dream-tx.lock"))?;
                let bound_vault = self
                    .vault
                    .lock()
                    .map_err(|_| T3Error::Other("test vault reference poisoned".to_owned()))?;
                if let Some(vault) = bound_vault.upgrade() {
                    let _db = vault.db.try_lock().map_err(|_| {
                        T3Error::Other("database mutex held during embedding".to_owned())
                    })?;
                }
            }
            let batch = self.inner.embed(texts, input_type)?;
            for text in texts {
                (self.after_compute)(text)?;
            }
            Ok(batch)
        }

        fn health(&self) -> Option<EmbedHealth> {
            self.inner.health()
        }
    }

    fn merge_requests(env: &TestEnv) -> (SaveRequest, SaveRequest) {
        (
            base_save(
                &env.primary_repo,
                "SQLite WAL Lock Discipline",
                "Keep SQLite WAL mode enabled and avoid holding file locks over HTTP calls.",
            ),
            base_save(
                &env.primary_repo,
                "SQLite WAL Lock Discipline Note",
                "Keep SQLite WAL mode enabled and avoid holding file locks over HTTP calls in production workers.",
            ),
        )
    }

    #[test]
    fn nit_2_precompute_embed_runs_before_write_locks_and_merged_reembed_runs_after_unlock()
    -> TestResult {
        let env = TestEnv::new("nit-2-preembed");
        let (seed, incoming) = merge_requests(&env);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&calls);
        let embed = Arc::new(ObservedEmbed {
            vault_dir: env.vault_dir.clone(),
            vault: Arc::default(),
            inner: MockEmbedProvider::new("mock-lock-check", 8),
            after_compute: move |text: &str| {
                observed
                    .lock()
                    .map_err(|_| T3Error::Other("test calls poisoned".to_owned()))?
                    .push(text.to_owned());
                Ok(())
            },
        });
        let vault = MemoryVault::open(&env.vault_dir, embed)?;
        let identity = vault.bind_identity(&env.primary_repo)?;
        let r1 = vault.save_detailed_with_identity(&identity, &seed, SaveOptions::default())?;
        assert!(r1.response.ok && r1.saved && !r1.markdown_pending);
        assert_eq!(vault.indexed_vector_count(), 1);

        let r2 = vault.save_detailed_with_identity(&identity, &incoming, SaveOptions::default())?;
        assert!(r2.response.ok && r2.saved);
        assert_eq!(r2.response.action.as_deref(), Some("merged"));
        let item = required_item(r2.response.item)?;
        assert_eq!(item.title, seed.title);
        assert_eq!(item.content, incoming.content);
        assert_eq!(
            *calls
                .lock()
                .map_err(|_| std::io::Error::other("test calls poisoned"))?,
            [
                embedding_text(&seed.title, &seed.content),
                embedding_text(&incoming.title, &incoming.content),
                embedding_text(&seed.title, &incoming.content),
            ]
        );
        assert_eq!(vault.indexed_vector_count(), 1);
        Ok(())
    }

    #[test]
    fn merged_embedding_cas_skips_a_concurrent_version_change_or_delete() -> TestResult {
        for deleted in [false, true] {
            let env = TestEnv::new("merged-embed-cas");
            let (seed, incoming) = merge_requests(&env);
            let final_text = embedding_text(&seed.title, &incoming.content);
            let db_path = env.vault_dir.join("index.sqlite");
            let other_path = db_path.clone();
            let title = seed.title.clone();
            let ran = Arc::new(AtomicBool::new(false));
            let mutation_ran = Arc::clone(&ran);
            let embed = Arc::new(ObservedEmbed {
                vault_dir: env.vault_dir.clone(),
                vault: Arc::default(),
                inner: MockEmbedProvider::new("merge-model", 8),
                after_compute: move |text: &str| {
                    if text != final_text {
                        return Ok(());
                    }
                    let mut conn = Connection::open(&other_path).map_err(sqlite_err)?;
                    let tx = conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)
                        .map_err(sqlite_err)?;
                    let id: String = tx
                        .query_row(
                            "SELECT id FROM memories WHERE title = ?1",
                            [&title],
                            |row| row.get(0),
                        )
                        .map_err(sqlite_err)?;
                    if deleted {
                        delete_record_by_id(&tx, &id)?;
                    } else {
                        // Keep identical text and hash to catch a comparison missing version.
                        tx.execute(
                            "UPDATE memories SET version = version + 1 WHERE id = ?1",
                            [&id],
                        )
                        .map_err(sqlite_err)?;
                        put_vector(&tx, &id, "concurrent-model", &[1.0, 0.0], &now_iso())?;
                    }
                    tx.commit().map_err(sqlite_err)?;
                    mutation_ran.store(true, Ordering::SeqCst);
                    Ok(())
                },
            });
            let vault = MemoryVault::open(&env.vault_dir, embed)?;
            assert!(vault.save(&seed)?.ok);
            let merged = vault.save(&incoming)?;
            assert_eq!(merged.action.as_deref(), Some("merged"));
            let item = required_item(merged.item)?;
            assert!(ran.load(Ordering::SeqCst));
            assert_eq!(vault.indexed_vector_count(), 0);
            let other = Connection::open(&db_path)?;
            let version: Option<u32> = other
                .query_row(
                    "SELECT version FROM memories WHERE id = ?1",
                    [&item.id],
                    |row| row.get(0),
                )
                .optional()?;
            let model: Option<String> = other
                .query_row(
                    "SELECT model_id FROM memory_vectors WHERE id = ?1",
                    [&item.id],
                    |row| row.get(0),
                )
                .optional()?;
            assert_eq!(version, (!deleted).then_some(item.version + 1));
            assert_eq!(model.as_deref(), (!deleted).then_some("concurrent-model"));
        }
        Ok(())
    }

    #[test]
    fn precomputed_vector_failure_rolls_back_the_record_update() -> TestResult {
        let env = TestEnv::new("save-atomic-vector");
        let vault = MemoryVault::open(&env.vault_dir, MockEmbedProvider::new("save-model", 8))?;
        let original = required_item(
            vault
                .save(&base_save(&env.primary_repo, "Seed", "First body"))?
                .item,
        )?;
        let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
        conn.execute_batch(
            "CREATE TRIGGER reject_vector BEFORE INSERT ON memory_vectors
             BEGIN SELECT RAISE(ABORT, 'test vector write failure'); END;",
        )?;
        let mut update = base_save(&env.primary_repo, "Seed", "Different body");
        update.id = Some(original.id.clone());
        assert!(vault.save(&update).is_err());

        let (version, content): (u32, String) = conn.query_row(
            "SELECT version, content FROM memories WHERE id = ?1",
            [&original.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((version, content), (original.version, original.content));
        assert!(
            get_meta(
                &conn,
                &format!("{PENDING_PROJECTION_PREFIX}{}", original.project_slug)
            )?
            .is_none()
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
                [&original.id],
                |row| row.get::<_, u32>(0),
            )?,
            1
        );
        assert_eq!(vault.indexed_vector_count(), 1);
        Ok(())
    }

    fn rollback_to_first(env: &TestEnv, id: &str) -> RollbackRequest {
        RollbackRequest {
            project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
            project_slug: None,
            id: id.to_owned(),
            revision_id: None,
            target_version: Some(1),
            reject_protected_rollback: None,
        }
    }

    #[test]
    fn rollback_reports_pending_markdown_and_reembeds_after_releasing_all_locks() -> TestResult {
        let env = TestEnv::new("rollback-pending");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&calls);
        let weak_vault = Arc::new(Mutex::new(std::sync::Weak::new()));
        let embed = Arc::new(ObservedEmbed {
            vault_dir: env.vault_dir.clone(),
            vault: Arc::clone(&weak_vault),
            inner: MockEmbedProvider::new("rollback-model", 8),
            after_compute: move |text: &str| {
                observed
                    .lock()
                    .map_err(|_| T3Error::Other("test calls poisoned".to_owned()))?
                    .push(text.to_owned());
                Ok(())
            },
        });
        let vault = Arc::new(MemoryVault::open(&env.vault_dir, embed)?);
        *weak_vault
            .lock()
            .map_err(|_| std::io::Error::other("test vault reference poisoned"))? =
            Arc::downgrade(&vault);
        let original = required_item(
            vault
                .save(&base_save(&env.primary_repo, "Seed", "Original body"))?
                .item,
        )?;
        let mut edit = base_save(&env.primary_repo, "Seed", "New body");
        edit.id = Some(original.id.clone());
        assert_eq!(required_item(vault.save(&edit)?.item)?.version, 2);
        calls
            .lock()
            .map_err(|_| std::io::Error::other("test calls poisoned"))?
            .clear();

        let md_path = module_file_for(
            &env.vault_dir,
            &original.project_slug,
            MemoryModule::Constraints,
        );
        fs::remove_file(&md_path)?;
        fs::create_dir(&md_path)?;
        fs::write(md_path.join("blocker"), b"block atomic rename")?;
        let rollback = vault.rollback(&rollback_to_first(&env, &original.id))?;
        assert!(rollback.ok);
        assert!(rollback.markdown_pending);
        assert!(
            rollback
                .error
                .as_deref()
                .is_some_and(|err| err.contains("sqlite committed, markdown pending publication"))
        );
        let wire = serde_json::to_value(&rollback)?;
        assert_eq!(wire["markdownPending"], true);
        assert!(
            !serde_json::from_value::<RollbackResponse>(serde_json::json!({"ok": true}))?
                .markdown_pending
        );
        let restored = required_item(rollback.item)?;
        assert_eq!(restored.version, 3);
        assert_eq!(restored.content, original.content);
        assert_eq!(
            *calls
                .lock()
                .map_err(|_| std::io::Error::other("test calls poisoned"))?,
            [embedding_text(&original.title, &original.content)]
        );
        assert_eq!(vault.indexed_vector_count(), 1);

        let outbox_key = format!("{PENDING_PROJECTION_PREFIX}{}", original.project_slug);
        assert!(get_meta(vault.lock_db()?.conn(), &outbox_key)?.is_some());
        drop(vault);
        fs::remove_dir_all(&md_path)?;
        let reopened = MemoryVault::open_offline(&env.vault_dir)?;
        let markdown = fs::read_to_string(&md_path)?;
        assert!(markdown.contains("Original body"));
        let db = reopened.lock_db()?;
        assert!(get_meta(db.conn(), &outbox_key)?.is_none());
        assert_eq!(
            db.conn().query_row(
                "SELECT version FROM memories WHERE id = ?1",
                [&original.id],
                |row| row.get::<_, u32>(0),
            )?,
            3
        );
        Ok(())
    }

    #[test]
    fn save_rejects_secret_branch_names_from_the_request_git_and_existing_record() -> TestResult {
        let env = TestEnv::new("save-secret-branch");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let mut request = base_save(&env.primary_repo, "Seed", "Safe body");
        let github = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
        let openai = "sk-1234567890abcdef";
        for secret in [github, openai] {
            request.branch_name = Some(format!("feature/{secret}"));
            assert!(matches!(
                vault.save(&request),
                Err(T3Error::SecretDetected { .. })
            ));
        }
        request.branch_name = None;
        let head_path = env.primary_repo.join(".git/HEAD");
        fs::write(&head_path, format!("ref: refs/heads/feature/{github}\n"))?;
        assert!(matches!(
            vault.save(&request),
            Err(T3Error::SecretDetected { .. })
        ));
        let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row
                .get::<_, u32>(0))?,
            0
        );

        fs::write(&head_path, "ref: refs/heads/main\n")?;
        let saved = required_item(vault.save(&request)?.item)?;
        conn.execute(
            "UPDATE memories SET branch_name = ?1 WHERE id = ?2",
            params![openai, saved.id],
        )?;
        fs::write(head_path, "ref: refs/tags/fixture\n")?;
        assert!(
            vault
                .bind_identity(&env.primary_repo)?
                .worktree()
                .branch_name
                .is_empty()
        );
        request.id = Some(saved.id.clone());
        request.content = "Updated body".to_owned();
        assert!(matches!(
            vault.save(&request),
            Err(T3Error::SecretDetected { .. })
        ));
        assert_eq!(
            conn.query_row(
                "SELECT content FROM memories WHERE id = ?1",
                [&saved.id],
                |row| row.get::<_, String>(0),
            )?,
            saved.content
        );
        Ok(())
    }

    #[test]
    fn rollback_rejects_legacy_secret_branches_on_the_record_and_its_history() -> TestResult {
        let env = TestEnv::new("rollback-secret-branch");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let original = required_item(
            vault
                .save(&base_save(&env.primary_repo, "Seed", "First body"))?
                .item,
        )?;
        let mut edit = base_save(&env.primary_repo, "Seed", "Second body");
        edit.id = Some(original.id.clone());
        assert_eq!(required_item(vault.save(&edit)?.item)?.version, 2);
        let rollback = rollback_to_first(&env, &original.id);
        let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
        let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
        conn.execute(
            "UPDATE memories SET branch_name = ?1 WHERE id = ?2",
            params![secret, original.id],
        )?;
        assert!(matches!(
            vault.rollback(&rollback),
            Err(T3Error::SecretDetected { .. })
        ));
        conn.execute(
            "UPDATE memories SET branch_name = 'main', history_json = json_set(history_json, '$[0].branch_name', ?1)
             WHERE id = ?2",
            params![secret, original.id],
        )?;
        assert!(matches!(
            vault.rollback(&rollback),
            Err(T3Error::SecretDetected { .. })
        ));
        assert_eq!(
            conn.query_row(
                "SELECT version FROM memories WHERE id = ?1",
                [&original.id],
                |row| row.get::<_, u32>(0),
            )?,
            2
        );
        Ok(())
    }

    #[test]
    fn markdown_sync_rejects_secret_branch_metadata_before_writing_any_rows() -> TestResult {
        let env = TestEnv::new("markdown-secret-branch");
        let vault = MemoryVault::open_offline(&env.vault_dir)?;
        let original = required_item(
            vault
                .save(&base_save(&env.primary_repo, "Seed", "First body"))?
                .item,
        )?;
        let md_path = module_file_for(
            &env.vault_dir,
            &original.project_slug,
            MemoryModule::Constraints,
        );
        let conn = Connection::open(env.vault_dir.join("index.sqlite"))?;
        let secret = "sk-1234567890abcdef";
        for history_only in [false, true] {
            let marker = serde_json::json!({
                "branch": if history_only { "main" } else { secret },
                "history": [{ "version": 1, "branchName": if history_only { secret } else { "main" } }]
            });
            fs::write(
                &md_path,
                format!("## Forged Rule\n<!-- mem:{marker} -->\nClean body\n"),
            )?;
            assert!(matches!(
                vault.sync_from_markdown_if_changed(&env.primary_repo, None),
                Err(T3Error::SecretDetected { .. })
            ));
            let rows: Vec<String> = conn
                .prepare("SELECT id FROM memories")?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            assert_eq!(rows, std::slice::from_ref(&original.id));
        }
        Ok(())
    }

    #[test]
    fn nit_3_markdown_publish_failure_returns_markdown_pending_and_self_heals_on_reopen() {
        let env = TestEnv::new("nit-3-md-pending");
        let slug: String;
        let pending_id: String;

        {
            let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();
            let identity = vault.bind_identity(&env.primary_repo).unwrap();

            // Seed initial record so project directory exists.
            let seed = vault
                .save_detailed_with_identity(
                    &identity,
                    &base_save(&env.primary_repo, "Seed Rule", "Initial safe content."),
                    SaveOptions::default(),
                )
                .unwrap();
            assert!(seed.response.ok && seed.saved && !seed.markdown_pending);
            slug = seed.response.item.unwrap().project_slug;

            // Replace `constraints.md` with a non-empty directory so Markdown projection fails
            // deterministically after SQLite COMMIT while read-only sync pre-check skips it.
            let md_path = module_file_for(vault.vault_dir(), &slug, MemoryModule::Constraints);
            fs::remove_file(&md_path).unwrap();
            fs::create_dir_all(&md_path).unwrap();
            fs::write(md_path.join("blocker"), b"block atomic rename").unwrap();

            let mut req2 = base_save(
                &env.primary_repo,
                "Committed Pending Rule",
                "Committed in SQLite while Markdown publication fails.",
            );
            req2.auto_evolve = Some(false);
            let detailed = vault
                .save_detailed_with_identity(&identity, &req2, SaveOptions::default())
                .unwrap();
            assert!(detailed.response.ok);
            assert!(detailed.saved);
            assert!(detailed.markdown_pending);
            assert!(
                detailed
                    .response
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("sqlite committed, markdown pending publication")),
                "unexpected publish warning: {:?}",
                detailed.response.error
            );
            pending_id = detailed.response.item.unwrap().id;

            // Outbox marker MUST remain intact in SQLite `meta`.
            let db = vault.lock_db().unwrap();
            assert!(
                get_meta(db.conn(), &format!("{PENDING_PROJECTION_PREFIX}{slug}"))
                    .unwrap()
                    .is_some()
            );
        }

        // Remove the blocking directory and reopen vault -> startup MUST self-heal outbox!
        let md_path = module_file_for(&env.vault_dir, &slug, MemoryModule::Constraints);
        fs::remove_dir_all(&md_path).unwrap();

        let reopened = MemoryVault::open_offline(&env.vault_dir).unwrap();
        assert!(md_path.is_file());
        let md_text = fs::read_to_string(&md_path).unwrap();
        assert!(md_text.contains(&pending_id));
        assert!(md_text.contains("Committed Pending Rule"));

        let index_text =
            fs::read_to_string(project_dir_for(reopened.vault_dir(), &slug).join("INDEX.md"))
                .unwrap();
        assert!(index_text.contains("Committed Pending Rule"));

        let db = reopened.lock_db().unwrap();
        assert!(
            get_meta(db.conn(), &format!("{PENDING_PROJECTION_PREFIX}{slug}"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn nit_4_embed_failure_on_content_update_deletes_stale_sqlite_vector_for_cross_process_refresh()
    {
        use std::sync::atomic::AtomicBool;

        struct ToggleEmbed {
            fail_embed: AtomicBool,
        }

        impl EmbedProvider for ToggleEmbed {
            fn embed(&self, texts: &[String], _input_type: Option<&str>) -> T3Result<EmbedBatch> {
                if self.fail_embed.load(Ordering::SeqCst) {
                    return Err(T3Error::Other("simulated embed outage".to_owned()));
                }
                Ok(EmbedBatch {
                    vectors: texts
                        .iter()
                        .map(|t| {
                            if t.contains("quantum") {
                                vec![1.0, 0.0, 0.0, 0.0]
                            } else {
                                vec![0.0, 1.0, 0.0, 0.0]
                            }
                        })
                        .collect(),
                    model_id: Some("toggle-model-v1".to_owned()),
                })
            }

            fn health(&self) -> Option<EmbedHealth> {
                Some(EmbedHealth {
                    model_id: Some("toggle-model-v1".to_owned()),
                    dim: Some(4),
                })
            }
        }

        let env = TestEnv::new("nit-4-stale-vec");
        let embed = Arc::new(ToggleEmbed {
            fail_embed: AtomicBool::new(false),
        });
        let vault_a = MemoryVault::open(&env.vault_dir, embed.clone()).unwrap();
        let vault_b = MemoryVault::open(&env.vault_dir, embed.clone()).unwrap();

        // 1. Save record via vault_b while embedding works.
        let saved = vault_b
            .save(&base_save(
                &env.primary_repo,
                "Quantum Cache",
                "Special quantum semantic entry",
            ))
            .unwrap()
            .item
            .unwrap();

        // vault_a caches the old vector via PRAGMA data_version refresh.
        let initial_hits = vault_a
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                query: Some("quantum".to_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(initial_hits.items.len(), 1);
        assert_eq!(vault_a.indexed_vector_count(), 1);

        // 2. Simulate embed outage and update the record's content via vault_b.
        embed.fail_embed.store(true, Ordering::SeqCst);
        let mut update = base_save(
            &env.primary_repo,
            "Ordinary Note",
            "Completely unrelated plain text after update",
        );
        update.id = Some(saved.id.clone());
        let updated = vault_b.save(&update).unwrap();
        assert!(updated.ok);
        assert_eq!(vault_b.indexed_vector_count(), 0);

        // SQLite `memory_vectors` MUST have zero rows for the updated ID!
        {
            let db = vault_b.lock_db().unwrap();
            let vec_count: i64 = db
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM memory_vectors WHERE id = ?1",
                    params![&saved.id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(vec_count, 0);
        }

        // 3. Re-enable embed provider for query encoding on vault_a; PRAGMA data_version refresh
        //    MUST drop the stale vector and NEVER resurrect the old "quantum" hit!
        embed.fail_embed.store(false, Ordering::SeqCst);
        let after_hits = vault_a
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                query: Some("quantum".to_owned()),
                min_cosine: Some(0.5),
                ..SearchRequest::default()
            })
            .unwrap();
        assert_eq!(vault_a.indexed_vector_count(), 0);
        assert!(
            after_hits.items.is_empty(),
            "stale vector must never resurrect across processes: {:?}",
            after_hits.items
        );
    }

    #[test]
    fn nit_5_secret_gate_blocks_secrets_in_kind_and_agent_fields() {
        let env = TestEnv::new("nit-5-secret-fields");
        let vault = MemoryVault::open_offline(&env.vault_dir).unwrap();

        let mut bad_kind = base_save(
            &env.primary_repo,
            "Clean Title",
            "Completely clean body content.",
        );
        bad_kind.kind = Some("api_key=sk-1234567890abcdef".to_owned());
        assert!(matches!(
            vault.save(&bad_kind),
            Err(T3Error::SecretDetected { .. })
        ));

        let mut bad_agent = base_save(
            &env.primary_repo,
            "Clean Title",
            "Completely clean body content.",
        );
        bad_agent.agent = Some("ghp_1234567890abcdefghijklmnopqrstuvwxyz".to_owned());
        assert!(matches!(
            vault.save(&bad_agent),
            Err(T3Error::SecretDetected { .. })
        ));

        let listed = vault
            .search(&SearchRequest {
                project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert!(listed.items.is_empty());
    }
}
