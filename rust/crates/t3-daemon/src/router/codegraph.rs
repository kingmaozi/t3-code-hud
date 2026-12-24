//! CodeGraph health / incremental-refresh RPC handlers for [`super::HubRouter`].
//!
//! Both actions are strictly local: the payload first passes
//! `bind_local_request`, and any remote marker (`remote` / `isRemote`, or a
//! non-local route environment rejected by the binder) fails closed with
//! `REMOTE_READONLY`. `codegraph:health` only opens the index store read-only
//! (zero writes, zero locks); `codegraph:refresh` is the sole writer and runs
//! the incremental Lazy Sync before returning the same snapshot shape.

use super::{HubRouter, err_json, non_empty_str};
use serde_json::{Value, json};
use std::path::Path;
use t3_core::VerifiedProjectIdentity;

const REMOTE_CODEGRAPH_ERROR: &str = "Remote codegraph is read-only";

impl HubRouter {
    pub(super) fn handle_codegraph_health(&self, payload: &Value) -> Value {
        self.codegraph_snapshot(payload, false)
    }

    pub(super) fn handle_codegraph_refresh(&self, payload: &Value) -> Value {
        self.codegraph_snapshot(payload, true)
    }

    fn codegraph_snapshot(&self, payload: &Value, refresh: bool) -> Value {
        let action = if refresh {
            "codegraph:refresh"
        } else {
            "codegraph:health"
        };
        let mut p = payload.clone();
        if p["remote"] == true || p["isRemote"] == true {
            return err_json("REMOTE_READONLY", REMOTE_CODEGRAPH_ERROR);
        }
        if let Err(err) = self.bind_local_request(action, &mut p) {
            if err["isRemote"] == true {
                return err_json("REMOTE_READONLY", REMOTE_CODEGRAPH_ERROR);
            }
            return err;
        }
        if p["remote"] == true || p["isRemote"] == true {
            return err_json("REMOTE_READONLY", REMOTE_CODEGRAPH_ERROR);
        }
        let Some(project_root) = non_empty_str(&p, "projectRoot") else {
            return err_json("INVALID_PARAMS", "valid absolute projectRoot required");
        };
        let identity = match VerifiedProjectIdentity::bind(Path::new(project_root)) {
            Ok(identity) => identity,
            Err(err) => return err_json("INVALID_PARAMS", err.to_string()),
        };

        if refresh {
            match t3_codegraph::CodeGraph::open_or_sync(&self.hub_dir, &identity) {
                Ok((store, sync)) => {
                    let sync_stats = match serde_json::to_value(&sync) {
                        Ok(value) => value,
                        Err(err) => {
                            return err_json(
                                "CODEGRAPH_ERROR",
                                format!("failed to serialize sync stats: {err}"),
                            );
                        }
                    };
                    let mut response = self.codegraph_response(&store);
                    if response["ok"] == true
                        && let Some(fields) = response.as_object_mut()
                    {
                        fields.insert("syncStats".to_owned(), sync_stats);
                    }
                    response
                }
                Err(err) => err_json("CODEGRAPH_ERROR", err.to_string()),
            }
        } else {
            match t3_codegraph::CodeGraph::open_readonly_offline(&self.hub_dir, &identity) {
                Ok(None) => json!({
                    "ok": true,
                    "indexed": false,
                    "status": Value::Null,
                    "bloat": Value::Null,
                    "topModules": [],
                }),
                Ok(Some(store)) => self.codegraph_response(&store),
                Err(err) => err_json("CODEGRAPH_ERROR", err.to_string()),
            }
        }
    }

    fn codegraph_response(&self, store: &t3_codegraph::CodeGraph) -> Value {
        let status = match store.status() {
            Ok(status) => match serde_json::to_value(&status) {
                Ok(value) => value,
                Err(err) => {
                    return err_json(
                        "CODEGRAPH_ERROR",
                        format!("failed to serialize codegraph status: {err}"),
                    );
                }
            },
            Err(err) => return err_json("CODEGRAPH_ERROR", err.to_string()),
        };
        let mut bloat = match store.bloat_signals() {
            Ok(report) => match serde_json::to_value(&report) {
                Ok(value) => value,
                Err(err) => {
                    return err_json(
                        "CODEGRAPH_ERROR",
                        format!("failed to serialize bloat report: {err}"),
                    );
                }
            },
            Err(err) => return err_json("CODEGRAPH_ERROR", err.to_string()),
        };
        truncate_bloat_arrays(&mut bloat);
        let top_modules = match store.project_skeleton(12, 6) {
            Ok(skeleton) => match serde_json::to_value(&skeleton.top_modules) {
                Ok(value) => value,
                Err(err) => {
                    return err_json(
                        "CODEGRAPH_ERROR",
                        format!("failed to serialize top modules: {err}"),
                    );
                }
            },
            Err(err) => return err_json("CODEGRAPH_ERROR", err.to_string()),
        };

        json!({
            "ok": true,
            "indexed": true,
            "status": status,
            "bloat": bloat,
            "topModules": top_modules,
        })
    }
}

/// Caps every bloat signal list at 20 entries so a pathological index can
/// never inflate the RPC payload (the store itself already bounds most lists).
fn truncate_bloat_arrays(bloat: &mut Value) {
    let Some(fields) = bloat.as_object_mut() else {
        return;
    };
    for key in [
        "oversizedFiles",
        "oversizedFunctions",
        "oversizedSymbols",
        "highParamFunctions",
        "duplicateWheels",
        "moduleCycles",
        "cycles",
    ] {
        if let Some(Value::Array(items)) = fields.get_mut(key) {
            items.truncate(20);
        }
    }
}
