//! Decoupled backend abstraction traits for T3 Hub MCP tools and silent recall hooks.
//!
//! Keeping storage, plan board, and skill reader behind small object-safe traits
//! allows `t3-mcp` to compile independently of SQLite/runtime crates and be tested
//! with in-memory mocks in milliseconds.
//!
//! Every project-scoped operation accepts an already-verified
//! [`VerifiedProjectIdentity`] so downstream storage never re-parses or drifts
//! from the server's pinned project + worktree binding.

use serde_json::Value;
use t3_core::{T3Result, VerifiedProjectIdentity};
use t3_protocol::memory::{
    ConsolidateRequest, RollbackRequest, RollbackResponse, SaveRequest, SearchDetailedResponse,
    SearchRequest, SearchResponse,
};

/// Project-scoped Memory Vault operations exposed to MCP tools and read-only hooks.
pub trait MemoryBackend {
    /// Reports vault status and diagnostics for the bound project `identity`.
    fn status(&self, identity: &VerifiedProjectIdentity) -> T3Result<Value>;

    /// Searches or lists project memories within the bound project `identity`.
    fn search(&self, identity: &VerifiedProjectIdentity, req: &SearchRequest) -> SearchResponse;

    /// Preserve optional code-anchor warnings in MCP search results.
    fn search_detailed(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> SearchDetailedResponse {
        SearchDetailedResponse {
            response: self.search(identity, req),
            drift_warnings: Default::default(),
        }
    }

    /// Fetch protected rules independently of the recent-memory window.
    fn session_start(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &SearchRequest,
    ) -> SearchResponse {
        self.search(identity, req)
    }

    /// Reads full detail (including revision history) for a memory record.
    fn read(&self, identity: &VerifiedProjectIdentity, req: &SearchRequest) -> SearchResponse;

    /// Saves, updates, or supersedes a memory record, returning the full structured
    /// response (including `conflict`, `existingId`, `conflictReason`, `candidates`
    /// when `conflictGuard` triggers).
    fn write(&self, identity: &VerifiedProjectIdentity, req: &SaveRequest) -> T3Result<Value>;

    fn export_spec(
        &self,
        _identity: &VerifiedProjectIdentity,
        _req: &t3_protocol::memory::ExportSpecRequest,
    ) -> T3Result<Value> {
        Err(t3_core::T3Error::Protocol("spec export unavailable".into()))
    }
    fn candidate_review(
        &self,
        _identity: &VerifiedProjectIdentity,
        _req: &t3_protocol::memory::CandidateReviewRequest,
    ) -> T3Result<Value> {
        Err(t3_core::T3Error::Protocol(
            "candidate review unavailable".into(),
        ))
    }

    /// Consolidates unprotected memories within the bound project `identity`.
    fn consolidate(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &ConsolidateRequest,
    ) -> T3Result<Value>;

    /// Rolls back an unprotected memory record to a prior revision.
    fn rollback(
        &self,
        identity: &VerifiedProjectIdentity,
        req: &RollbackRequest,
    ) -> RollbackResponse;

    /// Builds an optional compact project micro-index instruction for `initialize`.
    fn micro_index(&self, identity: &VerifiedProjectIdentity) -> Option<String>;
}

/// Active-chat T3 Hub plan checklist backend for `plan_update`.
pub trait PlanBackend {
    /// Updates or clears the current chat's checklist.
    fn update_plan(
        &self,
        identity: Option<&VerifiedProjectIdentity>,
        args: &Value,
    ) -> T3Result<Value>;
}

/// Registered skill reader backend for `skill_read`.
pub trait SkillBackend {
    /// Reads a skill document by `slug` strictly within the server's bound
    /// `identity` (if any) and trusted global Hub skill directories.
    fn read_skill(
        &self,
        slug: &str,
        relative_path: Option<&str>,
        identity: Option<&VerifiedProjectIdentity>,
    ) -> T3Result<Value>;
}

/// Validate a portable skill-relative file name before any directory traversal.
pub fn validate_skill_path(path: &str) -> T3Result<()> {
    if path.is_empty()
        || path.contains(['\\', '\0', ':'])
        || path.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(t3_core::T3Error::Protocol(
            "invalid skill relativePath".into(),
        ));
    }
    Ok(())
}
