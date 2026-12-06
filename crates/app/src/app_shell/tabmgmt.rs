//! Many tabs without losing track (ola 12A): pinning, preview tabs, closing in bulk (others, to
//! the right, a whole project), the most-recently-used switch (Ctrl+Tab), the per-project limit of
//! file tabs, the tab menu and the empty state that replaces the last tab. The pure rules live in
//! [`crate::tab_state`]; here is what touches tabs and windows.

use std::path::{Path, PathBuf};

use gpui::{Global, MouseButton, Point};
use ui_kit::{Button, Card, ListRow, TextField, TextFieldEvent};

use super::*;
use crate::grouping::project_key;
use crate::menus::tab_items;
use crate::paths::{is_within, same_path};
use crate::tab_state::{self, CloseScope, TabFlags};

/// What an in-place title editor is renaming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RenameTarget {
    /// A tab: a terminal stores the title, a chat renames its thread.
    Tab(TabId),
    /// A project: only its visible alias changes (never the folder).
    Project(PathBuf),
}

/// The title field shown over the tab pill / sidebar row / project header while renaming.
struct RenameEditor {
    target: RenameTarget,
    field: Entity<TextField>,
    /// Where the field was opened (the click or the menu); clamped to the window when painted.
    at: Point<Pixels>,
    /// The field's events: Submit saves, Cancel discards, Blur (a click outside) saves.
    _subs: Vec<Subscription>,
}

/// The open title editor, if any. A gpui global so the shell state does not need a new field (the
/// render tree that paints it lives in this module's `project_overlays`).
#[derive(Default)]
pub(super) struct RenameUi {
    editor: Option<RenameEditor>,
}

impl Global for RenameUi {}

/// A bulk close waiting for the user's click (some of the tabs have something running).
pub(super) struct ConfirmMany {
    pub ids: Vec<TabId>,
    pub title: SharedString,
    pub why: SharedString,
    /// The project to take off the list once its tabs are closed (removing a project).
    pub remove: Option<PathBuf>,
}

/// How long the same tab must be clicked again to count as a double click.
pub(super) const DOUBLE_CLICK: Duration = Duration::from_millis(500);

impl AppShell {
    // ------------------------------------------------------------------------------------
    // Flags
    // ------------------------------------------------------------------------------------

    /// Pinned / preview flags of the tabs that have any (what the chrome views paint).
    pub(super) fn tab_flags(&self) -> HashMap<TabId, TabFlags> {
        self.tabs
            .iter()
            .map(|t| t.handle.id())
            .filter_map(|id| {
                let f = self.tabstate.flags(id);
                (f != TabFlags::default()).then_some((id, f))
            })
            .collect()
    }

    pub(crate) fn toggle_pin(&mut self, id: TabId, cx: &mut Context<Self>) {
        if self.slot(id).is_none() {
            return;
        }
        let pinned = self.tabstate.is_pinned(id);
        self.tabstate.set_pinned(id, !pinned);
        self.refresh(cx);
    }

    pub(super) fn pin_active(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.active_id() {
            self.toggle_pin(id, cx);
        }
    }

    /// A preview tab that was double clicked (its pill or row): keep it.
    pub(super) fn keep_preview(&mut self, id: TabId, cx: &mut Context<Self>) {
        if self.tabstate.is_preview(id) {
            self.tabstate.set_preview(id, false);
            self.refresh(cx);
        }
    }

    #[cfg(test)]
    /// What the sidebar lists now, section by section (the sidebar paints the same listing).
    pub(crate) fn sidebar_listing(&self, cx: &App) -> Vec<crate::sidebar::SectionListing> {
        let l = &self.eff.layout.sidebar;
        crate::sidebar::listing(&l.sections, l.group_by, &self.infos(cx))
    }

    #[cfg(test)]
    /// Whether the tab strip along the top is drawn now.
    pub(crate) fn tab_strip_shown(&self) -> bool {
        self.tab_strip_now()
    }

