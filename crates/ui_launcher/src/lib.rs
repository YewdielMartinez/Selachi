//! `ui_launcher`: saved one-click commands ("lanzadores"), per project or global.
//!
//! * [`model`]: [`Launcher`] (`name`, `command`, `cwd`, `env`, `project`) and `launchers.json`.
//! * [`detect`]: what a project folder suggests (`package.json` scripts, .NET projects, compose,
//!   Django, uvicorn).
//! * [`runs`]: which tab runs which launcher and in what state; the shared [`Launchers`] entity.
//! * [`ports`]: the local URL a server announces in its output (and the "port in use" clash), fed
//!   to the run by the host with [`Launchers::note_output`].
//! * [`LauncherPanelProvider`]: the `PanelProvider` with id `"launcher"` (Right | Sidebar | Main |
//!   Bottom): the project's launchers, the suggestions, the global ones, and the add/edit form.
//!
//! The panel never opens terminals itself: it asks the host through a [`HostFn`] (run, stop,
//! restart) and reads the state back from the shared entity, which the host keeps in line with
//! its tabs. No timers: nothing is painted in the background.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod detect;
pub mod model;
pub mod ports;
pub mod runs;
#[cfg(test)]
mod tests;
mod view;

pub use detect::{Suggestion, suggest, unsaved};
pub use model::{Launcher, LauncherFile, format_env, parse_env};
pub use ports::{PortInUse, Signal, port_in_use, scan, url_in_line};
pub use runs::{
    HostFn, LauncherAction, Launchers, LaunchersGlobal, PanelRequest, RESTART_GRACE, RESTART_TIMEOUT,
    RestartStep, RestartWait, RunState, Runs, install,
};
pub use view::{LauncherPanel, LauncherPanelProvider, PANEL_ID};
