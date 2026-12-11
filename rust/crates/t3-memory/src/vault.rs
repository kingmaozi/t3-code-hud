//! Core [`MemoryVault`] facade unifying SQLite WAL persistence, Markdown
//! reconciliation, in-memory SIMD vector search, anti-pollution guards, and
//! strict project/linked-worktree isolation.

mod binding;
mod consolidate;
mod helpers;
mod mutate;
#[path = "vault_ops.rs"]
mod ops;
mod queries;
mod read;
mod reindex;
mod search;
mod sync;
mod types;
mod write;

#[cfg(test)]
mod tests_core;
#[cfg(test)]
mod tests_hardening;
#[cfg(test)]
mod tests_harness;
#[cfg(test)]
mod tests_runtime;
#[cfg(test)]
mod tests_security;

pub use crate::schema::BackupReceipt;
pub use ops::{
    PinToAgentsMdRequest, PinToAgentsMdResponse, ProjectMemoryDirResponse, PromoteRequest,
    PromoteResponse, WorktreeInfoResponse,
};
pub use t3_protocol::memory::ConsolidateRequest;
pub use types::{
    ConflictCandidate, ConsolidatePair, ConsolidateResponse, HealthRequest, MicroIndexCounts,
    MicroIndexRequest, MicroIndexResponse, ReindexRequest, ReindexResponse, RollbackResponse,
    SaveDetailedResponse, SaveOptions, SearchDetailedResponse, SyncResult, VaultConfig,
};

// Re-exports kept at `vault` scope for sibling `vault_ops.rs` compatibility.
use crate::embed_client::{EmbedHealth, EmbedProvider, NoopEmbedProvider};
use crate::markdown::project_dir_for;
use crate::schema::{
    VaultDb, cleanup_orphan_vectors, get_scoped_record_by_id, inspect_record_ownership,
    is_global_identifier, parse_scope_strict, query_data_version, run_in_immediate_tx, sqlite_err,
};
use crate::time::now_iso;
use crate::vector_index::VectorIndex;
use helpers::{assert_project_rows_bound, is_recent_file, pid_is_alive, row_project_matches};
use rusqlite::Connection;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use t3_core::{FlockGuard, SafePathGuard, T3Error, T3Result, normalize_project_root};
use types::{BoundProject, CachedHealth, PendingProjection, VaultWriteLocks};

const EMBED_HEALTH_CACHE_TTL: Duration = Duration::from_secs(5);
pub(super) const MAX_HISTORY_REVISIONS: usize = 10;
pub(super) const MAX_META_BYTES: u64 = 1024 * 1024;
pub(super) const REINDEX_BATCH_SIZE: usize = 16;
pub(super) const PENDING_PROJECTION_PREFIX: &str = "pending_projection:";
const DREAM_LOCK_CORRUPT_STALE_SECS: u64 = 5;
const LEGACY_DREAM_JOURNALS: [&str; 2] = ["_state/dream-tx-journal.json", "_state/dream-tx.json"];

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
        run_in_immediate_tx(db.conn(), cleanup_orphan_vectors)?;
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

    /// Creates an independent, defragmented SQLite backup at `dest_path` using
    /// parameterized `VACUUM INTO ?1`, sets `0600` permissions, and logs the
    /// receipt into the `vault_backups` `STRICT` table under vault write locks.
    pub fn backup_vacuum_into(&self, dest_path: &Path) -> T3Result<BackupReceipt> {
        self.require_writable()?;
        let _locks = self.acquire_write_locks()?;
        let db = self.lock_db()?;
        db.backup_vacuum_into(dest_path)
    }
}
