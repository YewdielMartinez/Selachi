//! `ui_http`: the API Runner panel (docs/ECOSISTEMA.md 5.5) built on [`http_core`].
//!
//! * [`state`]: file discovery, the loaded document, environment/selection/run state. Pure and
//!   unit-tested.
//! * [`launch`]: the one-shot hand-off from the command palette ("run the request under this line
//!   of the active file").
//! * [`HttpPanelProvider`]: the `PanelProvider` with id `"http"` (Right | Sidebar | Main | Bottom).
//!   No default rail entry: the panel is available through the registry and the palette.
//!
//! Panels get a project (`PanelCtx`), so the runner lists the project's `.http` / `.rest` files
//! and Postman collections, loads one, and lets the variables of the active environment be edited
//! inline; the palette can also point it at the active viewer file and line. Runs happen on the
//! background executor, are cancellable, capped at 10 MB and stored in a masked local history.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod import;
pub mod launch;
pub mod state;
#[cfg(test)]
mod tests;
pub mod view;

pub use launch::{Launch, launch, load_scratch, load_scratch_text, take_launch, take_scratch};
pub use state::{
    Doc, HttpState, Outcome, RunView, SCRATCH_LABEL, discover_files, is_http_path, request_at_line,
};
pub use view::{HttpPanel, HttpPanelProvider, PANEL_ID, accepts_path, format_bytes};
