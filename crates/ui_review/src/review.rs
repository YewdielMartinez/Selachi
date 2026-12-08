//! `ReviewView`: the multi-file diff review (A9). A file list on the left, the unified diff of the
//! selected file on the right, and line notes: click the line-number gutter (shift-click another
//! line to select a range) and a note editor opens right under the line; saved notes stay as cards
//! with their state (Borrador / Enviada / Resuelta). "Enviar al agente" builds the Markdown message
//! and emits [`ReviewEvent::SendToAgent`]; the host delivers it and calls `mark_sent`.
//!
//! Zero idle cost: no watchers and no timers. The diff loads in the background executor on open and
//! on [`ReviewView::refresh`]; notes are re-anchored to the new lines when it arrives.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Hsla, KeyDownEvent,
    Modifiers, ScrollHandle, Subscription, Task, Window, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{Icon, RowMenus, Spinner};

use crate::diff::{DiffRow, FileDiff, ReviewSource, load_source};
use crate::markdown::build_markdown;
use crate::note::{Note, NoteId, NoteRef, NoteSet, NoteState, Side};
use crate::store::{ReviewStore, draft_key};
use crate::tone::{Tone, ink, tint};

mod diff;
mod files;
mod header;
mod notes;


/// Rows of one file painted before the "show more" button.
pub const ROW_PAGE: usize = 1_200;
/// Row height (Geist Mono 13).
const ROW_H: f32 = 19.0;
/// Approximate advance of one mono column at 13 px.
const CH: f32 = 7.9;
/// Lines longer than this are cut (a minified bundle is one huge line).
const MAX_LINE_BYTES: usize = 1_200;
/// Width of the review's own zone under which the file list starts hidden.
const COMPACT_BELOW_PX: f32 = 720.0;

/// What the review tells the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    /// Deliver `markdown` to the agent (a terminal tab running it, or a chat thread), then call
    /// [`ReviewView::mark_sent`] / `ReviewTab::mark_sent` with the `notes` ids.
    SendToAgent {
        markdown: String,
        notes: Vec<NoteRef>,
    },
    /// Notes were added, edited, removed or changed state: persist `export_notes()` if you want to.
    NotesChanged { total: usize, drafts: usize },
}

enum Load {
    Loading,
    Ready,
    Failed(String),
}

struct Editor {
    path: String,
    side: Side,
    /// The line first clicked (the fixed end of a shift-click range).
    anchor: usize,
    start: usize,
    end: usize,
    editing: Option<NoteId>,
    field: Entity<ui_kit::TextArea>,
    _sub: Subscription,
}

/// The review content view.
pub struct ReviewView {
    source: ReviewSource,
    theme: Theme,
    load: Load,
    /// A (re)load is running in the background.
    loading: bool,
    files: Vec<FileDiff>,
    selected: usize,
    notes: NoteSet,
    editor: Option<Editor>,
    focus: FocusHandle,
    /// The diff pane (its scroll position also drives PageUp / PageDown / Home / End).
    scroll: ScrollHandle,
    /// The file list pane and its own scroll position.
    files_focus: FocusHandle,
    files_scroll: ScrollHandle,
    /// The context menu of each file row (right click and its "..." button).
    file_menus: RowMenus,
    /// `None` = decide from the width of the view's own zone.
    files_open: Option<bool>,
    measured: ui_kit::MeasuredWidth,
    shown_rows: usize,
    task: Option<Task<()>>,
    /// A file to select once the first load arrives (a history link asks for one file).
    pending_path: Option<String>,
}

impl EventEmitter<ReviewEvent> for ReviewView {}

impl Focusable for ReviewView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn state_colors(theme: &Theme, state: NoteState) -> (Hsla, Hsla) {
    match state {
        NoteState::Draft => (tint(theme, Tone::Warning, 0.20), ink(theme, Tone::Warning)),
        NoteState::Sent => (tint(theme, Tone::Info, 0.20), ink(theme, Tone::Info)),
        NoteState::Resolved => (tint(theme, Tone::Success, 0.20), ink(theme, Tone::Success)),
    }
}

fn gutter_width(digits: usize) -> f32 {
    (digits as f32 * CH).ceil() + 20.0
}

