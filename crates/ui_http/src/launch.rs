//! One-shot hand-offs from the rest of the app to the panel.
//!
//! * "run the request under this line of this file" (the command palette): [`launch`].
//! * "Probar en API" on a chat code block: [`load_scratch`], an in-memory draft that is never
//!   written to disk.
//!
//! The app writes them before opening the panel; the panel consumes them on its next render
//! (whether it is being built for the first time or was already mounted).

use std::path::PathBuf;

use gpui::{App, Global};
use http_core::Request;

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

#[derive(Default)]
struct ScratchGlobal(Option<Request>);

impl Global for ScratchGlobal {}

/// Leaves a request for the panel as a chat draft ("Borrador del chat"); nothing is written.
pub fn load_scratch(cx: &mut App, request: Request) {
    cx.set_global(ScratchGlobal(Some(request)));
}

/// Takes (and clears) the pending chat draft.
pub fn take_scratch(cx: &mut App) -> Option<Request> {
    let request = cx.try_global::<ScratchGlobal>().and_then(|g| g.0.clone());
    if request.is_some() {
        cx.set_global(ScratchGlobal(None));
    }
    request
}

/// Parses a chat code block and leaves it as a draft. `http_block` selects the `.http` parser
/// (`http` / `rest` fences); otherwise the text must be a `curl` command. Returns whether a
/// request could be read.
pub fn load_scratch_text(cx: &mut App, text: &str, http_block: bool) -> bool {
    let request = if http_block {
        http_core::parse(text)
            .requests
            .into_iter()
            .next()
            .or_else(|| http_core::from_curl(text))
    } else {
        http_core::from_curl(text)
    };
    match request {
        Some(request) => {
            load_scratch(cx, request);
            true
        }
        None => false,
    }
}
