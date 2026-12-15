//! Memory Vault and Embedding RPC handlers for [`super::HubRouter`].

use super::{HubRouter, domain_err, err_json, non_empty_str, to_json_or_err};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use t3_control::LaunchdBackend;
use t3_core::{SafePathGuard, T3Error, T3Result, VerifiedProjectIdentity};
use t3_mcp::{
    MemoryAccessConfig, MemoryAccessManager, get_memory_connections, get_t3_runtime_hints,
    set_t3_runtime_hints,
};
use t3_memory::embed_ops::{build_embed_status_for_home, run_embed_switch_with_fts};
use t3_memory::{
    ConsolidateRequest, HealthRequest, MicroIndexRequest, PinToAgentsMdRequest, PromoteRequest,
    ReindexRequest, SaveOptions, run_embed_test, run_embed_trim,
};
use t3_protocol::memory::{DeleteRequest, RollbackRequest, SaveRequest, SearchRequest};

impl HubRouter {
    fn memory_access_manager(&self) -> MemoryAccessManager {
        MemoryAccessManager::new(MemoryAccessConfig::new(
            &self.home_dir,
            Some(self.hub_dir.clone()),
            Some(self.t3_userdata_dir()),
        ))
    }

    pub(super) fn handle_memory_agent_access_get(&self) -> Value {
        self.memory_access_manager().get_agent_access()
    }

