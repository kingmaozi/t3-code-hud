//! Thread-scoped companion mirror, policy, model adapters and local RPC service.
mod context;
pub mod error;
pub mod memory;
pub mod redact;
pub mod store;
pub mod sync;
pub mod types;

pub use autoloop_budget::{HubAutoloopBudget, HubBudgetSnapshot};
pub use context::Purpose;
pub use error::{Error, Result};
pub use memory::Pointer;
pub use redact::{
    Action, Config, RedactionOutcome, Rule, SessionVault, Word, strip_media_payloads,
};
pub use stall_detector::{StallInput, StallReport, StallSeverity};
pub use store::{
    AutoloopBudget, FleetAuditEntry, FleetDispatchPermit, FleetSnapshot, FleetStats,
    FleetThreadRow, NeedsYouCard, NeedsYouCardInput, NewFleetDispatchInput,
    ResolvedNeedsYouOutcome, Store,
};
pub use sync::SyncReport;
pub use types::*;
pub mod advisor;
pub mod autoloop_budget;
pub mod brief;
pub mod config;
pub(crate) mod connect_mirror;
pub mod github_scout;
pub mod grill;
pub mod prompt_cache;
pub mod prompts_v3;
pub mod protocol;
pub mod runner;
pub mod server;
pub mod stall_detector;
pub mod supervision;
pub mod whip_engine;
pub mod wiki;
pub mod wiki_compiler;
pub(crate) mod wiki_graph;
pub mod work_bus;
pub mod workspace;