fn digits_of(file: &FileDiff) -> usize {
    let max = file
        .rows
        .iter()
        .filter_map(|r| {
            if let DiffRow::Line(l) = r {
                Some(l)
            } else {
                None
            }
        })
        .flat_map(|l| [l.old_line, l.new_line])
        .flatten()
        .max()
        .unwrap_or(1);
    max.to_string().len().max(2)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl ReviewView {
    pub fn new(source: ReviewSource, theme: Theme, cx: &mut Context<Self>) -> Self {
        let notes = ReviewStore::global(cx)
            .get(&draft_key(&source))
            .cloned()
            .unwrap_or_default();
        let mut this = Self {
            source,
            theme,
            load: Load::Loading,
            loading: false,
            files: Vec::new(),
            selected: 0,
            notes,
            editor: None,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            files_focus: cx.focus_handle(),
            files_scroll: ScrollHandle::new(),
            file_menus: RowMenus::new(),
            files_open: None,
            measured: ui_kit::MeasuredWidth::new(COMPACT_BELOW_PX),
            shown_rows: ROW_PAGE,
            task: None,
            pending_path: None,
        };
        this.refresh(cx);
        this
    }

    // ------------------------------------------------------------------------- public API

    pub fn source(&self) -> &ReviewSource {
        &self.source
    }

    /// The notes of this review.
    pub fn notes(&self) -> &NoteSet {
        &self.notes
    }

    /// The loaded files (empty while loading).
    pub fn files(&self) -> &[FileDiff] {
        &self.files
    }

    /// Scroll position of the diff pane (a host can read it or `set_offset` it, e.g. to show a line).
    pub fn diff_scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Scroll position of the file list pane.
    pub fn files_scroll(&self) -> &ScrollHandle {
        &self.files_scroll
    }

    /// The focus handle of the file list pane (tests).
    #[cfg(test)]
    pub(crate) fn files_focus_handle(&self) -> FocusHandle {
        self.files_focus.clone()
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn load_error(&self) -> Option<&str> {
        match &self.load {
            Load::Failed(e) => Some(e),
            _ => None,
        }
    }

    /// Path of the selected file.
    pub fn selected_path(&self) -> Option<&str> {
        self.files.get(self.selected).map(|f| f.path.as_str())
    }

    /// Number of notes in the review and how many are still drafts.
    pub fn counts(&self) -> (usize, usize) {
        (self.notes.len(), self.notes.count(NoteState::Draft))
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        if let Some(ed) = &self.editor {
            ed.field.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        cx.notify();
    }

    /// Reads the diff again in the background and re-anchors the notes to the new lines.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        let source = self.source.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { load_source(&source) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = bg.await;
            let _ = this.update(cx, |this, cx| this.finish_load(result, cx));
        }));
        cx.notify();
    }

    fn finish_load(&mut self, result: Result<Vec<FileDiff>, String>, cx: &mut Context<Self>) {
        self.loading = false;
        self.task = None;
        match result {
            Ok(files) => {
                let keep = self.selected_path().map(str::to_owned);
                let present: std::collections::BTreeSet<String> =
                    files.iter().map(|f| f.path.clone()).collect();
                for f in &files {
                    if self.notes.paths().contains(f.path.as_str()) {
                        self.notes.reanchor_path(
                            &f.path,
                            &f.side_lines(Side::Old),
                            &f.side_lines(Side::New),
                        );
                    }
                }
                self.notes.mark_missing_stale(&present);
                self.files = files;
                self.selected = keep
                    .and_then(|p| self.files.iter().position(|f| f.path == p))
                    .unwrap_or(0);
                if let Some(i) = self
                    .pending_path
                    .take()
                    .and_then(|p| self.files.iter().position(|f| f.path == p))
                {
                    self.selected = i;
                }
                self.shown_rows = ROW_PAGE;
                self.load = Load::Ready;
                self.persist(cx);
            }
            Err(e) => self.load = Load::Failed(e),
        }
        // An open editor whose line vanished keeps working: it only needs its path to exist.
        if let Some(ed) = &self.editor
            && !self.files.iter().any(|f| f.path == ed.path)
        {
            self.editor = None;
        }
        cx.notify();
    }

    /// Selects a file by its repository-relative path.
    pub fn select_path(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(i) = self.files.iter().position(|f| f.path == path) {
            self.select(i, cx);
        }
    }

    /// Selects `path` now if it is loaded, else as soon as the first load arrives.
    pub fn reveal_path(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.files.iter().any(|f| f.path == path) {
            self.select_path(path, cx);
        } else {
            self.pending_path = Some(path.to_string());
        }
    }

    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.files.len() && i != self.selected {
            self.selected = i;
            self.shown_rows = ROW_PAGE;
            self.editor = None;
            self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            cx.notify();
        }
    }

    /// Keyboard scrolling of the pane that has the focus (the file list or the diff): PageUp /
    /// PageDown move a page, Home / End go to the ends. Up / Down pick the previous / next file
    /// while the file list has the focus. Home / End are left to the note editor while it is open.
    fn pane_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.keystroke.modifiers != Modifiers::none() {
            return;
        }
        let in_files = self.files_focus.is_focused(window);
        let key = ev.keystroke.key.as_str();
        if in_files && matches!(key, "up" | "down") {
            let next = if key == "up" {
                self.selected.saturating_sub(1)
            } else {
                self.selected + 1
            };
            self.select(next, cx);
            cx.stop_propagation();
            return;
        }
        if !in_files
            && self.editor.is_some()
            && matches!(
                key,
                "home" | "end" | "up" | "down" | "left" | "right" | "space"
            )
        {
            return;
        }
        let handle = if in_files {
            &self.files_scroll
        } else {
            &self.scroll
        };
        if ui_kit::scroll_by_key(
            handle,
            key,
            ev.keystroke.modifiers,
            ui_kit::ScrollAxis::Vertical,
        ) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// The host delivered the message: `Draft` -> `Sent` for those notes.
    pub fn mark_sent(&mut self, ids: &[NoteId], cx: &mut Context<Self>) {
        if self.notes.mark_sent(ids) > 0 {
            self.notes_changed(cx);
        }
    }

    /// `Sent` / `Draft` -> `Resolved`.
    pub fn mark_resolved(&mut self, ids: &[NoteId], cx: &mut Context<Self>) {
        let mut any = false;
        for id in ids {
            any |= self.notes.set_state(*id, NoteState::Resolved);
        }
        if any {
            self.notes_changed(cx);
        }
    }

    /// The notes of this review as JSON (for the host to store).
    pub fn export_notes(&self) -> String {
        self.notes.to_json()
    }

    /// Merges notes exported earlier; returns how many were added. Notes are re-anchored on the
    /// next [`ReviewView::refresh`] (or right away when the diff is loaded).
    pub fn import_notes(&mut self, json: &str, cx: &mut Context<Self>) -> Result<usize, String> {
        let added = self.notes.merge_json(json)?;
        if added > 0 {
            for f in &self.files {
                self.notes.reanchor_path(
                    &f.path,
                    &f.side_lines(Side::Old),
                    &f.side_lines(Side::New),
                );
            }
            self.notes_changed(cx);
        }
        Ok(added)
    }

    /// Builds the message for the drafts and emits [`ReviewEvent::SendToAgent`]. Returns `false`
    /// when there is nothing to send.
    pub fn send(&mut self, cx: &mut Context<Self>) -> bool {
        let drafts: Vec<&Note> = self.notes.drafts().collect();
        if drafts.is_empty() {
            return false;
        }
        let message = build_markdown(&self.source.phrase(), &drafts);
        let refs: Vec<NoteRef> = drafts.iter().map(|n| NoteRef::from(*n)).collect();
        cx.emit(ReviewEvent::SendToAgent {
            markdown: message.markdown,
            notes: refs,
        });
        true
    }

    // ------------------------------------------------------------------------- editing

    /// Opens the editor on `line` of `side` in the selected file (what a gutter click does).
    /// With `extend` (shift) and an editor already open on that side, the range grows instead.
    pub fn begin_note(
        &mut self,
        side: Side,
        line: usize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.selected_path().map(str::to_owned) else {
            return;
        };
        if extend
            && let Some(ed) = &mut self.editor
            && ed.editing.is_none()
            && ed.path == path
            && ed.side == side
        {
            ed.start = ed.anchor.min(line);
            ed.end = ed.anchor.max(line);
            cx.notify();
            return;
        }
        self.open_editor(path, side, line, line, None, "", window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_editor(
        &mut self,
        path: String,
        side: Side,
        start: usize,
        end: usize,
        editing: Option<NoteId>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme = self.theme;
        // `Enter` adds a line, `Ctrl+Enter` saves (the editor of a note is a small document).
        let field = cx.new(|cx| {
            ui_kit::TextArea::area(theme, cx)
                .lines(3, 12)
                .enter_mode(ui_kit::EnterMode::Newline)
                .placeholder("Escribe tu nota para el agente...")
        });
        field.update(cx, |f, cx| f.set_text(text, cx));
        let sub = cx.subscribe(
            &field,
            |this, _, ev: &ui_kit::TextFieldEvent, cx| match ev {
                ui_kit::TextFieldEvent::Submit => this.save_editor(cx),
                ui_kit::TextFieldEvent::Cancel => this.cancel_editor(cx),
                ui_kit::TextFieldEvent::Changed => cx.notify(),
                ui_kit::TextFieldEvent::SubmitReverse
                | ui_kit::TextFieldEvent::Blur
                | ui_kit::TextFieldEvent::Nav(_) => {}
            },
        );
        field.read(cx).focus(window);
        self.editor = Some(Editor {
            path,
            side,
            anchor: start,
            start,
            end,
            editing,
            field,
            _sub: sub,
        });
        cx.notify();
    }

    /// Saves the editor's text as a new note (or as the new text of the note being edited). An
    /// empty text just closes the editor.
    pub fn save_editor(&mut self, cx: &mut Context<Self>) {
        let Some(ed) = self.editor.take() else { return };
        let text = ed.field.read(cx).text().trim().to_string();
        if text.is_empty() {
            cx.notify();
            return;
        }
        match ed.editing {
            Some(id) => {
                self.notes.set_text(id, &text);
            }
            None => {
                self.add_note(&ed.path, ed.side, ed.start, ed.end, &text, cx);
                return;
            }
        }
        self.notes_changed(cx);
    }

    /// Adds a draft note on `start..=end` of `side` of `path` (what saving the editor does; also
    /// for hosts that create notes themselves). The excerpt comes from the loaded diff; `None`
    /// when `text` is empty.
    pub fn add_note(
        &mut self,
        path: &str,
        side: Side,
        start: usize,
        end: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Option<NoteId> {
        if text.trim().is_empty() {
            return None;
        }
        let lines = self
            .files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.side_lines(side))
            .unwrap_or_default();
        let id = self.notes.next_id();
        self.notes.push(Note::new(
            id,
            path,
            side,
            start,
            end,
            text,
            &lines,
            now_secs(),
        ));
        self.notes_changed(cx);
        Some(id)
    }

    pub fn cancel_editor(&mut self, cx: &mut Context<Self>) {
        if self.editor.take().is_some() {
            cx.notify();
        }
    }

    /// Whether the note editor is open.
    pub fn is_editing(&self) -> bool {
        self.editor.is_some()
    }

    /// The text typed in the editor, if it is open.
    pub fn editor_text(&self, cx: &App) -> Option<String> {
        self.editor
            .as_ref()
            .map(|e| e.field.read(cx).text().to_string())
    }

    /// Sets the editor text (tests, scripted demos).
    pub fn set_editor_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(ed) = &self.editor {
            ed.field.update(cx, |f, cx| f.set_text(text, cx));
        }
    }

    pub(crate) fn edit_note(&mut self, id: NoteId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(n) = self.notes.get(id) else { return };
        let (path, side, start, end, text) =
            (n.path.clone(), n.side, n.start, n.end, n.text.clone());
        if let Some(i) = self.files.iter().position(|f| f.path == path) {
            self.select(i, cx);
        }
        self.open_editor(path, side, start, end, Some(id), &text, window, cx);
    }

    pub(crate) fn delete_note(&mut self, id: NoteId, cx: &mut Context<Self>) {
        if self.editor.as_ref().is_some_and(|e| e.editing == Some(id)) {
            self.editor = None;
        }
        if self.notes.remove(id) {
            self.notes_changed(cx);
        }
    }

    fn set_note_state(&mut self, id: NoteId, state: NoteState, cx: &mut Context<Self>) {
        if self.notes.set_state(id, state) {
            self.notes_changed(cx);
        }
    }

    fn notes_changed(&mut self, cx: &mut Context<Self>) {
        self.persist(cx);
        let (total, drafts) = self.counts();
        cx.emit(ReviewEvent::NotesChanged { total, drafts });
        cx.notify();
    }

    fn persist(&self, cx: &mut Context<Self>) {
        ReviewStore::global(cx).set(draft_key(&self.source), self.notes.clone());
    }

    /// Stops background work (the diff load). Notes stay in the store.
    pub fn release(&mut self) {
        self.task = None;
        self.loading = false;
    }
}

