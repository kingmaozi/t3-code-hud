//! Thread-scoped companion mirror, policy, model adapters and local RPC service.
mod context;
pub mod error;
pub mod memory;
pub mod redact;
pub mod store;
pub mod sync;
pub mod types;

pub use context::Purpose;
pub use error::{Error, Result};
pub use memory::Pointer;
pub use redact::{
    Action, Config, RedactionOutcome, Rule, SessionVault, Word, strip_media_payloads,
};
pub use store::{
    FleetAuditEntry, FleetSnapshot, FleetStats, FleetThreadRow, NeedsYouCard, NeedsYouCardInput,
    Store,
};
pub use sync::SyncReport;
pub use types::*;
pub mod advisor;
pub mod brief;
pub mod config;
pub(crate) mod connect_mirror;
pub mod github_scout;
pub mod grill;
pub mod prompts_v3;
pub mod protocol;
pub mod runner;
pub mod server;
pub mod supervision;
pub mod wiki;
pub mod wiki_compiler;
pub mod workspace;
