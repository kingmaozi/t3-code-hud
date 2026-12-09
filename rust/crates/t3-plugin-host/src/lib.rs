//! Official plugin catalog, bounded local installation, and verified UI delivery.

mod host;
mod manifest;
mod state;
mod tree;

use std::fmt;

use serde::Serialize;
use t3_core::T3Error;
use t3_protocol::mcp::JsonRpcError;

pub use host::{
    InstallRequest, PluginHost, PluginList, PluginListing, PluginMutation, PluginUiScript,
    PluginsDirectory, TrustCheckRequest, TrustCheckResult, UiBundle, UninstallResult,
};
pub use manifest::{
    MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_PLUGIN_TREE_DEPTH, MAX_PLUGIN_TREE_FILES, MAX_UI_BYTES,
    PluginManifest, validate_plugin_id,
};
pub use state::{PluginSource, StateStatus, TrustLevel};

pub type PluginResult<T> = Result<T, PluginError>;

/// Structured error suitable for returning from a Hub RPC.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginError {
    ok: bool,
    pub code: &'static str,
    pub error: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_status: Option<StateStatus>,
    #[serde(skip)]
    detail: Option<String>,
}

impl PluginError {
    const fn new(code: &'static str, error: &'static str) -> Self {
        Self {
            ok: false,
            code,
            error,
            field: None,
            revision: None,
            state_status: None,
            detail: None,
        }
    }

    fn with_detail(mut self, detail: impl fmt::Display) -> Self {
        self.detail = Some(detail.to_string());
        self
    }

    const fn corrupt() -> Self {
        let mut error = Self::new("PLUGIN_STATE_CORRUPT", "plugin_state_corrupt");
        error.state_status = Some(StateStatus::Corrupt);
        error
    }

    fn filesystem(error: impl fmt::Display) -> Self {
        Self::new("PLUGIN_IO_ERROR", "plugin_io_error").with_detail(error)
    }

    const fn invalid_id() -> Self {
        Self::new("INVALID_PLUGIN_ID", "invalid_plugin_id")
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}: {}", self.code, self.error)?;
        if let Some(detail) = &self.detail {
            write!(out, " ({detail})")?;
        }
        Ok(())
    }
}

impl std::error::Error for PluginError {}

impl From<&PluginError> for JsonRpcError {
    fn from(error: &PluginError) -> Self {
        Self {
            code: -32000,
            message: error.error.to_owned(),
            data: serde_json::to_value(error).ok(),
        }
    }
}

fn is_missing(error: &T3Error) -> bool {
    matches!(error, T3Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests;
