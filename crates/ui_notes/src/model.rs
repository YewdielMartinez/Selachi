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
use notes_core::{Note, NoteError, NoteSource};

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
    /// "Enviar al chat": `text` (a note or a selection) becomes the chat's message or context.
    SendText { text: String, root: Option<PathBuf> },
    /// "Enviar a la terminal": the host pastes `text` at the prompt **without** pressing Enter.
    SendToTerminal { text: String },
    /// "Asignar a agente": open a chat with `text` and mark the task at `note:line` with the new
    /// thread's name. The host decides when the thread exists and calls [`NotesModel::assign_task`].
    AssignTask {
        note: PathBuf,
        line: usize,
        text: String,
        root: Option<PathBuf>,
    },
    /// A task assigned to a thread was clicked: open that chat thread.
    OpenThread { thread: i64 },
    /// «Abrir en Quetzal» on a note: the host opens it there (launching it if needed).
    OpenInQuetzal { path: PathBuf, scope: NoteScope },
    /// The palette's "Atajos de Markdown": the notes panel opens its shortcuts sheet.
    ShowShortcuts,
    /// «Abrir en Dronte» on the SQL block attached to a task: the host opens it in Dronte (never
    /// executes it).
    OpenInDronte {
        sql: String,
        connection: Option<String>,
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

    /// Appends `text` to `target` (the project's notes, or Bandeja without a project) with a
    /// one-line header for `source`. `None`/empty `target` is `inbox.md`.
    pub fn append(
        &mut self,
        target: Option<&str>,
        text: &str,
        source: NoteSource,
        cx: &mut Context<Self>,
    ) -> Result<(PathBuf, NoteScope), NoteError> {
        let scope = default_scope(self);
        self.append_to(scope, target, text, source, cx)
    }

    /// Like [`NotesModel::append`] but into an explicit scope.
    pub fn append_to(
        &mut self,
        scope: NoteScope,
        target: Option<&str>,
        text: &str,
        source: NoteSource,
        cx: &mut Context<Self>,
    ) -> Result<(PathBuf, NoteScope), NoteError> {
        let dir = self.dir_of(scope).ok_or(NoteError::InvalidName)?;
        let path = notes_core::append_to_note(&dir, target, text, &source)?;
        self.reload(cx);
        Ok((path, scope))
    }

    /// Adds a checklist task to `note_name` of `scope` (creating the note when missing). With
    /// `query`, the task is persisted together with its read-only SQL block. Returns the note path.
    pub fn add_task(
        &mut self,
        scope: NoteScope,
        note_name: &str,
        title: &str,
        query: Option<&notes_core::TaskQuery>,
        cx: &mut Context<Self>,
    ) -> Result<PathBuf, NoteError> {
        let dir = self.dir_of(scope).ok_or(NoteError::InvalidName)?;
        let existing = self
            .entries
            .iter()
            .find(|e| e.scope == scope && e.note.title.eq_ignore_ascii_case(note_name.trim()))
            .map(|e| e.note.path.clone());
        let path = match existing {
            Some(path) => path,
            None => notes_core::create(&dir, note_name)?,
        };
        let note = notes_core::read(&path)?;
        let body = notes_core::append_task(&note.body, title, query);
        notes_core::save(&path, &body, note.pinned)?;
        self.reload(cx);
        Ok(path)
    }

    /// Adds a checklist task with an attached SQL query (`sql` + optional Dronte connection
    /// alias; never credentials) to `note_name` of `scope`, creating the note when missing.
    /// Persisted with the task in the note itself.
    pub fn add_query_task(
        &mut self,
        scope: NoteScope,
        note_name: &str,
        title: &str,
        sql: &str,
        connection: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<PathBuf, NoteError> {
        let query = notes_core::TaskQuery {
            sql: sql.to_string(),
            connection: connection.map(str::to_string),
        };
        self.add_task(scope, note_name, title, Some(&query), cx)
    }

    /// Asks the host to show the note at `path` in Quetzal.
    pub fn open_in_quetzal(&mut self, path: PathBuf, scope: NoteScope, cx: &mut Context<Self>) {
        cx.emit(NotesEvent::OpenInQuetzal { path, scope });
    }

    /// Asks the host to open `sql` in Dronte (never executes it). Empty SQL is ignored.
    pub fn open_in_dronte(
        &mut self,
        sql: impl Into<String>,
        connection: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let sql = sql.into();
        if sql.trim().is_empty() {
            return;
        }
        cx.emit(NotesEvent::OpenInDronte { sql, connection });
    }

    /// Marks the task at `note:line` with `(agente: <title>)` and a link to its thread, then
    /// reloads.
    pub fn assign_task(
        &mut self,
        note: &Path,
        line: usize,
        title: &str,
        thread_id: i64,
        cx: &mut Context<Self>,
    ) -> Result<bool, NoteError> {
        let mut n = notes_core::read(note)?;
        if !notes_core::assign_with_link(&mut n, line, title, thread_id) {
            return Ok(false);
        }
        notes_core::save(note, &n.body, n.pinned)?;
        self.reload(cx);
        Ok(true)
    }

    /// Marks the task at `note:line` done and reloads. `false` when it was already done or when
    /// that line is not a task.
    pub fn complete_task(
        &mut self,
        note: &Path,
        line: usize,
        cx: &mut Context<Self>,
    ) -> Result<bool, NoteError> {
        let mut n = notes_core::read(note)?;
        let Some(body) = notes_core::set_task_done(&n.body, line, true) else {
            return Ok(false);
        };
        if body == n.body {
            return Ok(false);
        }
        n.body = body;
        notes_core::save(note, &n.body, n.pinned)?;
        self.reload(cx);
        Ok(true)
    }

    /// Flips the task at `note:line` and reloads.
    pub fn toggle_task(
        &mut self,
        note: &Path,
        line: usize,
        cx: &mut Context<Self>,
    ) -> Result<bool, NoteError> {
        let mut n = notes_core::read(note)?;
        if !notes_core::toggle_task(&mut n, line) {
            return Ok(false);
        }
        notes_core::save(note, &n.body, n.pinned)?;
        self.reload(cx);
        Ok(true)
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

    /// The first `limit` note titles (the project's first), for the "send to note" picker.
    pub fn recent_titles(&self, limit: usize) -> Vec<String> {
        self.entries
            .iter()
            .take(limit)
            .map(|e| e.note.title.clone())
            .collect()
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

    /// "Enviar al chat": `text` goes to the chat in front (empty text is ignored).
    pub fn send_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        cx.emit(NotesEvent::SendText {
            text,
            root: self.project_root.clone(),
        });
    }

    /// "Enviar a la terminal": the host pastes `text` (empty text is ignored).
    pub fn send_to_terminal(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        cx.emit(NotesEvent::SendToTerminal { text });
    }

    /// Asks the host to open a chat for the task and, once it has a thread, call
    /// [`NotesModel::assign_task`].
    pub fn request_assign_task(
        &mut self,
        note: PathBuf,
        line: usize,
        text: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        cx.emit(NotesEvent::AssignTask {
            note,
            line,
            text,
            root: self.project_root.clone(),
        });
    }

    /// "Atajos de Markdown" from the palette: opens the notes panel's shortcuts sheet.
    pub fn show_shortcuts(&mut self, cx: &mut Context<Self>) {
        cx.emit(NotesEvent::ShowShortcuts);
    }

    /// A task assigned to `thread` was clicked: the host opens its chat.
    pub fn open_thread(&mut self, thread: i64, cx: &mut Context<Self>) {
        cx.emit(NotesEvent::OpenThread { thread });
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
