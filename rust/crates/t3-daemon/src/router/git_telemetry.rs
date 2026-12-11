//! Telemetry and Git RPC handlers plus strict repository path guards for [`super::HubRouter`].

use super::{HubRouter, err_json, non_empty_str, to_json_or_err};
use serde_json::{Value, json};
use std::fs;
use std::path::{Component, Path, PathBuf};
use t3_core::{VerifiedProjectIdentity, normalize_project_root};
use t3_telemetry::{
    BranchDiffDetailRequest, get_branch_diff_detail, get_commit_detail, get_git_graph,
};

impl HubRouter {
    pub(super) fn handle_telemetry_projects(&self) -> Value {
        let Ok(mut agg) = self.telemetry.lock() else {
            return err_json("INTERNAL_ERROR", "telemetry aggregator lock poisoned");
        };
        match agg.list_projects() {
            Ok(projects) => json!({ "ok": true, "projects": projects }),
            Err(err) => err_json("TELEMETRY_ERROR", err.to_string()),
        }
    }

    pub(super) fn handle_telemetry_thread(&self, payload: &Value) -> Value {
        let thread_id = non_empty_str(payload, "threadId");
        let Ok(mut agg) = self.telemetry.lock() else {
            return err_json("INTERNAL_ERROR", "telemetry aggregator lock poisoned");
        };
        match agg.aggregate_thread(thread_id) {
            Ok(snapshot) => to_json_or_err(snapshot),
            Err(err) => err_json("TELEMETRY_ERROR", err.to_string()),
        }
    }

    pub(super) fn handle_git_graph(&self, payload: &Value) -> Value {
        let Some(repo_path) = non_empty_str(payload, "repoPath")
            .or_else(|| non_empty_str(payload, "cwd"))
            .or_else(|| non_empty_str(payload, "projectRoot"))
        else {
            return err_json(
                "INVALID_PARAMS",
                "repoPath (or cwd/projectRoot) is required",
            );
        };
        let verified = match self.validate_git_repo_path(repo_path) {
            Ok(p) => p,
            Err(err_val) => return err_val,
        };
        let max_commits = payload
            .get("maxCommits")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .map_or(120, |v| v.clamp(1, 500));
        to_json_or_err(get_git_graph(&verified, max_commits))
    }

    pub(super) fn handle_git_branch_diff_detail(&self, payload: &Value) -> Value {
        let Some(repo_path) = non_empty_str(payload, "repoPath")
            .or_else(|| non_empty_str(payload, "cwd"))
            .or_else(|| non_empty_str(payload, "projectRoot"))
        else {
            return err_json(
                "INVALID_PARAMS",
                "repoPath (or cwd/projectRoot) is required",
            );
        };
        let Some(base_ref) = non_empty_str(payload, "baseRef") else {
            return err_json("INVALID_PARAMS", "baseRef is required");
        };
        let verified = match self.validate_git_repo_path(repo_path) {
            Ok(p) => p,
            Err(err_val) => return err_val,
        };
        let req = BranchDiffDetailRequest {
            repo_path: verified,
            base_ref: base_ref.to_owned(),
        };
        to_json_or_err(get_branch_diff_detail(&req))
    }

    pub(super) fn handle_git_commit_detail(&self, payload: &Value) -> Value {
        let Some(repo_path) = non_empty_str(payload, "repoPath")
            .or_else(|| non_empty_str(payload, "cwd"))
            .or_else(|| non_empty_str(payload, "projectRoot"))
        else {
            return err_json(
                "INVALID_PARAMS",
                "repoPath (or cwd/projectRoot) is required",
            );
        };
        let Some(commit_sha) = non_empty_str(payload, "commitSha")
            .or_else(|| non_empty_str(payload, "commitHash"))
            .or_else(|| non_empty_str(payload, "hash"))
            .or_else(|| non_empty_str(payload, "sha"))
        else {
            return err_json("INVALID_PARAMS", "commitSha (or hash/sha) is required");
        };
        let verified = match self.validate_git_repo_path(repo_path) {
            Ok(p) => p,
            Err(err_val) => return err_val,
        };
        to_json_or_err(get_commit_detail(&verified, commit_sha))
    }

