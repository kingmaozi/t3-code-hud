//! Persistent read-only SQLite telemetry aggregator for T3 `statev2.sqlite`,
//! Antigravity `conversations/<convId>.db`, Devin `sessions.db`, and native JSONL logs.
//!
//! Strictly opens every SQLite database with `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`,
//! `busy_timeout = 5000`, `foreign_keys = ON`, and `cache_size = -64000`.
//! Missing databases gracefully yield empty snapshots and never create or mutate any database file.

mod aggregator;
mod context;
mod paths;
mod payload;
mod queries;
mod readers;
mod ro_vfs;
mod sqlite;
mod thread_agg;
mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_context;
#[cfg(test)]
mod tests_sqlite;

pub use aggregator::TelemetryAggregator;
pub use paths::{TelemetryPaths, is_safe_telemetry_id};
pub use readers::{read_antigravity_conv_db, read_devin_session_db};
pub use sqlite::open_readonly_sqlite;
pub use types::{ProjectSummary, SubagentSummary, ThreadTelemetrySnapshot};
