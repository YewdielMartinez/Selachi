//! File operations on a notes folder. Each one is small and synchronous; hosts call them off the
//! UI thread when they can wait.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use crate::name::sanitize_name;
use crate::note::{Note, parse, serialize};

/// What a note operation can fail with.
#[derive(Debug, thiserror::Error)]
pub enum NoteError {
    /// The name (or text) is empty or unusable on Windows.
    #[error("nombre no válido")]
    InvalidName,
    /// A note with that name already exists.
    #[error("ya existe una nota con ese nombre")]
    Exists(PathBuf),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The notes of `dir`, pinned first, then by title. A missing folder is an empty list.
pub fn list(dir: &Path) -> Result<Vec<Note>, NoteError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut notes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_md = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if !is_md || !path.is_file() {
            continue;
        }
        // One unreadable file must not hide the others.
        if let Ok(note) = read(&path) {
            notes.push(note);
        }
    }
    notes.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    Ok(notes)
}

/// Reads one note file.
pub fn read(path: &Path) -> io::Result<Note> {
    let raw = fs::read_to_string(path)?;
    let (pinned, body) = parse(&raw);
    let title = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Note {
        path: path.to_path_buf(),
        title,
        body: body.to_string(),
        pinned,
    })
}

/// Creates an empty note called `name` in `dir` (`name (2).md` if taken).
pub fn create(dir: &Path, name: &str) -> Result<PathBuf, NoteError> {
    let base = sanitize_name(name).ok_or(NoteError::InvalidName)?;
    fs::create_dir_all(dir)?;
    for n in 1..10_000 {
        let file = if n == 1 {
            format!("{base}.md")
        } else {
            format!("{base} ({n}).md")
        };
        let path = dir.join(file);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(NoteError::Exists(dir.join(&base)))
}

/// Writes `body` and the pin to `path`. Goes through a temporary file, so a crash mid-write keeps
/// the old text.
pub fn save(path: &Path, body: &str, pinned: bool) -> io::Result<()> {
    let tmp = path.with_extension("md.tmp");
    fs::write(&tmp, serialize(pinned, body))?;
    fs::rename(&tmp, path)
}

/// Changes only the pin, keeping the body.
pub fn set_pinned(path: &Path, pinned: bool) -> io::Result<()> {
    let raw = fs::read_to_string(path)?;
    let (_, body) = parse(&raw);
    save(path, body, pinned)
}

/// Renames a note to `new_name` (same folder). Case-only changes are allowed.
pub fn rename(path: &Path, new_name: &str) -> Result<PathBuf, NoteError> {
    let base = sanitize_name(new_name).ok_or(NoteError::InvalidName)?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let target = dir.join(format!("{base}.md"));
    if target == path {
        return Ok(target);
    }
    let same_file_ignoring_case = target
        .to_string_lossy()
        .eq_ignore_ascii_case(&path.to_string_lossy());
    if target.exists() && !same_file_ignoring_case {
        return Err(NoteError::Exists(target));
    }
    fs::rename(path, &target)?;
    Ok(target)
}

/// Deletes the note file. The caller confirms first.
pub fn delete(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}

/// Quick capture: a new note `"<prefix> <stamp>"` whose body is the stamp as heading and `text`.
/// `stamp` comes from [`crate::stamp_label`].
pub fn capture(dir: &Path, prefix: &str, text: &str, stamp: &str) -> Result<PathBuf, NoteError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(NoteError::InvalidName);
    }
    let path = create(dir, &format!("{prefix} {stamp}"))?;
    save(&path, &format!("# {stamp}\n\n{text}\n"), false)?;
    Ok(path)
}
