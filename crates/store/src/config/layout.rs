//! Layout model: how Selachi's shell is organised (rail, sidebar, tabs, right
//! panel, status bar, splits, density). UI-agnostic: this module only describes
//! the layout; `app_shell` / `ui_layout` render and edit it.
//!
//! Resolution order, lowest to highest priority:
//!
//! 1. the selected preset ([`LayoutConfig::preset`]: built-in or custom),
//! 2. the global overrides (`[layout.overrides]`),
//! 3. every `[[layout.project_overrides]]` whose `path` is a prefix of the
//!    working directory, least specific first (so a nested project wins).
//!
//! The merged result is then validated: invalid combinations are corrected and
//! reported as warnings, never as errors (see [`ResolvedLayout::normalize`]).
//!
//! Editing goes through [`Config::set_layout`] + [`Config::save`], which keep the
//! comments in `config.toml`. Hot reload re-emits the whole `Arc<Config>`; use
//! [`layout_changed`] to re-layout only when something here changed.

mod presets;
mod resolve;
mod types;
mod wireframe;

#[cfg(test)]
mod tests;

pub use presets::*;
pub use resolve::*;
pub use types::*;
pub use wireframe::*;
