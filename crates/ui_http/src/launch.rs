//! One-shot hand-off from the command palette to the panel: "run the request under this line of
//! this file". The app writes it before opening the panel; the panel consumes it on its next render
//! (whether it is being built for the first time or was already mounted).

use std::path::PathBuf;

use gpui::{App, Global};

/// What the palette asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub file: PathBuf,
    /// 0-based line of the active viewer (its first visible line).
    pub line: usize,
}

#[derive(Default)]
struct LaunchGlobal(Option<Launch>);

impl Global for LaunchGlobal {}

/// Leaves a run request for the panel.
pub fn launch(cx: &mut App, file: PathBuf, line: usize) {
    cx.set_global(LaunchGlobal(Some(Launch { file, line })));
}

/// Takes (and clears) the pending request.
pub fn take_launch(cx: &mut App) -> Option<Launch> {
    let launch = cx.try_global::<LaunchGlobal>().and_then(|g| g.0.clone());
    if launch.is_some() {
        cx.set_global(LaunchGlobal(None));
    }
    launch
}
