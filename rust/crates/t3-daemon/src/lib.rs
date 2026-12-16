//! Single-instance Sync-First UDS (`0600`) + loopback HTTP/1.1 + SSE daemon (`t3-hub daemon`)
//! unifying all active T3 Hub backend domains and sidecar bridge functionality.

pub mod assets;
pub mod auth;
pub mod context;
pub mod daemon;
pub mod event_bus;
pub mod http_server;
pub mod router;
pub mod uds_server;
pub mod updater_runtime;

pub use assets::{
    AssembleExportOptions, EmbeddedAssetInfo, ExportedAssetsReport, embedded_assets_summary,
    embedded_drawer_script, embedded_drawer_script_sha256, embedded_memory_plugin_manifest,
    embedded_memory_plugin_ui, embedded_renderer_base, embedded_version, export_embedded_assets,
};
pub use auth::{
    EXACT_T3_ORIGINS, OriginPolicy, TOKEN_HEX_LEN, constant_time_eq, generate_token,
    normalize_desktop_origin, normalize_loopback_origin, verify_token,
};
pub use context::{HubContextDeps, resolve_hub_context};
pub use daemon::{
    DaemonConfig, DaemonHandle, HubDaemon, install_signal_handlers, is_pid_alive,
    signal_shutdown_requested,
};
pub use http_server::{
    DEFAULT_REQUEST_DEADLINE, DEFAULT_WRITE_TIMEOUT, HTTP_SHUTDOWN_DRAIN_TIMEOUT, HttpServerHandle,
    MAX_BODY_BYTES, MAX_HEADER_BYTES, MAX_HEADERS, MAX_HTTP_WORKERS, MAX_SSE_WORKERS,
    MAX_TRAILER_BYTES, OriginChangedCallback, SSE_HEARTBEAT_INTERVAL,
};
pub use router::{
    DaemonRuntimeMeta, FolderOpener, GuardianDispatch, HubRouter, HubRouterServices,
    MockFolderOpener, QuotaDispatch, SystemFolderOpener, TelemetryGuardDispatch, UpdaterDispatch,
    is_retired_domain, sanitize_payload,
};
pub use uds_server::{
    MAX_UDS_LINE_BYTES, MAX_UDS_WORKERS, UDS_READ_TIMEOUT, UDS_SHUTDOWN_DRAIN_TIMEOUT,
    UDS_WRITE_TIMEOUT, UdsServerHandle, uds_call,
};
pub use updater_runtime::DaemonUpdaterRuntime;
mod companion_supervisor;
