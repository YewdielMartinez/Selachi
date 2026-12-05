//! `ui_env`: the environment panel (docs/ECOSISTEMA.md 5.3 envkit), built on `secrets_core`.
//!
//! * [`snapshot`]: reads the project's `.env*` files and git state on a background thread. The
//!   values stay in memory (the reveal and the terminal need them) and are never logged.
//! * [`state`]: the panel's state machine (project, generation, one revealed value, the
//!   `.gitignore` confirmation). Pure, unit-tested.
//! * [`EnvPanelProvider`]: the `PanelProvider` with id `"env"` (Right | Sidebar | Main | Bottom).
//!   Keys x files table with gaps marked ("falta", "sobra"), values masked until clicked, a warning
//!   with "Añadir a .gitignore" (behind a confirmation) when git would publish a file, and
//!   "Abrir terminal con este entorno", which hands the project's variables to the host.
//!
//! No timers: the panel reads the files when it is shown, when its project changes and on
//! "Revisar". Nothing is painted in the background.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod snapshot;
mod state;
#[cfg(test)]
mod tests;
mod view;

pub use snapshot::{CellKind, EnvFile, EnvSnapshot, Risk, load};
pub use state::EnvState;
pub use view::{EnvPanel, EnvPanelProvider, OpenTerminalFn, PANEL_ID, cell_label};
