//! `mcp_svc`: MCP server discovery and on-demand inspection for the Selachi MCP panel.
//!
//! * [`discover`]: reads the MCP declarations of the installed agents — project `.mcp.json`,
//!   `~/.claude.json` (global and per-project), `~/.codex/config.toml`, opencode's
//!   `~/.config/opencode/opencode.json` and `~/.gemini/settings.json` — tolerantly and without
//!   touching any file. Only env/header **keys** reach the model; values are never kept or logged.
//! * [`inspect`]: one server on demand (never at startup): a stdio child or an HTTP endpoint, an
//!   MCP `initialize` → `notifications/initialized` → `tools/list` (+ `prompts/list` /
//!   `resources/list` when advertised) handshake, a 15 s deadline and a process-tree kill.
//! * [`InspectError`]: keeps an authentication wall (`RequiresLogin`) apart from other errors.
//!
//! No UI, no timers, no polling.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod discover;
mod managed;
#[cfg(test)]
mod managed_quetzal_tests;
mod model;
mod rpc;

#[cfg(test)]
mod tests;

pub use discover::discover;
pub use managed::{
    DRONTE_DISPLAY_NAME, DRONTE_SERVER_KEY, QUETZAL_DISPLAY_NAME, QUETZAL_SERVER_KEY,
    QUETZAL_SESSION_ENV, RegistrationReport, dronte_exe, quetzal_exe, quetzal_registered,
    register_dronte, register_managed, unregister_dronte, unregister_managed,
};
pub use model::{
    Agent, DiscoveryPaths, InspectError, Inspection, ManagedKind, ManagedServer, McpServer,
    McpSource, ParamInfo, ToolInfo, Transport, default_home, default_local_app_data,
};
pub use rpc::{INSPECT_TIMEOUT, inspect, looks_like_login};
