//! Project-scoped memory operational helpers (`memory:worktreeInfo`, `memory:promote`,
//! `memory:openFolder`, `memory:pinToAgentsMd`), strictly bound via
//! [`VerifiedProjectIdentity`] with fail-closed isolation and anti-symlink atomic writes.

use super::{
    MemoryVault, PendingProjection, assert_project_rows_bound, get_scoped_record_by_id,
    inspect_record_ownership, is_global_identifier, now_iso, parse_scope_strict, project_dir_for,
    row_project_matches, run_in_immediate_tx, sqlite_err,
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use t3_core::{SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity};
use t3_protocol::memory::{MemoryRecord, MemoryScope};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const MAX_AGENTS_MD_BYTES: u64 = 2 * 1024 * 1024;
const PINNED_RULES_HEADER: &str = "## 📌 Pinned Project Rules";

/// Worktree & scope isolation metadata returned by `memory:worktreeInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfoResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// Canonical primary project root shared across linked worktrees.
    pub canonical_project_root: String,
    /// Alias for canonical primary project root.
    pub project_root: String,
    /// Active worktree checkout path.
    pub worktree_path: String,
    /// Stable SHA-256 derived worktree identifier.
    pub worktree_id: String,
    /// Linked worktree basename (empty for primary checkout).
    pub worktree_name: String,
    /// Current branch name (or detached HEAD short ref).
    pub branch_name: String,
    /// Convenience alias for `branch_name` consumed by the Memory drawer UI.
    pub branch: String,
    /// Whether this checkout is a linked Git worktree.
    pub is_linked_worktree: bool,
    /// Canonical vault project slug.
    pub canonical_slug: String,
    /// Alias for `canonical_slug`.
    pub project_slug: String,
    /// Shared scope tag (`"shared"`).
    pub shared_scope: String,
    /// Worktree-private scope tag (`"worktree"`).
    pub isolated_scope: String,
}

/// Request payload for `memory:promote`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteRequest {
    /// Memory record ID to promote from worktree-private to project-shared.
    pub id: String,
    /// Bound absolute project/worktree root.
    #[serde(default)]
    pub project_root: Option<String>,
    /// Optional project slug verification hint.
    #[serde(default)]
    pub project_slug: Option<String>,
}

/// Response payload for `memory:promote`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteResponse {
    /// Whether promotion succeeded.
    pub ok: bool,
    /// `true` when the record was promoted from `worktree` to `shared`.
    pub promoted: bool,
    /// Updated memory record after promotion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<MemoryRecord>,
    /// Previous owning worktree ID before promotion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_worktree_id: Option<String>,
    /// True if SQLite committed but the Markdown projection still needs publication.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub markdown_pending: bool,
    /// Failure message, or a projection warning when committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Verified managed project memory directory returned for `memory:openFolder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMemoryDirResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// Verified canonical non-symlink vault directory for this project.
    pub vault_path: PathBuf,
    /// Resolved project slug.
    pub project_slug: String,
}

/// Request payload for `memory:pinToAgentsMd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinToAgentsMdRequest {
    /// Memory record ID to pin into `<project_root>/AGENTS.md`.
    pub id: String,
    /// Bound absolute project/worktree root.
    #[serde(default)]
    pub project_root: Option<String>,
    /// Optional project slug verification hint.
    #[serde(default)]
    pub project_slug: Option<String>,
}

/// Response payload for `memory:pinToAgentsMd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinToAgentsMdResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// Canonical path to the updated `AGENTS.md` file.
    pub agents_md_path: String,
    /// `true` when the memory was already pinned and no write was needed.
    pub already_pinned: bool,
    /// Human-readable confirmation message.
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_secs: i64,
    mtime_nanos: i64,
    mode: u32,
}

#[cfg(unix)]
fn fingerprint_from_meta(meta: &fs::Metadata) -> FileFingerprint {
    FileFingerprint {
        dev: meta.dev(),
        ino: meta.ino(),
        size: meta.len(),
        mtime_secs: meta.mtime(),
        mtime_nanos: meta.mtime_nsec(),
        mode: meta.permissions().mode() & 0o777,
    }
}

#[cfg(not(unix))]
fn fingerprint_from_meta(meta: &fs::Metadata) -> FileFingerprint {
    FileFingerprint {
        dev: 0,
        ino: 0,
        size: meta.len(),
        mtime_secs: 0,
        mtime_nanos: 0,
        mode: 0o600,
    }
}