    /// Ctrl+Alt+O: the searchable list of every tab. The tab strip has it (the chevron at its
    /// end); without a strip (tabs live in the sidebar) the sidebar, which lists them all, gets
    /// the keyboard focus.
    pub(super) fn show_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let strip = !self.layout.zen && self.tab_strip_now();
        if strip {
            self.chrome
                .titlebar
                .update(cx, |t, cx| t.open_tabs_menu(window, cx));
        } else {
            self.focus_zone(Zone::Sidebar, window, cx);
        }
    }

    /// Strip groups fold and unfold (the sidebar's spaces have their own fold set).
    pub(crate) fn toggle_strip_group(&mut self, key: PathBuf, cx: &mut Context<Self>) {
        if !self.tabstate.folded.remove(&key) {
            self.tabstate.folded.insert(key);
        }
        self.refresh(cx);
    }

    // ------------------------------------------------------------------------------------
    // Closing in bulk
    // ------------------------------------------------------------------------------------

    /// The tabs a close command around `anchor` is about.
    pub(super) fn close_scope_ids(&self, anchor: TabId, scope: CloseScope, cx: &App) -> Vec<TabId> {
        tab_state::close_plan(&self.infos(cx), &self.tabstate, anchor, scope)
    }

    pub(crate) fn close_scope(
        &mut self,
        anchor: TabId,
        scope: CloseScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.close_scope_ids(anchor, scope, cx);
        if ids.is_empty() {
            self.show_hint(
                Hint::text("No hay pestañas que cerrar (las fijadas se quedan)"),
                cx,
            );
            return;
        }
        let title = match scope {
            CloseScope::Others => "¿Cerrar las demás pestañas?",
            CloseScope::Right => "¿Cerrar las pestañas de la derecha?",
            CloseScope::Project => "¿Cerrar las pestañas del proyecto?",
        };
        self.close_many(ids, title.into(), None, window, cx);
    }

    /// Ctrl+K-style commands on the active tab.
    pub(super) fn close_scope_of_active(
        &mut self,
        scope: CloseScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.active_id() {
            self.close_scope(id, scope, window, cx);
        }
    }

    /// Closes `ids` now when nothing in them is running (or `[general] confirm_close_running` is
    /// off), else asks once for all of them. `remove`: a project to take off the list afterwards.
    pub(super) fn close_many(
        &mut self,
        ids: Vec<TabId>,
        title: SharedString,
        remove: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut ids_ok = Vec::new();
        let mut whys: Vec<String> = Vec::new();
        for id in ids {
            let Some(slot) = self.slot(id) else { continue };
            match slot.handle.can_close(cx) {
                CloseCheck::Allow => ids_ok.push(id),
                CloseCheck::Deny => {}
                CloseCheck::Confirm(why) => {
                    ids_ok.push(id);
                    if self.config.general.confirm_close_running {
                        whys.push(format!("{}: {why}", slot.handle.info(cx).title));
                    }
                }
            }
        }
        if whys.is_empty() {
            self.finish_close_many(ids_ok, remove, window, cx);
            return;
        }
        let shown = whys.iter().take(3).cloned().collect::<Vec<_>>().join("\n");
        let more = whys.len().saturating_sub(3);
        let why = if more > 0 {
            format!("{shown}\ny {more} más con algo en marcha.")
        } else {
            shown
        };
        self.prompts.confirm_many = Some(ConfirmMany {
            ids: ids_ok,
            title,
            why: why.into(),
            remove,
        });
        self.refresh(cx);
    }

    pub(super) fn finish_close_many(
        &mut self,
        ids: Vec<TabId>,
        remove: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompts.confirm_many = None;
        let n = ids.len();
        for id in ids {
            self.close_tab(id, window, cx);
        }
        if let Some(root) = remove {
            self.forget_project(root, n, cx);
        } else {
            self.show_hint(
                Hint::text(match n {
                    1 => "1 pestaña cerrada".to_string(),
                    n => format!("{n} pestañas cerradas"),
                }),
                cx,
            );
        }
        self.refresh(cx);
    }

    pub(super) fn confirm_many_accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(c) = self.prompts.confirm_many.take() {
            self.finish_close_many(c.ids, c.remove, window, cx);
        }
    }

    pub(super) fn confirm_many_cancel(&mut self, cx: &mut Context<Self>) {
        if self.prompts.confirm_many.take().is_some() {
            self.refresh(cx);
        }
    }

    /// The tabs that live in `root` (or a folder inside it), in list order.
    pub(super) fn tabs_within(&self, root: &Path, cx: &App) -> Vec<TabId> {
        self.infos(cx)
            .iter()
            .filter(|i| project_key(i).is_some_and(|k| same_path(&k, root) || is_within(&k, root)))
            .map(|i| i.id)
            .collect()
    }

    // ------------------------------------------------------------------------------------
    // Ctrl+Tab (most recently used)
    // ------------------------------------------------------------------------------------

    /// One step of the MRU walk. The order stays frozen until the chord is released
    /// ([`Self::end_mru_walk`]) or something else selects a tab.
    pub(super) fn mru_step(&mut self, dir: isize, window: &mut Window, cx: &mut Context<Self>) {
        let live = self.tab_ids();
        let Some(id) = self
            .tabstate
            .cycle(dir, self.active_id(), &live, Instant::now())
        else {
            return;
        };
        self.select_tab_in_walk(id, window, cx);
    }

    /// The modifier keys came up: the tab the walk ended on is now the most recent one.
    pub(super) fn end_mru_walk(&mut self) {
        self.tabstate.end_cycle();
    }

    // ------------------------------------------------------------------------------------
    // File tabs: preview and the per-project limit
    // ------------------------------------------------------------------------------------

    /// The preview tab of the project `key` (a file opened with a single click), if any. Projects
    /// are told apart the way the strip and the sidebar do ([`crate::grouping::project_key`]).
    pub(super) fn preview_tab_of(&self, key: Option<&PathBuf>, cx: &App) -> Option<TabId> {
        self.tabs.iter().find_map(|t| {
            let id = t.handle.id();
            if !self.tabstate.is_preview(id) || t.handle.downcast::<ViewerTab>().is_none() {
                return None;
            }
            let theirs = project_key(&t.handle.info(cx));
            let same = match (theirs.as_ref(), key) {
                (Some(a), Some(b)) => same_path(a, b),
                (None, None) => true,
                _ => false,
            };
            same.then_some(id)
        })
    }

    /// A click on a file that is (or becomes) a preview: a second one within the double-click time
    /// keeps it.
    pub(super) fn preview_clicked(&mut self, id: TabId) -> bool {
        self.tabstate
            .preview_click(id, Instant::now(), DOUBLE_CLICK)
    }

    /// `[tabs] max_file_tabs`: closes the least recently used unpinned file tabs of `keep`'s
    /// project until the limit holds. Files are viewers: nothing runs in them, so no prompt.
    pub(super) fn enforce_file_limit(
        &mut self,
        keep: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let limit = self.config.tabs.max_file_tabs as usize;
        if limit == 0 {
            return;
        }
        let infos = self.infos(cx);
        let is_file = |id: TabId| {
            self.slot(id)
                .is_some_and(|s| s.handle.downcast::<ViewerTab>().is_some())
        };
        let victims = tab_state::file_limit_plan(&infos, is_file, &self.tabstate, keep, limit);
        for id in victims {
            self.close_tab(id, window, cx);
        }
    }

    // ------------------------------------------------------------------------------------
    // The tab menu
    // ------------------------------------------------------------------------------------

    /// Right click on a tab: pin, close, close others / to the right / the project's.
    pub(crate) fn open_tab_menu(
        &mut self,
        id: TabId,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.slot(id).is_none() {
            return;
        }
        let has = |scope| !self.close_scope_ids(id, scope, cx).is_empty();
        let items = tab_items(
            id,
            self.tabstate.is_pinned(id),
            self.slot(id)
                .is_some_and(|s| s.handle.downcast::<ChatTab>().is_some()),
            self.is_renamable(id, cx),
            has(CloseScope::Others),
            has(CloseScope::Right),
            has(CloseScope::Project),
        );
        self.open_menu(items, Some(at), window, cx);
    }

    // ------------------------------------------------------------------------------------
    // Renaming (tabs and projects): an in-place field over the pill / row / header
    // ------------------------------------------------------------------------------------

    /// Terminals keep a title; chat tabs rename their thread. Viewers, review and settings have
    /// no user-facing name the shell could persist.
    pub(super) fn is_renamable(&self, id: TabId, _cx: &App) -> bool {
        self.slot(id).is_some_and(|s| {
            s.handle.downcast::<TerminalTab>().is_some() || s.handle.downcast::<ChatTab>().is_some()
        })
    }

    /// The title the editor starts with: the user's, or the automatic one (the same text the pill
    /// shows, so the user edits what they see).
    fn rename_text_of(&self, id: TabId, cx: &App) -> Option<String> {
        let slot = self.slot(id)?;
        if slot.handle.downcast::<TerminalTab>().is_some() {
            return Some(slot.handle.info(cx).title.to_string());
        }
        let tab = slot.handle.downcast::<ChatTab>()?;
        // A draft thread has no stored title yet: the first message creates it.
        tab.read(cx).thread_id()?;
        Some(slot.handle.info(cx).title.to_string())
    }

    /// F2 / the palette / a double click: the editor over the active tab.
    pub(crate) fn begin_rename_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active_id() else {
            return;
        };
        self.begin_rename_tab(id, window.mouse_position(), window, cx);
    }

    /// Opens the title editor of a tab. `at` is where the field is painted (the click or the menu).
    pub(crate) fn begin_rename_tab(
        &mut self,
        id: TabId,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_renamable(id, cx) {
            self.show_hint(
                Hint::text("Esta pestaña no tiene un título que se pueda cambiar"),
                cx,
            );
            return;
        }
        let Some(text) = self.rename_text_of(id, cx) else {
            self.show_hint(
                Hint::text("Escribe un mensaje primero: el hilo aún no tiene título"),
                cx,
            );
            return;
        };
        self.open_rename_editor(RenameTarget::Tab(id), text, at, window, cx);
    }

    /// Opens the alias editor of a project (`root` is its folder; nothing on disk changes).
    pub(crate) fn begin_rename_project(
        &mut self,
        root: PathBuf,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self
            .spaces
            .known
            .iter()
            .find(|k| same_path(&k.path, &root))
            .map(|k| k.label.trim().to_string())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| crate::grouping::project_name(&root));
        self.open_rename_editor(RenameTarget::Project(root), text, at, window, cx);
    }

    fn open_rename_editor(
        &mut self,
        target: RenameTarget,
        text: String,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A second rename saves the first one (the editor is a single one).
        self.finish_rename(true, window, cx);
        let theme = self.theme;
        let field = cx.new(|cx| TextField::new(theme, cx).placeholder("Nuevo título"));
        field.update(cx, |f, cx| f.set_text(&text, cx));
        let sub = cx.subscribe_in(
            &field,
            window,
            |this, _, ev: &TextFieldEvent, window, cx| match ev {
                TextFieldEvent::Submit | TextFieldEvent::Blur => {
                    this.finish_rename(true, window, cx)
                }
                TextFieldEvent::Cancel => this.finish_rename(false, window, cx),
                _ => {}
            },
        );
        if cx.try_global::<RenameUi>().is_none() {
            cx.set_global(RenameUi::default());
        }
        cx.update_global::<RenameUi, _>(|ui, _| {
            ui.editor = Some(RenameEditor {
                target,
                field: field.clone(),
                at,
                _subs: vec![sub],
            });
        });
        field.read(cx).focus(window);
        self.refresh(cx);
    }

    /// Closes the editor: `commit` saves what was typed (Enter, a click outside), otherwise it
    /// discards it (Esc). An empty title goes back to the automatic one.
    fn finish_rename(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if cx.try_global::<RenameUi>().is_none() {
            return;
        }
        let Some(editor) = cx.update_global::<RenameUi, _>(|ui, _| ui.editor.take()) else {
            return;
        };
        if commit {
            let text = editor.field.read(cx).text().trim().to_string();
            self.apply_rename(&editor.target, &text, cx);
        }
        drop(editor);
        self.refocus_active(window, cx);
        self.refresh(cx);
    }

    fn apply_rename(&mut self, target: &RenameTarget, text: &str, cx: &mut Context<Self>) {
        match target {
            RenameTarget::Tab(id) => {
                let Some(slot) = self.slot(*id) else { return };
                if let Some(tab) = slot.handle.downcast::<TerminalTab>() {
                    let auto = tab.read(cx).auto_title(cx).to_string();
                    let title =
                        (!text.is_empty() && text != auto.as_str()).then(|| text.to_string());
                    tab.update(cx, |t, cx| t.set_user_title(title, cx));
                } else if let Some(tab) = slot.handle.downcast::<ChatTab>()
                    && let Some(thread) = tab.read(cx).thread_id()
                    && let Some(hub) = self.chat.read(cx).hub()
                {
                    // The tab shows the thread's title: one name, not two.
                    hub.update(cx, |h, cx| h.rename_thread(thread, text.to_string(), cx));
                }
            }
            RenameTarget::Project(root) => self.set_project_alias(root.clone(), text, cx),
        }
    }

    #[cfg(test)]
    pub(crate) fn rename_editor_is_open(&self, cx: &App) -> bool {
        cx.try_global::<RenameUi>()
            .is_some_and(|ui| ui.editor.is_some())
    }

    #[cfg(test)]
    pub(crate) fn rename_editor_text(&self, cx: &App) -> Option<String> {
        cx.try_global::<RenameUi>()?
            .editor
            .as_ref()
            .map(|e| e.field.read(cx).text().to_string())
    }

    #[cfg(test)]
    pub(crate) fn rename_editor_set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let field = cx
            .try_global::<RenameUi>()
            .and_then(|ui| ui.editor.as_ref().map(|e| e.field.clone()));
        if let Some(field) = field {
            field.update(cx, |f, cx| f.set_text(text, cx));
        }
    }

    /// The open title editor, painted over everything else (`project_overlays`).
    pub(super) fn rename_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let editor = cx.try_global::<RenameUi>()?.editor.as_ref()?;
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let vp = window.viewport_size();
        let (w, h) = (280.0_f32, 62.0_f32);
        let x = f32::from(editor.at.x)
            .min(f32::from(vp.width) - w - 8.0)
            .max(8.0);
        let y = f32::from(editor.at.y)
            .min(f32::from(vp.height) - h - 8.0)
            .max(8.0);
        let label = match editor.target {
            RenameTarget::Tab(_) => "Título de la pestaña",
            RenameTarget::Project(_) => "Nombre visible del proyecto",
        };
        let shell = cx.entity();
        Some(
            div()
                .absolute()
                .inset_0()
                .id("rename-scrim")
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    shell.update(cx, |s, cx| s.finish_rename(true, window, cx));
                })
                .child(
                    div()
                        .id("rename-editor")
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(w))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Card::new(&theme)
                                .radius(Radius::MD)
                                .p(px(8.0))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(ty.ui_size_sm))
                                        .text_color(c.muted)
                                        .child(label),
                                )
                                .child(editor.field.clone()),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The alias of a project in the sidebar list (never the folder). Empty = the folder's name.
    fn set_project_alias(&mut self, root: PathBuf, alias: &str, cx: &mut Context<Self>) {
        let folder = crate::grouping::project_name(&root);
        let alias = alias.trim();
        let label = if alias.is_empty() || alias == folder {
            String::new()
        } else {
            alias.to_string()
        };
        super::projects::apply_alias(&mut self.spaces.known, &root, &label);
        if let Some(db) = self.session.read(cx).db().cloned() {
            let path = root.to_string_lossy().into_owned();
            let label = label.clone();
            cx.background_executor()
                .spawn(async move {
                    // Favorites keep the label; an empty one falls back to the folder name.
                    let _ = db.add_favorite(&path, &label);
                })
                .detach();
        }
        self.refresh(cx);
    }

    // ------------------------------------------------------------------------------------
    // Empty state
    // ------------------------------------------------------------------------------------

    /// What the main zone shows with no tab at all (the last one was closed): the three ways to
    /// start again and the projects that were listed.
    pub(super) fn empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let shell = cx.entity();
        let (add, open, term) = (shell.clone(), shell.clone(), shell.clone());
        let mut col = div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.0))
            .child(ui_kit::Logo::new(t.mode).size(44.0))
            .child(
                div()
                    .text_size(px(ty.ui_size_lg))
                    .text_color(c.text)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child("No hay nada abierto"),
            )
            .child(
                div()
                    .max_w(px(420.0))
                    .text_center()
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(
                        "Agrega un proyecto, abre una carpeta o empieza con una terminal. \
                         Selachi sigue abierta aunque cierres la última pestaña.",
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        Button::primary("empty-add-project", &t, "Agregar proyecto")
                            .icon(ui_kit::Icon::FolderPlus)
                            .on_click(move |e, window, cx| {
                                let at = e.position();
                                add.update(cx, |s, cx| {
                                    s.open_add_project_menu(Some(at), window, cx)
                                });
                            }),
                    )
                    .child(
                        Button::tonal("empty-open-folder", &t, "Abrir carpeta")
                            .icon(ui_kit::Icon::FolderOpen)
                            .on_click(move |_, _, cx| {
                                open.update(cx, |s, cx| s.pick_project_folder(cx));
                            }),
                    )
                    .child(
                        Button::tonal("empty-new-terminal", &t, "Nueva terminal")
                            .icon(ui_kit::Icon::Terminal)
                            .on_click(move |_, window, cx| {
                                term.update(cx, |s, cx| s.new_tab_here(window, cx));
                            }),
                    ),
            );
        let recent: Vec<_> = self
            .spaces
            .known
            .iter()
            .filter(|k| !self.projects.missing.iter().any(|m| same_path(m, &k.path)))
            .take(5)
            .cloned()
            .collect();
        if !recent.is_empty() {
            let mut list = div()
                .mt(px(10.0))
                .w(px(320.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .px(px(10.0))
                        .pb(px(4.0))
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child("Proyectos"),
                );
            for (i, k) in recent.into_iter().enumerate() {
                let name = if k.label.trim().is_empty() {
                    crate::grouping::project_name(&k.path)
                } else {
                    k.label.clone()
                };
                let path = k.path.clone();
                let v = shell.clone();
                list = list.child(
                    ListRow::new(("empty-proj", i), &t)
                        .icon(ui_kit::Icon::Folder)
                        .title(name)
                        .subtitle(crate::paths::middle_truncate(&path.to_string_lossy(), 44))
                        .on_click(move |_, window, cx| {
                            let p = path.clone();
                            v.update(cx, |s, cx| s.new_tab_in(p, window, cx));
                        }),
                );
            }
            col = col.child(list);
        }
        col.into_any_element()
    }

    /// The "close these tabs?" prompt.
    pub(super) fn confirm_many_overlay(
        &self,
        c: &ConfirmMany,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let col = self.theme.colors;
        let ty = self.theme.typography;
        let (accept, cancel) = (cx.entity(), cx.entity());
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: 0.4,
            })
            .child(
                Card::new(&self.theme)
                    .radius(Radius::MD)
                    .p_4()
                    .w(px(420.0))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_lg))
                            .text_color(col.text)
                            .child(c.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(col.muted)
                            .child(c.why.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                Button::ghost("confirm-many-cancel", &self.theme, "Cancelar")
                                    .on_click(move |_, _, cx| {
                                        cancel.update(cx, |s, cx| s.confirm_many_cancel(cx));
                                    }),
                            )
                            .child(
                                Button::primary(
                                    "confirm-many-accept",
                                    &self.theme,
                                    format!("Cerrar {}", c.ids.len()),
                                )
                                .on_click(move |_, window, cx| {
                                    accept.update(cx, |s, cx| s.confirm_many_accept(window, cx));
                                }),
                            ),
                    ),
            )
    }
}

