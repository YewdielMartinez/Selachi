//! `notes_core`: notes as plain Markdown files, without any UI.
//!
//! * Project notes live in `<proyecto>/.selachi/notes/*.md`, global ones in the directory the host
//!   passes (`%APPDATA%\Selachi\notes`). See [`project_notes_dir`].
//! * A note is its file: the title is the file stem. A pin is a one-line front matter block
//!   (`---` / `pinned: true` / `---`) at the top of the file, so the notes stay readable outside
//!   Selachi.
//! * [`search`] is a case-insensitive fuzzy match over title and body (every word must match);
//!   [`links`] / [`find_link`] resolve `[[nota]]` references; [`sanitize_name`] keeps names safe
//!   on Windows (no separators, no reserved device names, no traversal).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod append;
mod format;
mod fs;
mod links;
mod name;
mod note;
mod search;
mod tasks;

use std::path::{Path, PathBuf};

pub use append::{NoteSource, append_to_note};
pub use format::{
    COMMANDS, Command, Edit, ListKind, add_table_row, apply_command, commands_matching,
    continue_list, in_table, indent_list, insert_table, looks_like_url, realign_table, slash_range,
    table_tab, toggle_code, toggle_heading, toggle_inline, toggle_link, toggle_list,
    toggle_note_link, toggle_task_at,
};
pub use fs::{NoteError, capture, create, delete, list, read, rename, save, set_pinned};
pub use links::{find_link, links};
pub use name::sanitize_name;
pub use note::{Note, parse, serialize};
pub use search::{fuzzy_score, search};
pub use tasks::{
    Task, TaskQuery, append_task, assign, assign_with_link, set_task_done, tasks, tasks_in,
    toggle_task,
};

#[cfg(test)]
mod tests;

/// Folder of the project notes, relative to the project root.
pub const PROJECT_NOTES_REL: &str = ".selachi/notes";

/// `<root>/.selachi/notes`.
pub fn project_notes_dir(root: &Path) -> PathBuf {
    root.join(".selachi").join("notes")
}

/// Whether a `.gitignore` text already keeps `.selachi/notes` out of git. Only the common spellings
/// count; anything fancier is reported as "not ignored" and the user decides.
pub fn gitignore_covers_notes(text: &str) -> bool {
    text.lines().any(|line| {
        let l = line.trim();
        matches!(
            l,
            ".selachi"
                | ".selachi/"
                | "/.selachi"
                | "/.selachi/"
                | ".selachi/notes"
                | ".selachi/notes/"
                | "/.selachi/notes"
                | "/.selachi/notes/"
                | ".selachi/*"
                | "/.selachi/*"
                | ".selachi/**"
                | "/.selachi/**"
        )
    })
}

/// A timestamp for captured notes, built by the host (no clock in this crate).
/// `when` is `2026-12-04 10:32`: the file name drops the colon (`Nota 2026-12-04 1032.md`).
pub fn stamp_label(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> String {
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}
