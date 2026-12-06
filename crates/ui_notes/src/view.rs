//! The notes panel (`PanelProvider` id `"notes"`): a list with instant search and a project /
//! global filter, and an editor with autosave, a Markdown preview, `[[links]]` and "Enviar al
//! agente". One column: the list, or the open note with a back button; it works from 240 px up.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AnyView, AppContext as _, ClickEvent, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, px,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone};
use theme::{Radius, Theme, tokens};
use ui_chat::{ParsedMd, parse_markdown, render_md};
use ui_kit::{
    Checkbox, EmptyState, EnterMode, GhostButton, IconButton, ListRow, MenuItem, Pill, ReflowList,
    RowMenus, SavePhase, SaveStatus, ScrollArea, SectionLabel, SegmentedControl, TextField,
    TextFieldEvent,
};

use crate::editor;
use crate::model::{Entry, NoteScope, NotesModel};

/// Registry id of the panel.
pub const PANEL_ID: &str = "notes";

/// The autosave pause after the last keystroke.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(700);

/// Registers the panel. Hand it the shared [`NotesModel`] (the app keeps one for the palette too).
pub struct NotesPanelProvider {
    model: Entity<NotesModel>,
}

impl NotesPanelProvider {
    pub fn new(model: Entity<NotesModel>) -> Self {
        Self { model }
    }
}

impl PanelProvider for NotesPanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Notas".into()
    }

    fn icon(&self) -> Icon {
        Icon::Note
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[
            PanelZone::Right,
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
        ]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut gpui::App) -> AnyView {
        let model = self.model.clone();
        let root = ctx.project_root.clone();
        model.update(cx, |m, cx| m.set_project_root(root, cx));
        let theme = ctx.theme;
        cx.new(|cx| NotesPanel::new(model, theme, cx)).into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut gpui::App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<NotesPanel>() else {
            return false;
        };
        let root = ctx.project_root.clone();
        self.model.update(cx, |m, cx| m.set_project_root(root, cx));
        let theme = ctx.theme;
        panel.update(cx, |p, cx| p.set_theme(theme, cx));
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Project,
    Global,
}

impl Filter {
    fn admits(self, scope: NoteScope) -> bool {
        match self {
            Filter::All => true,
            Filter::Project => scope == NoteScope::Project,
            Filter::Global => scope == NoteScope::Global,
        }
    }
}