    pub(super) fn handle_memory_agent_access_set(&self, payload: &Value) -> Value {
        let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
            return err_json("INVALID_PARAMS", "enabled must be boolean");
        };
        self.memory_access_manager().set_agent_access(enabled)
    }

    pub(super) fn handle_memory_setup(&self) -> Value {
        self.memory_access_manager().setup()
    }

    pub(super) fn handle_memory_connections(&self, payload: &Value) -> Value {
        let project_root = non_empty_str(payload, "projectRoot").map(Path::new);
        get_memory_connections(&self.home_dir, project_root)
    }

    pub(super) fn handle_memory_runtime_hints_get(&self) -> Value {
        get_t3_runtime_hints(&self.hub_dir)
    }

    pub(super) fn handle_memory_runtime_hints_set(&self, payload: &Value) -> Value {
        set_t3_runtime_hints(&self.hub_dir, payload)
    }

    pub(super) fn handle_memory_status(&self) -> Value {
        let health = self.embed_provider.health();
        json!({
            "ok": true,
            "pluginEnabled": true,
            "vaultDir": self.memory_vault.vault_dir().to_string_lossy(),
            "readOnly": self.memory_vault.is_read_only(),
            "indexedVectors": self.memory_vault.indexed_vector_count(),
            "embed": {
                "url": self.embed_url,
                "ready": health.is_some(),
                "modelId": health.as_ref().and_then(|h| h.model_id.clone()),
                "dim": health.as_ref().and_then(|h| h.dim),
            }
        })
    }

    pub(super) fn handle_embed_status(&self, payload: &Value) -> Value {
        if let Some(err) = reject_global_in_params(payload) {
            return err;
        }
        let mut status = build_embed_status_for_home(
            self.embed_provider.as_ref(),
            &self.hub_dir,
            &self.home_dir,
            &self.embed_url,
        );
        if let Some(root) = non_empty_str(payload, "projectRoot") {
            let model = non_empty_str(&status, "activeModelId").unwrap_or_default();
            let dim = status["dim"].as_u64().and_then(|d| usize::try_from(d).ok());
            match self.memory_vault.embed_vector_stats(
                root,
                non_empty_str(payload, "projectSlug"),
                model,
                dim,
            ) {
                Ok((stats, stale)) => {
                    let mut data = json!(stats);
                    data["total"] = json!(stats.total_memories);
                    data["indexed"] = json!(stats.synced_vectors);
                    data["pending"] =
                        json!(stats.total_memories.saturating_sub(stats.synced_vectors));
                    data["model"] = json!(stats.active_model_id);
                    data["stale"] = json!(stale);
                    status["vectorStats"] = data;
                }
                Err(err) => status["vectorStatsError"] = json!(err.to_string()),
            }
        }
        status
    }

    pub(super) fn handle_embed_test(&self) -> Value {
        run_embed_test(self.embed_provider.as_ref(), &self.hub_dir)
    }

    pub(super) fn handle_embed_trim(&self) -> Value {
        run_embed_trim(self.embed_provider.as_ref())
    }

    pub(super) fn handle_embed_switch(&self, payload: &Value) -> Value {
        #[cfg(test)]
        let launchd = t3_control::MockLaunchd::new();
        #[cfg(not(test))]
        let launchd = t3_control::SystemLaunchd;
        self.switch_with_launchd(payload, &launchd)
    }

    fn switch_with_launchd(&self, payload: &Value, launchd: &dyn LaunchdBackend) -> Value {
        if let Some(err) = reject_global_in_params(payload) {
            return err;
        }
        let identity = match non_empty_str(payload, "projectRoot")
            .map(|root| self.memory_vault.bind_identity(root))
            .transpose()
        {
            Ok(id) => id,
            Err(err) => return domain_err(err.to_string()),
        };
        if let (Some(id), Some(slug)) = (&identity, non_empty_str(payload, "projectSlug"))
            && let Err(err) = self
                .memory_vault
                .worktree_info_with_identity(id, Some(slug))
        {
            return domain_err(err.to_string());
        }
        let mut res = run_embed_switch_with_fts(
            self.embed_provider.as_ref(),
            &self.hub_dir,
            &self.home_dir,
            &self.embed_url,
            payload,
            || disable_embedding_agents(&self.home_dir, launchd),
        );
        if res["ok"] == true && res["persisted"] == true {
            self.memory_vault.invalidate_embed_health_cache();
            if res["mode"] == "mlx"
                && res["running"] == true
                && res["switched"] == true
                && let Some(identity) = identity
            {
                let req = ReindexRequest {
                    project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
                    project_slug: non_empty_str(payload, "projectSlug").map(str::to_owned),
                    target_model_id: non_empty_str(&res, "activeModelId").map(str::to_owned),
                };
                let vault = Arc::clone(&self.memory_vault);
                match std::thread::Builder::new()
                    .name("embed-model-sync".into())
                    .spawn(move || {
                        if !matches!(vault.force_model_sync(&identity, &req), Ok(result) if result.ok)
                        {
                            eprintln!(
                                "t3-hub: project vector synchronization failed after model switch"
                            );
                        }
                    }) {
                    Ok(_) => res["reindexScheduled"] = json!(true),
                    Err(err) => res["reindexError"] = json!(err.to_string()),
                }
            }
        }
        res
    }

    pub(super) fn handle_memory_worktree_info(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        match self.memory_vault.worktree_info(project_root, project_slug) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_promote(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_or_unknown_scope(params, false) {
            return err;
        }
        let Some(id) = non_empty_str(params, "id") else {
            return domain_err("id required");
        };
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug").map(str::to_owned);
        let req = PromoteRequest {
            id: id.to_owned(),
            project_root: Some(project_root.to_owned()),
            project_slug,
        };
        match self.memory_vault.promote_worktree_memory(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_open_folder(&self, params: &Value, open: bool) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        if self.memory_vault.is_read_only() {
            return domain_err("memory vault is read-only");
        }
        let identity = match self.memory_vault.bind_identity(project_root) {
            Ok(id) => id,
            Err(err) => return domain_err(err.to_string()),
        };
        let open_in_finder = open
            && params
                .get("openInFinder")
                .and_then(Value::as_bool)
                .unwrap_or(true);
        let dir_resp = match self
            .memory_vault
            .resolve_project_memory_dir(project_root, project_slug)
        {
            Ok(r) => r,
            Err(err) => return domain_err(err.to_string()),
        };
        let link_path = match ensure_project_link(&identity, &dir_resp.vault_path) {
            Ok(path) => path,
            Err(err) => return domain_err(err.to_string()),
        };
        if open_in_finder && let Err(err) = self.folder_opener.open_folder(&dir_resp.vault_path) {
            return domain_err(err.to_string());
        }
        json!({
            "ok": true,
            "vaultPath": dir_resp.vault_path.to_string_lossy(),
            "projectSlug": dir_resp.project_slug,
            "opened": open_in_finder,
            "linkPath": link_path,
        })
    }

    pub(super) fn handle_memory_pin_to_agents_md(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(id) = non_empty_str(params, "id") else {
            return domain_err("id required");
        };
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug").map(str::to_owned);
        let req = PinToAgentsMdRequest {
            id: id.to_owned(),
            project_root: Some(project_root.to_owned()),
            project_slug,
        };
        match self.memory_vault.pin_to_agents_md(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_health(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
        let req: HealthRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:health params: {err}")),
        };
        match self.memory_vault.health(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_search(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return json!({
                "ok": false,
                "items": [],
                "error": err.get("error").and_then(Value::as_str).unwrap_or("global memory is unavailable"),
            });
        }
        let cleaned = sanitize_optional_strings(
            params,
            &[
                "projectRoot",
                "projectSlug",
                "query",
                "module",
                "scope",
                "scopeFilter",
                "id",
            ],
        );
        let req: SearchRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => {
                return json!({
                    "ok": false,
                    "items": [],
                    "error": format!("invalid memory:search params: {err}"),
                });
            }
        };
        if let Err(err) = req.effective_scope_filter() {
            return json!({
                "ok": false,
                "items": [],
                "error": err,
            });
        }
        match self.memory_vault.search_detailed(&req) {
            Ok(detailed) => match serde_json::to_value(detailed) {
                Ok(Value::Object(mut map)) => {
                    map.entry("items".to_owned())
                        .or_insert_with(|| Value::Array(Vec::new()));
                    Value::Object(map)
                }
                Ok(other) => other,
                Err(err) => json!({
                    "ok": false,
                    "items": [],
                    "error": format!("failed to serialize search response: {err}"),
                }),
            },
            Err(err) => json!({
                "ok": false,
                "items": [],
                "error": err.to_string(),
            }),
        }
    }

    pub(super) fn handle_memory_save(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_or_unknown_scope(params, false) {
            return err;
        }
        let auto_evolve = params
            .get("autoEvolve")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let cleaned = sanitize_optional_strings(
            params,
            &[
                "projectRoot",
                "projectSlug",
                "id",
                "supersedesId",
                "module",
                "kind",
                "agent",
                "scope",
                "scopeFilter",
                "memoryScope",
                "memory_scope",
                "worktreeId",
                "worktree_id",
                "branchName",
                "branch_name",
                "branch",
            ],
        );
        let req: SaveRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:save params: {err}")),
        };
        match self
            .memory_vault
            .save_detailed(&req, SaveOptions { auto_evolve })
        {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_delete(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
        let req: DeleteRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:delete params: {err}")),
        };
        match self.memory_vault.delete(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_rollback(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned =
            sanitize_optional_strings(params, &["projectRoot", "projectSlug", "revisionId"]);
        let req: RollbackRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:rollback params: {err}")),
        };
        match self.memory_vault.rollback(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_overview(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        match self.memory_vault.overview(project_root, project_slug) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_vector_stats(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let Some(project_root) = non_empty_str(params, "projectRoot") else {
            return domain_err("valid absolute projectRoot required");
        };
        let project_slug = non_empty_str(params, "projectSlug");
        match self.memory_vault.vector_stats(project_root, project_slug) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_reindex(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned =
            sanitize_optional_strings(params, &["projectRoot", "projectSlug", "targetModelId"]);
        let req: ReindexRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:reindex params: {err}")),
        };
        match self.memory_vault.reindex_vectors(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_consolidate(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let cleaned = sanitize_optional_strings(
            params,
            &["projectRoot", "projectSlug", "scope", "scopeFilter"],
        );
        let req: ConsolidateRequest = match serde_json::from_value(cleaned) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:consolidate params: {err}")),
        };
        if let Err(err) = req.effective_scope_filter() {
            return domain_err(err);
        }
        match self.memory_vault.consolidate(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }

    pub(super) fn handle_memory_micro_index(&self, params: &Value) -> Value {
        if let Some(err) = reject_global_in_params(params) {
            return err;
        }
        let mut normalized = sanitize_optional_strings(params, &["projectRoot", "projectSlug"]);
        if let Value::Object(ref mut map) = normalized
            && !map.contains_key("sharedOnly")
            && let Some(val) = map.get("_sharedOnly").cloned()
        {
            map.insert("sharedOnly".to_owned(), val);
        }
        let req: MicroIndexRequest = match serde_json::from_value(normalized) {
            Ok(r) => r,
            Err(err) => return domain_err(format!("invalid memory:microIndex params: {err}")),
        };
        match self.memory_vault.build_micro_index(&req) {
            Ok(resp) => to_json_or_err(resp),
            Err(err) => domain_err(err.to_string()),
        }
    }
}

fn sanitize_optional_strings(params: &Value, keys: &[&str]) -> Value {
    let Some(obj) = params.as_object() else {
        return params.clone();
    };
    let mut map = obj.clone();
    for key in keys {
        if let Some(Value::String(s)) = map.get(*key)
            && s.trim().is_empty()
        {
            map.remove(*key);
        }
    }
    Value::Object(map)
}

fn reject_global_or_unknown_scope(params: &Value, allow_filter_in_scope: bool) -> Option<Value> {
    let obj = params.as_object()?;

    if let Some(slug_val) = obj.get("projectSlug")
        && !slug_val.is_null()
    {
        let Some(slug) = slug_val.as_str() else {
            return Some(domain_err("projectSlug must be a string"));
        };
        let low = slug.trim().to_ascii_lowercase();
        if low == "_global" || low == "global" {
            return Some(domain_err("global memory is unavailable"));
        }
    }

    if let Some(sf_val) = obj.get("scopeFilter")
        && !sf_val.is_null()
    {
        let Some(s) = sf_val.as_str() else {
            return Some(domain_err("scopeFilter must be a string"));
        };
        let low = s.trim().to_ascii_lowercase();
        if !low.is_empty() {
            if low == "global" || low == "_global" {
                return Some(domain_err("global memory is unavailable"));
            }
            if !matches!(
                low.as_str(),
                "auto" | "default" | "shared" | "project" | "worktree" | "all"
            ) {
                return Some(domain_err(format!("invalid scopeFilter: {s}")));
            }
        }
    }

    for key in ["scope", "memory_scope", "memoryScope"] {
        if let Some(val) = obj.get(key)
            && !val.is_null()
        {
            let Some(s) = val.as_str() else {
                return Some(domain_err(format!("{key} must be a string")));
            };
            let low = s.trim().to_ascii_lowercase();
            if low.is_empty() {
                continue;
            }
            if low == "global" || low == "_global" {
                return Some(domain_err("global memory is unavailable"));
            }
            let valid = if allow_filter_in_scope {
                matches!(
                    low.as_str(),
                    "auto" | "default" | "shared" | "project" | "worktree" | "all"
                )
            } else {
                matches!(low.as_str(), "shared" | "project" | "worktree")
            };
            if !valid {
                return Some(domain_err(format!("invalid {key}: {s}")));
            }
        }
    }

    None
}

fn reject_global_in_params(params: &Value) -> Option<Value> {
    reject_global_or_unknown_scope(params, true)
}

#[cfg(target_os = "macos")]
fn disable_embedding_agents(home: &Path, launchd: &dyn LaunchdBackend) -> T3Result<()> {
    use std::process::Command;
    let agents = home.join("Library/LaunchAgents");
    let guard = match SafePathGuard::open_existing_dir_no_follow(&agents) {
        Ok(guard) => guard,
        Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    // SAFETY: getuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::getuid() };
    for label in [
        "com.t3hub.embed",
        "com.t3tools.powercontext-embed",
        "powercontext-embed",
    ] {
        let path = agents.join(format!("{label}.plist"));
        let mut file = match guard.open_regular_nofollow(&path) {
            Ok(file) => file,
            Err(T3Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let target = format!("gui/{uid}/{label}");
        if !launchd.is_loaded(&target, label)? {
            continue;
        }
        if file.metadata()?.len() > 1024 * 1024 {
            return Err(T3Error::Protocol("embedding plist too large".into()));
        }
        // Parse only the pinned descriptor. Never let plutil edit the host file in place.
        let mut plutil = |args: &[&str]| -> T3Result<Vec<u8>> {
            use std::io::Seek;
            file.rewind()?;
            let out = Command::new("/usr/bin/plutil")
                .args(args)
                .args(["--", "-"])
                .stdin(file.try_clone()?)
                .output()?;
            if !out.status.success() {
                return Err(T3Error::Protocol("invalid embedding plist".into()));
            }
            Ok(out.stdout)
        };
        let actual = plutil(&["-extract", "Label", "raw"])?;
        if String::from_utf8_lossy(&actual).trim() != label {
            return Err(T3Error::Protocol("embedding plist label mismatch".into()));
        }
        let updated = plutil(&["-replace", "KeepAlive", "-bool", "false", "-o", "-"])?;
        launchd.bootout(&target, &path)?;
        guard.atomic_write_0600(&path, &updated)?;
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn disable_embedding_agents(_: &Path, _: &dyn LaunchdBackend) -> T3Result<()> {
    Ok(())
}

#[cfg(unix)]
fn ensure_project_link(identity: &VerifiedProjectIdentity, vault: &Path) -> T3Result<PathBuf> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    identity.verify_unchanged()?;
    let root = identity.canonical_root();
    let guard = SafePathGuard::open_existing_dir_no_follow(root)?;
    if (guard.dev(), guard.ino()) != (identity.binding().dev(), identity.binding().ino()) {
        return Err(T3Error::InvalidProjectScope(
            "project changed during link creation".into(),
        ));
    }
    let info = match guard.open_verified_dir(Path::new(".git/info"), false) {
        Ok((fd, _, _)) => {
            guard.assert_no_symlink_segments(".git/info/exclude", true)?;
            Some(fd)
        }
        // A linked checkout has a .git file. Never follow its pointer outside this project.
        Err(T3Error::Io(e))
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            guard.assert_no_symlink_segments(".git", true)?;
            if root.join(".git").is_dir() {
                guard.assert_no_symlink_segments(".git/info", true)?;
            }
            None
        }
        Err(e) => return Err(e),
    };
    let (parent, _, _) = guard.open_verified_dir(Path::new(".t3"), true)?;
    let path = root.join(".t3/memory");
    let target = CString::new(vault.as_os_str().as_bytes())
        .map_err(|_| T3Error::Protocol("invalid vault path".into()))?;
    // SAFETY: both strings are NUL-terminated and the verified directory descriptor
    // remains open. symlinkat does not replace an existing directory entry.
    if unsafe { libc::symlinkat(target.as_ptr(), parent.as_raw_fd(), c"memory".as_ptr()) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err.into());
        }
        let mut buf = vec![0_u8; target.as_bytes().len() + 1];
        // SAFETY: the pinned parent remains live and buf has exactly the supplied capacity.
        let n = unsafe {
            libc::readlinkat(
                parent.as_raw_fd(),
                c"memory".as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if usize::try_from(n).ok() != Some(target.as_bytes().len())
            || !buf.starts_with(target.as_bytes())
        {
            return Err(T3Error::SymlinkEscape { path });
        }
    }
    if let Some(fd) = info {
        append_git_exclude(fd)?;
    }
    identity.verify_unchanged()?;
    Ok(path)
}

#[cfg(unix)]
fn append_git_exclude(info: std::os::fd::OwnedFd) -> T3Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;
    let flags = libc::O_RDWR
        | libc::O_APPEND
        | libc::O_CREAT
        | libc::O_NOFOLLOW
        | libc::O_CLOEXEC
        | libc::O_NONBLOCK;
    // SAFETY: the verified info dirfd is live, the leaf is a fixed C string, and
    // the creation mode is passed as a promoted integer.
    let raw = unsafe {
        libc::openat(
            info.as_raw_fd(),
            c"exclude".as_ptr(),
            flags,
            0o600 as libc::c_int,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openat returned a new descriptor and File takes sole ownership.
    let mut file = unsafe { std::fs::File::from_raw_fd(raw) };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(T3Error::Protocol("unsafe git exclude".into()));
    }
    file.lock()?;
    let mut contents = Vec::new();
    (&mut file)
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut contents)?;
    if contents.len() > 2 * 1024 * 1024 {
        return Err(T3Error::Protocol("git exclude too large".into()));
    }
    if !contents
        .split(|b| *b == b'\n')
        .any(|line| line.trim_ascii() == b".t3/memory")
    {
        let line: &[u8] = if contents.is_empty() || contents.ends_with(b"\n") {
            b".t3/memory\n"
        } else {
            b"\n.t3/memory\n"
        };
        file.write_all(line)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_project_link(_: &VerifiedProjectIdentity, _: &Path) -> T3Result<PathBuf> {
    Err(T3Error::Other("project links require Unix".into()))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{TestDir, make_test_router, write_official_memory_plugin};
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use t3_memory::{EmbedBatch, EmbedHealth, EmbedProvider, MemoryVault};

    fn router(dir: &TestDir) -> T3Result<HubRouter> {
        let builtin = dir.0.join("builtin");
        write_official_memory_plugin(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        assert_eq!(
            router.dispatch("hubPlugins:install", json!({"id":"t3-hub-memory"}), false)["ok"],
            true
        );
        Ok(router)
    }

    #[cfg(unix)]
    #[test]
    fn project_link_idempotence_and_no_symlink_escape() -> T3Result<()> {
        use std::os::unix::fs::symlink;
        let dir = TestDir::new("link")?;
        let router = router(&dir)?;
        let root = dir.0.join("repo");
        let info = root.join(".git/info");
        fs::create_dir_all(&info)?;
        fs::write(info.join("exclude"), b"keep")?;
        fs::write(root.join(".gitignore"), b"untouched")?;
        let params = json!({"projectRoot":root,"openInFinder":false});
        let open = router.dispatch("memory:openFolder", params.clone(), false);
        assert_eq!(open["ok"], true, "{open}");
        let link = root.join(".t3/memory");
        assert_eq!(open["linkPath"], json!(link));
        assert_eq!(json!(fs::read_link(&link)?), open["vaultPath"]);
        assert_eq!(
            router.dispatch("memory:ensureLink", params.clone(), false)["ok"],
            true
        );
        assert_eq!(fs::read(info.join("exclude"))?, b"keep\n.t3/memory\n");
        assert_eq!(fs::read(root.join(".gitignore"))?, b"untouched");
        fs::remove_file(&link)?;
        fs::remove_file(info.join("exclude"))?;
        symlink(root.join(".gitignore"), info.join("exclude"))?;
        assert_eq!(
            router.dispatch("memory:ensureLink", params.clone(), false)["ok"],
            false
        );
        assert_eq!(fs::read(root.join(".gitignore"))?, b"untouched");
        fs::remove_file(info.join("exclude"))?;
        symlink(&dir.0, &link)?;
        assert_eq!(
            router.dispatch("memory:ensureLink", params.clone(), false)["ok"],
            false
        );
        assert_eq!(fs::read_link(&link)?, dir.0);
        fs::remove_file(&link)?;
        fs::remove_dir(root.join(".t3"))?;
        symlink(&dir.0, root.join(".t3"))?;
        assert_eq!(
            router.dispatch("memory:ensureLink", params, false)["ok"],
            false
        );
        assert!(!dir.0.join("memory").exists());
        let other = dir.0.join("other");
        fs::create_dir_all(&other)?;
        assert_eq!(
            router.dispatch("memory:ensureLink", json!({"projectRoot":other}), false)["ok"],
            true
        );
        assert!(!other.join(".git").exists());
        assert_eq!(
            router.dispatch("memory:ensureLink", json!({}), false)["ok"],
            false
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fts_only_boots_out_known_loaded_agents_after_validation() -> T3Result<()> {
        let dir = TestDir::new("fts")?;
        let router = router(&dir)?;
        let backend = t3_control::MockLaunchd::new();
        let agents = dir.0.join("Library/LaunchAgents");
        fs::create_dir_all(&agents)?;
        let label = "com.t3tools.powercontext-embed";
        let path = agents.join(format!("{label}.plist"));
        let xml = format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict><key>Label</key><string>{label}</string><key>KeepAlive</key><true/><key>Other</key><string>preserve</string></dict></plist>"#
        );
        fs::write(&path, &xml)?;
        // SAFETY: getuid has no preconditions and does not access launchd.
        let uid = unsafe { libc::getuid() };
        let target = format!("gui/{uid}/{label}");
        backend.set_loaded(&target, true);
        let bad = router.switch_with_launchd(&json!({"mode":"fts","port":0}), &backend);
        assert_eq!(bad["ok"], false);
        assert!(backend.calls().is_empty());
        let config = dir.0.join("hub/embed-config.json");
        fs::write(&config, "malformed")?;
        let invalid = router.switch_with_launchd(&json!({"mode":"fts"}), &backend);
        assert_eq!(invalid["code"], "PERSIST_FAILED");
        assert!(backend.calls().is_empty());
        fs::remove_file(config)?;
        backend.set_fail_bootout(Some("denied".into()));
        let failed = router.switch_with_launchd(&json!({"mode":"fts"}), &backend);
        assert_eq!(failed["code"], "EMBED_BOOTOUT_FAILED", "{failed}");
        assert_eq!(fs::read_to_string(&path)?, xml);
        assert!(!dir.0.join("hub/embed-config.json").exists());
        backend.set_fail_bootout(None);
        let success = router.switch_with_launchd(&json!({"mode":"fts"}), &backend);
        assert_eq!(success["ok"], true, "{success}");
        assert!(!backend.is_loaded(&target, label)?);
        let updated = fs::read_to_string(&path)?;
        assert!(updated.contains("<false/>") && updated.contains("preserve"));
        fs::write(&path, &xml)?;
        assert_eq!(
            router.switch_with_launchd(&json!({"mode":"fts5"}), &backend)["ok"],
            true
        );
        assert_eq!(fs::read_to_string(&path)?, xml);
        Ok(())
    }

    struct SwitchingProvider(AtomicBool);
    impl EmbedProvider for SwitchingProvider {
        fn health(&self) -> Option<EmbedHealth> {
            let switched = self.0.load(Ordering::SeqCst);
            Some(EmbedHealth {
                model_id: Some(if switched { "test/new" } else { "test/old" }.to_owned()),
                dim: Some(if switched { 4 } else { 2 }),
            })
        }
        fn hot_switch_model(&self, id: &str, _: bool) -> T3Result<Value> {
            assert_eq!(id, "test/new");
            self.0.store(true, Ordering::SeqCst);
            Ok(json!({"ok":true}))
        }
        fn embed(&self, texts: &[String], _: Option<&str>) -> T3Result<EmbedBatch> {
            let health = self
                .health()
                .ok_or_else(|| T3Error::Other("missing health".into()))?;
            Ok(EmbedBatch {
                model_id: health.model_id,
                vectors: vec![vec![1.0; health.dim.unwrap_or_default()]; texts.len()],
            })
        }
    }

    #[test]
    fn switch_reindexes_only_bound_project_and_status_reports_actual_stale_count() -> T3Result<()> {
        let dir = TestDir::new("switch")?;
        let mut router = router(&dir)?;
        router.embed_provider = Arc::new(SwitchingProvider(AtomicBool::new(false)));
        router.memory_vault = Arc::new(MemoryVault::open(
            dir.0.join("test-vault"),
            router.embed_provider.clone(),
        )?);
        let a = dir.0.join("a");
        let b = dir.0.join("b");
        let status =
            |root: &Path| router.dispatch("embed:status", json!({"projectRoot":root}), false);
        for project in [&a, &b] {
            fs::create_dir_all(project)?;
            let saved=router.dispatch("memory:save",json!({"projectRoot":project,"title":"Project indexing","content":"Scoped vector test for model switching","module":"pitfalls"}),false);
            assert_eq!(saved["ok"], true, "{saved}");
            assert_eq!(status(project)["vectorStats"]["indexed"], 1);
        }
        for payload in [
            json!({}),
            json!({"projectRoot":"relative"}),
            json!({"projectRoot":a,"projectSlug":"_global"}),
        ] {
            assert!(
                router
                    .dispatch("embed:status", payload, false)
                    .get("vectorStats")
                    .is_none()
            );
        }
        let result = router.dispatch(
            "embed:switch",
            json!({"projectRoot":a,"modelId":"test/new"}),
            false,
        );
        assert_eq!(result["reindexScheduled"], true, "{result}");
        let deadline = Instant::now() + Duration::from_secs(3);
        let stats = loop {
            let data = status(&a);
            if data["vectorStats"]["indexed"] == 1 && data["vectorStats"]["reindexing"] == false {
                break data["vectorStats"].clone();
            }
            assert!(Instant::now() < deadline, "{data}");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(stats["model"], "test/new");
        assert_eq!(stats["pending"], 0);
        assert_eq!(stats["total"], 1);
        assert_eq!(stats["syncedVectors"], 1);
        let untouched = status(&b);
        assert_eq!(untouched["vectorStats"]["indexed"], 0);
        assert_eq!(untouched["vectorStats"]["stale"], 1);
        assert_eq!(untouched["vectorStats"]["pending"], 1);
        Ok(())
    }
}