    /// Enforces strict source constraints for `git:graph` and `git:branchDiffDetail`:
    /// 1. Must be an absolute, NUL-free, `..`-free, existing non-symlink directory (rejecting
    ///    both leaf and intermediate symlinks outside macOS `/tmp`/`/var` system aliases).
    /// 2. Must bind cleanly via [`VerifiedProjectIdentity::bind`] (preventing `.git` symlink
    ///    escape, forged linked worktree pointers, and inode drift).
    /// 3. Must NOT be `/` or any sensitive system/home/config directory.
    /// 4. Must either be a verified Git checkout (`git_dir != worktree_path` with regular `HEAD`)
    ///    OR reside inside a registered T3 project in `statev2.sqlite`.
    fn validate_git_repo_path(&self, raw_path: &str) -> Result<PathBuf, Value> {
        if raw_path.contains('\0') {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must not contain NUL bytes",
            ));
        }
        let path = Path::new(raw_path);
        if !path.is_absolute() {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must be an absolute directory path",
            ));
        }
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must not contain parent traversal segments",
            ));
        }
        assert_no_untrusted_symlinks(path)?;

        let meta = fs::symlink_metadata(path).map_err(|_| {
            err_json(
                "INVALID_REPO_PATH",
                "repoPath does not exist or is inaccessible",
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath symlink escape rejected",
            ));
        }
        if !meta.file_type().is_dir() {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath must be an existing directory",
            ));
        }

        let identity = VerifiedProjectIdentity::bind(path).map_err(|err| {
            err_json(
                "INVALID_REPO_PATH",
                format!("repoPath failed project identity verification: {err}"),
            )
        })?;
        identity.verify_unchanged().map_err(|err| {
            err_json(
                "INVALID_REPO_PATH",
                format!("repoPath identity drifted: {err}"),
            )
        })?;

        let canonical = identity.canonical_root();
        if self.is_forbidden_git_root(canonical) {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath targets a forbidden system or host root",
            ));
        }

        let wt = identity.worktree();
        let is_verified_git_checkout = wt.git_dir != wt.worktree_path
            && fs::symlink_metadata(wt.git_dir.join("HEAD")).is_ok_and(|m| m.file_type().is_file());
        if !is_verified_git_checkout && !self.is_inside_registered_project(canonical) {
            return Err(err_json(
                "INVALID_REPO_PATH",
                "repoPath is neither a verified Git checkout nor a registered T3 project",
            ));
        }

        Ok(canonical.to_path_buf())
    }

    fn is_forbidden_git_root(&self, canonical: &Path) -> bool {
        if canonical.parent().is_none() {
            return true;
        }
        let canon_home = normalize_project_root(&self.home_dir);
        if canonical == canon_home {
            return true;
        }
        let system_denied = [
            "/System",
            "/Library",
            "/Applications",
            "/etc",
            "/private/etc",
            "/usr",
            "/bin",
            "/sbin",
            "/dev",
            "/proc",
            "/sys",
            "/var/root",
            "/private/var/root",
        ];
        for raw in system_denied {
            let base = normalize_project_root(Path::new(raw));
            if canonical == base || canonical.starts_with(&base) {
                return true;
            }
        }
        let host_denied = [
            canon_home.join(".t3"),
            canon_home.join(".ssh"),
            canon_home.join(".gnupg"),
            canon_home.join(".aws"),
            canon_home.join(".config"),
            self.hub_dir.clone(),
            self.plugin_dir.clone(),
            self.memory_vault.vault_dir().to_path_buf(),
        ];
        host_denied.iter().any(|dir| {
            let base = normalize_project_root(dir);
            canonical == base || canonical.starts_with(&base)
        })
    }

    fn is_inside_registered_project(&self, canonical: &Path) -> bool {
        let Ok(mut agg) = self.telemetry.lock() else {
            return false;
        };
        let Ok(projects) = agg.list_projects() else {
            return false;
        };
        for proj in projects {
            let raw = proj.workspace_root.trim();
            if raw.is_empty() {
                continue;
            }
            let p = Path::new(raw);
            if !p.is_absolute() {
                continue;
            }
            if let Ok(reg_canon) = fs::canonicalize(p)
                && (canonical == reg_canon || canonical.starts_with(&reg_canon))
            {
                return true;
            }
        }
        false
    }
}

/// Rejects any symlink segment along `path`, permitting only standard macOS system
/// root directory aliases (`/tmp` -> `/private/tmp`, `/var` -> `/private/var`).
fn assert_no_untrusted_symlinks(path: &Path) -> Result<(), Value> {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => cur.push(comp.as_os_str()),
            Component::Normal(seg) => {
                cur.push(seg);
                let meta = fs::symlink_metadata(&cur).map_err(|_| {
                    err_json(
                        "INVALID_REPO_PATH",
                        "repoPath does not exist or is inaccessible",
                    )
                })?;
                if meta.file_type().is_symlink() {
                    let allowed_macos_alias =
                        cfg!(target_os = "macos") && matches!(cur.to_str(), Some("/tmp" | "/var"));
                    if !allowed_macos_alias {
                        return Err(err_json(
                            "INVALID_REPO_PATH",
                            "repoPath symlink escape rejected",
                        ));
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(err_json(
                    "INVALID_REPO_PATH",
                    "repoPath contains unsupported path segment",
                ));
            }
        }
    }
    Ok(())
}
