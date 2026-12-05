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
    EmptyState, EnterMode, GhostButton, IconButton, ListRow, Pill, SavePhase, SaveStatus,
    SegmentedControl, TextField, TextFieldEvent,
};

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
    _subs: Vec<Subscription>,
}

impl NotesPanel {
    pub fn new(model: Entity<NotesModel>, theme: Theme, cx: &mut Context<Self>) -> Self {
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
        subs.push(cx.subscribe(&model, |this, _, _: &crate::NotesEvent, cx| {
            // A note deleted or moved outside the panel closes its editor (nothing is written back).
            if let Some(open) = &this.open
                && !open.path.exists()
            {
                this.detach();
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
        let fields: Vec<Entity<TextField>> = std::iter::once(self.search.clone())
            .chain(self.editor.clone())
            .chain(self.rename.clone())
            .collect();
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
        let note = match notes_core::read(&path) {
            Ok(n) => n,
            Err(e) => {
                self.notice = Some(format!("No se pudo abrir la nota: {e}").into());
                cx.notify();
                return;
            }
        };
        let theme = self.theme;
        let editor = cx.new(|cx| {
            TextField::area(theme, cx)
                .bare()
                .enter_mode(EnterMode::Newline)
                .lines(12, 100_000)
                .placeholder("Escribe en Markdown. Enlaza otra nota con [[nombre]].")
        });
        editor.update(cx, |e, cx| e.set_text(&note.body, cx));
        let sub = cx.subscribe(&editor, |this, _, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed => this.on_edit(cx),
            TextFieldEvent::Blur => this.flush(cx),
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
        div()
            .id("notes-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .children(entries.into_iter().enumerate().map(|(n, e)| {
                let path = e.note.path.clone();
                let scope = e.scope;
                let entity = entity.clone();
                let meta = match scope {
                    NoteScope::Project => "Proyecto",
                    NoteScope::Global => "Global",
                };
                ListRow::new(("notes-row", n), &t)
                    .icon(if e.note.pinned { Icon::Pin } else { Icon::Note })
                    .title(e.note.title.clone())
                    .subtitle(snippet(&e.note.body))
                    .meta(meta)
                    .on_click(move |_: &ClickEvent, window, cx| {
                        entity.update(cx, |v, cx| v.open_note(path.clone(), scope, window, cx));
                    })
            }))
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
                    .child(SharedString::from(title)),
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
        if let Some(notice) = &self.notice {
            col = col.child(
                div()
                    .text_color(t.colors.muted)
                    .text_size(px(t.typography.ui_size_xs))
                    .child(notice.clone()),
            );
        }

        let content = if self.preview {
            let parsed = self.parsed.clone().unwrap_or_else(|| parse_markdown(""));
            div()
                .id("notes-preview")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(render_md(&parsed, t, 9_100))
                .into_any_element()
        } else {
            div()
                .id("notes-editor")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(self.editor.clone())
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

        let send = {
            let e = entity;
            GhostButton::new("notes-send", &t, "Enviar al agente")
                .icon(Icon::Send)
                .on_click(move |_, _, cx| e.update(cx, |v, cx| v.send_to_agent(cx)))
        };
        col = col.child(div().flex().justify_end().child(send));
        col.into_any_element()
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

    /// Types `text` into the open editor (emits `Changed` like a keystroke, so autosave runs).
    pub(crate) fn insert_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |e, cx| e.insert(text, cx));
        }
    }
}
