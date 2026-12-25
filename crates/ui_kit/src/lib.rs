//! Selachi UI kit: a thin shim over the motion-kit-gpui library (`mk_ui`, `mk_icons`).
//!
//! The generic, theme-driven components (pills, buttons, fields, selects, popovers, lists, meters,
//! tooltips...) and the pixel icon set live in the library; this crate re-exports them under the
//! `ui_kit::` path every Selachi crate uses and adds what only Selachi has:
//!
//! | Selachi-only | What |
//! |---|---|
//! | [`Assets`] | The app's asset source: the library icons + the agent marks + the logos |
//! | [`AgentMark`] / [`agent_icon`] | Per-agent brand marks (`assets/icons/agents-color` and `agents-stroke-color`) |
//! | [`Logo`] | The shark logo, one PNG per theme mode |
//! | [`Wireframe`] | Layout presets drawn as 1-bit pixel-art blocks (the layout panel) |
//!
//! Register the assets once: `Application::new().with_assets(ui_kit::Assets)`. Everything else is
//! documented in `mk_ui` (design rules in docs/DESIGN.md).
//!
//! `Pill::agent(mark)` / `ListRow::agent(mark)` of the old kit are `.brand(mark.path())` now.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod agent_mark;
mod assets;
mod logo;
mod row_menu;
mod wireframe;

pub use mk_icons::{FileIcon, file_icon};
pub use mk_ui::*;

pub use agent_mark::{AgentMark, agent_icon};
pub use assets::Assets;
pub use logo::Logo;
pub use row_menu::{RowMenu, RowMenus};
pub use wireframe::{WireFill, WirePreset, WireRect, Wireframe};
