//! Persistent JSON-Lines RPC server (`t3-hub memory rpc`) and single-shot
//! `t3-hub memory <subcommand>` CLI entrypoints.

use serde::Serialize;
use serde_json::{Map, Value, json};
use std::io::{BufRead, Write};
use t3_memory::{MemoryVault, rpc};

const MAX_RPC_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RpcResponseEnvelope {
    id: Value,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl RpcResponseEnvelope {
    fn ok(id: Value, result: Value) -> Value {
        serde_json::to_value(Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        })
        .unwrap_or_else(|err| json!({ "id": Value::Null, "ok": false, "error": err.to_string() }))
    }

    fn err(id: Value, error: impl Into<String>) -> Value {
        serde_json::to_value(Self {
            id,
            ok: false,
            result: None,
            error: Some(error.into()),
        })
        .unwrap_or_else(|err| json!({ "id": Value::Null, "ok": false, "error": err.to_string() }))
    }
}

/// Runs the persistent JSON-Lines RPC loop over `reader` and `writer`,
/// reusing a single [`MemoryVault`] (WAL pool + in-memory SIMD `VectorIndex`).
pub fn run_memory_rpc<R: BufRead, W: Write>(
    vault: &MemoryVault,
    mut reader: R,
    mut writer: W,
) -> Result<(), String> {
    let mut line_buf = Vec::new();
    loop {
        line_buf.clear();
        let bytes_read = read_line_limited(&mut reader, &mut line_buf, MAX_RPC_LINE_BYTES)?;
        if bytes_read == 0 {
            break;
        }
        let line = match std::str::from_utf8(&line_buf) {
            Ok(s) => s.trim(),
            Err(err) => {
                write_jsonl(
                    &mut writer,
                    &json!({ "id": Value::Null, "ok": false, "error": format!("invalid UTF-8: {err}") }),
                )?;
                continue;
            }
        };
        if line.is_empty() {
            continue;
        }

        let response = handle_rpc_line(vault, line);
        write_jsonl(&mut writer, &response)?;
    }
    Ok(())
}

/// Parses and dispatches a single JSON-Lines RPC request string.
#[must_use]
pub fn handle_rpc_line(vault: &MemoryVault, line: &str) -> Value {
    let raw: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => {
            return json!({
                "id": Value::Null,
                "ok": false,
                "error": format!("invalid JSON request: {err}"),
            });
        }
    };

    let Some(obj) = raw.as_object() else {
        return json!({
            "id": Value::Null,
            "ok": false,
            "error": "RPC request must be a JSON object",
        });
    };

    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json!({
            "id": id,
            "ok": false,
            "error": "RPC request missing non-empty 'method'",
        });
    };

    let params = match obj.get("params") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => {
            return json!({
                "id": id,
                "ok": false,
                "error": "RPC 'params' must be a JSON object",
            });
        }
    };

    match dispatch_rpc_method(vault, method, &params) {
        Ok(result) => RpcResponseEnvelope::ok(id, result),
        Err(err) => RpcResponseEnvelope::err(id, err),
    }
}

/// Dispatches an RPC `method` against `vault`.
///
/// Returns `Ok(Value)` for all known methods (domain rejections such as secret
/// detection or `_global` scope are returned as `{ "ok": false, "error": ... }`
/// matching `src/memory-vault.cjs` semantics). Returns `Err(String)` only for
/// unknown RPC methods or protocol-level framing failures.
pub fn dispatch_rpc_method(
    vault: &MemoryVault,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    match method {
        "ping" => Ok(json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "indexedVectors": vault.indexed_vector_count(),
            "vaultDir": vault.vault_dir().to_string_lossy(),
        })),
        "listMemories" => Ok(rpc::rpc_list_memories(vault, params, method, false)),
        "saveMemory" => Ok(rpc::rpc_save_memory(vault, params, method)),
        "rollbackMemory" => Ok(rpc::rpc_rollback_memory(vault, params, method)),
        "deleteMemory" => Ok(rpc::rpc_delete_memory(vault, params, method)),
        "consolidateMemories" => Ok(rpc::rpc_consolidate_memories(vault, params, method)),
        "exportSpec" | "memory_export_spec" => Ok(rpc::rpc_export_spec(vault, params)),
        "candidateReview" | "memory_candidate_review" => {
            Ok(rpc::rpc_candidate_review(vault, params))
        }
        "getOverview" => Ok(rpc::rpc_get_overview(vault, params)),
        "getMemoryHealth" => Ok(rpc::rpc_get_memory_health(vault, params, method)),
        "getVectorStats" => Ok(rpc::rpc_get_vector_stats(vault, params)),
        "reindexVectors" => Ok(rpc::rpc_reindex_vectors(vault, params, method)),
        "syncFromMarkdownIfChanged" => Ok(rpc::rpc_sync_from_markdown(vault, params)),
        "buildProjectMicroIndex" => Ok(rpc::rpc_build_micro_index(vault, params, method)),
        other => Err(format!("unknown RPC method: {other}")),
    }
}

