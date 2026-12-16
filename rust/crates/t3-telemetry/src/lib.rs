//! Telemetry aggregation, model rate resolution, incremental JSONL/Protobuf readers,
//! and Git Graph / branch diff analysis engine for T3 Hub.

pub mod git_detail;
pub mod git_graph;
pub mod git_remote;
pub mod jsonl_tail;
pub mod protobuf;
pub mod rates;
pub mod store;

pub use git_detail::{CommitDetailResponse, get_commit_detail, is_valid_commit_sha};
pub use git_remote::{build_remote_commit_detail, build_remote_git_graph};

pub use git_graph::{
    ALLOWED_BASE_REFS, BranchDiffDetailRequest, BranchDiffDetailResponse, BranchDiffSummary,
    DEFAULT_GIT_TIMEOUT, DEFAULT_MAX_GIT_STDERR_BYTES, DEFAULT_MAX_GIT_STDOUT_BYTES, DiffAnalysis,
    DiffFileEntry, DiffInsight, DiffStatBucket, DiffStats, FileCategory, GitCommit,
    GitGraphResponse, GitRef, GitRefKind, InsightLocation, NumstatFile, ParentConnection,
    ParentConnectionKind, SwimlaneLayout, WorkingTreeStatus, analyze_commit_diff, build_swimlanes,
    compute_diff_stats, get_branch_diff_detail, get_git_graph, get_git_graph_with_options,
    is_allowed_base_ref, is_test_file_path, normalize_git_diff_path, parse_numstat_lines,
    parse_refs, run_git_bounded,
};
pub use jsonl_tail::{
    IncrementalJsonlTailer, JsonlFormat, ModelDecodeBucket, TailCursorSnapshot, UsageStepSample,
    UsageSummary, parse_iso8601_ms,
};
pub use protobuf::{
    AgyStepMetadata, AgyStepUsage, MAX_PROTO_BYTES, MAX_PROTO_DEPTH, MAX_PROTO_FIELDS, ProtoError,
    ProtoField, ProtoFieldIter, ProtoValue, decode_agy_step_metadata,
    decode_agy_step_metadata_at_depth, decode_proto_fields, decode_proto_nested,
    decode_proto_timestamp_sec, decode_submessage,
};
pub use rates::{
    CatalogModelEntry, ContextRateTier, DEFAULT_DREAM_FALLBACK_RATE, DEFAULT_HUD_FALLBACK_RATE,
    FallbackModelRateRule, HudModelRatesResponse, ModelRate, OfficialRateCatalog, RateCatalogCache,
    RateMode, TokenCost, TokenUsageCounts, compute_token_cost, fallback_model_rate_rules,
    hud_model_rates_response, normalize_model_for_rate, normalize_model_identifier, price_step,
    resolve_fallback_model_rate, resolve_fallback_model_rate_with_rules, resolve_model_rate,
};
pub use store::{
    ProjectSummary, SharedTelemetryAggregator, SubagentSummary, TelemetryAggregator,
    TelemetryPaths, ThreadTelemetrySnapshot, is_safe_telemetry_id, open_readonly_sqlite,
    read_antigravity_conv_db, read_devin_session_db,
};

use t3_protocol::mcp::{ERR_INTERNAL, JsonRpcError, JsonRpcId, JsonRpcResponse};

/// Crate version exported for daemon diagnostics.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Wraps [`hud_model_rates_response`] into a standard JSON-RPC 2.0 envelope for `t3-daemon`.
#[must_use]
pub fn hud_model_rates_rpc_envelope(id: JsonRpcId) -> JsonRpcResponse {
    match serde_json::to_value(hud_model_rates_response()) {
        Ok(val) => JsonRpcResponse::ok(id, val),
        Err(err) => {
            JsonRpcResponse::err(Some(id), JsonRpcError::new(ERR_INTERNAL, err.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_model_rates_rpc_envelope_serializes_expected_contract() {
        let resp = hud_model_rates_rpc_envelope(JsonRpcId::Number(7));
        assert!(resp.error.is_none());
        let result = resp.result;
        assert!(result.is_some());
        if let Some(val) = result {
            assert_eq!(
                val.get("ok").and_then(serde_json::Value::as_bool),
                Some(true)
            );
            let rules = val
                .get("fallbackModelRateRules")
                .and_then(serde_json::Value::as_array);
            assert_eq!(rules.map(Vec::len), Some(11));
        }
    }
}
