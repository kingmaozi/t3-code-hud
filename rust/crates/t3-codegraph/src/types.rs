//! Public serializable data transfer objects for `t3-codegraph`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Supported source languages indexed by Tree-sitter (plus deterministic SQL DDL).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    Sql,
}

impl Language {
    /// Canonical lowercase storage identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Sql => "sql",
        }
    }

    /// Parses a stored or caller-supplied language name.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Some(Self::Rust),
            "typescript" | "ts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "javascript" | "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "python" | "py" => Some(Self::Python),
            "go" | "golang" => Some(Self::Go),
            "sql" => Some(Self::Sql),
            _ => None,
        }
    }

    /// Detects language from a file extension (without leading dot).
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Some(Self::Rust),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "js" | "jsx" | "mjs" | "cjs" => Some(Self::JavaScript),
            "py" => Some(Self::Python),
            "go" => Some(Self::Go),
            "sql" => Some(Self::Sql),
            _ => None,
        }
    }
}

/// Structural symbol categories extracted from AST / SQL DDL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Class,
    Enum,
    Trait,
    Interface,
    TypeAlias,
    Module,
    Constant,
    Table,
    Trigger,
    View,
}

impl SymbolKind {
    /// Canonical lowercase storage identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Class => "class",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Interface => "interface",
            Self::TypeAlias => "type_alias",
            Self::Module => "module",
            Self::Constant => "constant",
            Self::Table => "table",
            Self::Trigger => "trigger",
            Self::View => "view",
        }
    }
}

/// Directed structural relationship kinds stored in `cg_edges`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Calls,
    Imports,
    Implements,
    Extends,
    Contains,
    References,
    TypeRef,
    RouteHandler,
    RpcDispatch,
    SqlTable,
}

impl EdgeKind {
    /// Canonical lowercase storage identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Calls => "calls",
            Self::Imports => "imports",
            Self::Implements => "implements",
            Self::Extends => "extends",
            Self::Contains => "contains",
            Self::References => "references",
            Self::TypeRef => "type_ref",
            Self::RouteHandler => "route_handler",
            Self::RpcDispatch => "rpc_dispatch",
            Self::SqlTable => "sql_table",
        }
    }
}

/// Indexed code symbol returned by search and graph traversal APIs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolHit {
    pub id: String,
    pub rel_path: String,
    pub lang: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub signature: String,
    pub line_start: u32,
    pub line_end: u32,
    pub line_span: u32,
    pub param_count: u32,
    pub visibility: String,
    pub is_exported: bool,
    pub caller_count: u32,
    pub callee_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

/// Directed graph edge returned by callers/callees/impact queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeHit {
    pub depth: u32,
    pub edge_kind: String,
    pub src_symbol_id: String,
    pub src_name: String,
    pub src_rel_path: String,
    pub dst_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dst_symbol_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dst_rel_path: Option<String>,
    pub line: u32,
    pub confidence: f64,
}

/// Multi-hop blast-radius analysis for a target symbol or file path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImpactReport {
    pub target: String,
    pub max_depth: u32,
    pub risk_level: String,
    pub matched_symbols: Vec<SymbolHit>,
    pub affected_symbols: Vec<EdgeHit>,
    pub affected_files: Vec<String>,
    pub affected_modules: Vec<String>,
}

/// Strongly connected component of size >= 2 in `cg_module_deps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleCycle {
    pub modules: Vec<String>,
    pub size: usize,
}

/// Group of non-trivial functions sharing identical normalized `body_hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateWheelGroup {
    pub body_hash: String,
    pub line_span: u32,
    pub locations: Vec<String>,
}

/// Oversized source file detected by deterministic bloat check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OversizedFileSignal {
    pub rel_path: String,
    pub line_count: u32,
    pub size_bytes: u64,
}

/// Oversized or high-parameter function/method detected by deterministic bloat check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OversizedSymbolSignal {
    pub qualified_name: String,
    pub rel_path: String,
    pub line_start: u32,
    pub line_span: u32,
    pub param_count: u32,
}

/// Deterministic structural bloat and anti-blowup metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BloatReport {
    pub oversized_files: Vec<OversizedFileSignal>,
    pub oversized_functions: Vec<OversizedSymbolSignal>,
    pub high_param_functions: Vec<OversizedSymbolSignal>,
    pub duplicate_wheels: Vec<DuplicateWheelGroup>,
    pub module_cycles: Vec<ModuleCycle>,
}

/// High-level module summary used in compact skeleton briefings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModuleSummary {
    pub module: String,
    pub file_count: u32,
    pub symbol_count: u32,
    pub incoming_deps: u32,
    pub outgoing_deps: u32,
}

/// Compact architectural overview for hooks, MCP `initialize`, and `context-pack`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSkeleton {
    pub total_files: u32,
    pub total_symbols: u32,
    pub total_edges: u32,
    pub cycle_count: usize,
    pub top_modules: Vec<ModuleSummary>,
    pub hub_symbols: Vec<String>,
}

/// Result of one incremental or full synchronization pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub skipped_lock_busy: bool,
    pub is_worktree_overlay: bool,
    pub indexed_files: usize,
    pub deleted_files: usize,
    pub unchanged_files: usize,
    pub elapsed_ms: u64,
}

/// Diagnostic summary returned by `codegraph_status` and `t3-hub codegraph status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeGraphStatus {
    pub ok: bool,
    pub available: bool,
    pub stale: bool,
    pub schema_version: u32,
    pub db_path: String,
    pub canonical_slug: String,
    pub is_linked_worktree: bool,
    pub worktree_id: String,
    pub indexed_head: String,
    pub file_count: u32,
    pub symbol_count: u32,
    pub edge_count: u32,
    pub module_count: u32,
    pub cycle_count: usize,
    pub languages: BTreeMap<String, u32>,
}
