//! Regression tests validating real production `t3-daemon` wire JSON payloads
//! (`telemetry:thread` and `hub:getContext`) against exported JSON Schema Draft 2020-12
//! and TypeScript contracts.

use serde_json::{Map, Value, json};
use t3_protocol::hud::{HudHubContextResponse, HudThreadStatsResponse, RawThreadTelemetrySnapshot};
use t3_protocol::ts_export::{export_json_schema, export_typescript};

fn matches_json_type(val: &Value, expected: &str) -> bool {
    match expected {
        "null" => val.is_null(),
        "boolean" => val.is_boolean(),
        "string" => val.is_string(),
        "integer" => val.is_i64() || val.is_u64(),
        "number" => val.is_number(),
        "array" => val.is_array(),
        "object" => val.is_object(),
        _ => false,
    }
}

fn validate_schema_node(
    val: &Value,
    node: &Value,
    defs: &Map<String, Value>,
    path: &str,
) -> Result<(), String> {
    if let Some(ref_uri) = node.get("$ref").and_then(Value::as_str) {
        let def_name = ref_uri
            .strip_prefix("#/$defs/")
            .ok_or_else(|| format!("{path}: unsupported $ref '{ref_uri}'"))?;
        let target = defs
            .get(def_name)
            .ok_or_else(|| format!("{path}: unresolved $ref '{def_name}'"))?;
        return validate_schema_node(val, target, defs, path);
    }

    if let Some(branches) = node.get("anyOf").and_then(Value::as_array) {
        let mut errors = Vec::new();
        for branch in branches {
            match validate_schema_node(val, branch, defs, path) {
                Ok(()) => return Ok(()),
                Err(e) => errors.push(e),
            }
        }
        return Err(format!(
            "{path}: value {val} matched none of anyOf branches: {}",
            errors.join("; ")
        ));
    }

    if let Some(allowed_enum) = node.get("enum").and_then(Value::as_array)
        && !allowed_enum.contains(val)
    {
        return Err(format!("{path}: value {val} not in enum {allowed_enum:?}"));
    }

    if let Some(ty) = node.get("type") {
        let ok = match ty {
            Value::String(s) => matches_json_type(val, s),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .any(|s| matches_json_type(val, s)),
            _ => false,
        };
        if !ok {
            return Err(format!(
                "{path}: value {val} does not match expected JSON Schema type {ty}"
            ));
        }
    }

    if let Some(obj) = val.as_object() {
        if let Some(required) = node.get("required").and_then(Value::as_array) {
            for req_key in required {
                let key = req_key
                    .as_str()
                    .ok_or_else(|| format!("{path}: non-string required entry"))?;
                if !obj.contains_key(key) {
                    return Err(format!("{path}: missing required property '{key}'"));
                }
            }
        }
        let props = node.get("properties").and_then(Value::as_object);
        let addl = node.get("additionalProperties");
        for (k, v) in obj {
            let child_path = format!("{path}.{k}");
            if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                validate_schema_node(v, prop_schema, defs, &child_path)?;
            } else {
                match addl {
                    Some(Value::Bool(false)) => {
                        return Err(format!(
                            "{path}: unexpected additional property '{k}' rejected"
                        ));
                    }
                    Some(Value::Object(_)) => {
                        if let Some(addl_schema) = addl {
                            validate_schema_node(v, addl_schema, defs, &child_path)?;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(arr) = val.as_array()
        && let Some(item_schema) = node.get("items")
    {
        for (idx, item) in arr.iter().enumerate() {
            validate_schema_node(item, item_schema, defs, &format!("{path}[{idx}]"))?;
        }
    }

    Ok(())
}

fn action_response_schema<'a>(
    schema: &'a Value,
    action: &str,
) -> Result<(&'a Value, &'a Map<String, Value>), String> {
    let defs = schema
        .get("$defs")
        .and_then(Value::as_object)
        .ok_or_else(|| "schema missing $defs".to_owned())?;
    let resp_node = defs
        .get("HubRpcActionMap")
        .and_then(|m| m.get("properties"))
        .and_then(|p| p.get(action))
        .and_then(|a| a.get("properties"))
        .and_then(|p| p.get("response"))
        .ok_or_else(|| format!("schema missing HubRpcActionMap[{action}].response"))?;
    Ok((resp_node, defs))
}

#[test]
fn protocol_telemetry_thread_raw_wire_payload_matches_schema_and_ts() -> Result<(), String> {
    let ts = export_typescript();
    assert!(
        ts.contains(
            "\"telemetry:thread\": { request: HudThreadStatsRequest; response: RawThreadTelemetrySnapshot };"
        ),
        "HubRpcActionMap['telemetry:thread'] must map to RawThreadTelemetrySnapshot"
    );
    assert!(
        ts.contains("export interface RawThreadTelemetrySnapshot {"),
        "TypeScript export must include RawThreadTelemetrySnapshot"
    );
    assert!(
        ts.contains("export interface HudThreadStatsResponse {"),
        "TypeScript export must retain normalized HudThreadStatsResponse for bridge consumers"
    );

    let schema = export_json_schema();
    let (resp_ref, defs) = action_response_schema(&schema, "telemetry:thread")?;
    assert_eq!(
        resp_ref.get("$ref").and_then(Value::as_str),
        Some("#/$defs/RawThreadTelemetrySnapshot")
    );

    // Real flat payload matching t3-telemetry::ThreadTelemetrySnapshot / router::handle_telemetry_thread.
    let raw_populated: Value = serde_json::from_str(
        r#"{
            "ok": true,
            "threadId": "thr-live-001",
            "projectId": "proj-1",
            "projectTitle": "t3-code-hud",
            "repoPath": "/tmp/workspace/t3-code-hud",
            "branch": "main",
            "title": "Fix protocol contracts",
            "source": "native",
            "provider": "antigravity",
            "model": "gemini-4-neon",
            "isRunning": true,
            "activeTurnIds": ["provider-turn", "native-turn"],
            "activeTurnId": "provider-turn",
            "runningWithoutActiveTurn": false,
            "prevTurnRate": 0.45,
            "prevDecodeTps": 70.5,
            "currentTurnEstimateTps": 65.2,
            "taskRuntime": {
                "isRunning": true, "mainRunning": true, "activeSubagentCount": 0,
                "startedAtMs": 10000, "completedAtMs": null, "elapsedMs": 6000
            },
            "turnCount": 4,
            "stepCount": 9,
            "uncached": 1200,
            "cached": 48000,
            "cacheWrite": 300,
            "input": 49500,
            "output": 2100,
            "reasoning": 600,
            "usd": 0.1425,
            "savedUsd": 0.412,
            "sessionCacheRate": 0.969,
            "turnCacheRate": 0.981,
            "lastCallCacheRate": 0.985,
            "tokPerSec": 74.2,
            "lastDecodeTps": 78.5,
            "e2eTokPerSec": 52.1,
            "byModelSpeed": { "gemini-4-neon": 74.2 },
            "contextUsed": 51600,
            "contextCleared": false,
            "contextUpdatedMs": 1730000000123,
            "contextMax": 1048576,
            "contextMaxSource": "catalog",
            "subagentCount": 1,
            "subagentUsd": 0.02,
            "subagentSavedUsd": 0.05,
            "subagentInput": 8000,
            "subagentCached": 6000,
            "subagentOutput": 400,
            "subagentReasoning": 100,
            "combinedUsd": 0.1625,
            "combinedSavedUsd": 0.462,
            "combinedTokens": 60000,
            "subagents": [
                {
                    "subagentId": "sub-1",
                    "runId": "run-1",
                    "childThreadId": "thr-child-1",
                    "driver": "muse",
                    "status": "completed",
                    "startedAt": "2026-12-10T10:00:00Z",
                    "completedAt": "2026-12-10T10:01:00Z"
                }
            ]
        }"#,
    )
    .map_err(|e| format!("invalid raw_populated JSON fixture: {e}"))?;

    let parsed: RawThreadTelemetrySnapshot = serde_json::from_value(raw_populated.clone())
        .map_err(|e| format!("failed to deserialize RawThreadTelemetrySnapshot: {e}"))?;
    let roundtrip = serde_json::to_value(&parsed).map_err(|e| e.to_string())?;
    assert_eq!(roundtrip, raw_populated);
    validate_schema_node(&raw_populated, resp_ref, defs, "telemetry:thread.populated")?;

    // Real empty snapshot emitted by ThreadTelemetrySnapshot::empty().
    let raw_empty: Value = serde_json::from_str(
        r#"{
            "ok": false,
            "threadId": null,
            "projectId": null,
            "projectTitle": null,
            "repoPath": null,
            "branch": null,
            "title": null,
            "source": "empty",
            "provider": null,
            "model": null,
            "isRunning": false,
            "taskRuntime": {
                "isRunning": false, "mainRunning": false, "activeSubagentCount": 0,
                "startedAtMs": null, "completedAtMs": null, "elapsedMs": null
            },
            "turnCount": 0,
            "stepCount": 0,
            "uncached": 0,
            "cached": 0,
            "cacheWrite": 0,
            "input": 0,
            "output": 0,
            "reasoning": 0,
            "usd": 0.0,
            "savedUsd": 0.0,
            "sessionCacheRate": null,
            "turnCacheRate": null,
            "lastCallCacheRate": null,
            "tokPerSec": null,
            "lastDecodeTps": null,
            "e2eTokPerSec": null,
            "byModelSpeed": {},
            "contextUsed": null,
            "contextCleared": false,
            "contextUpdatedMs": null,
            "contextMax": null,
            "contextMaxSource": null,
            "subagentCount": 0,
            "subagentUsd": 0.0,
            "subagentSavedUsd": 0.0,
            "subagentInput": 0,
            "subagentCached": 0,
            "subagentOutput": 0,
            "subagentReasoning": 0,
            "combinedUsd": 0.0,
            "combinedSavedUsd": 0.0,
            "combinedTokens": 0,
            "subagents": []
        }"#,
    )
    .map_err(|e| format!("invalid raw_empty JSON fixture: {e}"))?;
    let empty: RawThreadTelemetrySnapshot = serde_json::from_value(raw_empty.clone())
        .map_err(|e| format!("failed to deserialize empty RawThreadTelemetrySnapshot: {e}"))?;
    assert!(empty.active_turn_ids.is_empty() && empty.active_turn_id.is_none());
    assert!(!empty.running_without_active_turn);
    assert_eq!(
        (
            empty.prev_turn_rate,
            empty.prev_decode_tps,
            empty.current_turn_estimate_tps
        ),
        (None, None, None)
    );
    validate_schema_node(&raw_empty, resp_ref, defs, "telemetry:thread.empty")?;

    // Normalized HUD renderer payload must validate against HudThreadStatsResponse,
    // and must NOT silently pass RawThreadTelemetrySnapshot.
    let normalized_val =
        serde_json::to_value(HudThreadStatsResponse::default()).map_err(|e| e.to_string())?;
    let normalized_ref = json!({ "$ref": "#/$defs/HudThreadStatsResponse" });
    validate_schema_node(&normalized_val, &normalized_ref, defs, "hudThreadStats")?;
    assert!(
        validate_schema_node(&normalized_val, resp_ref, defs, "telemetry:thread.wrong").is_err(),
        "normalized HudThreadStatsResponse must not match raw telemetry:thread schema"
    );
    Ok(())
}

#[test]
fn protocol_hub_get_context_new_session_nulls_match_schema_and_ts() -> Result<(), String> {
    let ts = export_typescript();
    let nullable_fields = [
        "threadId",
        "environmentId",
        "localEnvironmentId",
        "projectId",
        "projectRoot",
        "projectSlug",
        "projectTitle",
        "activeProvider",
        "activeModel",
    ];
    for field in nullable_fields {
        let expected_line = format!("  {field}?: string | null;");
        assert!(
            ts.contains(&expected_line),
            "HudHubContextResponse TS export missing nullable declaration: {expected_line}"
        );
    }

    let schema = export_json_schema();
    let (resp_ref, defs) = action_response_schema(&schema, "hub:getContext")?;
    let ctx_props = defs
        .get("HudHubContextResponse")
        .and_then(|d| d.get("properties"))
        .and_then(Value::as_object)
        .ok_or_else(|| "missing HudHubContextResponse.properties".to_owned())?;
    for field in nullable_fields {
        assert_eq!(
            ctx_props.get(field),
            Some(&json!({ "type": ["string", "null"] })),
            "HudHubContextResponse.{field} JSON Schema must allow [\"string\", \"null\"]"
        );
    }

    // 1. Real draft/new session success from t3-daemon::context::build_context_success (line 233).
    let draft_session_payload = json!({
        "ok": true,
        "threadId": "__NEW__",
        "environmentId": null,
        "isRemote": false,
        "projectId": null,
        "projectRoot": "/tmp/workspace-app",
        "projectSlug": "workspace-app-1234",
        "projectTitle": "workspace-app",
        "activeProvider": null,
        "activeModel": null,
        "counts": {
            "activePlugins": 0,
            "activeSkills": 0,
            "activeMcps": 0,
            "activeHooks": 0,
            "projectMemories": 3,
            "subagents": 0
        },
        "draftProjectVerified": true
    });
    let parsed_draft: HudHubContextResponse = serde_json::from_value(draft_session_payload.clone())
        .map_err(|e| format!("failed to deserialize draft HudHubContextResponse: {e}"))?;
    assert!(parsed_draft.ok);
    assert_eq!(parsed_draft.active_provider, None);
    assert_eq!(parsed_draft.active_model, None);
    assert_eq!(parsed_draft.environment_id, None);
    assert_eq!(parsed_draft.project_id, None);
    validate_schema_node(
        &draft_session_payload,
        resp_ref,
        defs,
        "hub:getContext.draft",
    )?;

    // 2. All nullable string fields explicitly null (e.g. unbound fresh session).
    let all_null_payload = json!({
        "ok": true,
        "threadId": null,
        "environmentId": null,
        "localEnvironmentId": null,
        "isRemote": false,
        "projectId": null,
        "projectRoot": null,
        "projectSlug": null,
        "projectTitle": null,
        "activeProvider": null,
        "activeModel": null
    });
    let _: HudHubContextResponse = serde_json::from_value(all_null_payload.clone())
        .map_err(|e| format!("failed to deserialize all-null HudHubContextResponse: {e}"))?;
    validate_schema_node(&all_null_payload, resp_ref, defs, "hub:getContext.allNull")?;

    // 3. Remote environment mismatch from context.rs:64 (localEnvironmentId = null).
    let remote_mismatch = json!({
        "ok": false,
        "isRemote": true,
        "environmentId": "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
        "localEnvironmentId": null,
        "error": "无法确认当前运行环境，请切回本机工作区"
    });
    let _: HudHubContextResponse = serde_json::from_value(remote_mismatch.clone())
        .map_err(|e| format!("failed to deserialize remote HudHubContextResponse: {e}"))?;
    validate_schema_node(&remote_mismatch, resp_ref, defs, "hub:getContext.remote")?;

    // 4. Negative check: non-string/non-null activeProvider must still be rejected.
    let invalid_type = json!({
        "ok": true,
        "isRemote": false,
        "activeProvider": 42
    });
    assert!(
        validate_schema_node(&invalid_type, resp_ref, defs, "hub:getContext.invalid").is_err(),
        "non-string non-null activeProvider must be rejected by schema"
    );
    Ok(())
}
