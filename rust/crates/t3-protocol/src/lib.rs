//! Pure data-contract crate for T3 Hub.
//!
//! Contains strongly-typed schemas for the Memory Vault ([`memory`]),
//! JSON-RPC 2.0 / MCP tools ([`mcp`]), read-only silent recall hooks ([`hook`]),
//! Rust <-> HUD RPC wire contracts ([`hud`]), and deterministic TypeScript /
//! JSON Schema Draft 2020-12 exporters ([`ts_export`]).
//! Depends exclusively on `serde` and `serde_json`.

pub mod hook;
pub mod hud;
mod hud_ops;
pub mod mcp;
pub mod memory;
pub mod ts_export;
mod ts_schema_core;
mod ts_schema_ops;