fn format_pinned_agents_md(existing: &str, entry: &str) -> String {
    if !existing.contains(PINNED_RULES_HEADER) {
        let trimmed_end = existing.trim_end();
        if trimmed_end.is_empty() {
            format!("{PINNED_RULES_HEADER}\n\n{entry}\n")
        } else {
            format!("{trimmed_end}\n\n{PINNED_RULES_HEADER}\n\n{entry}\n")
        }
    } else if let Some(idx) = existing.find(PINNED_RULES_HEADER) {
        let after_start = idx + PINNED_RULES_HEADER.len();
        let after = &existing[after_start..];
        if let Some(next_idx) = after.find("\n## ") {
            let insert_at = after_start + next_idx + 1;
            let prefix = &existing[..insert_at];
            let suffix = &existing[insert_at..];
            let mut out = String::with_capacity(existing.len() + entry.len() + 4);
            out.push_str(prefix);
            out.push_str(entry);
            out.push('\n');
            out.push_str(suffix);
            out
        } else {
            let trimmed_end = existing.trim_end();
            format!("{trimmed_end}\n\n{entry}\n")
        }
    } else {
        format!("{existing}\n\n{PINNED_RULES_HEADER}\n\n{entry}\n")
    }
}

fn flatten_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl MemoryVault {
    /// Returns verified worktree & shared/isolated scope context for `project_root`
    /// (`memory:worktreeInfo`). Strictly fail-closed without a valid bound project.
    pub fn worktree_info(
        &self,
        project_root: &str,
        project_slug: Option<&str>,
    ) -> T3Result<WorktreeInfoResponse> {
        let bound = self.resolve_bound_project(Some(project_root), project_slug)?;
        self.worktree_info_with_identity(&bound.identity, Some(&bound.slug))
    }

    /// Returns verified worktree metadata for a pre-bound [`VerifiedProjectIdentity`].
    pub fn worktree_info_with_identity(
        &self,
        identity: &VerifiedProjectIdentity,
        project_slug: Option<&str>,
    ) -> T3Result<WorktreeInfoResponse> {
        let bound = self.bind_from_verified_identity(identity, project_slug)?;
        let wt = bound.identity.worktree();
        let worktree_name = if wt.is_linked_worktree {
            wt.git_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned()
        } else {
            String::new()
        };
        Ok(WorktreeInfoResponse {
            ok: true,
            canonical_project_root: bound.canonical_root_str.clone(),
            project_root: bound.canonical_root_str,
            worktree_path: wt.worktree_path.to_string_lossy().into_owned(),
            worktree_id: bound.worktree_id,
            worktree_name,
            branch_name: bound.branch_name.clone(),
            branch: bound.branch_name,
            is_linked_worktree: bound.is_linked_worktree,
            canonical_slug: bound.slug.clone(),
            project_slug: bound.slug,
            shared_scope: "shared".to_owned(),
            isolated_scope: "worktree".to_owned(),
        })
    }

    /// Promotes a worktree-private memory belonging to the bound project + active worktree
    /// into project-shared memory inside an atomic SQLite transaction (`memory:promote`).
    pub fn promote_worktree_memory(&self, req: &PromoteRequest) -> T3Result<PromoteResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        self.promote_worktree_memory_bound(&bound, req)
    }

    fn promote_worktree_memory_bound(
        &self,
        bound: &super::BoundProject,
        req: &PromoteRequest,
    ) -> T3Result<PromoteResponse> {
        self.require_writable()?;
        let id = req.id.trim();
        if id.is_empty() {
            return Ok(PromoteResponse {
                markdown_pending: false,
                ok: false,
                promoted: false,
                item: None,
                from_worktree_id: None,
                error: Some("id required".to_owned()),
            });
        }

        let _locks = self.acquire_write_locks()?;
        let _ = self.sync_under_lock(bound)?;

        let db = self.lock_db()?;
        enum TxOutcome {
            Promoted {
                projection: PendingProjection,
                from_worktree_id: String,
                item: Box<MemoryRecord>,
            },
            Rejected(String),
        }

        let tx_res = run_in_immediate_tx(db.conn(), |conn| {
            bound.identity.verify_unchanged()?;
            let _owners = assert_project_rows_bound(
                conn,
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;

            let Some(own) = inspect_record_ownership(conn, id)? else {
                return Ok(TxOutcome::Rejected("memory not found".to_owned()));
            };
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
                return Ok(TxOutcome::Rejected("memory not found".to_owned()));
            }
            let parsed_scope = parse_scope_strict(own.memory_scope.as_deref())?;
            if parsed_scope != MemoryScope::Worktree {
                return Ok(TxOutcome::Rejected(
                    "memory is not worktree scoped".to_owned(),
                ));
            }
            if own.worktree_id != bound.worktree_id {
                return Ok(TxOutcome::Rejected("memory not found".to_owned()));
            }

            if !crate::schema::engineering::active_verified(conn, id)? {
                return Ok(TxOutcome::Rejected("memory not found".to_owned()));
            }
            let Some(mut row) = get_scoped_record_by_id(conn, id, &bound.slug, &bound.worktree_id)?
            else {
                return Ok(TxOutcome::Rejected("memory not found".to_owned()));
            };

            let updated_at = now_iso();
            let changed = conn
                .execute(
                    "UPDATE memories
                     SET memory_scope = 'shared',
                         worktree_id = '',
                         branch_name = '',
                         updated_at = ?1
                     WHERE id = ?2
                       AND project_slug = ?3
                       AND memory_scope = 'worktree'
                       AND worktree_id = ?4",
                    params![updated_at, id, &bound.slug, &bound.worktree_id],
                )
                .map_err(sqlite_err)?;
            if changed == 0 {
                return Ok(TxOutcome::Rejected("memory not found".to_owned()));
            }

            let from_wid = std::mem::take(&mut row.worktree_id);
            row.scope = MemoryScope::Shared;
            row.branch_name.clear();
            row.updated_at.clone_from(&updated_at);
            let wid_hints = if from_wid.is_empty() {
                Vec::new()
            } else {
                vec![from_wid.clone()]
            };
            let projection = PendingProjection {
                slug: bound.slug.clone(),
                project_root: bound.canonical_root_str.clone(),
                modules: vec![row.module],
                worktree_id: bound.worktree_id.clone(),
                deleted_worktree_hints: wid_hints,
                updated_at,
            };
            Self::record_pending_projection_in_tx(conn, &projection)?;
            Ok(TxOutcome::Promoted {
                projection,
                from_worktree_id: from_wid,
                item: Box::new(row),
            })
        })?;

        let (projection, from_worktree_id, item) = match tx_res {
            TxOutcome::Promoted {
                projection,
                from_worktree_id,
                item,
            } => (projection, from_worktree_id, *item),
            TxOutcome::Rejected(msg) => {
                return Ok(PromoteResponse {
                    markdown_pending: false,
                    ok: false,
                    promoted: false,
                    item: None,
                    from_worktree_id: None,
                    error: Some(msg),
                });
            }
        };

        // Update in-memory VectorIndex visibility ONLY AFTER SQLite COMMIT succeeded.
        if let Ok(mut idx) = self.vector_index.write() {
            idx.update_scope(id, MemoryScope::Shared, String::new());
        }

        let warning = self
            .publish_projection_after_commit(db.conn(), &projection)
            .err()
            .map(|err| err.to_string());

        Ok(PromoteResponse {
            markdown_pending: warning.is_some(),
            ok: true,
            promoted: true,
            item: Some(item),
            from_worktree_id: Some(from_worktree_id),
            error: warning,
        })
    }

    /// Resolves and ensures the managed project memory directory (`<vault_dir>/projects/<slug>`)
    /// after verifying [`VerifiedProjectIdentity`] and rejecting symlinks (`memory:openFolder`).
    pub fn resolve_project_memory_dir(
        &self,
        project_root: &str,
        project_slug: Option<&str>,
    ) -> T3Result<ProjectMemoryDirResponse> {
        let bound = self.resolve_bound_project(Some(project_root), project_slug)?;
        bound.identity.verify_unchanged()?;

        if !self.read_only {
            let _locks = self.acquire_write_locks()?;
            let db = self.lock_db()?;
            self.ensure_project_vault_under_lock(
                db.conn(),
                &bound.slug,
                &bound.canonical_root,
                &bound.canonical_root_str,
            )?;
        }

        let dir = project_dir_for(&self.vault_dir, &bound.slug);
        let meta = fs::symlink_metadata(&dir).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                T3Error::InvalidProjectScope("project memory directory does not exist".to_owned())
            } else {
                T3Error::Io(err)
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(T3Error::SymlinkEscape { path: dir });
        }
        if !meta.file_type().is_dir() {
            return Err(T3Error::InvalidProjectScope(
                "project memory path is not a directory".to_owned(),
            ));
        }
        let canon_vault = fs::canonicalize(&self.vault_dir)?;
        let canon_dir = fs::canonicalize(&dir)?;
        if !canon_dir.starts_with(&canon_vault) || canon_dir == canon_vault {
            return Err(T3Error::SymlinkEscape { path: dir });
        }

        Ok(ProjectMemoryDirResponse {
            ok: true,
            vault_path: canon_dir,
            project_slug: bound.slug,
        })
    }

    /// Safely pins a verified project memory into `<project_root>/AGENTS.md` inside a
    /// managed section while preserving all existing user content verbatim and enforcing
    /// anti-symlink + anti-TOCTOU atomic writes (`memory:pinToAgentsMd`).
    pub fn pin_to_agents_md(&self, req: &PinToAgentsMdRequest) -> T3Result<PinToAgentsMdResponse> {
        let bound =
            self.resolve_bound_project(req.project_root.as_deref(), req.project_slug.as_deref())?;
        let id = req.id.trim();
        if id.is_empty() {
            return Err(T3Error::InvalidProjectScope("id required".to_owned()));
        }

        // 1. Read verified project-scoped record.
        let record = {
            let db = self.lock_db()?;
            bound.identity.verify_unchanged()?;
            let _owners = assert_project_rows_bound(
                db.conn(),
                &bound.slug,
                &bound.worktree_id,
                &bound.canonical_root,
            )?;
            let Some(own) = inspect_record_ownership(db.conn(), id)? else {
                return Err(T3Error::InvalidProjectScope(format!(
                    "memory not found: {id}"
                )));
            };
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
                return Err(T3Error::InvalidProjectScope(format!(
                    "memory not found: {id}"
                )));
            }
            let parsed_scope = parse_scope_strict(own.memory_scope.as_deref())?;
            if parsed_scope == MemoryScope::Worktree && own.worktree_id != bound.worktree_id {
                return Err(T3Error::InvalidProjectScope(format!(
                    "memory not found: {id}"
                )));
            }
            if !crate::schema::engineering::active_verified(db.conn(), id)? {
                return Err(T3Error::InvalidProjectScope("memory not found".into()));
            }
            get_scoped_record_by_id(db.conn(), id, &bound.slug, &bound.worktree_id)?
                .ok_or_else(|| T3Error::InvalidProjectScope(format!("memory not found: {id}")))?
        };

        // 2. Open project root with anti-symlink SafePathGuard and inspect AGENTS.md.
        let project_guard = SafePathGuard::open_existing_dir_no_follow(&bound.input_root)?;
        let agents_rel = Path::new("AGENTS.md");
        let agents_path = bound.input_root.join(agents_rel);

        let (existing_content, original_fp) = match project_guard.open_regular_nofollow(agents_rel)
        {
            Ok(file) => {
                let meta = file.metadata()?;
                if !meta.is_file() {
                    return Err(T3Error::InvalidProjectScope(
                        "AGENTS.md is not a regular file".to_owned(),
                    ));
                }
                #[cfg(unix)]
                if meta.nlink() != 1 {
                    return Err(T3Error::InvalidProjectScope(
                        "AGENTS.md is not a single-link regular file".to_owned(),
                    ));
                }
                if meta.len() > MAX_AGENTS_MD_BYTES {
                    return Err(T3Error::FileTooLarge {
                        path: agents_path,
                        actual: meta.len(),
                        limit: MAX_AGENTS_MD_BYTES,
                    });
                }
                let fp = fingerprint_from_meta(&meta);
                let mut buf = Vec::new();
                let mut limited = file.take(MAX_AGENTS_MD_BYTES.saturating_add(1));
                limited.read_to_end(&mut buf)?;
                if (buf.len() as u64) > MAX_AGENTS_MD_BYTES {
                    return Err(T3Error::FileTooLarge {
                        path: agents_path,
                        actual: buf.len() as u64,
                        limit: MAX_AGENTS_MD_BYTES,
                    });
                }
                let text = String::from_utf8(buf).map_err(|_| {
                    T3Error::Protocol("AGENTS.md contains invalid UTF-8 bytes".to_owned())
                })?;
                (text, Some(fp))
            }
            Err(T3Error::Io(ref err)) if err.kind() == io::ErrorKind::NotFound => {
                (String::new(), None)
            }
            Err(err) => return Err(err),
        };

        let marker = format!("<!-- pinned:{id} -->");
        let agents_md_path_str = agents_path.to_string_lossy().into_owned();
        if existing_content.contains(&marker) {
            return Ok(PinToAgentsMdResponse {
                ok: true,
                agents_md_path: agents_md_path_str,
                already_pinned: true,
                message: "已置顶到项目 AGENTS.md".to_owned(),
            });
        }

        let kind = flatten_single_line(&record.kind);
        let title = flatten_single_line(&record.title);
        let flat = flatten_single_line(&record.content);
        let entry = format!("- **[{kind}] {title}**: {flat} {marker}");
        let updated = format_pinned_agents_md(&existing_content, &entry);

        // 3. Re-verify project identity and AGENTS.md fingerprint right before atomic write.
        bound.identity.verify_unchanged()?;
        match fs::symlink_metadata(&agents_path) {
            Ok(cur) => {
                if cur.file_type().is_symlink() || !cur.file_type().is_file() {
                    return Err(T3Error::SymlinkEscape { path: agents_path });
                }
                #[cfg(unix)]
                if cur.nlink() != 1 {
                    return Err(T3Error::InvalidProjectScope(
                        "AGENTS.md is not a single-link regular file".to_owned(),
                    ));
                }
                match original_fp {
                    Some(prev) if fingerprint_from_meta(&cur) == prev => {}
                    Some(_) => {
                        return Err(T3Error::Protocol(
                            "AGENTS.md changed during update".to_owned(),
                        ));
                    }
                    None => {
                        return Err(T3Error::Protocol(
                            "AGENTS.md appeared during update".to_owned(),
                        ));
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if original_fp.is_some() {
                    return Err(T3Error::Protocol(
                        "AGENTS.md removed during update".to_owned(),
                    ));
                }
            }
            Err(err) => return Err(T3Error::Io(err)),
        }

        let mode = original_fp.map_or(0o600, |fp| fp.mode);
        project_guard.write_atomic_private(agents_rel, updated.as_bytes(), mode)?;

        Ok(PinToAgentsMdResponse {
            ok: true,
            agents_md_path: agents_md_path_str,
            already_pinned: false,
            message: "已置顶到项目 AGENTS.md".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use t3_protocol::memory::{SaveRequest, ScopeFilter, SearchRequest};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(tag: &str) -> T3Result<Self> {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("t3-vops-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(fs::canonicalize(&dir)?))
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn init_git_repo_with_worktree(base: &Path) -> T3Result<(PathBuf, PathBuf)> {
        let main_repo = base.join("repo-main");
        let wt_repo = base.join("repo-wt");
        fs::create_dir_all(&main_repo)?;
        let run = |cwd: &Path, args: &[&str]| -> T3Result<()> {
            let status = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.com")
                .status()?;
            assert!(status.success(), "git {args:?} failed");
            Ok(())
        };
        run(&main_repo, &["init", "-b", "main"])?;
        fs::write(main_repo.join("README.md"), "# repo\n")?;
        run(&main_repo, &["add", "."])?;
        run(&main_repo, &["commit", "-m", "init"])?;
        run(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat-wt",
                &wt_repo.to_string_lossy(),
            ],
        )?;
        Ok((fs::canonicalize(&main_repo)?, fs::canonicalize(&wt_repo)?))
    }

    #[test]
    fn worktree_info_promote_open_folder_and_pin_preserve_boundaries() -> T3Result<()> {
        let dir = TestDir::new("ops")?;
        let vault_dir = dir.0.join("vault");
        let (main_repo, wt_repo) = init_git_repo_with_worktree(&dir.0)?;
        let other_repo = dir.0.join("other-proj");
        fs::create_dir_all(&other_repo)?;
        let vault = MemoryVault::open_offline(&vault_dir)?;

        let main_info = vault.worktree_info(&main_repo.to_string_lossy(), None)?;
        assert!(main_info.ok && !main_info.is_linked_worktree && main_info.branch_name == "main");
        let wt_info = vault.worktree_info(&wt_repo.to_string_lossy(), None)?;
        assert!(wt_info.ok && wt_info.is_linked_worktree && wt_info.branch_name == "feat-wt");
        assert_eq!(wt_info.canonical_slug, main_info.canonical_slug);
        assert_ne!(wt_info.worktree_id, main_info.worktree_id);
        assert!(vault.worktree_info("relative/path", None).is_err());

        let save_req: SaveRequest = serde_json::from_value(serde_json::json!({
            "projectRoot": wt_repo.to_string_lossy(),
            "module": "constraints",
            "kind": "constraint",
            "title": "Worktree WIP rule",
            "content": "Always run clippy before pushing",
            "agent": "tester",
            "scope": "worktree"
        }))
        .map_err(|e| T3Error::Protocol(e.to_string()))?;
        let saved = vault.save(&save_req)?;
        assert!(saved.ok);
        let mem_id = saved
            .item
            .as_ref()
            .map(|i| i.id.clone())
            .ok_or_else(|| T3Error::Other("missing saved item".to_owned()))?;

        // Cross-worktree promote from main_repo MUST fail closed.
        let bad_promote = vault.promote_worktree_memory(&PromoteRequest {
            id: mem_id.clone(),
            project_root: Some(main_repo.to_string_lossy().into_owned()),
            project_slug: None,
        })?;
        assert!(!bad_promote.ok);

        // Promote from owning wt_repo succeeds and becomes visible in main_repo shared scope.
        let promoted = vault.promote_worktree_memory(&PromoteRequest {
            id: mem_id.clone(),
            project_root: Some(wt_repo.to_string_lossy().into_owned()),
            project_slug: None,
        })?;
        assert!(promoted.ok && promoted.promoted);
        assert_eq!(
            promoted.item.as_ref().map(|i| i.scope),
            Some(MemoryScope::Shared)
        );

        let found = vault.search(&SearchRequest {
            project_root: Some(main_repo.to_string_lossy().into_owned()),
            query: Some("clippy".to_owned()),
            scope_filter: Some(ScopeFilter::Shared),
            ..SearchRequest::default()
        })?;
        assert_eq!(found.items.len(), 1);
        assert_eq!(found.items[0].id, mem_id);

        let folder = vault.resolve_project_memory_dir(&main_repo.to_string_lossy(), None)?;
        assert!(folder.ok && folder.vault_path.is_dir());
        assert!(folder.vault_path.starts_with(fs::canonicalize(&vault_dir)?));

        let agents_md = main_repo.join("AGENTS.md");
        fs::write(
            &agents_md,
            "# User Project Rules\n\nKeep user text intact.\n\n## Footer\n\nBottom line.\n",
        )?;
        let pin_req = |root: &Path, id: String| PinToAgentsMdRequest {
            id,
            project_root: Some(root.to_string_lossy().into_owned()),
            project_slug: None,
        };
        let pin1 = vault.pin_to_agents_md(&pin_req(&main_repo, mem_id.clone()))?;
        assert!(pin1.ok && !pin1.already_pinned);
        let after_pin1 = fs::read_to_string(&agents_md)?;
        assert!(after_pin1.contains("Keep user text intact."));
        assert!(after_pin1.contains("## Footer\n\nBottom line."));
        assert!(after_pin1.contains(PINNED_RULES_HEADER));
        assert!(after_pin1.contains(&format!("<!-- pinned:{mem_id} -->")));

        let pin2 = vault.pin_to_agents_md(&pin_req(&main_repo, mem_id.clone()))?;
        assert!(pin2.already_pinned);
        assert_eq!(fs::read_to_string(&agents_md)?, after_pin1);
        assert!(
            vault
                .pin_to_agents_md(&pin_req(&other_repo, mem_id.clone()))
                .is_err()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.0.join("outside.md");
            fs::write(&outside, "secret\n")?;
            fs::remove_file(&agents_md)?;
            symlink(&outside, &agents_md)?;
            assert!(
                vault
                    .pin_to_agents_md(&pin_req(&main_repo, mem_id))
                    .is_err()
            );
            assert_eq!(fs::read_to_string(&outside)?, "secret\n");
        }
        Ok(())
    }
}
