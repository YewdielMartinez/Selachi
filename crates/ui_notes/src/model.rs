//! `NotesModel`: the notes of the active project and the global ones, shared by the panel and the
//! app shell (quick capture from the palette, "send to agent").
//!
//! * Reads run on gpui's background executor and only when the project root changes or a note is
//!   created, renamed, deleted or pinned. No timers, no polling.
//! * Saves of the open note are debounced by the view and written in the background
//!   ([`NotesModel::note_saved`] only updates the in-memory copy).
//! * Nothing is added to git: a notice tells the panel when `.selachi/notes` is not in `.gitignore`.

use std::path::{Path, PathBuf};

use gpui::{Context, EventEmitter, SharedString, Task};
use notes_core::{Note, NoteError};

/// Where a note lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoteScope {
    /// `<project>/.selachi/notes`.
    Project,
    /// The global folder (`%APPDATA%\Selachi\notes`), shown as "Bandeja" / "Global".
    Global,
}

/// A note together with its scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub scope: NoteScope,
    pub note: Note,
}

/// What the model tells its listeners.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotesEvent {
    /// The list or a note changed.
    Changed,
    /// "Enviar al agente": `path` goes to the chat in front as an `@` mention; `root` is the
    /// project it belongs to (the folder of a new chat).
    SendToAgent {
        path: PathBuf,
        root: Option<PathBuf>,
    },
}

/// Result of one read of both folders.
#[derive(Default)]
struct Loaded {
    entries: Vec<Entry>,
    /// The project has notes and its `.gitignore` does not keep them out of git.
    unignored: bool,
    error: Option<String>,
}

pub struct NotesModel {
    project_root: Option<PathBuf>,
    global_dir: PathBuf,
    entries: Vec<Entry>,
    unignored: bool,
    error: Option<SharedString>,
    task: Option<Task<()>>,
}

impl EventEmitter<NotesEvent> for NotesModel {}

impl NotesModel {
    /// `global_dir` is the folder of the global notes (created on the first write).
    pub fn new(global_dir: PathBuf) -> Self {
        Self {
            project_root: None,
            global_dir,
            entries: Vec::new(),
            unignored: false,
            error: None,
            task: None,
        }
    }

    pub fn project_root(&self) -> Option<&Path> {
        self.project_root.as_deref()
    }

