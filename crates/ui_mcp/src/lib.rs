//! `ui_mcp`: the MCP panel. Lists the MCP servers configured for the installed agents, shows where
//! each one comes from and its transport, and inspects a server only when the user expands it
//! ("Inspeccionar" / "Actualizar"). The inspection itself lives in [`mcp_svc`]; this crate owns the
//! view and the per-session cache.
//!
//! No timers and no polling: config files are read once when the panel is built, and a server is
//! only launched when an inspection is requested.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod model;
#[cfg(test)]
mod tests;
mod view;

pub use model::{McpModel, Status};
pub use view::{McpPanel, McpPanelProvider, PANEL_ID, thumbnail};