/// The note open in the editor.
#[derive(Clone, Debug)]
struct Open {
    path: PathBuf,
    scope: NoteScope,
    pinned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuKind {
    /// `/` at the start of a line: commands, filtered as the user types.
    Slash,
    /// Autocomplete of an open `[[`.
    NoteLink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MenuAction {
    Command(notes_core::Command),
    Note(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MenuRow {
    label: SharedString,
    hint: SharedString,
    action: MenuAction,
}

/// The small popover over the editor (slash commands or `[[note]]` autocomplete).
struct Menu {
    kind: MenuKind,
    rows: Vec<MenuRow>,
    selected: usize,
}

/// The rows × columns prompt of "Insertar tabla".
struct TablePrompt {
    rows: Entity<TextField>,
    cols: Entity<TextField>,
    _subs: Vec<Subscription>,
}

pub struct NotesPanel {
    model: Entity<NotesModel>,
    theme: Theme,
    filter: Filter,
    search: Entity<TextField>,
    query: String,
    open: Option<Open>,
    editor: Option<Entity<TextField>>,
    editor_subs: Vec<Subscription>,
    /// `[[targets]]` of the open note, refreshed on every edit.
    links: Vec<String>,
    preview: bool,
    parsed: Option<ParsedMd>,
    phase: SavePhase,
    dirty: bool,
    save_task: Option<Task<()>>,
    rename: Option<Entity<TextField>>,
    rename_subs: Vec<Subscription>,
    confirm_delete: bool,
    notice: Option<SharedString>,
    menu: Option<Menu>,
    table_prompt: Option<TablePrompt>,
    shortcuts: bool,
    /// Right-click / "..." menus of the rows of the list.
    menus: RowMenus,
    _subs: Vec<Subscription>,
}

impl NotesPanel {
    pub fn new(model: Entity<NotesModel>, theme: Theme, cx: &mut Context<Self>) -> Self {
        editor::install_keys(cx);
        let search = cx.new(|cx| TextField::new(theme, cx).placeholder("Buscar notas…"));
        let mut subs = Vec::new();
        subs.push(
            cx.subscribe(&search, |this, field, ev: &TextFieldEvent, cx| {
                if let TextFieldEvent::Changed = ev {
                    this.query = field.read(cx).text().to_string();
                    cx.notify();
                }
            }),
        );
        subs.push(cx.subscribe(&model, |this, _, ev: &crate::NotesEvent, cx| {
            // A note deleted or moved outside the panel closes its editor (nothing is written back).
            if let Some(open) = &this.open
                && !open.path.exists()
            {
                this.detach();
            }
            if matches!(ev, crate::NotesEvent::ShowShortcuts) {
                this.shortcuts = true;
                this.close_menu(cx);
            }
            cx.notify();
        }));
        Self {
            model,
            theme,
            filter: Filter::All,
            search,
            query: String::new(),
            open: None,
            editor: None,
            editor_subs: Vec::new(),
            links: Vec::new(),
            preview: false,
            parsed: None,
            phase: SavePhase::Idle,
            dirty: false,
            save_task: None,
            rename: None,
            rename_subs: Vec::new(),
            confirm_delete: false,
            notice: None,
            menu: None,
            table_prompt: None,
            shortcuts: false,
            menus: RowMenus::new(),
            _subs: subs,
        }
    }

    /// Sets the search text (the same as typing it).
    pub fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.query = query.to_string();
        self.search.update(cx, |f, cx| f.set_text(query, cx));
        cx.notify();
    }

    /// The palette tone changed (light / dark): the fields and the view follow.
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        let mut fields: Vec<Entity<TextField>> = std::iter::once(self.search.clone())
            .chain(self.editor.clone())
            .chain(self.rename.clone())
            .collect();
        if let Some(prompt) = &self.table_prompt {
            fields.push(prompt.rows.clone());
            fields.push(prompt.cols.clone());
        }
        for f in fields {
            f.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        cx.notify();
    }

    /// Path of the open note (tests and the host).
    pub fn open_path_now(&self) -> Option<&Path> {
        self.open.as_ref().map(|o| o.path.as_path())
    }

    /// Text of the open editor (tests and the host).
    pub fn editor_text(&self, cx: &gpui::App) -> Option<String> {
        self.editor.as_ref().map(|e| e.read(cx).text().to_string())
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Opens `path` (scope `scope`) in the editor. Pending edits of the previous note are saved first.
    pub fn open_note(
        &mut self,
        path: PathBuf,
        scope: NoteScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush(cx);
        editor::install_keys(cx);
        let note = match notes_core::read(&path) {
            Ok(n) => n,
            Err(e) => {
                self.notice = Some(format!("No se pudo abrir la nota: {e}").into());
                cx.notify();
                return;
            }
        };
        let theme = self.theme;
        let panel = cx.entity().downgrade();
        let editor = cx.new(|cx| {
            let panel = panel.clone();
            TextField::area(theme, cx)
                .bare()
                .monospace(true)
                .enter_mode(EnterMode::Newline)
                .lines(12, 100_000)
                .placeholder("Escribe en Markdown. Enlaza otra nota con [[nombre]].")
                .on_key_intercept(move |event, state, window, cx| {
                    let Some(panel) = panel.upgrade() else {
                        return false;
                    };
                    panel.update(cx, |panel, cx| {
                        panel.intercept_key(event, state, window, cx)
                    })
                })
        });
        editor.update(cx, |e, cx| e.set_text(&note.body, cx));
        let sub = cx.subscribe(&editor, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed => this.on_edit(cx),
            TextFieldEvent::Blur => this.flush(cx),
            TextFieldEvent::Nav(nav) => this.on_nav(*nav, cx),
            TextFieldEvent::Cancel => this.on_cancel(cx),
            _ => {}
        });
        editor.read(cx).focus(window);
        self.links = notes_core::links(&note.body);
        self.open = Some(Open {
            path,
            scope,
            pinned: note.pinned,
        });
        self.editor = Some(editor);
        self.editor_subs = vec![sub];
        self.preview = false;
        self.parsed = None;
        self.dirty = false;
        self.phase = SavePhase::Idle;
        self.confirm_delete = false;
        self.notice = None;
        self.menu = None;
        self.table_prompt = None;
        self.shortcuts = false;
        cx.notify();
    }

    /// Clears the editor without saving anything.
    fn detach(&mut self) {
        self.open = None;
        self.editor = None;
        self.editor_subs.clear();
        self.links.clear();
        self.parsed = None;
        self.dirty = false;
        self.save_task = None;
        self.rename = None;
        self.rename_subs.clear();
        self.confirm_delete = false;
        self.phase = SavePhase::Idle;
        self.menu = None;
        self.table_prompt = None;
        self.shortcuts = false;
    }

    /// Writes the open note now if it has unsaved edits (synchronous: a small file, on a user
    /// action such as switching notes or leaving the field).
    fn flush(&mut self, cx: &mut Context<Self>) {
        if !self.dirty {
            return;
        }
        let (Some(open), Some(editor)) = (self.open.clone(), self.editor.clone()) else {
            return;
        };
        let body = editor.read(cx).text().to_string();
        self.dirty = false;
        self.save_task = None;
        match notes_core::save(&open.path, &body, open.pinned) {
            Ok(()) => {
                self.phase = SavePhase::Saved(None);
                self.model
                    .update(cx, |m, cx| m.note_saved(&open.path, &body, open.pinned, cx));
            }
            Err(e) => {
                log::warn!("notes: saving {} failed: {e}", open.path.display());
                self.phase = SavePhase::Error(None);
            }
        }
        cx.notify();
    }

    fn on_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        self.links = notes_core::links(editor.read(cx).text());
        self.dirty = true;
        self.parsed = None;
        self.phase = SavePhase::Dirty;
        self.refresh_menus(cx);
        // One pause after the last key; a new edit replaces the pending task (dropping it cancels it).
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |v, cx| v.save_now(cx));
        }));
        cx.notify();
    }

    fn save_now(&mut self, cx: &mut Context<Self>) {
        if !self.dirty {
            return;
        }
        let (Some(open), Some(editor)) = (self.open.clone(), self.editor.clone()) else {
            return;
        };
        let body = editor.read(cx).text().to_string();
        self.dirty = false;
        self.phase = SavePhase::Saving;
        let write = body.clone();
        let path = open.path.clone();
        let pinned = open.pinned;
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let target = path.clone();
            let ok = cx
                .background_executor()
                .spawn(async move { notes_core::save(&target, &write, pinned).is_ok() })
                .await;
            let _ = this.update(cx, |v, cx| v.saved(path, body, pinned, ok, cx));
        }));
        cx.notify();
    }

    fn saved(
        &mut self,
        path: PathBuf,
        body: String,
        pinned: bool,
        ok: bool,
        cx: &mut Context<Self>,
    ) {
        // A save that finishes after the user moved to another note only updates the model.
        let current = self.open.as_ref().is_some_and(|o| o.path == path);
        if ok {
            if current {
                self.phase = if self.dirty {
                    SavePhase::Dirty
                } else {
                    SavePhase::Saved(None)
                };
            }
            self.model
                .update(cx, |m, cx| m.note_saved(&path, &body, pinned, cx));
        } else if current {
            self.phase = SavePhase::Error(None);
        }
        cx.notify();
    }

    fn set_filter(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.filter = match ix {
            1 => Filter::Project,
            2 => Filter::Global,
            _ => Filter::All,
        };
        cx.notify();
    }

    /// Switches between the editor and the rendered Markdown.
    pub fn set_preview(&mut self, preview: bool, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor
            && preview
        {
            let text = editor.read(cx).text().to_string();
            self.parsed = Some(parse_markdown(&text));
        }
        self.preview = preview;
        cx.notify();
    }

    /// Entries that pass the filter and the search, best match first.
    pub(crate) fn visible(&self, cx: &gpui::App) -> Vec<usize> {
        let m = self.model.read(cx);
        let idx: Vec<usize> = m
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| self.filter.admits(e.scope))
            .map(|(i, _)| i)
            .collect();
        let q = self.query.trim();
        if q.is_empty() {
            return idx;
        }
        let entries = m.entries();
        notes_core::search(idx.iter().map(|&i| &entries[i].note), q)
            .into_iter()
            .map(|p| idx[p])
            .collect()
    }

    fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.open.clone() else {
            return;
        };
        self.flush(cx);
        let pinned = !open.pinned;
        match self
            .model
            .update(cx, |m, cx| m.set_pinned(&open.path, pinned, cx))
        {
            Ok(()) => {
                if let Some(o) = self.open.as_mut() {
                    o.pinned = pinned;
                }
            }
            Err(e) => self.notice = Some(format!("No se pudo fijar: {e}").into()),
        }
        cx.notify();
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open.clone() else {
            return;
        };
        self.flush(cx);
        let title = open
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let theme = self.theme;
        let field = cx.new(|cx| {
            TextField::new(theme, cx)
                .placeholder("Nombre de la nota")
                .with_text(&title)
        });
        field.update(cx, |f, cx| f.select_all(cx));
        field.read(cx).focus(window);
        let sub = cx.subscribe(&field, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Submit => this.commit_rename(cx),
            TextFieldEvent::Cancel => this.cancel_rename(cx),
            _ => {}
        });
        self.rename = Some(field);
        self.rename_subs = vec![sub];
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.rename = None;
        self.rename_subs.clear();
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let (Some(field), Some(open)) = (self.rename.clone(), self.open.clone()) else {
            return;
        };
        let name = field.read(cx).text().trim().to_string();
        self.rename = None;
        self.rename_subs.clear();
        if name.is_empty() {
            cx.notify();
            return;
        }
        match self
            .model
            .update(cx, |m, cx| m.rename(&open.path, &name, cx))
        {
            Ok(new_path) => {
                if let Some(o) = self.open.as_mut() {
                    o.path = new_path;
                }
                self.notice = None;
            }
            Err(e) => self.notice = Some(format!("No se pudo renombrar: {e}").into()),
        }
        cx.notify();
    }

    fn delete_confirmed(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.open.clone() else {
            return;
        };
        // The text is not written back: the note is going away.
        self.dirty = false;
        match self.model.update(cx, |m, cx| m.delete(&open.path, cx)) {
            Ok(()) => self.detach(),
            Err(e) => {
                self.confirm_delete = false;
                self.notice = Some(format!("No se pudo borrar: {e}").into());
            }
        }
        cx.notify();
    }

    fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush(cx);
        match self.model.update(cx, |m, cx| m.quick_note(cx)) {
            Ok((path, scope)) => self.open_note(path, scope, window, cx),
            Err(e) => {
                self.notice = Some(format!("No se pudo crear la nota: {e}").into());
                cx.notify();
            }
        }
    }

    /// A `[[target]]` link: opens the note it names, or creates it in the same folder.
    fn follow_link(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.flush(cx);
        let found = self
            .model
            .read(cx)
            .find(target)
            .map(|e| (e.note.path.clone(), e.scope));
        if let Some((path, scope)) = found {
            self.open_note(path, scope, window, cx);
            return;
        }
        let scope = self.open.as_ref().map_or(NoteScope::Global, |o| o.scope);
        match self.model.update(cx, |m, cx| m.create(scope, target, cx)) {
            Ok(path) => self.open_note(path, scope, window, cx),
            Err(e) => {
                self.notice = Some(format!("No se pudo crear «{target}»: {e}").into());
                cx.notify();
            }
        }
    }

    fn send_to_agent(&mut self, cx: &mut Context<Self>) {
        self.flush(cx);
        if let Some(open) = self.open.clone() {
            self.model
                .update(cx, |m, cx| m.send_to_agent(open.path, cx));
        }
    }

    /// The selection of the editor, or the whole note when nothing is selected.
    fn current_text(&self, cx: &gpui::App) -> String {
        let Some(editor) = &self.editor else {
            return String::new();
        };
        let field = editor.read(cx);
        let selection = field.selection();
        if selection.is_empty() {
            field.text().to_string()
        } else {
            field.text().get(selection).unwrap_or_default().to_string()
        }
    }

    fn send_chat(&mut self, cx: &mut Context<Self>) {
        self.flush(cx);
        let text = self.current_text(cx);
        self.model.update(cx, |m, cx| m.send_text(text, cx));
    }

    fn send_to_terminal(&mut self, cx: &mut Context<Self>) {
        self.flush(cx);
        let text = self.current_text(cx);
        self.model.update(cx, |m, cx| m.send_to_terminal(text, cx));
    }

    // ---- Markdown editing -----------------------------------------------------------------

    /// Text and selection of the open editor.
    fn caret_state(&self, cx: &gpui::App) -> Option<(String, std::ops::Range<usize>)> {
        self.editor.as_ref().map(|e| editor::state(e, cx))
    }

    fn apply(&mut self, edit: Option<notes_core::Edit>, cx: &mut Context<Self>) {
        let (Some(editor), Some(edit)) = (self.editor.clone(), edit) else {
            return;
        };
        editor::apply_edit(&editor, edit, cx);
    }

    fn clipboard(&self, cx: &gpui::App) -> Option<String> {
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    fn toggle_mark(&mut self, mark: &str, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_inline(&text, sel, mark), cx);
    }

    pub fn bold(&mut self, cx: &mut Context<Self>) {
        self.toggle_mark("**", cx);
    }

    pub fn italic(&mut self, cx: &mut Context<Self>) {
        self.toggle_mark("*", cx);
    }

    pub fn strike(&mut self, cx: &mut Context<Self>) {
        self.toggle_mark("~~", cx);
    }

    pub fn code(&mut self, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_code(&text, sel), cx);
    }

    pub fn link(&mut self, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        let clip = self.clipboard(cx);
        let has_url = clip.as_deref().is_some_and(notes_core::looks_like_url);
        let mut edit = notes_core::toggle_link(&text, sel, clip.as_deref());
        if !has_url && let Some(edit) = edit.as_mut() {
            editor::select_url_placeholder(edit);
        }
        self.apply(edit, cx);
    }

    pub fn note_link(&mut self, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_note_link(&text, sel, None), cx);
    }

    pub fn heading(&mut self, level: u8, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_heading(&text, sel, level), cx);
    }

    pub fn list(&mut self, kind: notes_core::ListKind, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_list(&text, sel, kind), cx);
    }

    /// `Tab` / `Shift+Tab`: a table cell, or a list indent.
    fn indent(&mut self, backward: bool, cx: &mut Context<Self>) {
        let Some((text, sel)) = self.caret_state(cx) else {
            return;
        };
        if sel.is_empty() && notes_core::in_table(&text, sel.start) {
            self.apply(notes_core::table_tab(&text, sel.start, backward), cx);
            return;
        }
        self.apply(notes_core::indent_list(&text, sel, backward), cx);
    }

    pub fn toggle_task_at_caret(&mut self, cx: &mut Context<Self>) {
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        self.apply(notes_core::toggle_task_at(&text, caret.start), cx);
    }

    /// Key hook of the editor, called by the field before it handles the key. `Enter` / `Tab` /
    /// `Shift+Tab` are handled here (continue a list, add a table row, indent) instead of
    /// rebinding the field's actions; every other key returns `false` and follows its own path
    /// (formatting actions or text input).
    pub fn intercept_key(
        &mut self,
        event: &gpui::KeystrokeEvent,
        _state: &ui_kit::text_field::FieldKeyState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "enter" => {
                // Ctrl+Enter toggles a task and Shift+Enter adds a line: their actions do that.
                if modifiers.control || modifiers.shift || modifiers.alt || modifiers.platform {
                    return false;
                }
                self.enter(window, cx);
                true
            }
            "tab" => {
                if modifiers.control || modifiers.alt || modifiers.platform {
                    return false;
                }
                // With a completion or the shortcuts sheet open, Tab must not touch the text nor
                // move the focus: swallow it (the menu list owns Up/Down/Enter).
                if self.menu.is_some() || self.shortcuts {
                    return true;
                }
                self.indent(modifiers.shift, cx);
                true
            }
            _ => false,
        }
    }

    /// `Enter`: accept an open menu, add a table row, continue a list or insert a newline.
    pub fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.accept_menu(window, cx);
            return;
        }
        if self.table_prompt.is_some() {
            self.accept_table(cx);
            return;
        }
        if self.shortcuts {
            self.shortcuts = false;
            cx.notify();
            return;
        }
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        if notes_core::in_table(&text, caret.start) {
            self.apply(notes_core::add_table_row(&text, caret.start), cx);
            return;
        }
        if let Some(edit) = notes_core::continue_list(&text, caret.start) {
            self.apply(Some(edit), cx);
            return;
        }
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert("\n", cx));
        }
    }

    /// `Ctrl+V`: a URL over a selection becomes a link; anything else is pasted as usual.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(clip) = self.clipboard(cx) else {
            return;
        };
        if let Some((text, sel)) = self.caret_state(cx)
            && !sel.is_empty()
            && notes_core::looks_like_url(&clip)
        {
            self.apply(notes_core::toggle_link(&text, sel, Some(&clip)), cx);
            return;
        }
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert(&clip, cx));
        }
    }

    // ---- menus ---------------------------------------------------------------------------

    fn sync_capture(&mut self, cx: &mut Context<Self>) {
        let on = self.menu.is_some();
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, _| e.set_capture_nav(on));
        }
    }

    fn refresh_menus(&mut self, cx: &mut Context<Self>) {
        let Some((text, caret)) = self.caret_state(cx) else {
            self.close_menu(cx);
            return;
        };
        if let Some((_, _, query)) = notes_core::slash_range(&text, caret.start) {
            let filter = query.split_whitespace().next().unwrap_or("");
            let rows: Vec<MenuRow> = notes_core::commands_matching(filter)
                .into_iter()
                .map(|command| MenuRow {
                    label: command.label().into(),
                    hint: SharedString::default(),
                    action: MenuAction::Command(command),
                })
                .collect();
            if rows.is_empty() {
                self.close_menu(cx);
                return;
            }
            self.set_menu(MenuKind::Slash, rows, cx);
            return;
        }
        if let Some((_, query)) = editor::note_link_query(&text, caret.start) {
            let needle = query.to_lowercase();
            let titles: Vec<String> = {
                let model = self.model.read(cx);
                model
                    .entries()
                    .iter()
                    .filter(|e| e.note.title.to_lowercase().contains(&needle))
                    .take(8)
                    .map(|e| e.note.title.clone())
                    .collect()
            };
            if titles.is_empty() {
                self.close_menu(cx);
                return;
            }
            let rows = titles
                .into_iter()
                .map(|title| MenuRow {
                    label: title.clone().into(),
                    hint: "Nota".into(),
                    action: MenuAction::Note(title),
                })
                .collect();
            self.set_menu(MenuKind::NoteLink, rows, cx);
            return;
        }
        self.close_menu(cx);
    }

    fn set_menu(&mut self, kind: MenuKind, rows: Vec<MenuRow>, cx: &mut Context<Self>) {
        let same = self
            .menu
            .as_ref()
            .is_some_and(|m| m.kind == kind && m.rows == rows);
        if same {
            if let Some(menu) = &mut self.menu {
                menu.selected = menu.selected.min(rows.len().saturating_sub(1));
            }
        } else {
            self.menu = Some(Menu {
                kind,
                rows,
                selected: 0,
            });
        }
        self.sync_capture(cx);
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            self.sync_capture(cx);
            cx.notify();
        }
    }

    fn menu_up(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.menu
            && !menu.rows.is_empty()
        {
            menu.selected = menu.selected.saturating_sub(1);
            cx.notify();
        }
    }

    fn menu_down(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.menu
            && !menu.rows.is_empty()
        {
            menu.selected = (menu.selected + 1).min(menu.rows.len() - 1);
            cx.notify();
        }
    }

    fn on_nav(&mut self, nav: ui_kit::Nav, cx: &mut Context<Self>) {
        match nav {
            ui_kit::Nav::Up => self.menu_up(cx),
            ui_kit::Nav::Down => self.menu_down(cx),
            ui_kit::Nav::Tab => {}
        }
    }

    fn accept_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        self.sync_capture(cx);
        let Some(row) = menu.rows.get(menu.selected).cloned() else {
            cx.notify();
            return;
        };
        match (menu.kind, row.action) {
            (MenuKind::Slash, MenuAction::Command(notes_core::Command::Table)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                if let Some((start, end, _)) = notes_core::slash_range(&text, caret.start)
                    && let Some(editor) = self.editor.clone()
                {
                    editor.update(cx, |e, cx| {
                        e.replace_range(start..end, "", cx);
                    });
                }
                self.open_table_prompt(window, cx);
            }
            (MenuKind::Slash, MenuAction::Command(notes_core::Command::NoteLink)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                if let Some((start, end, _)) = notes_core::slash_range(&text, caret.start)
                    && let Some(editor) = self.editor.clone()
                {
                    editor.update(cx, |e, cx| {
                        e.replace_range(start..end, "[[", cx);
                    });
                }
            }
            (MenuKind::Slash, MenuAction::Command(command)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                let today = today_label();
                let edit = notes_core::apply_command(&text, caret.start, command, &today);
                self.apply(edit, cx);
            }
            (MenuKind::NoteLink, MenuAction::Note(title)) => {
                let Some((text, caret)) = self.caret_state(cx) else {
                    return;
                };
                if let Some((start, _)) = editor::note_link_query(&text, caret.start) {
                    let end = if text[caret.start..].starts_with("]]") {
                        caret.start + 2
                    } else {
                        caret.start
                    };
                    let new = format!("[[{title}]]");
                    let len = new.len();
                    let edit = notes_core::Edit::new(start..end, new, start + len..start + len);
                    self.apply(Some(edit), cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn on_cancel(&mut self, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            self.close_menu(cx);
        } else if self.table_prompt.is_some() {
            self.table_prompt = None;
            cx.notify();
        } else if self.shortcuts {
            self.shortcuts = false;
            cx.notify();
        }
    }

    // ---- table prompt --------------------------------------------------------------------

    pub fn open_table_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = self.theme;
        let rows = cx.new(|cx| TextField::new(theme, cx).with_text("3"));
        let cols = cx.new(|cx| TextField::new(theme, cx).with_text("3"));
        let row_sub = cx.subscribe(&rows, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Submit => this.accept_table(cx),
            TextFieldEvent::Cancel => this.cancel_table(cx),
            _ => {}
        });
        let col_sub = cx.subscribe(&cols, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Submit => this.accept_table(cx),
            TextFieldEvent::Cancel => this.cancel_table(cx),
            _ => {}
        });
        rows.update(cx, |f, cx| f.select_all(cx));
        rows.read(cx).focus(window);
        self.table_prompt = Some(TablePrompt {
            rows,
            cols,
            _subs: vec![row_sub, col_sub],
        });
        self.close_menu(cx);
        cx.notify();
    }

    fn accept_table(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.table_prompt.take() else {
            return;
        };
        let rows = prompt
            .rows
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(3);
        let cols = prompt
            .cols
            .read(cx)
            .text()
            .trim()
            .parse::<usize>()
            .unwrap_or(3);
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        self.apply(
            Some(notes_core::insert_table(&text, caret.start, rows, cols)),
            cx,
        );
        cx.notify();
    }

    fn cancel_table(&mut self, cx: &mut Context<Self>) {
        self.table_prompt = None;
        cx.notify();
    }

    // ---- shortcuts sheet -----------------------------------------------------------------

    /// Opens or closes the Markdown shortcuts sheet (the "?" button and the palette command).
    pub fn toggle_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcuts = !self.shortcuts;
        if self.shortcuts {
            self.close_menu(cx);
        }
        cx.notify();
    }

    /// Types `text` into the open editor (tests and the demo screenshots).
    pub fn type_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert(text, cx));
        }
    }

    /// Inserts a table now (demo screenshots and tests).
    pub fn insert_table_now(&mut self, rows: usize, cols: usize, cx: &mut Context<Self>) {
        let Some((text, caret)) = self.caret_state(cx) else {
            return;
        };
        self.apply(
            Some(notes_core::insert_table(&text, caret.start, rows, cols)),
            cx,
        );
    }

    /// Selects `range` and applies bold (demo screenshots and tests). The selection ends over the
    /// formatted word, like the same shortcut in the app.
    pub fn bold_range_now(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.set_selection(range, cx));
        }
        self.bold(cx);
    }

    fn toggle_task(&mut self, note: &Path, line: usize, cx: &mut Context<Self>) {
        if let Err(e) = self.model.update(cx, |m, cx| m.toggle_task(note, line, cx)) {
            self.notice = Some(format!("No se pudo marcar la tarea: {e}").into());
            cx.notify();
        }
    }

    fn assign_task(&mut self, note: PathBuf, line: usize, text: String, cx: &mut Context<Self>) {
        self.model
            .update(cx, |m, cx| m.request_assign_task(note, line, text, cx));
    }

    /// Open tasks of the project's notes, with their note.
    fn project_tasks(&self, cx: &gpui::App) -> Vec<(Entry, notes_core::Task)> {
        let model = self.model.read(cx);
        let mut out = Vec::new();
        for entry in model
            .entries()
            .iter()
            .filter(|e| e.scope == NoteScope::Project)
        {
            for task in notes_core::tasks(&entry.note) {
                if !task.done {
                    out.push((entry.clone(), task));
                }
            }
        }
        out
    }

    fn entry_title(&self, path: &Path, cx: &gpui::App) -> String {
        let from_model = self
            .model
            .read(cx)
            .entries()
            .iter()
            .find(|e| e.note.path == path)
            .map(|e| e.note.title.clone());
        from_model.unwrap_or_else(|| {
            path.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    }

    fn render_list(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let rows = self.visible(cx);
        let total = self.model.read(cx).entries().len();
        if total == 0 {
            return EmptyState::new(&t, "Sin notas")
                .icon(Icon::Note)
                .body("Crea una con + o escribe «note: texto» en la paleta de comandos.")
                .into_any_element();
        }
        if rows.is_empty() {
            return EmptyState::new(&t, "Ninguna nota coincide")
                .body("Prueba con otras palabras o cambia el filtro.")
                .into_any_element();
        }
        let entity = cx.entity();
        let entries: Vec<Entry> = {
            let m = self.model.read(cx);
            rows.iter().map(|&i| m.entries()[i].clone()).collect()
        };
        let model = self.model.clone();
        let keyed: Vec<(String, gpui::AnyElement)> = entries
            .into_iter()
            .enumerate()
            .map(|(n, e)| {
                let path = e.note.path.clone();
                let scope = e.scope;
                let pinned = e.note.pinned;
                let key = path.to_string_lossy().into_owned();
                let meta = match scope {
                    NoteScope::Project => "Proyecto",
                    NoteScope::Global => "Global",
                };
                let open_entity = entity.clone();
                let open_path = path.clone();
                let row = ListRow::new(("notes-row", n), &t)
                    .icon(if pinned { Icon::Pin } else { Icon::Note })
                    .title(display_title(&e.note.title))
                    .subtitle(snippet(&e.note.body))
                    .meta(meta)
                    .on_click(move |_: &ClickEvent, window, cx| {
                        open_entity.update(cx, |v, cx| {
                            v.open_note(open_path.clone(), scope, window, cx)
                        });
                    });
                let menu = self.menus.get(key.clone());
                let items = {
                    let (e_open, p_open) = (entity.clone(), path.clone());
                    let (m_pin, p_pin) = (model.clone(), path.clone());
                    let (e_ren, p_ren) = (entity.clone(), path.clone());
                    let (e_del, p_del) = (entity.clone(), path);
                    vec![
                        MenuItem::action("open", "Abrir")
                            .icon(Icon::FolderOpen)
                            .on_select(move |window, cx| {
                                e_open.update(cx, |v, cx| {
                                    v.open_note(p_open.clone(), scope, window, cx);
                                });
                            }),
                        MenuItem::action("pin", if pinned { "Desfijar" } else { "Fijar" })
                            .icon(Icon::Pin)
                            .on_select(move |_, cx| {
                                // A failed write leaves the list as it was; the next reload shows the truth.
                                let _ = m_pin.update(cx, |m, cx| m.set_pinned(&p_pin, !pinned, cx));
                            }),
                        MenuItem::action("rename", "Renombrar")
                            .icon(Icon::Edit)
                            .on_select(move |window, cx| {
                                e_ren.update(cx, |v, cx| {
                                    v.open_note(p_ren.clone(), scope, window, cx);
                                    v.start_rename(window, cx);
                                });
                            }),
                        MenuItem::separator(),
                        MenuItem::action("delete", "Eliminar")
                            .icon(Icon::Trash)
                            .danger(true)
                            .on_select(move |window, cx| {
                                // The same confirmation as the editor's trash button.
                                e_del.update(cx, |v, cx| {
                                    v.open_note(p_del.clone(), scope, window, cx);
                                    v.confirm_delete = true;
                                    cx.notify();
                                });
                            }),
                    ]
                };
                let el = menu.wrap(format!("ctx-notes-row-{n}"), &t, items, row);
                (key, el)
            })
            .collect();
        ScrollArea::new("notes-list", &t)
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(ReflowList::new("notes-list-rows").w_full().items(keyed))
            .into_any_element()
    }

    fn render_tasks(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let rows = self.project_tasks(cx);
        if rows.is_empty() {
            return None;
        }
        let t = self.theme;
        let entity = cx.entity();
        let mut col = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S1))
            .child(SectionLabel::new(&t, "Tareas"));
        for (ix, (entry, task)) in rows.into_iter().enumerate() {
            let path = entry.note.path.clone();
            let note_title = entry.note.title.clone();
            let line = task.line;
            let text = task.text.clone();
            let assigned = task.assigned.clone();
            let assigned_thread = task.assigned_thread;
            let check = {
                let e = entity.clone();
                let path = path.clone();
                Checkbox::new(format!("notes-task-{ix}"), &t)
                    .checked(false)
                    .label(text.clone())
                    .on_change(move |_done, _, cx| {
                        e.update(cx, |v, cx| v.toggle_task(&path, line, cx));
                    })
            };
            let assign = match assigned_thread {
                Some(id) => {
                    let e = entity.clone();
                    GhostButton::new(format!("notes-task-open-{ix}"), &t, "Abrir hilo").on_click(
                        move |_, _, cx| {
                            e.update(cx, |v, cx| {
                                v.model.update(cx, |m, cx| m.open_thread(id, cx))
                            })
                        },
                    )
                }
                None => {
                    let e = entity.clone();
                    let path = path.clone();
                    let text = text.clone();
                    GhostButton::new(format!("notes-task-assign-{ix}"), &t, "Asignar").on_click(
                        move |_, _, cx| {
                            e.update(cx, |v, cx| {
                                v.assign_task(path.clone(), line, text.clone(), cx)
                            });
                        },
                    )
                }
            };
            let mut meta = div()
                .flex()
                .items_center()
                .gap(px(tokens::space::S1))
                .pl(px(24.0))
                .child(Pill::compact(format!("notes-task-note-{ix}"), &t).label(note_title));
            if let Some(thread) = assigned {
                let label = format!("agente: {thread}");
                let pill = Pill::compact(format!("notes-task-agent-{ix}"), &t).label(label);
                meta = meta.child(match task.assigned_thread {
                    Some(id) => {
                        let e = entity.clone();
                        pill.on_click(move |_, _, cx| {
                            e.update(cx, |v, cx| {
                                v.model.update(cx, |m, cx| m.open_thread(id, cx))
                            })
                        })
                    }
                    None => pill,
                });
            }
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::space::S1))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(tokens::space::S1))
                            .child(div().flex_1().min_w_0().child(check))
                            .child(assign),
                    )
                    .child(meta),
            );
        }
        Some(col.into_any_element())
    }

    fn render_format_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let e = cx.entity();
        let button = |id: &'static str, label: &'static str| GhostButton::new(id, &t, label);
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(tokens::space::S1))
            .child({
                let e = e.clone();
                button("notes-fmt-bold", "B")
                    .tooltip("Negrita (Ctrl+B)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.bold(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-italic", "I")
                    .tooltip("Cursiva (Ctrl+I)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.italic(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-strike", "S")
                    .tooltip("Tachado (Ctrl+Shift+X)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.strike(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-code", "C")
                    .tooltip("Código (Ctrl+E)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.code(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-link", "Enlace")
                    .icon(Icon::Link)
                    .tooltip("Enlace (Ctrl+K)")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.link(cx)))
            })
            .child({
                let e = e.clone();
                button("notes-fmt-list", "Lista")
                    .icon(Icon::List)
                    .tooltip("Viñetas (Ctrl+Shift+8)")
                    .on_click(move |_, _, cx| {
                        e.update(cx, |v, cx| v.list(notes_core::ListKind::Bullet, cx))
                    })
            })
            .child({
                let e = e.clone();
                button("notes-fmt-task", "Tarea")
                    .icon(Icon::Task)
                    .tooltip("Tarea (Ctrl+Shift+9)")
                    .on_click(move |_, _, cx| {
                        e.update(cx, |v, cx| v.list(notes_core::ListKind::Task, cx))
                    })
            })
            .child({
                let e = e.clone();
                button("notes-fmt-table", "Tabla")
                    .icon(Icon::Grid)
                    .tooltip("Insertar tabla (Ctrl+Alt+T)")
                    .on_click(move |_, window, cx| {
                        e.update(cx, |v, cx| v.open_table_prompt(window, cx))
                    })
            })
            .child({
                button("notes-fmt-help", "?")
                    .tooltip("Atajos de Markdown")
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.toggle_shortcuts(cx)))
            });
        bar = bar.flex_none();
        bar.into_any_element()
    }

    fn render_table_prompt(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let prompt = self.table_prompt.as_ref()?;
        let t = self.theme;
        let e = cx.entity();
        let label = |text: &'static str| {
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_color(t.colors.muted)
                .text_size(px(t.typography.ui_size_xs))
                .child(text)
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(tokens::space::S2))
                .p(px(tokens::space::S2))
                .rounded(px(Radius::CONTROL))
                .bg(t.colors.surface_2)
                .child(label("Filas"))
                .child(div().w(px(56.0)).child(prompt.rows.clone()))
                .child(label("Columnas"))
                .child(div().w(px(56.0)).child(prompt.cols.clone()))
                .child({
                    let e = e.clone();
                    GhostButton::new("notes-table-insert", &t, "Insertar")
                        .on_click(move |_, _, cx| e.update(cx, |v, cx| v.accept_table(cx)))
                })
                .child({
                    GhostButton::new("notes-table-cancel", &t, "Cancelar")
                        .on_click(move |_, _, cx| e.update(cx, |v, cx| v.cancel_table(cx)))
                })
                .into_any_element(),
        )
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(menu) = &self.menu else {
            return div().into_any_element();
        };
        let t = self.theme;
        let e = cx.entity();
        // Keyboard focus stays in the editor (the menu filters while typing), so this is a
        // scrollable list rather than a `Menu`, which takes focus when it opens.
        let mut card = ScrollArea::new("notes-menu", &t)
            .flex_none()
            .max_h(px(220.0))
            .flex_col()
            .gap(px(tokens::space::S1))
            .p(px(tokens::space::S1))
            .rounded(px(Radius::CONTROL))
            .bg(t.colors.surface_2);
        for (ix, row) in menu.rows.iter().enumerate() {
            let selected = ix == menu.selected;
            let mut item = div()
                .id(("notes-menu-row", ix))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(tokens::space::S2))
                .px(px(tokens::space::S2))
                .py(px(tokens::space::S1))
                .rounded(px(Radius::SM))
                .text_color(t.colors.text)
                .child(div().flex_1().min_w_0().truncate().child(row.label.clone()));
            if !row.hint.is_empty() {
                item = item.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_color(t.colors.muted)
                        .text_size(px(t.typography.ui_size_xs))
                        .child(row.hint.clone()),
                );
            }
            if selected {
                item = item.bg(t.colors.surface_3);
            }
            let e = e.clone();
            card = card.child(item.on_click(move |_, window, cx| {
                e.update(cx, |v, cx| {
                    if let Some(m) = &mut v.menu {
                        m.selected = ix;
                    }
                    v.accept_menu(window, cx);
                })
            }));
        }
        card.into_any_element()
    }

    fn render_shortcuts(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let e = cx.entity();
        let rows = [
            ("Ctrl+B", "Negrita"),
            ("Ctrl+I", "Cursiva"),
            ("Ctrl+Shift+X", "Tachado"),
            ("Ctrl+E", "Código (bloque si varias líneas)"),
            ("Ctrl+K", "Enlace: el portapapeles o la URL seleccionada"),
            ("Ctrl+Shift+K", "Enlace a nota [[…]] con autocompletado"),
            ("Ctrl+1 / 2 / 3", "Título 1, 2 o 3 (alterna)"),
            ("Ctrl+Shift+7", "Lista numerada"),
            ("Ctrl+Shift+8", "Viñetas"),
            ("Ctrl+Shift+9", "Tarea - [ ]"),
            ("Ctrl+Shift+.", "Cita"),
            (
                "Tab / Shift+Tab",
                "Sangrar / desangrar la lista; saltar celdas",
            ),
            ("Enter", "Siguiente elemento; nueva fila en una tabla"),
            ("Ctrl+Enter", "Marcar o desmarcar la tarea del cursor"),
            ("Ctrl+Alt+T", "Insertar tabla"),
            ("/", "Comandos al inicio de línea"),
        ];
        let mut list = ScrollArea::new("notes-shortcuts-list", &t)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S1));
        for (ix, (keys, label)) in rows.iter().enumerate() {
            list = list.child(
                div()
                    .id(("notes-shortcut", ix))
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(tokens::space::S2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(t.colors.text)
                            .child(*label),
                    )
                    .child(Pill::compact(format!("notes-shortcut-key-{ix}"), &t).label(*keys)),
            );
        }
        div()
            .id("notes-shortcuts")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S2))
            .p(px(tokens::space::S3))
            .rounded(px(Radius::MD))
            .bg(t.colors.surface_1)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(tokens::space::S2))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.colors.text)
                            .child("Atajos de Markdown"),
                    )
                    .child({
                        IconButton::new("notes-shortcuts-close", &t, Icon::Close)
                            .on_click(move |_, _, cx| e.update(cx, |v, cx| v.toggle_shortcuts(cx)))
                    }),
            )
            .child(list)
            .child(
                div()
                    .flex_none()
                    .text_color(t.colors.muted)
                    .text_size(px(t.typography.ui_size_xs))
                    .child(
                        "Ctrl+B, Ctrl+K y Ctrl+1–3 también son atajos globales de la app; \
                         dentro del editor hacen formato.",
                    ),
            )
            .into_any_element()
    }

    fn render_note(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        let Some(open) = self.open.clone() else {
            return div().into_any_element();
        };
        let entity = cx.entity();
        let title = self.entry_title(&open.path, cx);
        let scope_label = match open.scope {
            NoteScope::Project => "Proyecto",
            NoteScope::Global => "Global",
        };

        let back = {
            let e = entity.clone();
            IconButton::new("notes-back", &t, Icon::Close).on_click(move |_, _, cx| {
                e.update(cx, |v, cx| {
                    v.flush(cx);
                    v.detach();
                    cx.notify();
                });
            })
        };
        let header = div()
            .flex()
            .items_center()
            .gap(px(tokens::space::S2))
            .child(back)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.colors.text)
                    .child(display_title(&title)),
            )
            .child(Pill::compact("notes-scope", &t).label(scope_label))
            .child({
                let e = entity.clone();
                IconButton::new("notes-pin", &t, Icon::Pin)
                    .active(open.pinned)
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.toggle_pin(cx)))
            })
            .child({
                let e = entity.clone();
                IconButton::new("notes-rename", &t, Icon::Edit)
                    .on_click(move |_, window, cx| e.update(cx, |v, cx| v.start_rename(window, cx)))
            })
            .child({
                let e = entity.clone();
                IconButton::new("notes-delete", &t, Icon::Trash).on_click(move |_, _, cx| {
                    e.update(cx, |v, cx| {
                        v.confirm_delete = true;
                        cx.notify();
                    })
                })
            });

        let mode = SegmentedControl::new("notes-mode", &t, ["Editar", "Ver"])
            .compact(true)
            .selected(usize::from(self.preview))
            .on_change({
                let e = entity.clone();
                move |ix, _, cx| e.update(cx, |v, cx| v.set_preview(ix == 1, cx))
            });
        let status = SaveStatus::new("notes-save", &t, self.phase.clone())
            .saved_label("Guardada")
            .saving_label("Guardando…")
            .dirty_label("Sin guardar")
            .error_label("No se pudo guardar")
            .focusable(false);
        let toolbar = div()
            .flex()
            .items_center()
            .gap(px(tokens::space::S2))
            .child(mode)
            .child(div().flex_1())
            .child(status);

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S2))
            .size_full()
            .min_h_0()
            .child(header);

        if let Some(field) = &self.rename {
            let e = entity.clone();
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(tokens::space::S2))
                    .child(div().flex_1().min_w_0().child(field.clone()))
                    .child(
                        GhostButton::new("notes-rename-ok", &t, "Aceptar")
                            .on_click(move |_, _, cx| e.update(cx, |v, cx| v.commit_rename(cx))),
                    ),
            );
        }
        if self.confirm_delete {
            let (ok, cancel) = (entity.clone(), entity.clone());
            col =
                col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(tokens::space::S2))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(t.colors.text)
                                .child("¿Borrar esta nota?"),
                        )
                        .child(GhostButton::new("notes-delete-ok", &t, "Borrar").on_click(
                            move |_, _, cx| ok.update(cx, |v, cx| v.delete_confirmed(cx)),
                        ))
                        .child(
                            GhostButton::new("notes-delete-no", &t, "Cancelar").on_click(
                                move |_, _, cx| {
                                    cancel.update(cx, |v, cx| {
                                        v.confirm_delete = false;
                                        cx.notify();
                                    })
                                },
                            ),
                        ),
                );
        }
        col = col.child(toolbar);
        if !self.preview && !self.shortcuts {
            col = col.child(self.render_format_bar(cx));
        }
        if let Some(notice) = &self.notice {
            col = col.child(
                div()
                    .text_color(t.colors.muted)
                    .text_size(px(t.typography.ui_size_xs))
                    .child(notice.clone()),
            );
        }
        if let Some(prompt) = self.render_table_prompt(cx) {
            col = col.child(prompt);
        }
        if self.menu.is_some() {
            col = col.child(self.render_menu(cx));
        }

        let content = if self.shortcuts {
            self.render_shortcuts(cx)
        } else if self.preview {
            let parsed = self.parsed.clone().unwrap_or_else(|| parse_markdown(""));
            ScrollArea::new("notes-preview", &t)
                .flex_1()
                .min_h_0()
                .child(render_md(&parsed, t, 9_100))
                .into_any_element()
        } else {
            div()
                .id("notes-editor")
                .key_context(editor::WRAPPER_CONTEXT)
                .on_action(cx.listener(|v, _: &editor::act::Bold, _, cx| v.bold(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Italic, _, cx| v.italic(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Strike, _, cx| v.strike(cx)))
                .on_action(cx.listener(|v, _: &editor::act::InlineCode, _, cx| v.code(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Link, _, cx| v.link(cx)))
                .on_action(cx.listener(|v, _: &editor::act::NoteLink, _, cx| v.note_link(cx)))
                .on_action(cx.listener(|v, _: &editor::act::Heading1, _, cx| v.heading(1, cx)))
                .on_action(cx.listener(|v, _: &editor::act::Heading2, _, cx| v.heading(2, cx)))
                .on_action(cx.listener(|v, _: &editor::act::Heading3, _, cx| v.heading(3, cx)))
                .on_action(cx.listener(|v, _: &editor::act::OrderedList, _, cx| {
                    v.list(notes_core::ListKind::Ordered, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::BulletList, _, cx| {
                    v.list(notes_core::ListKind::Bullet, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::TaskList, _, cx| {
                    v.list(notes_core::ListKind::Task, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::Quote, _, cx| {
                    v.list(notes_core::ListKind::Quote, cx)
                }))
                .on_action(
                    cx.listener(|v, _: &editor::act::ToggleTask, _, cx| v.toggle_task_at_caret(cx)),
                )
                .on_action(cx.listener(|v, _: &editor::act::Table, window, cx| {
                    v.open_table_prompt(window, cx)
                }))
                .on_action(cx.listener(|v, _: &editor::act::Paste, _, cx| v.paste(cx)))
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    ScrollArea::new("notes-editor-scroll", &t)
                        .flex_1()
                        .min_h_0()
                        .children(self.editor.clone()),
                )
                .into_any_element()
        };
        col = col.child(content);

        if !self.links.is_empty() {
            let pills = self.links.iter().enumerate().map(|(i, target)| {
                let e = entity.clone();
                let target = target.clone();
                Pill::new(format!("notes-link-{i}"), &t)
                    .icon(Icon::Link)
                    .label(target.clone())
                    .on_click(move |_, window, cx| {
                        e.update(cx, |v, cx| v.follow_link(&target, window, cx))
                    })
            });
            col = col.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(tokens::space::S1))
                    .children(pills),
            );
        }

        let chat = {
            let e = entity.clone();
            GhostButton::new("notes-send-chat", &t, "Enviar al chat")
                .icon(Icon::Send)
                .on_click(move |_, _, cx| e.update(cx, |v, cx| v.send_chat(cx)))
        };
        let terminal = {
            let e = entity.clone();
            GhostButton::new("notes-send-terminal", &t, "Enviar a la terminal")
                .icon(Icon::Terminal)
                .on_click(move |_, _, cx| e.update(cx, |v, cx| v.send_to_terminal(cx)))
        };
        let send = {
            let e = entity;
            GhostButton::new("notes-send", &t, "Enviar al agente")
                .icon(Icon::Send)
                .on_click(move |_, _, cx| e.update(cx, |v, cx| v.send_to_agent(cx)))
        };
        col = col.child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap(px(tokens::space::S1))
                .child(chat)
                .child(terminal)
                .child(send),
        );
        col.into_any_element()
    }
}

/// `2026-12-05`, for the "Fecha de hoy" `/` command.
fn today_label() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// The name the UI shows for a note title: `inbox` is the default note, "Bandeja".
pub fn display_title(title: &str) -> SharedString {
    if title.eq_ignore_ascii_case("inbox") {
        "Bandeja".into()
    } else {
        SharedString::from(title.to_string())
    }
}

/// The first line of text that is not blank, without heading marks. A heading is used only when
/// the note has no other text (the title already shows it).
pub fn snippet(body: &str) -> String {
    let lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let text = lines
        .iter()
        .find(|l| !l.starts_with('#'))
        .or(lines.first())
        .map(|l| l.trim_start_matches('#').trim())
        .unwrap_or_default();
    text.chars().take(90).collect()
}
impl Render for NotesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let entity = cx.entity();
        let filter_ix = match self.filter {
            Filter::All => 0,
            Filter::Project => 1,
            Filter::Global => 2,
        };
        let header = div()
            .flex()
            .items_center()
            .gap(px(tokens::space::S2))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.colors.text)
                    .child("Notas"),
            )
            .child({
                let e = entity.clone();
                IconButton::new("notes-new", &t, Icon::Plus)
                    .on_click(move |_, window, cx| e.update(cx, |v, cx| v.new_note(window, cx)))
            })
            .child({
                let e = entity.clone();
                IconButton::new("notes-help", &t, Icon::Help)
                    .tooltip("Atajos de Markdown")
                    .active(self.shortcuts)
                    .on_click(move |_, _, cx| e.update(cx, |v, cx| v.toggle_shortcuts(cx)))
            });
        let filter = SegmentedControl::new("notes-filter", &t, ["Todas", "Proyecto", "Global"])
            .compact(true)
            .selected(filter_ix)
            .on_change({
                let e = entity;
                move |ix, _, cx| e.update(cx, |v, cx| v.set_filter(ix, cx))
            });

        let mut root = div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(tokens::space::S2))
            .p(px(tokens::space::S3))
            .child(header);

        if self.shortcuts && self.open.is_none() {
            root = root.child(self.render_shortcuts(cx));
            return root.rounded(px(Radius::CONTROL));
        }

        if self.open.is_none() {
            root = root
                .child(filter)
                .child(div().flex_none().child(self.search.clone()));
            let model = self.model.read(cx);
            if model.unignored() {
                root = root.child(
                    div()
                        .text_color(t.colors.muted)
                        .text_size(px(t.typography.ui_size_xs))
                        .child(
                            "Las notas del proyecto no están en .gitignore. Añade .selachi/notes/ si no quieres subirlas.",
                        ),
                );
            }
            if let Some(err) = model.error() {
                root = root.child(
                    div()
                        .text_color(t.colors.error)
                        .text_size(px(t.typography.ui_size_xs))
                        .child(err.clone()),
                );
            }
            if let Some(notice) = &self.notice {
                root = root.child(
                    div()
                        .text_color(t.colors.muted)
                        .text_size(px(t.typography.ui_size_xs))
                        .child(notice.clone()),
                );
            }
            if let Some(tasks) = self.render_tasks(cx) {
                root = root.child(tasks);
            }
            root = root.child(self.render_list(cx));
        } else {
            root = root.child(self.render_note(cx));
        }
        root.rounded(px(Radius::CONTROL))
    }
}

#[cfg(test)]
impl NotesPanel {
    /// Entries the list shows now (filter and search applied).
    pub(crate) fn visible_count(&self, cx: &gpui::App) -> usize {
        self.visible(cx).len()
    }

    /// Open tasks of the project's notes (the "Tareas" section).
    pub(crate) fn open_task_count(&self, cx: &gpui::App) -> usize {
        self.project_tasks(cx).len()
    }

    /// Types `text` into the open editor (emits `Changed` like a keystroke, so autosave runs).
    pub(crate) fn insert_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert(text, cx));
        }
    }

    pub(crate) fn menu_is_open(&self) -> bool {
        self.menu.is_some()
    }

    pub(crate) fn menu_selected(&self) -> usize {
        self.menu.as_ref().map_or(0, |m| m.selected)
    }

    pub(crate) fn shortcuts_open(&self) -> bool {
        self.shortcuts
    }

    pub(crate) fn editor_caret(&self, cx: &gpui::App) -> Option<usize> {
        self.editor.as_ref().map(|e| e.read(cx).caret())
    }

    pub(crate) fn editor_selection(&self, cx: &gpui::App) -> Option<std::ops::Range<usize>> {
        self.editor.as_ref().map(|e| e.read(cx).selection())
    }
}