    pub fn global_dir(&self) -> &Path {
        &self.global_dir
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn unignored(&self) -> bool {
        self.unignored
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The folder of a scope, if it exists for this app state (a project scope needs a project).
    pub fn dir_of(&self, scope: NoteScope) -> Option<PathBuf> {
        match scope {
            NoteScope::Project => self
                .project_root
                .as_deref()
                .map(notes_core::project_notes_dir),
            NoteScope::Global => Some(self.global_dir.clone()),
        }
    }

    /// The project whose notes are shown. Reloads only when it changes.
    pub fn set_project_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.project_root == root {
            return;
        }
        self.project_root = root;
        self.reload(cx);
    }

    /// Re-reads both folders in the background.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let project = self.project_root.clone();
        let global = self.global_dir.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { load(project, global) })
                .await;
            let _ = this.update(cx, |m, cx| m.apply(loaded, cx));
        }));
    }

    fn apply(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        self.entries = loaded.entries;
        self.unignored = loaded.unignored;
        self.error = loaded.error.map(SharedString::from);
        cx.emit(NotesEvent::Changed);
        cx.notify();
    }

    /// Creates an empty note in `scope` and reloads. Returns its path.
    pub fn create(
        &mut self,
        scope: NoteScope,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<PathBuf, NoteError> {
        let dir = self.dir_of(scope).ok_or(NoteError::InvalidName)?;
        let path = notes_core::create(&dir, name)?;
        self.reload(cx);
        Ok(path)
    }

    /// "Nota rápida…": an empty dated note in the project (or the global folder without one).
    pub fn quick_note(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(PathBuf, NoteScope), NoteError> {
        let (scope, stamp) = (default_scope(self), now_stamp());
        let path = self.create(scope, &format!("Nota {stamp}"), cx)?;
        Ok((path, scope))
    }

    /// Quick capture of `text` with a date: into the project, or "Bandeja" (global) without one.
    pub fn capture(
        &mut self,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(PathBuf, NoteScope), NoteError> {
        let scope = default_scope(self);
        let dir = self.dir_of(scope).ok_or(NoteError::InvalidName)?;
        let prefix = match scope {
            NoteScope::Project => "Nota",
            NoteScope::Global => "Bandeja",
        };
        let path = notes_core::capture(&dir, prefix, text, &now_stamp())?;
        self.reload(cx);
        Ok((path, scope))
    }

    /// Renames the note at `path`. Returns the new path.
    pub fn rename(
        &mut self,
        path: &Path,
        new_name: &str,
        cx: &mut Context<Self>,
    ) -> Result<PathBuf, NoteError> {
        let new_path = notes_core::rename(path, new_name)?;
        self.reload(cx);
        Ok(new_path)
    }

    pub fn delete(&mut self, path: &Path, cx: &mut Context<Self>) -> std::io::Result<()> {
        notes_core::delete(path)?;
        self.reload(cx);
        Ok(())
    }

    pub fn set_pinned(
        &mut self,
        path: &Path,
        pinned: bool,
        cx: &mut Context<Self>,
    ) -> std::io::Result<()> {
        notes_core::set_pinned(path, pinned)?;
        self.reload(cx);
        Ok(())
    }

    /// Updates the in-memory copy after the view wrote `path` (no re-read of the folder).
    pub fn note_saved(&mut self, path: &Path, body: &str, pinned: bool, cx: &mut Context<Self>) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.note.path == path) {
            e.note.body = body.to_string();
            e.note.pinned = pinned;
            cx.emit(NotesEvent::Changed);
            cx.notify();
        }
    }

    /// The note a `[[link]]` names, in any scope (the project's first).
    pub fn find(&self, target: &str) -> Option<&Entry> {
        let mut found: Option<&Entry> = None;
        for scope in [NoteScope::Project, NoteScope::Global] {
            let hit = notes_core::find_link(
                self.entries
                    .iter()
                    .filter(|e| e.scope == scope)
                    .map(|e| &e.note),
                target,
            );
            if let Some(note) = hit {
                found = self.entries.iter().find(|e| e.note.path == note.path);
                break;
            }
        }
        found
    }

    /// "Enviar al agente": the host mentions `path` in the chat in front.
    pub fn send_to_agent(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let root = self.project_root.clone();
        cx.emit(NotesEvent::SendToAgent { path, root });
    }
}

/// The project when there is one, else the global folder.
fn default_scope(m: &NotesModel) -> NoteScope {
    if m.project_root.is_some() {
        NoteScope::Project
    } else {
        NoteScope::Global
    }
}

/// `2026-12-04 10:32`, local time.
pub fn now_stamp() -> String {
    use chrono::{Datelike, Local, Timelike};
    let now = Local::now();
    notes_core::stamp_label(now.year(), now.month(), now.day(), now.hour(), now.minute())
}

fn load(project: Option<PathBuf>, global: PathBuf) -> Loaded {
    let mut out = Loaded::default();
    let mut errors = Vec::new();
    if let Some(root) = &project {
        let dir = notes_core::project_notes_dir(root);
        match notes_core::list(&dir) {
            Ok(notes) => out.entries.extend(notes.into_iter().map(|note| Entry {
                scope: NoteScope::Project,
                note,
            })),
            Err(e) => errors.push(e.to_string()),
        }
        let has_notes = out.entries.iter().any(|e| e.scope == NoteScope::Project);
        if has_notes {
            let ignore = std::fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
            out.unignored = !notes_core::gitignore_covers_notes(&ignore);
        }
    }
    match notes_core::list(&global) {
        Ok(notes) => out.entries.extend(notes.into_iter().map(|note| Entry {
            scope: NoteScope::Global,
            note,
        })),
        Err(e) => errors.push(e.to_string()),
    }
    out.entries.sort_by(|a, b| {
        b.note
            .pinned
            .cmp(&a.note.pinned)
            .then(a.scope.cmp(&b.scope))
            .then_with(|| {
                a.note
                    .title
                    .to_lowercase()
                    .cmp(&b.note.title.to_lowercase())
            })
    });
    if !errors.is_empty() {
        out.error = Some(errors.join("; "));
    }
    out
}
