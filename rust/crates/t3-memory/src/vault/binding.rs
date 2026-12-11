//! Project/worktree identity binding, slug resolution, and managed project directory layout.

use super::helpers::{project_meta_matches_root, row_project_matches};
use super::types::BoundProject;
use super::{MAX_META_BYTES, MemoryVault};
use crate::anti_pollution::{DEFAULT_MICRO_INDEX_MAX_CHARS, format_project_micro_index};
use crate::markdown::{ALL_MODULES, module_file_for, project_dir_for, record_file_sync_state};
use crate::schema::{
    MEMORY_SELECT_COLS, is_global_identifier, row_to_record, slug_has_rows, sqlite_err,
};
use crate::time::now_iso;
use rusqlite::{Connection, params};
use serde_json::{Map, Value};
use std::fs;
use std::path::Path;
use t3_core::{
    T3Error, T3Result, VerifiedProjectIdentity, contains_secret, module_header, scope_hash_for,
    slug_from_project_root,
};

impl MemoryVault {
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
    pub(super) fn bind_from_verified_identity(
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
    pub(super) fn resolve_bound_project(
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

    pub(super) fn resolve_vault_slug(&self, canonical_root: &Path) -> T3Result<String> {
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

    pub(super) fn read_project_meta(&self, slug: &str) -> Option<Value> {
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

    pub(super) fn ensure_project_vault_under_lock(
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

    pub(super) fn touch_project_meta(&self, slug: &str, timestamp: &str) -> T3Result<()> {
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

    pub(super) fn sync_project_index_file_under_lock(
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

    /// Returns whether the bound workspace is a linked Git worktree (diagnostic helper).
    pub fn is_linked_worktree(&self, project_root: impl AsRef<Path>) -> T3Result<bool> {
        let root_str = project_root.as_ref().to_string_lossy();
        let bound = self.resolve_bound_project(Some(root_str.as_ref()), None)?;
        Ok(bound.is_linked_worktree)
    }
}