impl Render for ReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let c = theme.colors;
        let compact = self.measured.narrow(window);
        let files_open = self.files_open.unwrap_or(!compact);

        let body: AnyElement = match &self.load {
            Load::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .text_size(px(theme.typography.ui_size_md))
                .text_color(c.muted)
                .child(Spinner::new(c.accent))
                .child("Leyendo los cambios...")
                .into_any_element(),
            Load::Failed(e) => self.message(Icon::Alert, e.clone()),
            Load::Ready if self.files.is_empty() => {
                self.message(Icon::Check, "No hay cambios que revisar")
            }
            Load::Ready => {
                let diff = self.diff_body(cx);
                let mut row = div().flex_1().min_h_0().flex().flex_row();
                if files_open {
                    row = row.child(self.file_list(cx));
                }
                row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .py(px(8.0))
                        .flex()
                        .flex_col()
                        .child(diff),
                )
                .into_any_element()
            }
        };

        div()
            .key_context("ReviewView")
            .track_focus(&self.focus)
            .on_key_down(
                cx.listener(|this, ev: &KeyDownEvent, window, cx| this.pane_key(ev, window, cx)),
            )
            .relative()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(Radius::MD))
            .bg(c.surface_0)
            .font_family(theme.typography.ui_family)
            .text_color(c.text)
            .child(self.measured.probe())
            .child(self.header(cx, compact))
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}
