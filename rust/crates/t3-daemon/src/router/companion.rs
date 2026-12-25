use super::{HubRouter, err_json, non_empty_str};
use crate::context::{HubContextDeps, local_environment_id, resolve_hub_context, verified_route};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

impl HubRouter {
    fn check_companion_plugin_gate(&self) -> Result<(), Value> {
        if self.plugin_host.is_companion_plugin_enabled() {
            return Ok(());
        }
        let corrupt = self
            .plugin_host
            .list()
            .is_ok_and(|l| l.state_status == t3_plugin_host::StateStatus::Corrupt);
        Err(
            json!({"ok":false,"pluginId":"t3-hub-companion","code":if corrupt{"PLUGIN_STATE_CORRUPT"}else{"PLUGIN_DISABLED"},"error":"Companion unavailable"}),
        )
    }
    fn prepare_companion(&self, action: &str, p: &mut Value) -> Result<(), Value> {
        self.check_companion_plugin_gate()?;
        let invalid = || err_json("INVALID_PARAMS", "Missing or conflicting companion scope");
        if (action.starts_with("companion:wiki:")
            || action.starts_with("companion:dream:")
            || action.starts_with("companion:memory:")
            || action.starts_with("companion:fleet:")
            || action.starts_with("companion:bus:"))
            && p["scope"].is_object()
        {
            for field in ["environmentId", "projectId", "worktreeId", "threadId"] {
                if p["scope"][field].is_null() {
                    continue;
                }
                if !p[field].is_null() && p[field] != p["scope"][field] {
                    return Err(invalid());
                }
                p[field] = p["scope"][field].clone();
            }
            p.as_object_mut().ok_or_else(invalid)?.remove("scope");
        }
        if matches!(
            action,
            "companion:wiki:dismissAlert"
                | "companion:wiki:compile"
                | "companion:wiki:boundarySet"
                | "companion:dream:status"
                | "companion:dream:toggle"
                | "companion:dream:run"
                | "companion:dream:conflicts"
                | "companion:dream:resolve"
                | "companion:dream:passBPreview"
                | "companion:dream:passBApply"
                | "companion:memory:reconcile"
                | "companion:memory:migrateCompanion"
                | "companion:memory:promoteRule"
                | "companion:fleet:watched"
                | "companion:fleet:resolveCard"
                | "companion:fleet:setMode"
                | "companion:fleet:evaluate"
                | "companion:fleet:claimDispatch"
                | "companion:fleet:reportDispatch"
                | "companion:bus:enqueue"
                | "companion:bus:claim"
                | "companion:bus:complete"
        ) && p["remote"] == true
        {
            return Err(err_json(
                "REMOTE_READONLY",
                if action.starts_with("companion:fleet:") || action.starts_with("companion:bus:") {
                    "Remote fleet is read-only"
                } else {
                    "Remote wiki is read-only"
                },
            ));
        }
        let map = p.as_object_mut().ok_or_else(invalid)?;
        map.remove("statePath");
        map.remove("vaultDir");
        p["memoryEnabled"] = json!(self.plugin_host.is_memory_plugin_enabled());
        match action {
            "companion:advisor:status"
            | "companion:status"
            | "companion:models:list"
            | "companion:config:get"
            | "companion:config:set"
            | "companion:redaction:test" => return Ok(()),
            "companion:strategy:get"
            | "companion:strategy:apply"
            | "companion:session:apply"
            | "companion:grill:apply"
            | "companion:brief:get"
            | "companion:brief:setMode"
            | "companion:brief:refresh"
            | "companion:brief:promote"
            | "companion:brief:dismiss"
            | "companion:advisor:run"
            | "companion:wiki:get"
            | "companion:wiki:dismissAlert"
            | "companion:wiki:compile"
            | "companion:wiki:boundarySet"
            | "companion:dream:status"
            | "companion:dream:toggle"
            | "companion:dream:run"
            | "companion:dream:conflicts"
            | "companion:dream:resolve"
            | "companion:dream:passBPreview"
            | "companion:dream:passBApply"
            | "companion:memory:reconcile"
            | "companion:memory:migrateCompanion"
            | "companion:memory:promoteRule"
            | "companion:fleet:snapshot"
            | "companion:fleet:watched"
            | "companion:fleet:resolveCard"
            | "companion:fleet:setMode"
            | "companion:fleet:evaluate"
            | "companion:fleet:claimDispatch"
            | "companion:fleet:reportDispatch"
            | "companion:bus:list"
            | "companion:bus:enqueue"
            | "companion:bus:claim"
            | "companion:bus:complete"
            | "companion:thread:state"
            | "companion:thread:reportRemoteProjection"
            | "companion:analyze"
            | "companion:rewrite"
            | "companion:tab:predict"
            | "companion:chat:history"
            | "companion:chat:clear"
            | "companion:cancel"
            | "companion:probe"
            | "companion:ledger:list"
            | "companion:ledger:confirm"
            | "companion:ledger:forget"
            | "companion:evidence:read"
            | "companion:redaction:stats"
            | "companion:supervise:start"
            | "companion:supervise:stop" => {}
            _ => return Err(err_json("UNKNOWN_ACTION", "Unknown companion action")),
        }
        // Vault A actions additionally require t3-hub-memory (fail-closed):
        // dream governance, boundary migration, and rule promotion all read
        // or write Vault A, so a disabled/corrupt memory plugin blocks them
        // even when the companion plugin itself is enabled.
        if matches!(
            action,
            "companion:dream:status"
                | "companion:dream:toggle"
                | "companion:dream:run"
                | "companion:dream:conflicts"
                | "companion:dream:resolve"
                | "companion:dream:passBPreview"
                | "companion:dream:passBApply"
                | "companion:memory:reconcile"
                | "companion:memory:migrateCompanion"
                | "companion:memory:promoteRule"
        ) && let Some(gate_err) = self.check_memory_plugin_gate()
        {
            return Err(gate_err);
        }
        let userdata = self.t3_userdata_dir();
        let local = local_environment_id(&userdata);
        // Use the strict context branch, including the projection root consistency checks.
        if let Err(e) = self.bind_local_request("memory:search", p) {
            if e["isRemote"] != true {
                return Err(e);
            }
            if matches!(
                action,
                "companion:wiki:dismissAlert"
                    | "companion:wiki:compile"
                    | "companion:wiki:boundarySet"
                    | "companion:dream:status"
                    | "companion:dream:toggle"
                    | "companion:dream:run"
                    | "companion:dream:conflicts"
                    | "companion:dream:resolve"
                    | "companion:dream:passBPreview"
                    | "companion:dream:passBApply"
                    | "companion:memory:reconcile"
                    | "companion:memory:migrateCompanion"
                    | "companion:memory:promoteRule"
                    | "companion:fleet:watched"
                    | "companion:fleet:resolveCard"
                    | "companion:fleet:setMode"
                    | "companion:fleet:evaluate"
                    | "companion:fleet:claimDispatch"
                    | "companion:fleet:reportDispatch"
                    | "companion:bus:enqueue"
                    | "companion:bus:claim"
                    | "companion:bus:complete"
            ) {
                return Err(err_json(
                    "REMOTE_READONLY",
                    if action.starts_with("companion:fleet:")
                        || action.starts_with("companion:bus:")
                    {
                        "Remote fleet is read-only"
                    } else {
                        "Remote wiki is read-only"
                    },
                ));
            }
            let env = non_empty_str(p, "environmentId").ok_or_else(invalid)?;
            if action.starts_with("companion:brief:")
                || action == "companion:advisor:run"
                || (action == "companion:chat:history" && p["allThreads"] == true)
                || (action == "companion:chat:clear" && p["allThreads"] == true)
            {
                return Err(invalid());
            }
            if env == "local"
                || local.is_none()
                || p.get("projectRoot").is_some()
                || p.get("fallbackCwd").is_some()
            {
                return Err(e);
            }
            let route = verified_route(p, Some(env))?;
            if route.thread_id.as_deref() != non_empty_str(p, "threadId")
                || route.thread_id.as_deref().is_none_or(|id| id == "__NEW__")
                || non_empty_str(p, "projectId").is_none()
                || non_empty_str(p, "worktreeId").is_none()
            {
                return Err(invalid());
            }
            // A remote projection is an isolated namespace, never an authority for local I/O.
            return Ok(());
        }
        if non_empty_str(p, "threadId").is_none()
            || action == "companion:thread:reportRemoteProjection"
        {
            return Err(invalid());
        }
        let ctx = resolve_hub_context(
            p,
            &HubContextDeps {
                t3_userdata_dir: &userdata,
                home_dir: &self.home_dir,
                memory_vault: &self.memory_vault,
                memory_enabled: false,
            },
        );
        let root = non_empty_str(&ctx, "projectRoot").ok_or_else(invalid)?;
        let id = t3_core::ProjectBinding::bind(root)
            .and_then(|b| b.resolve_identity())
            .map_err(|_| invalid())?;
        let worktree = json!(id.worktree().worktree_id);
        let conflicts =
            |field: &str, expected: &Value| !p[field].is_null() && &p[field] != expected;
        if conflicts("projectId", &ctx["projectId"])
            || conflicts("worktreeId", &worktree)
            || conflicts("projectSlug", &ctx["projectSlug"])
        {
            return Err(err_json(
                "PROJECT_MISMATCH",
                "Project or worktree does not match the active thread",
            ));
        }
        p["projectId"] = ctx["projectId"].clone();
        p["worktreeId"] = worktree;
        p["environmentId"] = json!("local");
        p["projectRoot"] = json!(root);
        p["statePath"] = json!(userdata.join("statev2.sqlite"));

        Ok(())
    }
    pub(super) fn dispatch_companion(
        &self,
        action: &str,
        mut payload: Value,
        deadline: Option<Instant>,
    ) -> Value {
        if let Err(e) = self.prepare_companion(action, &mut payload) {
            return e;
        }
        let timeout = deadline.map_or_else(
            || match action {
                "companion:advisor:run" => Duration::from_secs(1920),
                "companion:dream:passBPreview" => Duration::from_secs(300),
                "companion:wiki:compile" => Duration::from_secs(65),
                "companion:tab:predict" => Duration::from_secs(45),
                _ => Duration::from_secs(185),
            },
            |d| d.saturating_duration_since(Instant::now()),
        );
        if timeout.is_zero() {
            return super::deadline_error();
        }
        let response = self
            .companion
            .request(action, &payload, timeout, &self.t3_userdata_dir())
            .unwrap_or_else(|_| err_json("COMPANION_UNAVAILABLE", "Companion did not respond"));
        if matches!(
            action,
            "companion:fleet:watched"
                | "companion:fleet:resolveCard"
                | "companion:fleet:setMode"
                | "companion:fleet:evaluate"
                | "companion:fleet:claimDispatch"
                | "companion:fleet:reportDispatch"
                | "companion:bus:enqueue"
                | "companion:bus:claim"
                | "companion:bus:complete"
        ) && response["ok"] == true
        {
            self.event_bus
                .publish("companion:fleet-changed", json!({ "action": action }));
        }
        response
    }
}
#[cfg(test)]
mod tests {
    use super::super::tests::{TestDir, make_test_router};
    use serde_json::json;
    use t3_plugin_host::InstallRequest;
    #[test]
    fn companion_gate_binding_and_memory_override() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("companion")?;
        let builtin = dir.0.join("builtin");
        std::fs::create_dir(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        let id = "t3-hub-companion";
        assert_eq!(
            router.dispatch("companion:status", json!({}), false)["code"],
            "PLUGIN_DISABLED"
        );
        let actions = [
            "companion:strategy:get",
            "companion:strategy:apply",
            "companion:session:apply",
            "companion:grill:apply",
            "companion:brief:get",
            "companion:brief:setMode",
            "companion:brief:refresh",
            "companion:brief:promote",
            "companion:brief:dismiss",
            "companion:advisor:run",
            "companion:advisor:status",
        ];
        for action in actions {
            assert_eq!(
                router.dispatch(action, json!({}), false)["code"],
                "PLUGIN_DISABLED"
            );
        }
        // Cross-layer timeout consistency: the daemon RPC deadline for
        // `companion:advisor:run` must cover the companion execution budget
        // `t3_companion::advisor::MAX_ADVISE_TIMEOUT` (1800s) plus 120s of
        // upper-layer overhead => 1920s total.
        let advisor_remaining = super::super::rpc_deadline("companion:advisor:run")
            .saturating_duration_since(std::time::Instant::now());
        assert!(
            advisor_remaining > std::time::Duration::from_secs(1800),
            "advisor RPC deadline {advisor_remaining:?} must strictly exceed \
             MAX_ADVISE_TIMEOUT (1800s)"
        );
        assert!(
            advisor_remaining <= std::time::Duration::from_secs(1920)
                && advisor_remaining > std::time::Duration::from_secs(1919),
            "advisor RPC deadline {advisor_remaining:?} must be ~1920s \
             (1800s budget + 120s overhead)"
        );
        router.plugin_host.install(InstallRequest {
            id: Some(id.into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled(id, true)?;
        assert_ne!(
            router.dispatch("companion:analyze", json!({"projectRoot":"/tmp"}), false)["ok"],
            true
        );
        let mut p = json!({"memoryEnabled":true});
        router
            .prepare_companion("companion:status", &mut p)
            .map_err(|_| "prepare")?;
        assert_eq!(p["memoryEnabled"], false);
        assert!(
            router
                .prepare_companion(
                    "companion:rewrite",
                    &mut json!({"threadId":"absent","projectRoot":"/tmp"})
                )
                .is_err()
        );
        let root = dir.0.join("proj");
        std::fs::create_dir(&root)?;
        std::fs::write(dir.0.join("environment-id"), "host")?;
        let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))?;
        db.execute_batch("CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY,workspace_root TEXT,title TEXT,deleted_at TEXT) STRICT;
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
        INSERT INTO orchestration_v2_projection_threads VALUES('t','p','fixture','codex','2026-12-10','{}');")?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p',?1,'fixture',NULL)",
            [root.to_string_lossy().as_ref()],
        )?;
        let mut scope =
            json!({"threadId":"t","memoryEnabled":true,"statePath":"/forged","vaultDir":"/forged"});
        router
            .prepare_companion("companion:thread:state", &mut scope)
            .map_err(|e| e.to_string())?;
        assert_eq!(scope["environmentId"], "local");
        assert_eq!(scope["projectId"], "p");
        assert_eq!(scope["projectRoot"], json!(root));
        assert_eq!(scope["statePath"], json!(dir.0.join("statev2.sqlite")));
        assert_eq!(scope["memoryEnabled"], false);
        for action in ["companion:wiki:get", "companion:wiki:dismissAlert"] {
            let mut wiki = json!({"scope":{"threadId":"t"},"sequence":42,"fingerprint":"fp"});
            router
                .prepare_companion(action, &mut wiki)
                .map_err(|e| e.to_string())?;
            assert_eq!(wiki["projectRoot"], json!(root));
            assert_eq!(wiki["sequence"], 42);
            assert_eq!(wiki["fingerprint"], "fp");
        }
        assert_eq!(
            router
                .prepare_companion("companion:wiki:dismissAlert", &mut json!({"remote":true}))
                .err()
                .ok_or("remote accepted")?["code"],
            "REMOTE_READONLY"
        );
        assert!(
            router
                .prepare_companion(
                    "companion:thread:state",
                    &mut json!({"threadId":"t","projectId":"other"})
                )
                .is_err()
        );
        let mut nullable =
            json!({"threadId":"t","projectId":null,"worktreeId":null,"projectSlug":null});
        router
            .prepare_companion("companion:thread:state", &mut nullable)
            .map_err(|e| e.to_string())?;
        assert_eq!(nullable["projectId"], scope["projectId"]);
        assert_eq!(nullable["worktreeId"], scope["worktreeId"]);
        for field in ["projectId", "worktreeId", "projectSlug"] {
            let mut mismatch = json!({"threadId":"t"});
            mismatch[field] = json!("other");
            let err = router
                .prepare_companion("companion:thread:state", &mut mismatch)
                .err()
                .ok_or("accepted conflicting scope")?;
            assert_eq!(err["code"], "PROJECT_MISMATCH", "{field}");
        }
        let mut remote = json!({"environmentId":"remote","threadId":"t","projectId":"p","worktreeId":"remote-w","statePath":"/forged","vaultDir":"/forged"});
        router
            .prepare_companion("companion:thread:reportRemoteProjection", &mut remote)
            .map_err(|e| e.to_string())?;
        assert!(remote.get("statePath").is_none() && remote.get("vaultDir").is_none());
        for action in ["companion:chat:history", "companion:chat:clear"] {
            let mut local = json!({"threadId":"t","limit":7,"allThreads":true});
            router
                .prepare_companion(action, &mut local)
                .map_err(|e| e.to_string())?;
            assert_eq!(local["projectId"], "p");
            assert_eq!(local["limit"], 7);
            assert_eq!(local["allThreads"], true);
            let mut scoped = remote.clone();
            router
                .prepare_companion(action, &mut scoped)
                .map_err(|e| e.to_string())?;
            assert_eq!(scoped["environmentId"], "remote");
            assert!(scoped.get("statePath").is_none());
            assert!(router.prepare_companion(action, &mut json!({})).is_err());
        }
        remote["allThreads"] = json!(true);
        assert_eq!(
            router
                .prepare_companion("companion:chat:history", &mut remote)
                .err()
                .ok_or("remote project history accepted")?["code"],
            "INVALID_PARAMS"
        );
        assert_eq!(
            router
                .prepare_companion("companion:chat:clear", &mut remote)
                .err()
                .ok_or("remote project clear accepted")?["code"],
            "INVALID_PARAMS"
        );
        for action in actions {
            let mut payload = json!({});
            if action != "companion:advisor:status" {
                let remote_allowed = matches!(
                    action,
                    "companion:strategy:get"
                        | "companion:strategy:apply"
                        | "companion:grill:apply"
                        | "companion:session:apply"
                );
                assert_eq!(
                    router
                        .prepare_companion(action, &mut remote.clone())
                        .is_ok(),
                    remote_allowed,
                    "{action}"
                );
                assert!(router.prepare_companion(action, &mut payload).is_err());
                payload = json!({"threadId":"t","statePath":"/forged"});
            }
            router
                .prepare_companion(action, &mut payload)
                .map_err(|e| e.to_string())?;
            if action != "companion:advisor:status" {
                assert_eq!(payload["projectId"], "p");
                assert_eq!(payload["projectRoot"], json!(root));
                assert_eq!(payload["statePath"], json!(dir.0.join("statev2.sqlite")));
            }
        }
        super::super::tests::write_official_memory_plugin(&builtin)?;
        router.plugin_host.install(InstallRequest {
            id: Some("t3-hub-memory".into()),
            ..Default::default()
        })?;
        router
            .prepare_companion("companion:status", &mut p)
            .map_err(|e| e.to_string())?;
        assert_eq!(p["memoryEnabled"], true);
        router.plugin_host.set_enabled(id, false)?;
        assert!(!router.plugin_host.is_companion_plugin_enabled());
        Ok(())
    }

    #[test]
    fn companion_tab_predict_route_gate_heavy_and_deadline()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("companion-tab-predict")?;
        let builtin = dir.0.join("builtin");
        std::fs::create_dir(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        let id = "t3-hub-companion";

        assert!(super::super::is_heavy("companion:tab:predict"));
        let remaining = super::super::rpc_deadline("companion:tab:predict")
            .saturating_duration_since(std::time::Instant::now());
        assert!(
            remaining <= std::time::Duration::from_secs(45)
                && remaining > std::time::Duration::from_secs(44),
            "tab:predict RPC deadline {remaining:?} must be ~45s"
        );
        assert_eq!(
            router.dispatch("companion:tab:predict", json!({}), false)["code"],
            "PLUGIN_DISABLED"
        );

        router.plugin_host.install(InstallRequest {
            id: Some(id.into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled(id, true)?;

        let root = dir.0.join("proj");
        std::fs::create_dir(&root)?;
        std::fs::write(dir.0.join("environment-id"), "host")?;
        let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY,workspace_root TEXT,title TEXT,deleted_at TEXT) STRICT;
             CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
             INSERT INTO orchestration_v2_projection_threads VALUES('t','p','fixture','codex','2026-12-10','{}');",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p',?1,'fixture',NULL)",
            [root.to_string_lossy().as_ref()],
        )?;

        let mut local = json!({"threadId":"t","statePath":"/forged","vaultDir":"/forged"});
        router
            .prepare_companion("companion:tab:predict", &mut local)
            .map_err(|e| e.to_string())?;
        assert_eq!(local["environmentId"], "local");
        assert_eq!(local["projectId"], "p");
        assert_eq!(local["projectRoot"], json!(root));
        assert_eq!(local["statePath"], json!(dir.0.join("statev2.sqlite")));

        let mut remote = json!({
            "environmentId":"remote",
            "threadId":"t",
            "projectId":"p",
            "worktreeId":"remote-w",
            "statePath":"/forged",
            "vaultDir":"/forged"
        });
        router
            .prepare_companion("companion:tab:predict", &mut remote)
            .map_err(|e| e.to_string())?;
        assert_eq!(remote["environmentId"], "remote");
        assert!(remote.get("statePath").is_none() && remote.get("vaultDir").is_none());

        assert!(
            router
                .prepare_companion("companion:tab:predict", &mut json!({}))
                .is_err()
        );
        assert_eq!(
            router
                .prepare_companion(
                    "companion:tab:predict",
                    &mut json!({"threadId":"t","projectId":"other"})
                )
                .err()
                .ok_or("expected project mismatch")?["code"],
            "PROJECT_MISMATCH"
        );
        Ok(())
    }

    #[test]
    fn companion_wiki_compile_route_gate_heavy_and_deadline()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("companion-wiki-compile")?;
        let builtin = dir.0.join("builtin");
        std::fs::create_dir(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        let id = "t3-hub-companion";

        assert!(super::super::is_heavy("companion:wiki:compile"));
        let remaining = super::super::rpc_deadline("companion:wiki:compile")
            .saturating_duration_since(std::time::Instant::now());
        assert!(
            remaining <= std::time::Duration::from_secs(65)
                && remaining > std::time::Duration::from_secs(64),
            "wiki:compile RPC deadline {remaining:?} must be ~65s"
        );
        assert_eq!(
            router.dispatch("companion:wiki:compile", json!({}), false)["code"],
            "PLUGIN_DISABLED"
        );

        router.plugin_host.install(InstallRequest {
            id: Some(id.into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled(id, true)?;

        assert_eq!(
            router
                .prepare_companion("companion:wiki:compile", &mut json!({"remote":true}))
                .err()
                .ok_or("expected remote readonly")?["code"],
            "REMOTE_READONLY"
        );

        let root = dir.0.join("proj");
        std::fs::create_dir(&root)?;
        std::fs::write(dir.0.join("environment-id"), "host")?;
        let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY,workspace_root TEXT,title TEXT,deleted_at TEXT) STRICT;
             CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
             INSERT INTO orchestration_v2_projection_threads VALUES('t','p','fixture','codex','2026-12-10','{}');",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p',?1,'fixture',NULL)",
            [root.to_string_lossy().as_ref()],
        )?;

        let mut local = json!({
            "scope": {"threadId": "t"},
            "mode": "lint",
            "statePath": "/forged",
            "vaultDir": "/forged"
        });
        router
            .prepare_companion("companion:wiki:compile", &mut local)
            .map_err(|e| e.to_string())?;
        assert_eq!(local["environmentId"], "local");
        assert_eq!(local["projectId"], "p");
        assert_eq!(local["projectRoot"], json!(root));
        assert_eq!(local["mode"], "lint");
        assert_eq!(local["statePath"], json!(dir.0.join("statev2.sqlite")));

        let mut remote = json!({
            "environmentId": "remote",
            "threadId": "t",
            "projectId": "p",
            "worktreeId": "remote-w",
        });
        assert_eq!(
            router
                .prepare_companion("companion:wiki:compile", &mut remote)
                .err()
                .ok_or("expected remote readonly")?["code"],
            "REMOTE_READONLY"
        );
        Ok(())
    }

    #[test]
    fn companion_wiki_boundary_set_route_and_remote_readonly()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("companion-wiki-boundary-set")?;
        let builtin = dir.0.join("builtin");
        std::fs::create_dir(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        let id = "t3-hub-companion";

        assert_eq!(
            router.dispatch("companion:wiki:boundarySet", json!({}), false)["code"],
            "PLUGIN_DISABLED"
        );

        router.plugin_host.install(InstallRequest {
            id: Some(id.into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled(id, true)?;

        assert_eq!(
            router
                .prepare_companion(
                    "companion:wiki:boundarySet",
                    &mut json!({"remote": true, "op": "customAdd", "plainText": "禁止越权写入"})
                )
                .err()
                .ok_or("expected remote readonly")?["code"],
            "REMOTE_READONLY"
        );

        let root = dir.0.join("proj");
        std::fs::create_dir(&root)?;
        std::fs::write(dir.0.join("environment-id"), "host")?;
        let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY,workspace_root TEXT,title TEXT,deleted_at TEXT) STRICT;
             CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
             INSERT INTO orchestration_v2_projection_threads VALUES('t','p','fixture','codex','2026-12-10','{}');",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p',?1,'fixture',NULL)",
            [root.to_string_lossy().as_ref()],
        )?;

        let mut local = json!({
            "scope": {"threadId": "t"},
            "op": "customAdd",
            "plainText": "禁止绕过审批流",
            "statePath": "/forged",
            "vaultDir": "/forged"
        });
        router
            .prepare_companion("companion:wiki:boundarySet", &mut local)
            .map_err(|e| e.to_string())?;
        assert_eq!(local["environmentId"], "local");
        assert_eq!(local["projectId"], "p");
        assert_eq!(local["projectRoot"], json!(root));
        assert_eq!(local["op"], "customAdd");
        assert_eq!(local["plainText"], "禁止绕过审批流");
        assert_eq!(local["statePath"], json!(dir.0.join("statev2.sqlite")));
        assert!(local.get("vaultDir").is_none());

        let mut remote_bound = json!({
            "environmentId": "remote",
            "threadId": "t",
            "projectId": "p",
            "worktreeId": "remote-w",
            "op": "confirm",
            "boundaryId": "b1"
        });
        assert_eq!(
            router
                .prepare_companion("companion:wiki:boundarySet", &mut remote_bound)
                .err()
                .ok_or("expected remote readonly on bound branch")?["code"],
            "REMOTE_READONLY"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn companion_fleet_allowlist_dual_remote_readonly_non_heavy_and_sse_publish()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::event_bus::WaitResult;
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::process::{Command, Stdio};
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        let dir = TestDir::new("companion-fleet")?;
        let builtin = dir.0.join("builtin");
        std::fs::create_dir(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        let id = "t3-hub-companion";

        let all_fleet_actions = [
            "companion:fleet:snapshot",
            "companion:fleet:watched",
            "companion:fleet:resolveCard",
            "companion:fleet:setMode",
        ];
        let write_fleet_actions = [
            "companion:fleet:watched",
            "companion:fleet:resolveCard",
            "companion:fleet:setMode",
        ];

        for action in all_fleet_actions {
            assert!(
                !super::super::is_heavy(action),
                "{action} must never consume the heavy RPC pool"
            );
            assert_eq!(
                router.dispatch(action, json!({}), false)["code"],
                "PLUGIN_DISABLED",
                "{action} must respect companion plugin gate"
            );
        }

        router.plugin_host.install(InstallRequest {
            id: Some(id.into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled(id, true)?;

        // Guard 1: pre-check rejects explicit `remote: true` for all 3 write actions.
        for action in write_fleet_actions {
            assert_eq!(
                router
                    .prepare_companion(action, &mut json!({ "remote": true }))
                    .err()
                    .ok_or("expected pre-check REMOTE_READONLY")?["code"],
                "REMOTE_READONLY",
                "pre-check guard failed for {action}"
            );
        }

        let root = dir.0.join("proj");
        std::fs::create_dir(&root)?;
        std::fs::write(dir.0.join("environment-id"), "host")?;
        let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY,workspace_root TEXT,title TEXT,deleted_at TEXT) STRICT;
             CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
             INSERT INTO orchestration_v2_projection_threads VALUES('t','p','fixture','codex','2026-12-10','{}');",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p',?1,'fixture',NULL)",
            [root.to_string_lossy().as_ref()],
        )?;

        // Local allowlist + scope binding for all 4 fleet actions.
        for action in all_fleet_actions {
            let mut local = json!({
                "scope": { "threadId": "t" },
                "statePath": "/forged",
                "vaultDir": "/forged"
            });
            router
                .prepare_companion(action, &mut local)
                .map_err(|e| e.to_string())?;
            assert_eq!(local["environmentId"], "local");
            assert_eq!(local["projectId"], "p");
            assert_eq!(local["projectRoot"], json!(root));
            assert_eq!(local["statePath"], json!(dir.0.join("statev2.sqlite")));
            assert!(local.get("vaultDir").is_none());
        }

        // Guard 2: remote bound environment allows snapshot (stripping local paths)
        // and rejects all 3 write actions with REMOTE_READONLY.
        let mut remote_snap = json!({
            "environmentId": "remote",
            "threadId": "t",
            "projectId": "p",
            "worktreeId": "remote-w",
            "statePath": "/forged",
            "vaultDir": "/forged"
        });
        router
            .prepare_companion("companion:fleet:snapshot", &mut remote_snap)
            .map_err(|e| e.to_string())?;
        assert_eq!(remote_snap["environmentId"], "remote");
        assert!(remote_snap.get("statePath").is_none());
        assert!(remote_snap.get("vaultDir").is_none());

        for action in write_fleet_actions {
            let mut remote_write = json!({
                "environmentId": "remote",
                "threadId": "t",
                "projectId": "p",
                "worktreeId": "remote-w"
            });
            assert_eq!(
                router
                    .prepare_companion(action, &mut remote_write)
                    .err()
                    .ok_or("expected bound-remote REMOTE_READONLY")?["code"],
                "REMOTE_READONLY",
                "remote branch guard failed for {action}"
            );
        }

        // End-to-end dispatch_companion -> EventBus SSE bridge verification.
        let sock_path = router.companion.socket_path().to_path_buf();
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)?;
        let mock_server = std::thread::spawn(move || -> std::io::Result<()> {
            // Serve 5 requests: snapshot (ok), watched (ok), resolveCard (ok),
            // setMode (ok), resolveCard (ok=false).
            for idx in 0..5 {
                let (mut stream, _) = listener.accept()?;
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line)?;
                let req: serde_json::Value = serde_json::from_str(&line)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                let action = req["action"].as_str().unwrap_or_default();
                let body = if idx == 4 {
                    json!({ "ok": false, "code": "NOT_FOUND", "action": action })
                } else {
                    json!({ "ok": true, "action": action })
                };
                let mut out = serde_json::to_vec(&body)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                out.push(b'\n');
                stream.write_all(&out)?;
                stream.flush()?;
            }
            Ok(())
        });

        let dummy_child = Command::new("/bin/sleep")
            .arg("5")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        router.companion.attach_test_child(dummy_child)?;

        let stop = AtomicBool::new(false);
        let initial_cursor = router.event_bus.latest_id();

        let snap_res = router.dispatch(
            "companion:fleet:snapshot",
            json!({ "threadId": "t" }),
            false,
        );
        assert_eq!(snap_res["ok"], true, "{snap_res}");
        assert_eq!(
            router.event_bus.latest_id(),
            initial_cursor,
            "read-only snapshot must not emit companion:fleet-changed"
        );

        for action in write_fleet_actions {
            let before = router.event_bus.latest_id();
            let res = router.dispatch(action, json!({ "threadId": "t" }), false);
            assert_eq!(res["ok"], true, "{action} -> {res}");
            let WaitResult::Events(events) =
                router
                    .event_bus
                    .wait_after(before, &stop, Duration::from_millis(250))
            else {
                return Err(format!("missing SSE event for {action}").into());
            };
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event, "companion:fleet-changed");
            assert_eq!(events[0].data["action"], action);
        }

        let before_fail = router.event_bus.latest_id();
        let fail_res = router.dispatch(
            "companion:fleet:resolveCard",
            json!({ "threadId": "t", "cardId": "missing", "action": "dismiss" }),
            false,
        );
        assert_eq!(fail_res["ok"], false);
        assert_eq!(
            router.event_bus.latest_id(),
            before_fail,
            "failed mutating fleet RPC must not emit companion:fleet-changed"
        );

        router.companion.shutdown();
        let _ = mock_server.join();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn companion_v9_v10_whip_and_work_bus_allowlist_dual_remote_readonly_non_heavy_and_sse_publish()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::event_bus::WaitResult;
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        use std::process::{Command, Stdio};
        use std::sync::atomic::AtomicBool;
        use std::time::Duration;

        let dir = TestDir::new("companion-v9-v10")?;
        let builtin = dir.0.join("builtin");
        std::fs::create_dir(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        let id = "t3-hub-companion";

        let all_new_actions = [
            "companion:fleet:evaluate",
            "companion:fleet:claimDispatch",
            "companion:fleet:reportDispatch",
            "companion:bus:list",
            "companion:bus:enqueue",
            "companion:bus:claim",
            "companion:bus:complete",
        ];
        let write_new_actions = [
            "companion:fleet:evaluate",
            "companion:fleet:claimDispatch",
            "companion:fleet:reportDispatch",
            "companion:bus:enqueue",
            "companion:bus:claim",
            "companion:bus:complete",
        ];

        for action in all_new_actions {
            assert!(
                !super::super::is_heavy(action),
                "{action} must never be classified as heavy"
            );
            assert_eq!(
                router.dispatch(action, json!({}), false)["code"],
                "PLUGIN_DISABLED",
                "{action} must respect companion plugin gate"
            );
        }

        router.plugin_host.install(InstallRequest {
            id: Some(id.into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled(id, true)?;

        // Guard 1: pre-check rejects explicit `remote: true` for all 6 new write actions.
        for action in write_new_actions {
            assert_eq!(
                router
                    .prepare_companion(action, &mut json!({ "remote": true }))
                    .err()
                    .ok_or("expected pre-check REMOTE_READONLY")?["code"],
                "REMOTE_READONLY",
                "pre-check guard failed for {action}"
            );
        }

        let root = dir.0.join("proj");
        std::fs::create_dir(&root)?;
        std::fs::write(dir.0.join("environment-id"), "host")?;
        let db = rusqlite::Connection::open(dir.0.join("statev2.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY,workspace_root TEXT,title TEXT,deleted_at TEXT) STRICT;
             CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT PRIMARY KEY,project_id TEXT,title TEXT,default_provider TEXT,updated_at TEXT,payload_json TEXT) STRICT;
             INSERT INTO orchestration_v2_projection_threads VALUES('t','p','fixture','codex','2026-12-10','{}');",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES ('p',?1,'fixture',NULL)",
            [root.to_string_lossy().as_ref()],
        )?;

        // Local allowlist + `scope` object unwrapping for all 7 new actions.
        for action in all_new_actions {
            let mut local = json!({
                "scope": { "threadId": "t" },
                "statePath": "/forged",
                "vaultDir": "/forged"
            });
            router
                .prepare_companion(action, &mut local)
                .map_err(|e| format!("{action}: {e}"))?;
            assert_eq!(local["environmentId"], "local");
            assert_eq!(local["projectId"], "p");
            assert_eq!(local["projectRoot"], json!(root));
            assert_eq!(local["statePath"], json!(dir.0.join("statev2.sqlite")));
            assert!(local.get("vaultDir").is_none());
        }

        // Guard 2: remote bound environment allows `companion:bus:list` read-only
        // (stripping local paths) and blocks all 6 write actions with REMOTE_READONLY.
        let mut remote_list = json!({
            "environmentId": "remote",
            "threadId": "t",
            "projectId": "p",
            "worktreeId": "remote-w",
            "statePath": "/forged",
            "vaultDir": "/forged"
        });
        router
            .prepare_companion("companion:bus:list", &mut remote_list)
            .map_err(|e| e.to_string())?;
        assert_eq!(remote_list["environmentId"], "remote");
        assert!(remote_list.get("statePath").is_none());
        assert!(remote_list.get("vaultDir").is_none());

        for action in write_new_actions {
            let mut remote_write = json!({
                "environmentId": "remote",
                "threadId": "t",
                "projectId": "p",
                "worktreeId": "remote-w"
            });
            assert_eq!(
                router
                    .prepare_companion(action, &mut remote_write)
                    .err()
                    .ok_or("expected bound-remote REMOTE_READONLY")?["code"],
                "REMOTE_READONLY",
                "remote branch guard failed for {action}"
            );
        }

        // End-to-end dispatch_companion -> EventBus SSE bridge for bus:list + 6 writes + 1 failed write.
        let sock_path = router.companion.socket_path().to_path_buf();
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path)?;
        let mock_server = std::thread::spawn(move || -> std::io::Result<()> {
            // Serve 8 requests: bus:list (ok), 6 writes (ok), 1 failed claimDispatch (ok=false).
            for idx in 0..8 {
                let (mut stream, _) = listener.accept()?;
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line)?;
                let req: serde_json::Value = serde_json::from_str(&line)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                let action = req["action"].as_str().unwrap_or_default();
                let body = if idx == 7 {
                    json!({ "ok": false, "code": "REVISION_CONFLICT", "action": action })
                } else {
                    json!({ "ok": true, "action": action })
                };
                let mut out = serde_json::to_vec(&body)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
                out.push(b'\n');
                stream.write_all(&out)?;
                stream.flush()?;
            }
            Ok(())
        });

        let dummy_child = Command::new("/bin/sleep")
            .arg("5")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        router.companion.attach_test_child(dummy_child)?;

        let stop = AtomicBool::new(false);
        let initial_cursor = router.event_bus.latest_id();

        let list_res = router.dispatch("companion:bus:list", json!({ "threadId": "t" }), false);
        assert_eq!(list_res["ok"], true, "{list_res}");
        assert_eq!(
            router.event_bus.latest_id(),
            initial_cursor,
            "read-only companion:bus:list must not emit companion:fleet-changed"
        );

        for action in write_new_actions {
            let before = router.event_bus.latest_id();
            let res = router.dispatch(action, json!({ "threadId": "t" }), false);
            assert_eq!(res["ok"], true, "{action} -> {res}");
            let WaitResult::Events(events) =
                router
                    .event_bus
                    .wait_after(before, &stop, Duration::from_millis(250))
            else {
                return Err(format!("missing SSE event for {action}").into());
            };
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].event, "companion:fleet-changed");
            assert_eq!(events[0].data["action"], action);
        }

        let before_fail = router.event_bus.latest_id();
        let fail_res = router.dispatch(
            "companion:fleet:claimDispatch",
            json!({ "threadId": "t", "authGeneration": 999 }),
            false,
        );
        assert_eq!(fail_res["ok"], false);
        assert_eq!(
            router.event_bus.latest_id(),
            before_fail,
            "failed write RPC must not emit companion:fleet-changed"
        );

        router.companion.shutdown();
        let _ = mock_server.join();
        Ok(())
    }

    #[test]
    fn companion_memory_promote_rule_remote_readonly_and_allowlisted()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = TestDir::new("promote-rule")?;
        let builtin = dir.0.join("builtin");
        std::fs::create_dir(&builtin)?;
        let (router, _) = make_test_router(&dir.0, &builtin)?;
        let id = "t3-hub-companion";
        router.plugin_host.install(InstallRequest {
            id: Some(id.into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled(id, true)?;
        // promoteRule is a Vault A action: enable t3-hub-memory so the
        // scope-binding assertions below pass the memory plugin gate.
        super::super::tests::write_official_memory_plugin(&builtin)?;
        router.plugin_host.install(InstallRequest {
            id: Some("t3-hub-memory".into()),
            ..Default::default()
        })?;
        router.plugin_host.set_enabled("t3-hub-memory", true)?;

        // Guard 1: explicit `remote: true` pre-check rejects the write.
        assert_eq!(
            router
                .prepare_companion(
                    "companion:memory:promoteRule",
                    &mut json!({"remote": true, "title": "规则", "content": "正文"})
                )
                .err()
                .ok_or("expected pre-check REMOTE_READONLY")?["code"],
            "REMOTE_READONLY"
        );

        // Allowlist: a local (unscoped) payload must not fail as
        // UNKNOWN_ACTION; it proceeds to scope binding and fails there.
        let local_err = router
            .prepare_companion("companion:memory:promoteRule", &mut json!({}))
            .err()
            .ok_or("local promoteRule unexpectedly accepted")?;
        assert_ne!(local_err["code"], "UNKNOWN_ACTION", "{local_err}");
        assert_eq!(local_err["code"], "INVALID_PARAMS", "{local_err}");

        // Guard 2: bound remote environment rejects the write as read-only.
        let mut remote = json!({
            "environmentId": "remote",
            "threadId": "t",
            "projectId": "p",
            "worktreeId": "remote-w"
        });
        assert_eq!(
            router
                .prepare_companion("companion:memory:promoteRule", &mut remote)
                .err()
                .ok_or("expected bound-remote REMOTE_READONLY")?["code"],
            "REMOTE_READONLY"
        );
        Ok(())
    }
}