// ---------------------------------------------------------------------------------------------
// Demos for screenshots (`SELACHI_DEMO=...`, a throwaway `SELACHI_DATA_DIR`)
// ---------------------------------------------------------------------------------------------

/// `tabs-many`: three projects with terminals, files (one pinned, one preview) in the usual
/// layout. `tabs-list`: the same with the searchable list of all tabs open (`SELACHI_DEMO_QUERY`
/// is typed in its box). `tabs-menu`: the menu of a tab. `tabs-empty`: every tab closed.
/// `tabs-rename`: a terminal's title editor open in place. `tabs-renamed`: a tab with a title the
/// user chose (the folder stays as its subtitle).
pub(super) const TAB_DEMOS: &[&str] = &[
    "tabs-many",
    "tabs-list",
    "tabs-menu",
    "tabs-empty",
    "tabs-rename",
    "tabs-renamed",
];

impl AppShell {
    pub(super) fn run_tabs_demo(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !TAB_DEMOS.contains(&name) {
            return false;
        }
        for id in self.tab_ids() {
            self.close_tab(id, window, cx);
        }
        if name == "tabs-empty" {
            self.dismiss_hint(cx);
            return true;
        }
        let Some(base) = super::data_dir() else {
            return true;
        };
        let mut roots = Vec::new();
        for (n, files) in [
            ("api-gateway", ["main.rs", "routes.rs", "auth.rs"]),
            ("web-app", ["index.tsx", "App.tsx", "theme.ts"]),
            ("docs-site", ["README.md", "guide.md", "config.toml"]),
        ] {
            let p = base.join("demo-tabs").join(n);
            if std::fs::create_dir_all(&p).is_err() {
                return true;
            }
            for f in files {
                let _ = std::fs::write(p.join(f), format!("// {n}/{f}\n"));
            }
            if let Ok(c) = crate::projects::canonical(&p) {
                self.commit_add(c.clone(), cx);
                roots.push((c, files));
            }
        }
        let mut pin = None;
        for (root, files) in &roots {
            let id = self.add_tab(Some(root.clone()), true, window, cx);
            self.show_new_tab(id, window, cx);
            pin.get_or_insert(id);
            let id = self.add_tab(Some(root.clone()), true, window, cx);
            self.show_new_tab(id, window, cx);
            for f in &files[..2] {
                self.open_viewer_as(root.join(f), None, false, None, false, window, cx);
            }
            // the last file is the single-click preview of the project
            self.open_viewer_as(root.join(files[2]), None, false, None, true, window, cx);
        }
        if let Some(id) = pin {
            self.toggle_pin(id, cx);
        }
        self.dismiss_hint(cx);
        match name {
            "tabs-list" => {
                self.show_all_tabs(window, cx);
                if let Ok(q) = std::env::var("SELACHI_DEMO_QUERY") {
                    self.chrome
                        .titlebar
                        .update(cx, |t, cx| t.set_demo_query(&q, cx));
                }
            }
            "tabs-menu" => {
                if let Some(id) = self.tab_ids().get(3).copied() {
                    let at = gpui::point(px(420.0), px(52.0));
                    self.open_tab_menu(id, at, window, cx);
                }
            }
            "tabs-rename" => {
                if let Some(id) = self.first_terminal_tab() {
                    self.select_tab(id, window, cx);
                    let at = gpui::point(px(380.0), px(64.0));
                    self.begin_rename_tab(id, at, window, cx);
                }
            }
            "tabs-renamed" => {
                if let Some(id) = self.first_terminal_tab()
                    && let Some(tab) = self
                        .slot(id)
                        .and_then(|s| s.handle.downcast::<TerminalTab>())
                {
                    tab.update(cx, |t, cx| {
                        t.set_user_title(Some("Servidor de desarrollo".into()), cx)
                    });
                    self.select_tab(id, window, cx);
                }
            }
            _ => {}
        }
        true
    }

    /// The first terminal among the tabs (the demos choose one to rename).
    fn first_terminal_tab(&self) -> Option<TabId> {
        self.tabs.iter().find_map(|t| {
            t.handle
                .downcast::<TerminalTab>()
                .is_some()
                .then(|| t.handle.id())
        })
    }
}
