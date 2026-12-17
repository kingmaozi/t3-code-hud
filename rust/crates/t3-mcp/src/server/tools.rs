//! Tool handler methods (`memory_*`, `plan_update`, `skill_read`) for [`super::McpServer`].

use super::McpServer;
use super::access_hints::{
    attach_runtime_hints, is_t3_code_runtime, read_t3_runtime_hints_payload,
};
use super::tool_defs::{
    compact_search_response, json_error_result, json_text_result, optional_bool_arg,
    optional_string_arg, parse_limit_value, parse_scope_options, parse_tags_arg,
    resolve_query_scope_filter,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use t3_core::{T3Error, T3Result, VerifiedProjectIdentity};
use t3_protocol::mcp::CallToolResult;
use t3_protocol::memory::{
    ConsolidateRequest, MemoryModule, MemoryScope, RollbackRequest, SaveRequest, ScopeFilter,
    SearchRequest,
};

impl McpServer {
    pub(super) fn call_project_brief(&self) -> CallToolResult {
        use t3_companion::brief::{project_brief_key, read_brief, render_brief_markdown};
        let Some(identity) = self
            .identity
            .as_ref()
            .filter(|id| id.verify_unchanged().is_ok())
        else {
            return json_error_result(&json!({"ok":false,"error":"project_not_bound"}));
        };
        // ProjectBinding pins paths, while T3 assigns the opaque project ID.
        // Neither a slug nor a path hash can stand in for that projection ID.
        let unavailable = || {
            json_text_result(
                &json!({"ok":true,"available":false,"projectId":self.project_id,"markdown":"","brief":null}),
            )
        };
        let (Some(hub), Some(id)) = (&self.hub_dir, &self.project_id) else {
            return unavailable();
        };
        match project_brief_key(id).and_then(|key| read_brief(hub, &key)) {
            Ok(Some(brief)) if identity.verify_unchanged().is_ok() => json_text_result(
                &json!({"ok":true,"available":true,"projectId":id,"markdown":render_brief_markdown(&brief,None),"brief":brief}),
            ),
            Ok(None) => unavailable(),
            _ => json_error_result(&json!({"ok":false,"error":"brief_unavailable"})),
        }
    }

    fn resolve_bound_identity(&self, args: &Value) -> T3Result<&VerifiedProjectIdentity> {
        let Some(identity) = &self.identity else {
            return Err(T3Error::InvalidProjectScope(format!(
                "project context required: {}",
                self.binding_reason
            )));
        };

        identity.verify_unchanged()?;

        let requested = match args.get("projectRoot") {
            None | Some(Value::Null) => {
                return Err(T3Error::InvalidProjectScope(
                    "projectRoot required: call memory_status, confirm the current T3 project, then pass its projectRoot".to_owned(),
                ));
            }
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
            Some(Value::String(_)) => {
                return Err(T3Error::InvalidProjectScope(
                    "projectRoot required: call memory_status, confirm the current T3 project, then pass its projectRoot".to_owned(),
                ));
            }
            Some(_) => {
                return Err(T3Error::InvalidProjectScope(
                    "projectRoot must be an absolute path matching the bound T3 project".to_owned(),
                ));
            }
        };

        let req_path = Path::new(requested);
        if !req_path.is_absolute() {
            return Err(T3Error::InvalidProjectScope(
                "projectRoot must be an absolute path matching the bound T3 project".to_owned(),
            ));
        }

        let canonical_requested = fs::canonicalize(req_path).map_err(|_| {
            T3Error::InvalidProjectScope(
                "projectRoot does not match the bound T3 project".to_owned(),
            )
        })?;
        let meta = fs::metadata(&canonical_requested).map_err(|_| {
            T3Error::InvalidProjectScope(
                "projectRoot does not match the bound T3 project".to_owned(),
            )
        })?;
        if !meta.is_dir() || canonical_requested != identity.canonical_root() {
            return Err(T3Error::InvalidProjectScope(
                "projectRoot does not match the bound T3 project".to_owned(),
            ));
        }

        Ok(identity)
    }

    fn require_memory_enabled(&self) -> T3Result<()> {
        let access = self.current_memory_access();
        if !access.enabled || access.state != "enabled" {
            return Err(T3Error::InvalidProjectScope(
                "Agent memory access is disabled or unavailable".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn call_memory_status(&self) -> CallToolResult {
        let access = self.current_memory_access();
        let runtime_hints = self.current_t3_runtime_hints();

        let Some(identity) = &self.identity else {
            let mut payload = json!({
                "ok": access.ok,
                "enabled": access.enabled,
                "state": access.state,
                "projectBound": false,
                "projectRoot": Value::Null,
                "projectBindingSource": self.binding_source,
                "projectBindingReason": self.binding_reason,
            });
            attach_runtime_hints(&mut payload, runtime_hints);
            return json_text_result(&payload);
        };

        if let Err(err) = identity.verify_unchanged() {
            let mut payload = json!({
                "ok": false,
                "enabled": access.enabled,
                "state": access.state,
                "projectBound": false,
                "projectRoot": Value::Null,
                "projectBindingSource": self.binding_source,
                "projectBindingReason": err.to_string(),
            });
            attach_runtime_hints(&mut payload, runtime_hints);
            return json_text_result(&payload);
        }

        let canonical_root = identity.canonical_root().to_string_lossy().into_owned();
        // A disabled status probe must never trigger lazy vault initialization.
        let status = if access.enabled && access.state == "enabled" {
            self.memory.status(identity)
        } else {
            Ok(json!({}))
        };
        match status {
            Ok(Value::Object(mut map)) => {
                map.insert("ok".to_owned(), Value::Bool(access.ok));
                map.insert("enabled".to_owned(), Value::Bool(access.enabled));
                map.insert("state".to_owned(), Value::String(access.state.to_owned()));
                map.insert("projectBound".to_owned(), Value::Bool(true));
                map.insert("projectRoot".to_owned(), Value::String(canonical_root));
                map.insert(
                    "projectBindingSource".to_owned(),
                    self.binding_source
                        .as_deref()
                        .map_or(Value::Null, |s| Value::String(s.to_owned())),
                );
                map.insert(
                    "projectBindingReason".to_owned(),
                    Value::String(self.binding_reason.clone()),
                );
                if let Some(hints) = runtime_hints {
                    map.insert("t3RuntimeHints".to_owned(), hints);
                }
                json_text_result(&Value::Object(map))
            }
            Ok(other) => {
                let mut payload = json!({
                    "ok": access.ok,
                    "enabled": access.enabled,
                    "state": access.state,
                    "projectBound": true,
                    "projectRoot": canonical_root,
                    "projectBindingSource": self.binding_source,
                    "projectBindingReason": self.binding_reason,
                    "status": other,
                });
                attach_runtime_hints(&mut payload, runtime_hints);
                json_text_result(&payload)
            }
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    fn current_t3_runtime_hints(&self) -> Option<Value> {
        if !is_t3_code_runtime() {
            return None;
        }
        read_t3_runtime_hints_payload(self.hub_dir.as_deref())
    }

    pub(super) fn call_engineering(&self, name: &str, args: &Value) -> CallToolResult {
        let result = (|| -> T3Result<Value> {
            self.require_memory_enabled()?;
            let identity = self.resolve_bound_identity(args)?;
            match name {
                t3_protocol::mcp::TOOL_MEMORY_EXPORT_SPEC => self.memory.export_spec(
                    identity,
                    &serde_json::from_value(args.clone())
                        .map_err(|e| T3Error::Protocol(e.to_string()))?,
                ),
                t3_protocol::mcp::TOOL_MEMORY_CANDIDATE_REVIEW => self.memory.candidate_review(
                    identity,
                    &serde_json::from_value(args.clone())
                        .map_err(|e| T3Error::Protocol(e.to_string()))?,
                ),
                _ => crate::transcript_search::search(self.hub_dir.as_deref(), identity, args),
            }
        })();
        match result {
            Ok(v) => json_text_result(&v),
            Err(e) => CallToolResult::error(e.to_string()),
        }
    }

    pub(super) fn call_memory_search(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let query = match args.get("query") {
            Some(Value::String(q)) if !q.trim().is_empty() => Some(q.trim().to_owned()),
            Some(Value::String(_)) | None | Some(Value::Null) => {
                return CallToolResult::error("query required");
            }
            Some(_) => return CallToolResult::error("query must be a string"),
        };

        let module = match optional_string_arg(args, "module") {
            Ok(m) => m,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let scope_filter = resolve_query_scope_filter(explicit_scope, explicit_filter);
        let limit = parse_limit_value(args.get("limit"));

        let req = SearchRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug: None,
            query,
            module,
            scope: None,
            scope_filter: Some(scope_filter),
            id: None,
            limit: Some(limit),
            min_cosine: Some(0.40),
            check_code_anchors: Some(true),
            track_hits: Some(false),
            include_history: args["includeHistory"] == true,
            include_candidates: args["includeCandidates"] == true,
            track_read: None,
        };

        let compact = compact_search_response(self.memory.search_detailed(identity, &req));
        json_text_result(&compact)
    }

    pub(super) fn call_memory_read(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let id = match args.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => return CallToolResult::error("memory id required"),
        };
        let module = match optional_string_arg(args, "module") {
            Ok(m) => m,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let scope_filter = resolve_query_scope_filter(explicit_scope, explicit_filter);
        let req = SearchRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug: None,
            query: None,
            module,
            scope: None,
            scope_filter: Some(scope_filter),
            id: Some(id.clone()),
            limit: Some(1),
            min_cosine: None,
            check_code_anchors: None,
            track_hits: None,
            include_history: args["includeHistory"] == true,
            include_candidates: args["includeCandidates"] == true,
            track_read: Some(true),
        };

        let resp = self.memory.read(identity, &req);
        if resp.ok
            && let Some(item) = resp.items.into_iter().next()
        {
            return json_text_result(&json!({
                "ok": true,
                "projectSlug": resp.project_slug,
                "item": item,
            }));
        }

        let err_msg = resp
            .error
            .unwrap_or_else(|| format!("memory not found: {id}"));
        json_error_result(&json!({
            "ok": false,
            "item": Value::Null,
            "error": err_msg,
        }))
    }

    pub(super) fn call_memory_write(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, _explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        // Pin Shield: agents may never plant pinned/core records.
        if args.get("pinned").and_then(Value::as_bool) == Some(true) {
            return CallToolResult::error("pinned/core tags are human-only");
        }

        let tags = match parse_tags_arg(args) {
            Ok(t) => t,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        if tags
            .iter()
            .any(|t| matches!(t.trim().to_ascii_lowercase().as_str(), "pinned" | "core"))
        {
            return CallToolResult::error("pinned/core tags are human-only");
        }

        let title = match args.get("title") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => return CallToolResult::error("title required"),
        };
        let content = match args.get("content") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
            _ => return CallToolResult::error("content required"),
        };

        let module = match args.get("module") {
            None | Some(Value::Null) => None,
            Some(v) => match serde_json::from_value::<MemoryModule>(v.clone()) {
                Ok(m) => Some(m),
                Err(err) => {
                    return CallToolResult::error(format!("invalid memory module: {err}"));
                }
            },
        };

        let kind = match optional_string_arg(args, "kind") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let agent = match optional_string_arg(args, "agent") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let id = match optional_string_arg(args, "id") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let supersedes_id = match optional_string_arg(args, "supersedesId") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let conflict_guard = match optional_bool_arg(args, "conflictGuard") {
            Ok(Some(b)) => Some(b),
            Ok(None) => Some(true),
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let auto_evolve = match optional_bool_arg(args, "autoEvolve") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        // Preserve omitted `scope` as `None` so `id` / `supersedesId` edits retain the
        // existing record's scope and new writes infer scope cleanly inside MemoryVault.
        let spec = match serde_json::from_value(args.clone()) {
            Ok(s) => s,
            Err(e) => return CallToolResult::error(e.to_string()),
        };
        let req = SaveRequest {
            spec,
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug: None,
            id,
            supersedes_id,
            module,
            kind,
            title,
            content,
            agent,
            tags,
            scope: explicit_scope,
            worktree_id: None,
            branch_name: None,
            record_history: Some(true),
            reject_protected_supersedes: Some(true),
            conflict_guard,
            auto_evolve,
        };

        match self.memory.write(identity, &req) {
            Ok(val) => {
                let is_ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
                let is_conflict = val.get("conflict").and_then(Value::as_bool) == Some(true);
                if !is_ok && !is_conflict {
                    json_error_result(&val)
                } else {
                    json_text_result(&val)
                }
            }
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    pub(super) fn call_memory_consolidate(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let (explicit_scope, explicit_filter) = match parse_scope_options(args) {
            Ok(s) => s,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let project_slug = match optional_string_arg(args, "projectSlug") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let dry_run = match optional_bool_arg(args, "dryRun") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let exact_only = match optional_bool_arg(args, "exactOnly") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };

        let scope = explicit_scope.map(|sc| match sc {
            MemoryScope::Shared => ScopeFilter::Shared,
            MemoryScope::Worktree => ScopeFilter::Worktree,
        });

        let req = ConsolidateRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug,
            scope,
            scope_filter: explicit_filter,
            dry_run,
            exact_only,
        };

        match self.memory.consolidate(identity, &req) {
            Ok(val) => json_text_result(&val),
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    pub(super) fn call_memory_rollback(&self, args: &Value) -> CallToolResult {
        if let Err(err) = self.require_memory_enabled() {
            return CallToolResult::error(err.to_string());
        }
        let identity = match self.resolve_bound_identity(args) {
            Ok(id) => id,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        if let Err(err) = parse_scope_options(args) {
            return CallToolResult::error(err.to_string());
        }

        let id = match args.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => return CallToolResult::error("memory id required"),
        };
        let project_slug = match optional_string_arg(args, "projectSlug") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let revision_id = match optional_string_arg(args, "revisionId") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        let target_version = match args.get("targetVersion") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => match n.as_u64().and_then(|u| u32::try_from(u).ok()) {
                Some(v) if v >= 1 => Some(v),
                _ => return CallToolResult::error("targetVersion must be a positive integer"),
            },
            Some(_) => return CallToolResult::error("targetVersion must be a positive integer"),
        };

        let req = RollbackRequest {
            project_root: Some(identity.canonical_root().to_string_lossy().into_owned()),
            project_slug,
            id,
            revision_id,
            target_version,
            reject_protected_rollback: Some(true),
        };

        let resp = self.memory.rollback(identity, &req);
        if resp.ok {
            json_text_result(&resp)
        } else {
            json_error_result(&resp)
        }
    }

    pub(super) fn call_plan_update(&self, args: &Value) -> CallToolResult {
        let Some(plan_backend) = &self.plan else {
            return CallToolResult::error("Hub plan update is unavailable");
        };
        if let Some(identity) = &self.identity
            && let Err(err) = identity.verify_unchanged()
        {
            return CallToolResult::error(err.to_string());
        }
        match plan_backend.update_plan(self.identity.as_ref(), args) {
            Ok(val) => json_text_result(&val),
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }

    pub(super) fn call_skill_read(&self, args: &Value) -> CallToolResult {
        let Some(skill_backend) = &self.skill else {
            return CallToolResult::error("skill backend is unavailable");
        };
        let slug = match args.get("slug") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim(),
            _ => return CallToolResult::error("skill slug required"),
        };
        if slug.contains('/')
            || slug.contains('\\')
            || slug.contains("..")
            || slug.contains('\0')
            || Path::new(slug).is_absolute()
        {
            return CallToolResult::error(format!("invalid skill slug: {slug}"));
        }

        if let Some(identity) = &self.identity
            && let Err(err) = identity.verify_unchanged()
        {
            return CallToolResult::error(err.to_string());
        }

        // Reject any attempt to override the project root via tool arguments.
        let requested_root = match optional_string_arg(args, "projectRoot") {
            Ok(v) => v,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        if let Some(req_root) = requested_root {
            let Some(identity) = &self.identity else {
                return CallToolResult::error(
                    "projectRoot override is rejected when server is unbound",
                );
            };
            let req_path = Path::new(&req_root);
            if !req_path.is_absolute() {
                return CallToolResult::error("projectRoot does not match the bound T3 project");
            }
            let Ok(canon) = fs::canonicalize(req_path) else {
                return CallToolResult::error("projectRoot does not match the bound T3 project");
            };
            if canon != identity.canonical_root() {
                return CallToolResult::error("projectRoot does not match the bound T3 project");
            }
        }

        let relative = match optional_string_arg(args, "relativePath") {
            Ok(value) => value,
            Err(err) => return CallToolResult::error(err.to_string()),
        };
        if let Some(path) = &relative
            && let Err(err) = crate::backend::validate_skill_path(path)
        {
            return CallToolResult::error(err.to_string());
        }
        match skill_backend.read_skill(slug, relative.as_deref(), self.identity.as_ref()) {
            Ok(val) => json_text_result(&val),
            Err(err) => CallToolResult::error(err.to_string()),
        }
    }
}
