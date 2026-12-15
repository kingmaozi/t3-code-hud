//! Shared isolated test fixtures and mock embed providers for [`super::MemoryVault`].

use super::*;
use crate::anti_pollution::lexical_tokens;
use crate::embed_client::{EmbedBatch, EmbedHealth, EmbedProvider};
use std::sync::atomic::AtomicUsize;
use t3_core::FlockGuard;
use t3_protocol::memory::{MemoryModule, MemoryRecord, RollbackRequest, SaveRequest};

pub(super) struct TestEnv {
    pub(super) root: PathBuf,
    pub(super) vault_dir: PathBuf,
    pub(super) primary_repo: PathBuf,
    pub(super) worktree_a: PathBuf,
    pub(super) worktree_b: PathBuf,
}

impl TestEnv {
    pub(super) fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("t3-mem-vault-{label}-{}-{n}", std::process::id()));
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

pub(super) struct MockEmbedProvider {
    pub(super) model_id: String,
    pub(super) dim: usize,
}

impl MockEmbedProvider {
    pub(super) fn new(model_id: &str, dim: usize) -> Arc<Self> {
        Arc::new(Self {
            model_id: model_id.to_owned(),
            dim,
        })
    }

    pub(super) fn embed_one(&self, text: &str) -> Vec<f32> {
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

pub(super) fn base_save(project_root: &Path, title: &str, content: &str) -> SaveRequest {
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
        spec: Default::default(),
        auto_evolve: None,
    }
}

pub(super) type TestResult = Result<(), Box<dyn std::error::Error>>;

pub(super) fn required_item(item: Option<MemoryRecord>) -> std::io::Result<MemoryRecord> {
    item.ok_or_else(|| std::io::Error::other("expected committed memory record"))
}

pub(super) struct ObservedEmbed<F> {
    pub(super) vault_dir: PathBuf,
    pub(super) vault: Arc<Mutex<std::sync::Weak<MemoryVault>>>,
    pub(super) inner: Arc<MockEmbedProvider>,
    pub(super) after_compute: F,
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

pub(super) fn merge_requests(env: &TestEnv) -> (SaveRequest, SaveRequest) {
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

pub(super) fn rollback_to_first(env: &TestEnv, id: &str) -> RollbackRequest {
    RollbackRequest {
        project_root: Some(env.primary_repo.to_string_lossy().into_owned()),
        project_slug: None,
        id: id.to_owned(),
        revision_id: None,
        target_version: Some(1),
        reject_protected_rollback: None,
    }
}
