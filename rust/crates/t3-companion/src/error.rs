use thiserror::Error;
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid companion input or stale evidence")]
    Invalid,
    #[error("resource not found")]
    NotFound,
    #[error("ledger revision conflict")]
    CasConflict,
    #[error("hard constraints exceed budget")]
    ConstraintOverflow,
    #[error("content blocked by local policy")]
    Blocked,
    #[error("summary source integrity check failed")]
    Integrity,
    #[error("invalid redaction rule")]
    Rule,
    #[error("advisor needs user interaction")]
    AdvisorNeedsInteraction,
    #[error("deadline exceeded")]
    Deadline,
    #[error("backend CLI not found: {0}")]
    CliNotFound(String),
    #[error("unix socket path length {actual} bytes exceeds {max}-byte sun_path limit")]
    SocketPathTooLong { actual: usize, max: usize },
    #[error("source unavailable")]
    Unavailable,
    #[error("sqlite operation failed")]
    Sql(#[from] rusqlite::Error),
    #[error("invalid serialization")]
    Json(#[from] serde_json::Error),
    #[error("local IO failed")]
    Io(#[from] std::io::Error),
    #[error("project or read-only source error")]
    Core(#[from] t3_core::T3Error),
}
