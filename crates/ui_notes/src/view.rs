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

mod edit;
mod list;
mod menus;
mod note;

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
