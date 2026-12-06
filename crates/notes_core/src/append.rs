//! Appending a block to a note from another place (chat, terminal, a file range).
//!
//! The note stays plain Markdown: a one-line quote names the source and a blank line separates the
//! block from what was already there. Terminal text goes inside a fenced code block.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use crate::fs::{NoteError, create, read, save};
use crate::name::sanitize_name;

/// Where an appended block comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteSource {
    /// From the chat; `stamp` is the host's `2026-12-04 10:32`.
    Chat { stamp: String },
    /// From the terminal in `cwd`.
    Terminal { cwd: String },
    /// From a file range (`lines` is `10-20`, `22` or empty).
    File { path: String, lines: String },
}

impl NoteSource {
    pub fn chat(stamp: impl Into<String>) -> Self {
        Self::Chat {
            stamp: stamp.into(),
        }
    }

    pub fn terminal(cwd: impl Into<String>) -> Self {
        Self::Terminal { cwd: cwd.into() }
    }

    pub fn file(path: impl Into<String>, lines: impl Into<String>) -> Self {
        Self::File {
            path: path.into(),
            lines: lines.into(),
        }
    }

    fn header(&self) -> String {
        match self {
            NoteSource::Chat { stamp } => format!("> desde chat · {stamp}"),
            NoteSource::Terminal { cwd } => format!("> desde terminal · {cwd}"),
            NoteSource::File { path, lines } if lines.is_empty() => {
                format!("> desde archivo {path}")
            }
            NoteSource::File { path, lines } => format!("> desde archivo {path}:{lines}"),
        }
    }

    fn is_terminal(&self) -> bool {
        matches!(self, NoteSource::Terminal { .. })
    }
}

/// Appends `text` to the note `target` (or to `inbox.md` when `target` is `None` or empty).
///
/// An existing note is matched by title without case; anything else becomes a new note whose name
/// is the sanitized `target`. Returns the note's path.
pub fn append_to_note(
    dir: &Path,
    target: Option<&str>,
    text: &str,
    source: &NoteSource,
) -> Result<PathBuf, NoteError> {
    let text = text.trim_end();
    if text.trim().is_empty() {
        return Err(NoteError::InvalidName);
    }
    let path = resolve(dir, target)?;
    let note = read(&path)?;
    let mut body = note.body;
    if !body.is_empty() {
        if !body.ends_with('\n') {
            body.push('\n');
        }
        body.push('\n');
    }
    body.push_str(&source.header());
    body.push_str("\n\n");
    if source.is_terminal() {
        let fence = fence_for(text);
        body.push_str(&fence);
        body.push('\n');
        body.push_str(text);
        body.push('\n');
        body.push_str(&fence);
        body.push('\n');
    } else {
        body.push_str(text);
        body.push('\n');
    }
    save(&path, &body, note.pinned)?;
    Ok(path)
}

/// The note `target` names, case-insensitively; created when missing. No target is `inbox.md`.
fn resolve(dir: &Path, target: Option<&str>) -> Result<PathBuf, NoteError> {
    let wanted = target.map(str::trim).filter(|t| !t.is_empty());
    let base = match wanted {
        Some(name) => sanitize_name(name).ok_or(NoteError::InvalidName)?,
        None => "inbox".to_string(),
    };
    if let Some(path) = find_existing(dir, &base)? {
        return Ok(path);
    }
    create(dir, &base)
}

fn find_existing(dir: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_md = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if !is_md || !path.is_file() {
            continue;
        }
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
        if stem.is_some_and(|s| s.eq_ignore_ascii_case(name)) {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// A backtick fence longer than any run inside `text`, so terminal output cannot close it.
fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}