/// Executes a single-shot `t3-hub memory <subcmd>` CLI command and returns JSON.
pub fn run_memory_oneshot(
    vault: &MemoryVault,
    subcmd: &str,
    args: &[String],
) -> Result<Value, String> {
    let mut project_root: Option<String> = None;
    let mut project_slug: Option<String> = None;
    let mut query: Option<String> = None;
    let mut module: Option<String> = None;
    let mut scope: Option<String> = None;
    let mut scope_filter: Option<String> = None;
    let mut id: Option<String> = None;
    let mut supersedes_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut content: Option<String> = None;
    let mut kind: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut limit: Option<u64> = None;
    let mut stale_days: Option<u64> = None;
    let mut ceiling: Option<u64> = None;
    let mut revision_id: Option<String> = None;
    let mut target_version: Option<u64> = None;
    let mut auto_evolve = true;
    let mut dry_run = true;
    let mut params = Map::new();
    let mut reject_protected_supersedes = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--project-root" | "--project" => {
                project_root = Some(next_flag_val(args, &mut i, arg)?);
            }
            "--project-slug" => {
                project_slug = Some(next_flag_val(args, &mut i, "--project-slug")?);
            }
            "--query" | "-q" => {
                query = Some(next_flag_val(args, &mut i, "--query")?);
            }
            "--module" | "-m" => {
                module = Some(next_flag_val(args, &mut i, "--module")?);
            }
            "--scope" => {
                scope = Some(next_flag_val(args, &mut i, "--scope")?);
            }
            "--scope-filter" => {
                scope_filter = Some(next_flag_val(args, &mut i, "--scope-filter")?);
            }
            "--id" => {
                id = Some(next_flag_val(args, &mut i, "--id")?);
            }
            "--supersedes-id" | "--supersedes" => {
                supersedes_id = Some(next_flag_val(args, &mut i, arg)?);
            }
            "--title" => {
                title = Some(next_flag_val(args, &mut i, "--title")?);
            }
            "--content" => {
                content = Some(next_flag_val(args, &mut i, "--content")?);
            }
            "--kind" => {
                kind = Some(next_flag_val(args, &mut i, "--kind")?);
            }
            "--agent" => {
                agent = Some(next_flag_val(args, &mut i, "--agent")?);
            }
            "--tag" => {
                tags.push(next_flag_val(args, &mut i, "--tag")?);
            }
            "--tags" => {
                let raw = next_flag_val(args, &mut i, "--tags")?;
                for t in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    tags.push(t.to_owned());
                }
            }
            "--apply" => dry_run = false,
            "--subsystem" | "--action" => {
                params.insert(
                    arg[2..].into(),
                    Value::String(next_flag_val(args, &mut i, arg)?),
                );
            }
            "--max-depth" => {
                params.insert(
                    "maxDepth".into(),
                    Value::from(
                        next_flag_val(args, &mut i, arg)?
                            .parse::<u8>()
                            .map_err(|_| "invalid depth")?,
                    ),
                );
            }
            "--include-candidates" => {
                params.insert("includeCandidates".into(), Value::Bool(true));
            }
            "--include-history" => {
                params.insert("includeHistory".into(), Value::Bool(true));
            }
            "--include-transitive" => {
                params.insert("includeTransitive".into(), Value::Bool(true));
            }
            "--dry-run" => {
                dry_run = true;
            }
            "--reject-protected-supersedes" => {
                reject_protected_supersedes = true;
            }
            "--json" => {}
            "--limit" => {
                let raw = next_flag_val(args, &mut i, "--limit")?;
                limit = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid --limit: {raw}"))?,
                );
            }
            "--stale-days" => {
                let raw = next_flag_val(args, &mut i, "--stale-days")?;
                stale_days = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid --stale-days: {raw}"))?,
                );
            }
            "--ceiling" => {
                let raw = next_flag_val(args, &mut i, "--ceiling")?;
                ceiling = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid --ceiling: {raw}"))?,
                );
            }
            "--revision-id" => {
                revision_id = Some(next_flag_val(args, &mut i, "--revision-id")?);
            }
            "--target-version" => {
                let raw = next_flag_val(args, &mut i, "--target-version")?;
                target_version = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid --target-version: {raw}"))?,
                );
            }
            "--no-auto-evolve" => {
                auto_evolve = false;
            }
            "--vault-dir" | "--vault" | "--embed-url" => {
                // Already parsed by caller; skip flag + value if present.
                let _ = next_flag_val(args, &mut i, arg)?;
            }
            other => {
                return Err(format!("unknown argument for memory {subcmd}: {other}"));
            }
        }
        i += 1;
    }

    if project_root.is_none() {
        project_root = std::env::var("T3_PROJECT_ROOT")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            });
    }

    if let Some(v) = project_root {
        params.insert("projectRoot".to_owned(), Value::String(v));
    }
    if let Some(v) = project_slug {
        params.insert("projectSlug".to_owned(), Value::String(v));
    }

    match subcmd {
        "export-spec" => dispatch_rpc_method(vault, "exportSpec", &Value::Object(params)),
        "candidate-review" => {
            if let Some(id) = id {
                params.insert("id".into(), Value::String(id));
            }
            dispatch_rpc_method(vault, "candidateReview", &Value::Object(params))
        }
        "search" => {
            if let Some(v) = query {
                params.insert("query".to_owned(), Value::String(v));
            }
            if let Some(v) = module {
                params.insert("module".to_owned(), Value::String(v));
            }
            if let Some(v) = scope {
                params.insert("scope".to_owned(), Value::String(v));
            }
            if let Some(v) = scope_filter {
                params.insert("scopeFilter".to_owned(), Value::String(v));
            }
            if let Some(v) = id {
                params.insert("id".to_owned(), Value::String(v));
            }
            if let Some(v) = limit {
                params.insert("limit".to_owned(), Value::from(v));
            }
            dispatch_rpc_method(vault, "listMemories", &Value::Object(params))
        }
        "save" => {
            params.insert("title".to_owned(), Value::String(title.unwrap_or_default()));
            params.insert(
                "content".to_owned(),
                Value::String(content.unwrap_or_default()),
            );
            params.insert("autoEvolve".to_owned(), Value::Bool(auto_evolve));
            if let Some(v) = module {
                params.insert("module".to_owned(), Value::String(v));
            }
            if let Some(v) = kind {
                params.insert("kind".to_owned(), Value::String(v));
            }
            if let Some(v) = agent {
                params.insert("agent".to_owned(), Value::String(v));
            }
            if !tags.is_empty() {
                params.insert(
                    "tags".to_owned(),
                    Value::Array(tags.into_iter().map(Value::String).collect()),
                );
            }
            if let Some(v) = scope {
                params.insert("scope".to_owned(), Value::String(v));
            }
            if let Some(v) = id {
                params.insert("id".to_owned(), Value::String(v));
            }
            if let Some(v) = supersedes_id {
                params.insert("supersedesId".to_owned(), Value::String(v));
            }
            if reject_protected_supersedes {
                params.insert("rejectProtectedSupersedes".to_owned(), Value::Bool(true));
            }
            dispatch_rpc_method(vault, "saveMemory", &Value::Object(params))
        }
        "consolidate" => {
            params.insert("dryRun".to_owned(), Value::Bool(dry_run));
            if let Some(v) = scope {
                params.insert("scope".to_owned(), Value::String(v));
            }
            if let Some(v) = scope_filter {
                params.insert("scopeFilter".to_owned(), Value::String(v));
            }
            dispatch_rpc_method(vault, "consolidateMemories", &Value::Object(params))
        }
        "overview" => dispatch_rpc_method(vault, "getOverview", &Value::Object(params)),
        "health" => {
            if let Some(v) = stale_days {
                params.insert("staleDays".to_owned(), Value::from(v));
            }
            if let Some(v) = ceiling {
                params.insert("ceiling".to_owned(), Value::from(v));
            }
            dispatch_rpc_method(vault, "getMemoryHealth", &Value::Object(params))
        }
        "vector-stats" => dispatch_rpc_method(vault, "getVectorStats", &Value::Object(params)),
        "delete" => {
            params.insert("id".to_owned(), Value::String(id.unwrap_or_default()));
            dispatch_rpc_method(vault, "deleteMemory", &Value::Object(params))
        }
        "rollback" => {
            params.insert("id".to_owned(), Value::String(id.unwrap_or_default()));
            if let Some(v) = revision_id {
                params.insert("revisionId".to_owned(), Value::String(v));
            }
            if let Some(v) = target_version {
                params.insert("targetVersion".to_owned(), Value::from(v));
            }
            dispatch_rpc_method(vault, "rollbackMemory", &Value::Object(params))
        }
        other => Err(format!("unknown memory subcommand: {other}")),
    }
}

fn next_flag_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn read_line_limited<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize, String> {
    loop {
        let available = reader
            .fill_buf()
            .map_err(|err| format!("failed reading RPC stdin: {err}"))?;
        if available.is_empty() {
            return Ok(out.len());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                return Err(format!("RPC request line exceeded {max_bytes} bytes"));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(out.len());
        }
        let len = available.len();
        if out.len().saturating_add(len) > max_bytes {
            return Err(format!("RPC request line exceeded {max_bytes} bytes"));
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

fn write_jsonl<W: Write>(writer: &mut W, value: &Value) -> Result<(), String> {
    let encoded = serde_json::to_string(value)
        .map_err(|err| format!("failed to serialize RPC response: {err}"))?;
    writer
        .write_all(encoded.as_bytes())
        .map_err(|err| format!("failed writing RPC stdout: {err}"))?;
    writer
        .write_all(b"\n")
        .map_err(|err| format!("failed writing RPC newline: {err}"))?;
    writer
        .flush()
        .map_err(|err| format!("failed flushing RPC stdout: {err}"))?;
    Ok(())
}
