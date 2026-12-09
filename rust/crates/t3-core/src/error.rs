//! Unified error model for T3 Hub crates.

use std::path::PathBuf;
use thiserror::Error;

/// Unified error enum across T3 Hub subsystems.
#[derive(Debug, Error)]
pub enum T3Error {
    /// Underlying filesystem or OS I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// A symlink was encountered where real path containment is required.
    #[error("symlink escape detected at {}", path.display())]
    SymlinkEscape {
        /// Offending path segment.
        path: PathBuf,
    },

    /// A path resolved outside its anchored root directory.
    #[error("path {} escapes anchor root {}", path.display(), root.display())]
    PathOutsideRoot {
        /// Escaping path.
        path: PathBuf,
        /// Canonical anchor root.
        root: PathBuf,
    },

    /// A file exceeded the configured byte limit.
    #[error("file {} exceeds limit ({actual} > {limit} bytes)", path.display())]
    FileTooLarge {
        /// File path.
        path: PathBuf,
        /// Observed byte length.
        actual: u64,
        /// Maximum allowed bytes.
        limit: u64,
    },

    /// Suspected secret or credential content was detected.
    #[error("secret detected: {context}")]
    SecretDetected {
        /// Description or rule context.
        context: String,
    },

    /// Project or worktree identity/scope is invalid, unbound, or drifted.
    #[error("invalid project scope: {0}")]
    InvalidProjectScope(String),

    /// A non-blocking kernel lock acquisition failed because another holder owns it.
    #[error("lock busy: {}", path.display())]
    LockBusy {
        /// Lock file path.
        path: PathBuf,
    },

    /// Wire protocol, JSON-RPC, or MCP contract violation.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// SQLite storage layer error.
    #[error("sqlite error: {0}")]
    Sqlite(String),

    /// Catch-all structured error for operational limits or domain checks.
    #[error("{0}")]
    Other(String),
}

/// Convenience result alias using [`T3Error`].
pub type T3Result<T> = Result<T, T3Error>;
