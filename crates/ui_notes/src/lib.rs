//! `ui_notes`: the notes panel (ECOSISTEMA 5.1) on top of `eco_notes` (imported as `notes_core`).
//!
//! * [`NotesModel`]: the notes of the active project (`<proyecto>/.selachi/notes`) and the global
//!   ones (`%APPDATA%\Selachi\notes`), shared by the panel and the app shell.
//! * [`NotesPanelProvider`]: the `PanelProvider` with id `"notes"` (Right | Sidebar | Main | Bottom).
//!   It is registered like the other panels; it is not in the titlebar by default.
//! * [`NotesSource`]: the palette source for `note: texto` (quick capture).
//!
//! The app shell owns the wiring: it subscribes to [`NotesEvent::SendToAgent`] and calls its
//! `send_path_to_agent`, and it runs [`NotesModel::capture`] for [`CAPTURE_PREFIX`] actions.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod editor;
mod model;
mod palette;
mod view;

use std::path::PathBuf;

pub use editor::{CONTEXT as EDITOR_KEY_CONTEXT, WRAPPER_CONTEXT as EDITOR_CONTEXT, install_keys};
pub use model::{Entry, NoteScope, NotesEvent, NotesModel, now_stamp};
pub use palette::{
    ACTION_QUICK, ACTION_SEND_SELECTION, ACTION_SHORTCUTS, CAPTURE_PREFIX, DEFAULT_NOTE,
    NoteTarget, NotesSource, SEND_NEW_PREFIX, SEND_PREFIX, SendToNoteSource, capture_text,
    derived_name, parse_send_action,
};
pub use view::{NotesPanel, NotesPanelProvider, PANEL_ID, snippet};

#[cfg(test)]
mod tests;

/// The global notes folder: `%APPDATA%\Selachi\notes` (or `SELACHI_DATA_DIR\notes`).
pub fn global_notes_dir() -> PathBuf {
    store::paths::app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("notes")
}
