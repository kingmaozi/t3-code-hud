//! Pure data-contract crate for T3 Hub.
//!
//! Contains strongly-typed schemas for the Memory Vault ([`memory`]),
//! JSON-RPC 2.0 / MCP tools ([`mcp`]), and read-only silent recall hooks ([`hook`]).
//! Depends exclusively on `serde` and `serde_json`.

pub mod hook;
pub mod mcp;
pub mod memory;
