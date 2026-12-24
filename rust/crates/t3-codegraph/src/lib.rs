//! Local Rust + SQLite + Tree-sitter CodeGraph engine for T3 Hub.
//!
//! Provides subproject- and worktree-isolated structural indexing (`graph.sqlite`),
//! non-blocking `flock`-guarded incremental Lazy Sync, zero-write `t3_strict_ro`
//! read-only mode for `<5ms` hooks, FTS5 symbol search, callers/callees/impact
//! traversal, Tarjan SCC cycle detection, and deterministic bloat signals.

pub mod census;
pub mod extract;
pub mod query;
pub mod schema;
pub mod store;
pub mod types;

#[cfg(test)]
mod tests;

pub use store::{CodeGraph, codegraph_dir_for};
pub use types::{
    BloatReport, CodeGraphStatus, DuplicateWheelGroup, EdgeHit, EdgeKind, ImpactReport, Language,
    ModuleCycle, ModuleSummary, OversizedFileSignal, OversizedSymbolSignal, ProjectSkeleton,
    SymbolHit, SymbolKind, SyncReport,
};

/// Crate version exported for CLI diagnostics.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
