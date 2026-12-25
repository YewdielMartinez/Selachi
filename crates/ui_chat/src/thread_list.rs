//! `ThreadListView`: the list of threads, grouped Working / Esperando / Settled (collapsible, with
//! counts) or by project. It is embeddable (a section of the unified sidebar) and also a
//! `PanelProvider` with id `"threads"`.
//!
//! Rows: agent mark, title (ellipsis), subtitle (state, project, model), elapsed time and the
//! status glyph (the shark-bars spinner while Working). On hover the row offers rename, archive
//! and delete. Delete first asks the store for a [`DeletePreview`] and then shows a confirmation
//! that lists the worktree, its branch and git's dirty warnings: nothing is deleted on one click.
//!
//! Zero idle cost: the view re-renders when the hub notifies (status changes, list changes), never
//! on a timer; `elapsed` is computed when a row is painted.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use chat_core::{
    DeleteOptions, DeletePreview, ThreadGroups, ThreadId, ThreadRecord, ThreadSearchHit,
    ThreadStatus, group_by_project, now_ms,
};
use gpui::{
    AnyElement, AnyView, App, ClickEvent, Context, Entity, FontWeight, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, Styled as _, Subscription, Task,
    Window, div, prelude::*, px,
};
use panel_api::{PanelCtx, PanelProvider, PanelZone, WidthClass, format_elapsed};
use theme::{Radius, Theme};
use ui_kit::{
    Button, ContextMenu, GhostButton, Icon, IconButton, MenuItem, Pill, ReflowList, RowMenus,
    ScrollArea, StatusGlyph, TextField, TextFieldEvent, Toggle, agent_icon, icon,
};

use crate::hub::{ChatEvent, ChatHub, ExportFormat};
use crate::options::agent_mark;
use crate::util::project_name;

/// Id of the panel (`layout.right_panel`, sidebar sections).
pub const PANEL_ID: &str = "threads";

/// Key context of the list (scopes ctrl-shift-t to «reabrir último cerrado»).
pub const KEY_CONTEXT: &str = "ThreadList";

/// How the list is grouped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GroupMode {
    /// Working / Esperando / Settled.
    #[default]
    Status,
    /// One section per project.
    Project,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GroupKey {
    Pinned,
    Working,
    Waiting,
    Settled,
    Project(String),
}

/// Stable element id fragment of a group (the project path for project groups).
fn group_slug(key: &GroupKey) -> String {
    match key {
        GroupKey::Pinned => "pinned".into(),
        GroupKey::Working => "working".into(),
        GroupKey::Waiting => "waiting".into(),
        GroupKey::Settled => "settled".into(),
        GroupKey::Project(p) => format!("project-{p}"),
    }
}

/// One line of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum ListItem {
    Header {
        key: GroupKey,
        label: String,
        count: usize,
        collapsed: bool,
    },
    Thread(ThreadRecord),
    /// A delegated thread shown under its parent (`depth` >= 1).
    Nested(ThreadRecord, usize),
}

/// Identity of an item (what the list splices on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemKey {
    Header(GroupKey),
    Thread(ThreadId),
}

impl ItemKey {
    /// The stable key the animated list tracks the item by.
    fn element_key(&self) -> SharedString {
        match self {
            ItemKey::Header(g) => format!("hdr-{}", group_slug(g)).into(),
            ItemKey::Thread(id) => format!("thr-{}", id.0).into(),
        }
    }
}

impl ListItem {
    pub fn key(&self) -> ItemKey {
        match self {
            ListItem::Header { key, .. } => ItemKey::Header(key.clone()),
            ListItem::Thread(t) | ListItem::Nested(t, _) => ItemKey::Thread(t.id),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// «Historial»: search + date sections (pure)
// ---------------------------------------------------------------------------------------------

/// Section of the «Historial» list, by local date relative to now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DateBucket {
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
}

impl DateBucket {
    pub fn label(self) -> &'static str {
        match self {
            DateBucket::Today => "Hoy",
            DateBucket::Yesterday => "Ayer",
            DateBucket::ThisWeek => "Esta semana",
            DateBucket::Earlier => "Anteriores",
        }
    }
}

/// Local calendar date of a unix-ms timestamp.
fn local_date(ms: i64) -> chrono::NaiveDate {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(chrono::Local::now)
        .date_naive()
}

/// Weekday of a thread's last update, for the «Hoy / Ayer / Esta semana / Anteriores» sections.
pub fn date_bucket(updated_ms: i64, now_ms: i64) -> DateBucket {
    use chrono::Datelike as _;
    let today = local_date(now_ms);
    let day = local_date(updated_ms);
    if day >= today {
        DateBucket::Today
    } else if Some(day) == today.pred_opt() {
        DateBucket::Yesterday
    } else if day >= today - chrono::Duration::days(today.weekday().num_days_from_monday() as i64) {
        DateBucket::ThisWeek
    } else {
        DateBucket::Earlier
    }
}

/// Groups `hits` into date sections in display order (empty sections skipped). The hits keep the
/// order they arrive in (newest first).
pub fn history_sections(
    hits: &[ThreadSearchHit],
    now_ms: i64,
) -> Vec<(DateBucket, Vec<ThreadSearchHit>)> {
    let mut out: Vec<(DateBucket, Vec<ThreadSearchHit>)> = Vec::new();
    for hit in hits {
        let bucket = date_bucket(hit.thread.updated_ms, now_ms);
        match out.last_mut() {
            Some((b, list)) if *b == bucket => list.push(hit.clone()),
            _ => out.push((bucket, vec![hit.clone()])),
        }
    }
    out
}

/// Relative age of a history row ("ahora", "3h", "5d", else the date).
pub fn history_age(updated_ms: i64, now_ms: i64) -> String {
    let secs = ((now_ms - updated_ms).max(0) / 1000) as u64;
    if secs < 7 * 86_400 {
        return format_elapsed(secs);
    }
    use chrono::Datelike as _;
    let day = local_date(updated_ms);
    if day.year() == local_date(now_ms).year() {
        day.format("%d/%m").to_string()
    } else {
        day.format("%d/%m/%Y").to_string()
    }
}

/// Flattens `threads` into headers and rows. Collapsed groups keep their header only.
pub fn build_items(
    threads: &[ThreadRecord],
    mode: GroupMode,
    collapsed: &HashSet<GroupKey>,
) -> Vec<ListItem> {
    let mut out = Vec::new();
    let section =
        |key: GroupKey, label: String, list: Vec<ThreadRecord>, out: &mut Vec<ListItem>| {
            if list.is_empty() {
                return;
            }
            let is_collapsed = collapsed.contains(&key);
            out.push(ListItem::Header {
                key,
                label,
                count: list.len(),
                collapsed: is_collapsed,
            });
            if !is_collapsed {
                out.extend(crate::lineage::nest(list).into_iter().map(|(t, depth)| {
                    if depth == 0 {
                        ListItem::Thread(t)
                    } else {
                        ListItem::Nested(t, depth)
                    }
                }));
            }
        };
    match mode {
        GroupMode::Status => {
            let g = ThreadGroups::from_threads(threads);
            section(GroupKey::Pinned, "Fijadas".into(), g.pinned, &mut out);
            section(GroupKey::Working, "Working".into(), g.working, &mut out);
            section(GroupKey::Waiting, "Esperando".into(), g.waiting, &mut out);
            section(GroupKey::Settled, "Settled".into(), g.settled, &mut out);
        }
        GroupMode::Project => {
            for (root, list) in group_by_project(threads) {
                let key =
                    GroupKey::Project(root.to_string_lossy().replace('\\', "/").to_lowercase());
                section(key, project_name(&root), list, &mut out);
            }
        }
    }
    out
}

/// "Working · Opus" style second line of a row.
pub fn subtitle(t: &ThreadRecord, with_project: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    match t.status {
        ThreadStatus::Working => parts.push("Working".into()),
        ThreadStatus::WaitingForInput => parts.push("Esperando".into()),
        ThreadStatus::Error => parts.push("Error".into()),
        _ => {}
    }
    if with_project {
        parts.push(project_name(&t.project_root));
    }
    parts.push(
        match crate::options::model_effort_label(t.model.as_deref(), t.effort.as_deref()) {
            Some(label) => label,
            None => chat_core::agent_label(&t.agent),
        },
    );
    if let Some(w) = &t.worktree_path {
        parts.push(project_name(w));
    }
    if t.is_delegation() {
        parts.push("Delegado".into());
    }
    parts.join(" · ")
}

// ---------------------------------------------------------------------------------------------
// Delete confirmation (pure)
// ---------------------------------------------------------------------------------------------

/// The state of the "Eliminar hilo" confirmation. Nothing is deleted until [`DeleteDialog::can_confirm`]
/// and the user pressed the button; removing a worktree that has unsaved changes additionally
/// needs the explicit "descartar cambios" switch.
#[derive(Clone, Debug, PartialEq)]
pub struct DeleteDialog {
    pub preview: DeletePreview,
    /// Also remove the worktree directory (the branch is always kept).
    pub remove_worktree: bool,
    /// Acknowledged: discard uncommitted changes / a locked worktree.
    pub force: bool,
}

impl DeleteDialog {
    pub fn new(preview: DeletePreview) -> Self {
        Self {
            preview,
            remove_worktree: false,
            force: false,
        }
    }

    /// The thread has a worktree that is still on disk.
    pub fn has_worktree(&self) -> bool {
        self.preview.worktree.as_ref().is_some_and(|w| w.exists)
    }

    /// Removing the worktree would lose something: unsaved changes or git asked to confirm.
    pub fn is_risky(&self) -> bool {
        self.preview
            .worktree
            .as_ref()
            .is_some_and(|w| w.exists && (w.requires_confirmation || w.dirty == Some(true)))
    }

    /// The "descartar cambios" switch is needed before confirming.
    pub fn needs_force(&self) -> bool {
        self.remove_worktree && self.has_worktree() && self.is_risky()
    }

    /// The confirm button may be pressed.
    pub fn can_confirm(&self) -> bool {
        !self.needs_force() || self.force
    }

    /// What to pass to `ChatStore::delete_thread`.
    pub fn options(&self) -> DeleteOptions {
        let remove = self.remove_worktree && self.has_worktree();
        DeleteOptions {
            remove_worktree: remove,
            force: remove && self.force,
        }
    }

    /// Lines of the dialog body, in order.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        let n = self.preview.message_count;
        out.push(format!(
            "Se borrará el historial de este hilo ({n} {}).",
            if n == 1 { "mensaje" } else { "mensajes" }
        ));
        if let Some(w) = &self.preview.worktree {
            if w.exists {
                out.push(format!("Worktree: {}", w.path.display()));
                if let Some(b) = &w.branch {
                    out.push(format!("Rama: {b} (siempre se conserva)"));
                }
                if w.dirty == Some(true) {
                    out.push("Tiene cambios sin guardar.".into());
                }
                out.extend(w.warnings.iter().cloned());
                if let Some(stat) = &w.diff_stat {
                    out.extend(stat.lines().take(6).map(str::to_string));
                }
            } else {
                out.push("Su worktree ya no existe en disco.".into());
            }
        }
        out
    }
}

enum DeleteState {
    Loading(ThreadId),
    Ready(Box<DeleteDialog>),
}

/// The right-click actions of a thread row.
fn thread_menu_items(
    this: &Entity<ThreadListView>,
    rec: &ThreadRecord,
    pinned: bool,
) -> Vec<MenuItem> {
    let id = rec.id;
    let pin = {
        let this = this.clone();
        MenuItem::action("thread-ctx-pin", if pinned { "Desfijar" } else { "Fijar" })
            .icon(if pinned { Icon::StarFilled } else { Icon::Pin })
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| v.toggle_pin(id, !pinned, cx));
            })
    };
    let rename = {
        let this = this.clone();
        MenuItem::action("thread-ctx-rename", "Renombrar")
            .icon(Icon::Edit)
            .on_select(move |window, cx| {
                this.update(cx, |v, cx| v.begin_rename(id, window, cx));
            })
    };
    let archive = {
        let this = this.clone();
        MenuItem::action("thread-ctx-archive", "Archivar")
            .icon(Icon::Archive)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| {
                    v.hub.update(cx, |h, cx| h.archive_thread(id, cx))
                });
            })
    };
    let beside = {
        let this = this.clone();
        MenuItem::action("thread-ctx-beside", "Abrir al lado")
            .icon(Icon::Layout)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| v.open_beside(id, cx));
            })
    };
    let export = {
        let this = this.clone();
        MenuItem::action("thread-ctx-export", "Exportar…")
            .icon(Icon::Download)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| v.open_export(id, cx));
            })
    };
    let quetzal = {
        let this = this.clone();
        MenuItem::action("thread-ctx-quetzal", "Guardar en Quetzal")
            .icon(Icon::Note)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| {
                    v.hub.update(cx, |h, cx| {
                        h.emit_event(
                            ChatEvent::SaveToQuetzal {
                                thread: id,
                                message: None,
                                memory: false,
                            },
                            cx,
                        )
                    })
                });
            })
    };
    let memory = {
        let this = this.clone();
        MenuItem::action("thread-ctx-memory", "Guardar como memoria")
            .icon(Icon::Note)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| {
                    v.hub.update(cx, |h, cx| {
                        h.emit_event(
                            ChatEvent::SaveToQuetzal {
                                thread: id,
                                message: None,
                                memory: true,
                            },
                            cx,
                        )
                    })
                });
            })
    };
    let delete = {
        let this = this.clone();
        MenuItem::action("thread-ctx-delete", "Borrar…")
            .icon(Icon::Trash)
            .danger(true)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| v.request_delete(id, cx));
            })
    };
    vec![
        pin,
        rename,
        beside,
        archive,
        export,
        quetzal,
        memory,
        MenuItem::separator(),
        delete,
    ]
}

/// The right-click actions of a «Historial» row: reopen, rename, archive/restore, delete.
fn history_menu_items(
    this: &Entity<ThreadListView>,
    rec: &ThreadRecord,
    archived: bool,
) -> Vec<MenuItem> {
    let id = rec.id;
    let reopen = {
        let this = this.clone();
        MenuItem::action("hist-ctx-reopen", "Reabrir")
            .icon(Icon::History)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| v.open_thread(id, cx));
            })
    };
    let rename = {
        let this = this.clone();
        MenuItem::action("hist-ctx-rename", "Renombrar")
            .icon(Icon::Edit)
            .on_select(move |window, cx| {
                this.update(cx, |v, cx| v.begin_rename(id, window, cx));
            })
    };
    let archive = {
        let this = this.clone();
        MenuItem::action(
            "hist-ctx-archive",
            if archived { "Restaurar" } else { "Archivar" },
        )
        .icon(Icon::Archive)
        .on_select(move |_, cx| {
            this.update(cx, |v, cx| {
                v.reload_history();
                v.hub.update(cx, |h, cx| {
                    if archived {
                        h.restore_thread(id, cx)
                    } else {
                        h.archive_thread(id, cx)
                    }
                });
            });
        })
    };
    let delete = {
        let this = this.clone();
        MenuItem::action("hist-ctx-delete", "Borrar…")
            .icon(Icon::Trash)
            .danger(true)
            .on_select(move |_, cx| {
                this.update(cx, |v, cx| v.request_delete(id, cx));
            })
    };
    vec![reopen, rename, archive, MenuItem::separator(), delete]
}

struct Renaming {
    id: ThreadId,
    field: Entity<TextField>,
    _subs: Vec<Subscription>,
}

// ---------------------------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------------------------

/// See the module docs. Give it a definite height (`.flex_1().min_h_0()` or `.h(px(..))`): the
/// rows scroll inside it.
pub struct ThreadListView {
    hub: Entity<ChatHub>,
    theme: Theme,
    width_class: WidthClass,
    mode: GroupMode,
    collapsed: HashSet<GroupKey>,
    settled_seeded: bool,
    items: Vec<ListItem>,
    keys: Vec<ItemKey>,
    /// The `⋯` menu of each thread row (the same actions as its right click).
    menus: RowMenus,
    renaming: Option<Renaming>,
    /// The thread row under the pointer: drives the row actions (state, not group-hover).
    hovered: Option<ThreadId>,
    delete: Option<DeleteState>,
    /// How many archived threads there are (the «Archivadas (N)» footer), once known.
    archived_count: Option<usize>,
    /// The archived-threads view is open.
    show_archived: bool,
    /// The archived threads of that view (`None` while loading).
    archived: Option<Vec<ThreadRecord>>,
    /// The «Historial» view is open.
    show_history: bool,
    /// The search results of the «Historial» (`None` while loading).
    history: Option<Vec<ThreadSearchHit>>,
    /// The text of the «Historial» search box (also kept while the view is closed).
    history_query: String,
    /// Monotonic id of the last search: an older answer that arrives late is ignored.
    history_seq: u64,
    /// A thread changed (rename, archive…) and the open «Historial» must be read again.
    history_reload: bool,
    /// The search box of the «Historial».
    history_field: Entity<TextField>,
    /// The thread whose "Exportar ▸" menu is open, with the dialog position.
    export_for: Option<ThreadId>,
    /// A short confirmation ("Copiado") at the bottom of the list.
    notice: Option<String>,
    notice_task: Option<Task<()>>,
    show_header: bool,
    primary_action: bool,
    _subs: Vec<Subscription>,
}

impl ThreadListView {
    pub fn new(
        hub: Entity<ChatHub>,
        theme: Theme,
        width_class: WidthClass,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe(&hub, |this, _h, cx| this.rebuild(cx));
        let weak = cx.weak_entity();
        let key = cx.intercept_keystrokes(move |ev, window, cx| {
            if ev.keystroke.key == "f2" && ev.keystroke.modifiers.number_of_modifiers() == 0 {
                let _ = weak.update(cx, |v, cx| {
                    let id = v.hovered.or_else(|| v.hub.read(cx).active_thread());
                    if let Some(id) = id {
                        v.begin_rename(id, window, cx);
                    }
                });
            }
        });
        let history_field = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar por título o mensajes")
                .font_size(theme.typography.ui_size_md)
        });
        let history_sub =
            cx.subscribe(
                &history_field,
                |this, field, ev: &TextFieldEvent, cx| match ev {
                    TextFieldEvent::Changed => {
                        let q = field.read(cx).text().to_string();
                        this.on_history_query(q, cx);
                    }
                    TextFieldEvent::Cancel => {
                        field.update(cx, |f, cx| f.set_text("", cx));
                        this.on_history_query(String::new(), cx);
                    }
                    _ => {}
                },
            );
        let mut v = Self {
            hub,
            theme,
            width_class,
            mode: GroupMode::Status,
            collapsed: HashSet::new(),
            settled_seeded: false,
            items: Vec::new(),
            keys: Vec::new(),
            menus: RowMenus::new(),
            renaming: None,
            hovered: None,
            delete: None,
            archived_count: None,
            show_archived: false,
            archived: None,
            show_history: false,
            history: None,
            history_query: String::new(),
            history_seq: 0,
            history_reload: false,
            history_field,
            export_for: None,
            notice: None,
            notice_task: None,
            show_header: true,
            primary_action: false,
            _subs: vec![sub, key, history_sub],
        };
        v.rebuild(cx);
        v.refresh_archived(cx, false);
        v
    }

    /// Hides the "Hilos / Nuevo hilo" header (the host draws its own).
    pub fn show_header(mut self, show: bool) -> Self {
        self.show_header = show;
        self
    }

    /// Paints "Nuevo hilo" as the accent action button (when the list is a panel of its own).
    /// Default: a tonal button, because a sidebar already has its own primary action.
    pub fn primary_action(mut self, primary: bool) -> Self {
        self.primary_action = primary;
        self
    }

    pub fn group_mode(&self) -> GroupMode {
        self.mode
    }

    pub fn set_group_mode(&mut self, mode: GroupMode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            self.rebuild(cx);
        }
    }

    pub fn set_width_class(&mut self, wc: WidthClass, cx: &mut Context<Self>) {
        if self.width_class != wc {
            self.width_class = wc;
            cx.notify();
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }

    /// The flattened items currently shown.
    pub fn items(&self) -> &[ListItem] {
        &self.items
    }

    /// The «Historial» view is open.
    pub fn is_history_open(&self) -> bool {
        self.show_history
    }

    /// The «Historial» rows, once loaded (`None` while searching).
    pub fn history_hits(&self) -> Option<&[ThreadSearchHit]> {
        self.history.as_deref()
    }

    pub fn is_collapsed(&self, key: &GroupKey) -> bool {
        self.collapsed.contains(key)
    }

    /// The delete confirmation, once the preview arrived.
    pub fn delete_dialog(&self) -> Option<&DeleteDialog> {
        match &self.delete {
            Some(DeleteState::Ready(d)) => Some(d),
            _ => None,
        }
    }

    pub fn toggle_group(&mut self, key: &GroupKey, cx: &mut Context<Self>) {
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.clone());
        }
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let (threads, loaded) = {
            let h = self.hub.read(cx);
            (h.threads().to_vec(), h.is_loaded())
        };
        if loaded && !self.settled_seeded {
            self.settled_seeded = true;
            // Like T3: a long history starts folded ("Settled 43 ›").
            if self.mode == GroupMode::Status
                && threads
                    .iter()
                    .filter(|t| t.group() == chat_core::ThreadGroup::Settled)
                    .count()
                    > 12
            {
                self.collapsed.insert(GroupKey::Settled);
            }
        }
        let items = build_items(&threads, self.mode, &self.collapsed);
        let keys: Vec<ItemKey> = items.iter().map(ListItem::key).collect();
        self.items = items;
        self.keys = keys;
        if self.show_history && std::mem::take(&mut self.history_reload) {
            self.run_history_search(cx);
        }
        cx.notify();
    }

    // ----- actions -------------------------------------------------------------------------

    fn new_thread(&mut self, cx: &mut Context<Self>) {
        let project = self.hub.read(cx).default_project().map(PathBuf::from);
        self.hub.update(cx, |h, cx| {
            h.emit_event(ChatEvent::NewThread { project }, cx)
        });
    }

    fn open_thread(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.hub.update(cx, |h, cx| {
            h.set_active_thread(Some(id), cx);
            h.emit_event(ChatEvent::OpenThread(id), cx);
        });
    }

    /// "Abrir al lado": the thread joins the chat in front as another column.
    fn open_beside(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.hub.update(cx, |h, cx| {
            h.open_beside(id, cx);
        });
    }

    fn begin_rename(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rec) = self.hub.read(cx).thread(id).cloned() else {
            return;
        };
        let theme = self.theme;
        let title = rec.display_title().to_string();
        let field = cx.new(|cx| {
            let mut f = TextField::new(theme, cx)
                .bare()
                .placeholder("Título")
                .font_size(theme.typography.ui_size_md);
            f.set_text(&title, cx);
            f
        });
        let focus = gpui::Focusable::focus_handle(field.read(cx), cx);
        let subs = vec![
            cx.subscribe(&field, |this, f, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Submit => {
                    let t = f.read(cx).text().to_string();
                    this.commit_rename(t, cx);
                }
                TextFieldEvent::Cancel => {
                    this.renaming = None;
                    cx.notify();
                }
                _ => {}
            }),
            cx.on_focus_out(&focus, window, |this, _e, _w, cx| {
                if let Some(r) = &this.renaming {
                    let t = r.field.read(cx).text().to_string();
                    this.commit_rename(t, cx);
                }
            }),
        ];
        window.focus(&focus);
        self.renaming = Some(Renaming {
            id,
            field,
            _subs: subs,
        });
        cx.notify();
    }

    fn commit_rename(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(r) = self.renaming.take() else {
            return;
        };
        let text = text.trim().to_string();
        if !text.is_empty() {
            self.hub.update(cx, |h, cx| h.rename_thread(r.id, text, cx));
            self.reload_history();
        }
        cx.notify();
    }

    /// Asks the store what deleting involves, then shows the confirmation.
    pub fn request_delete(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.delete = Some(DeleteState::Loading(id));
        let task = self.hub.update(cx, |h, cx| h.delete_preview(id, cx));
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(p) => {
                    if matches!(this.delete, Some(DeleteState::Loading(i)) if i == id) {
                        this.delete = Some(DeleteState::Ready(Box::new(DeleteDialog::new(p))));
                    }
                    cx.notify();
                }
                Err(e) => {
                    this.delete = None;
                    this.hub.update(cx, |h, cx| {
                        h.report_error("no se pudo preparar la eliminación", e, cx)
                    });
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        if self.delete.take().is_some() {
            cx.notify();
        }
    }

    /// The confirm button of the dialog. Does nothing while [`DeleteDialog::can_confirm`] is false.
    pub fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        let Some(DeleteState::Ready(d)) = &self.delete else {
            return;
        };
        if !d.can_confirm() {
            return;
        }
        let (id, opts) = (d.preview.thread.id, d.options());
        self.delete = None;
        self.reload_history();
        let task = self.hub.update(cx, |h, cx| h.delete_thread(id, opts, cx));
        let open = self.show_archived;
        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_archived(cx, open);
                if this.show_history {
                    this.run_history_search(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn set_remove_worktree(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(DeleteState::Ready(d)) = &mut self.delete {
            d.remove_worktree = on;
            if !on {
                d.force = false;
            }
            cx.notify();
        }
    }

    pub fn set_force(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(DeleteState::Ready(d)) = &mut self.delete {
            d.force = on;
            cx.notify();
        }
    }

    // ----- pin / archived / export / import ------------------------------------------------

    fn toggle_pin(&mut self, id: ThreadId, pinned: bool, cx: &mut Context<Self>) {
        self.hub.update(cx, |h, cx| h.pin_thread(id, pinned, cx));
    }

    /// Loads the archived list (and its count). With `open`, also shows the archived view.
    fn refresh_archived(&mut self, cx: &mut Context<Self>, open: bool) {
        if open {
            self.show_archived = true;
            self.archived = None;
        }
        let task = self.hub.update(cx, |h, cx| h.archived_threads(cx));
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(list) => {
                        this.archived_count = Some(list.len());
                        if this.show_archived {
                            this.archived = Some(list);
                        }
                    }
                    Err(e) => this.hub.update(cx, |h, cx| {
                        h.report_error("no se pudieron leer las archivadas", e, cx)
                    }),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn hide_archived(&mut self, cx: &mut Context<Self>) {
        self.show_archived = false;
        self.archived = None;
        cx.notify();
    }

    // ----- historial -----------------------------------------------------------------------

    fn on_history_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.history_query == query {
            return;
        }
        self.history_query = query;
        if self.show_history {
            self.run_history_search(cx);
        }
    }

    pub fn open_history(&mut self, cx: &mut Context<Self>) {
        self.show_archived = false;
        self.archived = None;
        self.show_history = true;
        self.history = None;
        self.run_history_search(cx);
        cx.notify();
    }

    fn hide_history(&mut self, cx: &mut Context<Self>) {
        self.show_history = false;
        self.history = None;
        cx.notify();
    }

    /// Asks `chat_core` for the «Historial» rows in the background (no polling: it runs once per
    /// change of the query). A late answer of an older query is dropped.
    fn run_history_search(&mut self, cx: &mut Context<Self>) {
        self.history_seq = self.history_seq.wrapping_add(1);
        let seq = self.history_seq;
        let query = self.history_query.clone();
        self.history = None;
        let task = self
            .hub
            .update(cx, |h, cx| h.search_threads(query, 200, cx));
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.history_seq != seq || !this.show_history {
                    return;
                }
                match res {
                    Ok(list) => this.history = Some(list),
                    Err(e) => {
                        this.history = Some(Vec::new());
                        this.hub
                            .update(cx, |h, cx| h.report_error("no se pudo buscar", e, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The open «Historial» re-reads its rows on the next hub notification (after a rename,
    /// archive, restore or delete lands).
    fn reload_history(&mut self) {
        if self.show_history {
            self.history_reload = true;
        }
    }

    /// Ctrl+Shift+T and the header button: reopen the last closed thread tab.
    fn reopen_last_closed(&mut self, cx: &mut Context<Self>) {
        self.hub.update(cx, |h, cx| h.reopen_last_closed(cx));
        cx.notify();
    }

    fn restore_thread(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.hub.update(cx, |h, cx| h.restore_thread(id, cx));
        self.reload_history();
        self.refresh_archived(cx, true);
    }

    fn show_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice = Some(text);
        self.notice_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2600))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open_export(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.export_for = Some(id);
        cx.notify();
    }

    fn copy_export(&mut self, id: ThreadId, format: ExportFormat, cx: &mut Context<Self>) {
        let task = self.hub.update(cx, |h, cx| h.export_thread(id, format, cx));
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(text) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    this.export_for = None;
                    this.show_notice("Copiado al portapapeles".into(), cx);
                }
                Err(e) => this
                    .hub
                    .update(cx, |h, cx| h.report_error("no se pudo exportar", e, cx)),
            });
        })
        .detach();
    }

    fn save_export(&mut self, id: ThreadId, format: ExportFormat, cx: &mut Context<Self>) {
        let dir = self
            .hub
            .read(cx)
            .thread(id)
            .map(|t| t.project_root.clone())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let name = match format {
            ExportFormat::Markdown => "conversacion.md",
            ExportFormat::Handoff => "traspaso.md",
            ExportFormat::Json => "conversacion.json",
        };
        let rx = cx.prompt_for_new_path(&dir, Some(name));
        let hub = self.hub.clone();
        cx.spawn(async move |this, cx| {
            let picked = rx.await.ok().and_then(|r| r.ok()).flatten();
            let Some(path) = picked else { return };
            let task = match hub.update(cx, |h, cx| h.export_thread(id, format, cx)) {
                Ok(t) => t,
                Err(_) => return,
            };
            let res = task.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(text) => {
                    let path = path.clone();
                    cx.background_executor()
                        .spawn(async move { std::fs::write(path, text) })
                        .detach();
                    this.export_for = None;
                    this.show_notice("Guardado".into(), cx);
                }
                Err(e) => this
                    .hub
                    .update(cx, |h, cx| h.report_error("no se pudo exportar", e, cx)),
            });
        })
        .detach();
    }

    fn import_json_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Importar conversación (JSON)".into()),
        });
        let hub = self.hub.clone();
        cx.spawn(async move |this, cx| {
            let picked = rx
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten()
                .and_then(|v| v.into_iter().next());
            let Some(path) = picked else { return };
            let read = cx
                .background_executor()
                .spawn(async move { std::fs::read_to_string(path) })
                .await;
            let _ = this.update(cx, |_this, cx| {
                let json = match read {
                    Ok(j) => j,
                    Err(e) => {
                        hub.update(cx, |h, cx| {
                            h.report_error("no se pudo leer el archivo", e, cx)
                        });
                        return;
                    }
                };
                let task = hub.update(cx, |h, cx| h.import_json(json, cx));
                cx.spawn(async move |this, cx| {
                    let res = task.await;
                    let _ = this.update(cx, |this, cx| match res {
                        Ok(_) => this.show_notice("Conversación importada".into(), cx),
                        Err(e) => hub.update(cx, |h, cx| {
                            h.report_error("no se pudo importar la conversación", e, cx)
                        }),
                    });
                })
                .detach();
            });
        })
        .detach();
    }

    // ----- rendering -----------------------------------------------------------------------

    fn header_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let compact = self.width_class == WidthClass::Compact;
        let import_btn: AnyElement = if compact {
            IconButton::new("threads-import", &t, Icon::Download)
                .size(28.0)
                .tooltip("Importar conversación (JSON)…")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.import_json_file(cx)))
                .into_any_element()
        } else {
            GhostButton::new("threads-import", &t, "Importar")
                .icon(Icon::Download)
                .tooltip("Importar conversación (JSON)…")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.import_json_file(cx)))
                .into_any_element()
        };
        let new_btn: AnyElement = if self.primary_action {
            Button::action("threads-new", &t, "Nuevo hilo")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.new_thread(cx)))
                .into_any_element()
        } else if compact {
            IconButton::new("threads-new", &t, Icon::Plus)
                .size(28.0)
                .tooltip("Nuevo hilo")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.new_thread(cx)))
                .into_any_element()
        } else {
            Button::tonal("threads-new", &t, "Nuevo hilo")
                .icon(Icon::Plus)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.new_thread(cx)))
                .into_any_element()
        };
        let mode_pill = |id: &'static str,
                         label: &'static str,
                         mode: GroupMode,
                         cx: &mut Context<Self>| {
            Pill::compact(id, &t)
                .label(label)
                .active(self.mode == mode)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_group_mode(mode, cx)),
                )
        };
        div()
            .w_full()
            .flex_none()
            .px(px(12.0))
            .pt(px(6.0))
            .pb(px(8.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .font_family(ty.ui_family)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("Hilos"),
                    )
                    .child(div().flex_1())
                    .child(import_btn)
                    .child(new_btn),
            )
            .when(!compact, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(4.0))
                        .child(mode_pill(
                            "threads-by-status",
                            "Estado",
                            GroupMode::Status,
                            cx,
                        ))
                        .child(mode_pill(
                            "threads-by-project",
                            "Proyecto",
                            GroupMode::Project,
                            cx,
                        )),
                )
            })
            .into_any_element()
    }

    fn group_header(&mut self, item: &ListItem, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let ListItem::Header {
            key,
            label,
            count,
            collapsed,
        } = item
        else {
            return div().into_any_element();
        };
        let key = key.clone();
        div()
            .id(SharedString::from(format!("thr-hdr-{}", group_slug(&key))))
            .w_full()
            .h(px(32.0))
            .px(px(18.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_xs))
            .font_weight(FontWeight::MEDIUM)
            .text_color(c.muted)
            .hover(move |s| s.text_color(c.text))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_group(&key, cx)))
            .child(SharedString::from(label.clone()))
            .child(div().text_color(c.outline).child(count.to_string()))
            .child(icon(
                if *collapsed {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                },
                12.0,
                c.muted,
            ))
            .into_any_element()
    }

    /// The animated list: every header and row in one scroll, keyed so rows that appear, leave or
    /// change group glide, grow and fade (`ReflowList`; idle when nothing moves).
    fn thread_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let items = std::rc::Rc::new(self.items.clone());
        let keys: Vec<SharedString> = self.keys.iter().map(ItemKey::element_key).collect();
        let rows = ReflowList::new("threads-reflow").render(keys, move |ix, _key, window, cx| {
            let Some(item) = items.get(ix).cloned() else {
                return div().into_any_element();
            };
            this.update(cx, |v, cx| match &item {
                ListItem::Header { .. } => v.group_header(&item, cx),
                ListItem::Thread(_) | ListItem::Nested(..) => v.thread_row(&item, window, cx),
            })
        });
        ScrollArea::new("threads-scroll", &self.theme)
            .flex_1()
            .min_h_0()
            .w_full()
            .pb(px(6.0))
            .child(rows)
            .into_any_element()
    }

    fn is_renaming(&self, id: ThreadId) -> bool {
        self.renaming.as_ref().is_some_and(|r| r.id == id)
    }

    /// The pointer entered / left a thread row. Repaints only on a change; a late "left" of the
    /// previous row never clears the next one.
    fn set_hovered(&mut self, id: ThreadId, hovered: bool, cx: &mut Context<Self>) {
        let next = if hovered {
            Some(id)
        } else if self.hovered == Some(id) {
            None
        } else {
            self.hovered
        };
        if next != self.hovered {
            self.hovered = next;
            cx.notify();
        }
    }

    fn thread_row(
        &mut self,
        item: &ListItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = window;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (rec, depth) = match item {
            ListItem::Thread(rec) => (rec.clone(), 0),
            ListItem::Nested(rec, depth) => (rec.clone(), *depth),
            ListItem::Header { .. } => return div().into_any_element(),
        };
        let id = rec.id;
        let pinned = rec.pinned;
        let active = self.hub.read(cx).active_thread() == Some(id);
        let hovered = self.hovered == Some(id);
        let with_project =
            self.mode == GroupMode::Status && self.width_class == WidthClass::Regular;
        let elapsed = format_elapsed(((now_ms() - rec.updated_ms).max(0) / 1000) as u64);
        let glyph: Option<AnyElement> = match rec.status {
            ThreadStatus::Working => {
                Some(StatusGlyph::new(&t, ui_kit::RowStatus::Working).into_any_element())
            }
            ThreadStatus::WaitingForInput => {
                Some(icon(Icon::Dots, 16.0, t.colors.warning).into_any_element())
            }
            ThreadStatus::Done => {
                Some(StatusGlyph::new(&t, ui_kit::RowStatus::Done).into_any_element())
            }
            ThreadStatus::Error => {
                Some(StatusGlyph::new(&t, ui_kit::RowStatus::Error).into_any_element())
            }
            ThreadStatus::Idle => None,
        };
        let renaming = self
            .renaming
            .as_ref()
            .filter(|r| r.id == id)
            .map(|r| r.field.clone());
        let title_el: AnyElement = match renaming {
            Some(f) => div()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(Radius::CHIP))
                .bg(c.surface_3)
                .child(f)
                .into_any_element(),
            None => div()
                .w_full()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_md))
                .text_color(c.text)
                .child(SharedString::from(rec.display_title().to_string()))
                .into_any_element(),
        };
        let pin_icon = if rec.pinned {
            Icon::StarFilled
        } else {
            Icon::Pin
        };
        let menu = self.menus.get(format!("thr-{}", id.0));
        let actions = div()
            .absolute()
            .right(px(0.0))
            .top(px(0.0))
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.0))
            .child(
                IconButton::new(format!("thr-pin-{}", id.0), &t, pin_icon)
                    .passthrough(true)
                    .size(26.0)
                    .icon_size(14.0)
                    .tooltip(if rec.pinned { "Desfijar" } else { "Fijar" })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.toggle_pin(id, !pinned, cx)
                    })),
            )
            .child(
                IconButton::new(format!("thr-rename-{}", id.0), &t, Icon::Edit)
                    .passthrough(true)
                    .size(26.0)
                    .icon_size(14.0)
                    .tooltip("Renombrar")
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.begin_rename(id, window, cx)
                    })),
            )
            .child(
                IconButton::new(format!("thr-archive-{}", id.0), &t, Icon::Archive)
                    .passthrough(true)
                    .size(26.0)
                    .icon_size(14.0)
                    .tooltip("Archivar")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.hub.update(cx, |h, cx| h.archive_thread(id, cx))
                    })),
            )
            .child(menu.more_button(format!("thr-{}", id.0), &t));
        let meta = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .when(hovered && !self.is_renaming(id), |d| d.invisible())
            .child(elapsed)
            .children(glyph);
        let this = cx.entity();
        let menu_items = thread_menu_items(&this, &rec, pinned);
        let row = div()
            .w_full()
            .pl(px(8.0 + 14.0 * depth as f32))
            .pr(px(8.0))
            .py(px(2.0))
            .child(
                div()
                    .id(("thr", id.0 as usize))
                    .debug_selector(move || format!("thr-row-{}", id.0))
                    .relative()
                    .block_mouse_except_scroll()
                    .w_full()
                    .h(px(40.0))
                    .px(px(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .rounded(px(Radius::PILL))
                    .cursor_pointer()
                    .font_family(ty.ui_family)
                    .when(active, |d| d.bg(c.surface_3))
                    .when(!active, |d| d.hover(move |s| s.bg(c.surface_2)))
                    .on_hover(
                        cx.listener(move |this, h: &bool, _, cx| this.set_hovered(id, *h, cx)),
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(|_, _: &gpui::MouseDownEvent, _, cx| cx.notify()),
                    )
                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() >= 2 {
                            this.begin_rename(id, window, cx);
                        } else {
                            this.open_thread(id, cx);
                        }
                    }))
                    .child(agent_icon(agent_mark(&rec.agent), 16.0, c.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(title_el)
                            .child(
                                div()
                                    .w_full()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(ty.ui_size_sm))
                                    .text_color(c.muted)
                                    .child(SharedString::from(subtitle(&rec, with_project))),
                            ),
                    )
                    .child(meta)
                    .children((hovered && !self.is_renaming(id)).then_some(actions)),
            );
        ContextMenu::new(format!("thread-ctx-{}", id.0), &t)
            .handle(menu.handle())
            .fill(true)
            .items(menu_items)
            .target(row)
            .into_any_element()
    }

    fn archived_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut rows: Vec<AnyElement> = Vec::new();
        match &self.archived {
            None => rows.push(
                div()
                    .px(px(18.0))
                    .py(px(12.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child("Cargando archivadas…")
                    .into_any_element(),
            ),
            Some(list) if list.is_empty() => rows.push(
                div()
                    .px(px(18.0))
                    .py(px(12.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child("No hay hilos archivados.")
                    .into_any_element(),
            ),
            Some(list) => {
                for rec in list.clone() {
                    let id = rec.id;
                    let menu = self.menus.get(format!("archived-{}", id.0));
                    let items = {
                        let (restore, delete) = (cx.entity(), cx.entity());
                        vec![
                            MenuItem::action("archived-ctx-restore", "Restaurar")
                                .icon(Icon::Archive)
                                .on_select(move |_, cx| {
                                    restore.update(cx, |v, cx| v.restore_thread(id, cx))
                                }),
                            MenuItem::separator(),
                            MenuItem::action("archived-ctx-delete", "Borrar…")
                                .icon(Icon::Trash)
                                .danger(true)
                                .on_select(move |_, cx| {
                                    delete.update(cx, |v, cx| v.request_delete(id, cx))
                                }),
                        ]
                    };
                    let row = div()
                        .id(SharedString::from(format!("archived-{id}", id = id.0)))
                        .flex_none()
                        .w_full()
                        .px(px(12.0))
                        .py(px(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(Radius::PILL))
                        .hover(|s| s.bg(c.surface_2))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .w_full()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(ty.ui_size_md))
                                        .text_color(c.text)
                                        .child(SharedString::from(rec.display_title().to_string())),
                                )
                                .child(
                                    div()
                                        .text_size(px(ty.ui_size_sm))
                                        .text_color(c.muted)
                                        .child(SharedString::from(subtitle(&rec, false))),
                                ),
                        )
                        .child(
                            GhostButton::new(format!("archived-restore-{}", id.0), &t, "Restaurar")
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.restore_thread(id, cx)
                                })),
                        )
                        .child(menu.more_button(format!("archived-{}", id.0), &t));
                    rows.push(
                        ContextMenu::new(format!("archived-ctx-{}", id.0), &t)
                            .handle(menu.handle())
                            .fill(true)
                            .items(items)
                            .target(row)
                            .into_any_element(),
                    );
                }
            }
        }
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .font_family(ty.ui_family)
            .child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .pt(px(6.0))
                    .pb(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        IconButton::new("archived-back", &t, Icon::ChevronRight)
                            .rotate(ui_kit::Rotation::Deg180)
                            .size(28.0)
                            .tooltip("Volver a los hilos")
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.hide_archived(cx)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("Archivadas"),
                    ),
            )
            .child(
                ScrollArea::new("archived-list", &t)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(rows),
            )
            .into_any_element()
    }

    /// The «Historial»: every thread of the database (open, closed, archived), newest first,
    /// grouped by date, with a search box over titles and message text.
    fn history_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let now = now_ms();
        let mut rows: Vec<AnyElement> = Vec::new();
        match &self.history {
            None => rows.push(
                div()
                    .px(px(18.0))
                    .py(px(12.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child("Buscando…")
                    .into_any_element(),
            ),
            Some(list) if list.is_empty() => rows.push(
                div()
                    .px(px(18.0))
                    .py(px(12.0))
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(if self.history_query.trim().is_empty() {
                        "Todavía no hay hilos."
                    } else {
                        "Sin coincidencias."
                    })
                    .into_any_element(),
            ),
            Some(list) => {
                for (bucket, hits) in history_sections(list, now) {
                    rows.push(
                        div()
                            .w_full()
                            .h(px(30.0))
                            .px(px(18.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(ty.ui_size_xs))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.muted)
                            .child(bucket.label())
                            .child(div().text_color(c.outline).child(hits.len().to_string()))
                            .into_any_element(),
                    );
                    for hit in hits {
                        let rec = hit.thread;
                        let id = rec.id;
                        let archived = rec.archived;
                        let menu = self.menus.get(format!("history-{}", id.0));
                        let menu_items = {
                            let this = cx.entity();
                            history_menu_items(&this, &rec, archived)
                        };
                        let count = hit.message_count;
                        let meta = format!(
                            "{} · {} · {} · {} {}",
                            chat_core::agent_label(&rec.agent),
                            project_name(&rec.project_root),
                            history_age(rec.updated_ms, now),
                            count,
                            if count == 1 { "mensaje" } else { "mensajes" },
                        );
                        let row = div()
                            .id(("hist-row", id.0 as usize))
                            .debug_selector(move || format!("hist-row-{}", id.0))
                            .flex_none()
                            .w_full()
                            .px(px(12.0))
                            .py(px(6.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(Radius::PILL))
                            .cursor_pointer()
                            .hover(|s| s.bg(c.surface_2))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.open_thread(id, cx)
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .text_size(px(ty.ui_size_md))
                                                    .text_color(c.text)
                                                    .child(SharedString::from(
                                                        rec.display_title().to_string(),
                                                    )),
                                            )
                                            .when(archived, |d| {
                                                d.child(
                                                    div()
                                                        .flex_none()
                                                        .px(px(6.0))
                                                        .py(px(1.0))
                                                        .rounded(px(Radius::CHIP))
                                                        .bg(c.surface_3)
                                                        .text_size(px(ty.ui_size_xs))
                                                        .text_color(c.muted)
                                                        .child("archivado"),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .text_size(px(ty.ui_size_sm))
                                            .text_color(c.muted)
                                            .child(SharedString::from(meta)),
                                    ),
                            )
                            .child(menu.more_button(format!("history-{}", id.0), &t));
                        rows.push(
                            ContextMenu::new(format!("history-ctx-{}", id.0), &t)
                                .handle(menu.handle())
                                .fill(true)
                                .items(menu_items)
                                .target(row)
                                .into_any_element(),
                        );
                    }
                }
            }
        }
        let can_reopen = self.hub.read(cx).last_closed().is_some();
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .font_family(ty.ui_family)
            .child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .pt(px(6.0))
                    .pb(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        IconButton::new("history-back", &t, Icon::ChevronRight)
                            .rotate(ui_kit::Rotation::Deg180)
                            .size(28.0)
                            .tooltip("Volver a los hilos")
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.hide_history(cx)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("Historial"),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::tonal("history-reopen", &t, "Reabrir último cerrado")
                            .icon(Icon::History)
                            .tooltip("Ctrl+Shift+T")
                            .disabled(!can_reopen)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.reopen_last_closed(cx)
                            })),
                    ),
            )
            .child(
                div().w_full().px(px(12.0)).pb(px(8.0)).child(
                    div()
                        .w_full()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(Radius::CHIP))
                        .bg(c.surface_2)
                        .border_1()
                        .border_color(c.outline_soft)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(Icon::Search, 14.0, c.muted))
                        .child(div().flex_1().min_w_0().child(self.history_field.clone())),
                ),
            )
            .child(
                ScrollArea::new("history-list", &t)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(rows),
            )
            .into_any_element()
    }

    fn export_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.export_for?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let row = |key: &'static str,
                   label: &'static str,
                   hint: &'static str,
                   format: ExportFormat,
                   save: bool,
                   cx: &mut Context<Self>| {
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::ghost(format!("{key}-{id}", id = id.0), &t, label)
                        .tooltip(hint)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if save {
                                this.save_export(id, format, cx)
                            } else {
                                this.copy_export(id, format, cx)
                            }
                        })),
                )
                .into_any_element()
        };
        Some(
            div()
                .id("export-scrim")
                .absolute()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.0))
                .bg(c.scrim)
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.export_for = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("export-card")
                        .occlude()
                        .w_full()
                        .max_w(px(360.0))
                        .p(px(16.0))
                        .rounded(px(Radius::MD))
                        .bg(c.surface_2)
                        .border_1()
                        .border_color(c.outline_soft)
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .font_family(ty.ui_family)
                        .text_color(c.text)
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .text_size(px(ty.ui_size_lg))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Exportar"),
                        )
                        .child(
                            div()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .child("Copia al portapapeles o guarda en un archivo."),
                        )
                        .child(row(
                            "exp-copy-md",
                            "Copiar como Markdown",
                            "Transcripción legible, con un encabezado por rol",
                            ExportFormat::Markdown,
                            false,
                            cx,
                        ))
                        .child(row(
                            "exp-copy-handoff",
                            "Copiar para otro agente",
                            "Pack de traspaso para pegar en otro Claude/agente",
                            ExportFormat::Handoff,
                            false,
                            cx,
                        ))
                        .child(row(
                            "exp-save-md",
                            "Guardar como Markdown…",
                            "Diálogo de guardar del sistema",
                            ExportFormat::Markdown,
                            true,
                            cx,
                        ))
                        .child(row(
                            "exp-save-json",
                            "Guardar como JSON…",
                            "Formato selachi-chat/1 (se puede importar)",
                            ExportFormat::Json,
                            true,
                            cx,
                        ))
                        .child(div().flex().flex_row().justify_end().child(
                            Button::tonal("exp-cancel", &t, "Cancelar").on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    this.export_for = None;
                                    cx.notify();
                                },
                            )),
                        )),
                )
                .into_any_element(),
        )
    }

    fn notice_line(&self) -> Option<AnyElement> {
        let text = self.notice.clone()?;
        let t = self.theme;
        let c = t.colors;
        Some(
            div()
                .id("threads-notice")
                .mx(px(12.0))
                .mb(px(6.0))
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(Radius::PILL))
                .bg(c.surface_2)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(t.typography.ui_size_sm))
                .text_color(c.text)
                .child(icon(Icon::Check, 14.0, c.accent))
                .child(SharedString::from(text))
                .into_any_element(),
        )
    }

    fn delete_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.delete.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let card = div()
            .id("delete-card")
            .occlude()
            .w_full()
            .max_w(px(380.0))
            .p(px(18.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_2)
            .border_1()
            .border_color(c.outline_soft)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_md))
            .text_color(c.text);
        let card = match state {
            DeleteState::Loading(_) => card.child("Preparando la eliminación…"),
            DeleteState::Ready(d) => {
                let title = d.preview.thread.display_title().to_string();
                let lines = d.lines();
                let can = d.can_confirm();
                let (has_wt, remove, force, risky) =
                    (d.has_worktree(), d.remove_worktree, d.force, d.is_risky());
                let switch_row = |label: &str, hint: Option<&str>, toggle: Toggle| {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(SharedString::from(label.to_string()))
                                .children(hint.map(|h| {
                                    div()
                                        .text_size(px(ty.ui_size_sm))
                                        .text_color(c.muted)
                                        .child(SharedString::from(h.to_string()))
                                })),
                        )
                        .child(toggle)
                };
                card.child(
                    div()
                        .text_size(px(ty.ui_size_lg))
                        .font_weight(FontWeight::MEDIUM)
                        .child(SharedString::from(format!("Eliminar «{title}»"))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .text_size(px(12.5))
                        .text_color(c.muted)
                        .children(
                            lines
                                .into_iter()
                                .map(|l| div().child(SharedString::from(l))),
                        ),
                )
                .when(has_wt, |d| {
                    d.child(switch_row(
                        "Eliminar también el worktree",
                        Some("La rama se conserva"),
                        Toggle::new("del-worktree", &t).on(remove).on_change(
                            cx.listener_for_toggle(|this, on, cx| this.set_remove_worktree(on, cx)),
                        ),
                    ))
                })
                .when(has_wt && remove && risky, |d| {
                    d.child(switch_row(
                        "Descartar los cambios sin guardar",
                        Some("Obligatorio para borrar un worktree con cambios"),
                        Toggle::new("del-force", &t).on(force).on_change(
                            cx.listener_for_toggle(|this, on, cx| this.set_force(on, cx)),
                        ),
                    ))
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap(px(8.0))
                        .child(Button::tonal("del-cancel", &t, "Cancelar").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_delete(cx)),
                        ))
                        .child(
                            Button::primary(
                                "del-confirm",
                                &t,
                                if remove && has_wt {
                                    "Eliminar hilo y worktree"
                                } else {
                                    "Eliminar hilo"
                                },
                            )
                            .disabled(!can)
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.confirm_delete(cx)),
                            ),
                        ),
                )
            }
        };
        Some(
            div()
                .id("delete-scrim")
                .absolute()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.0))
                .bg(c.scrim)
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_delete(cx)))
                .child(card)
                .into_any_element(),
        )
    }
}

/// `Toggle::on_change` wants `Fn(bool, &mut Window, &mut App)`: bridge it to the view.
trait ListenerForToggle {
    fn listener_for_toggle(
        &self,
        f: impl Fn(&mut ThreadListView, bool, &mut Context<ThreadListView>) + 'static,
    ) -> impl Fn(bool, &mut Window, &mut App) + 'static;
}

impl ListenerForToggle for Context<'_, ThreadListView> {
    fn listener_for_toggle(
        &self,
        f: impl Fn(&mut ThreadListView, bool, &mut Context<ThreadListView>) + 'static,
    ) -> impl Fn(bool, &mut Window, &mut App) + 'static {
        let view = self.entity();
        move |on, _w, cx| {
            view.update(cx, |v, cx| f(v, on, cx));
        }
    }
}

impl Render for ThreadListView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let error = self.hub.read(cx).last_error().map(str::to_string);
        let body: AnyElement = if self.show_history {
            self.history_view(cx)
        } else if self.show_archived {
            self.archived_view(cx)
        } else if self.items.is_empty() {
            div()
                .flex_1()
                .px(px(18.0))
                .pt(px(12.0))
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child(if self.hub.read(cx).is_loaded() {
                    "Todavía no hay hilos."
                } else {
                    "Cargando hilos…"
                })
                .into_any_element()
        } else {
            self.thread_list(cx)
        };
        let footer_link = |id: &'static str, label: String, glyph: Icon, hint: &'static str| {
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .w_full()
                .flex_none()
                .px(px(18.0))
                .py(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .text_size(px(ty.ui_size_sm))
                .text_color(c.muted)
                .hover(move |s| s.text_color(c.text))
                .tooltip(ui_kit::Tooltip::text(&t, hint))
                .child(icon(glyph, 14.0, c.muted))
                .child(SharedString::from(label))
                .child(icon(Icon::ChevronRight, 12.0, c.muted))
        };
        let footers = (!self.show_archived && !self.show_history).then(|| {
            let n = self.archived_count;
            let archived_label = match n {
                Some(n) => format!("Archivadas ({n})"),
                None => "Archivadas".to_string(),
            };
            let archived = footer_link(
                "threads-archived",
                archived_label,
                Icon::Archive,
                "Ver los hilos archivados",
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_archived(cx, true)));
            let history = footer_link(
                "threads-history",
                "Historial".to_string(),
                Icon::History,
                "Todos los hilos, con búsqueda",
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_history(cx)));
            div()
                .flex_none()
                .w_full()
                .flex()
                .flex_col()
                .child(archived)
                .child(history)
        });
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font_family(ty.ui_family)
            .key_context(KEY_CONTEXT)
            .on_action(
                cx.listener(|this, _: &crate::ReopenClosedThread, _, cx| {
                    this.reopen_last_closed(cx)
                }),
            )
            .when(
                self.show_header && !self.show_archived && !self.show_history,
                |d| d.child(self.header_row(cx)),
            )
            .children(error.map(|e| {
                div()
                    .id("threads-error")
                    .mx(px(12.0))
                    .mb(px(6.0))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_2)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.error)
                    .child(div().flex_1().min_w_0().child(SharedString::from(e)))
                    .child(
                        GhostButton::new("threads-error-x", &t, "Cerrar").on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.hub.update(cx, |h, cx| h.clear_error(cx));
                            },
                        )),
                    )
            }))
            .child(body)
            .children(footers)
            .children(self.notice_line())
            .children(self.delete_overlay(cx))
            .children(self.export_overlay(cx))
    }
}

/// `PanelProvider` `"threads"`: the list as a sidebar section or a panel of its own.
pub struct ThreadsPanelProvider {
    hub: Entity<ChatHub>,
}

impl ThreadsPanelProvider {
    pub fn new(hub: Entity<ChatHub>) -> Self {
        Self { hub }
    }
}

impl PanelProvider for ThreadsPanelProvider {
    fn id(&self) -> panel_api::PanelId {
        panel_api::PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Hilos".into()
    }

    fn icon(&self) -> Icon {
        Icon::Agents
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Sidebar, PanelZone::Right, PanelZone::Main]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let hub = self.hub.clone();
        let primary = ctx.zone != PanelZone::Sidebar;
        cx.new(|cx| {
            ThreadListView::new(hub, ctx.theme, ctx.width_class, cx).primary_action(primary)
        })
        .into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        match view.clone().downcast::<ThreadListView>() {
            Ok(v) => {
                v.update(cx, |v, cx| {
                    v.set_width_class(ctx.width_class, cx);
                    v.set_theme(ctx.theme, cx);
                });
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_driver::{AgentKind, PermissionMode};
    use chat_core::{DeletePreview, WorktreePreview};
    use gpui::{TestAppContext, VisualTestContext};

    fn rec(id: i64, status: ThreadStatus, project: &str, updated: i64) -> ThreadRecord {
        ThreadRecord {
            id: ThreadId(id),
            title: format!("hilo {id}"),
            project_root: PathBuf::from(project),
            worktree_path: None,
            agent: AgentKind::ClaudeCode,
            model: Some("opus".into()),
            effort: None,
            permission: PermissionMode::Ask,
            status,
            created_ms: 0,
            updated_ms: updated,
            agent_session_id: None,
            archived: false,
            pinned: false,
            checkpoint_before_turn: false,
            link: chat_core::ThreadLink::default(),
        }
    }

    fn sample() -> Vec<ThreadRecord> {
        vec![
            rec(1, ThreadStatus::Working, "C:\\p\\a", 50),
            rec(2, ThreadStatus::Done, "C:\\p\\a", 40),
            rec(3, ThreadStatus::WaitingForInput, "C:\\p\\b", 60),
            rec(4, ThreadStatus::Idle, "C:\\p\\b", 30),
            rec(5, ThreadStatus::Error, "C:\\p\\a", 20),
        ]
    }

    fn headers(items: &[ListItem]) -> Vec<(String, usize, bool)> {
        items
            .iter()
            .filter_map(|i| match i {
                ListItem::Header {
                    label,
                    count,
                    collapsed,
                    ..
                } => Some((label.clone(), *count, *collapsed)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn groups_by_status_with_counts() {
        let items = build_items(&sample(), GroupMode::Status, &HashSet::new());
        assert_eq!(
            headers(&items),
            vec![
                ("Working".into(), 1, false),
                ("Esperando".into(), 1, false),
                ("Settled".into(), 3, false)
            ]
        );
        // header, 1, header, 3, header, 2, 4, 5 (newest first inside Settled: 2 (40), 4 (30), 5 (20))
        let ids: Vec<Option<i64>> = items
            .iter()
            .map(|i| {
                if let ListItem::Thread(t) = i {
                    Some(t.id.0)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                None,
                Some(1),
                None,
                Some(3),
                None,
                Some(2),
                Some(4),
                Some(5)
            ]
        );
    }

    #[test]
    fn collapsing_a_group_keeps_only_its_header() {
        let mut c = HashSet::new();
        c.insert(GroupKey::Settled);
        let items = build_items(&sample(), GroupMode::Status, &c);
        assert_eq!(items.len(), 5);
        assert_eq!(
            headers(&items).last(),
            Some(&("Settled".to_string(), 3, true))
        );
    }

    #[test]
    fn empty_groups_have_no_header() {
        let only_done = vec![rec(1, ThreadStatus::Done, "C:\\p\\a", 1)];
        let items = build_items(&only_done, GroupMode::Status, &HashSet::new());
        assert_eq!(headers(&items), vec![("Settled".into(), 1, false)]);
        assert!(build_items(&[], GroupMode::Status, &HashSet::new()).is_empty());
    }

    #[test]
    fn groups_by_project_most_recent_first() {
        let items = build_items(&sample(), GroupMode::Project, &HashSet::new());
        // project b has the newest thread (60), then a
        assert_eq!(
            headers(&items),
            vec![("b".into(), 2, false), ("a".into(), 3, false)]
        );
        let first_thread = items.iter().find_map(|i| {
            if let ListItem::Thread(t) = i {
                Some(t.id.0)
            } else {
                None
            }
        });
        assert_eq!(first_thread, Some(3));
    }

    #[test]
    fn delegated_threads_nest_under_their_parent() {
        let mut parent = rec(1, ThreadStatus::Done, "C:/p/a", 40);
        parent.title = "padre".into();
        let mut child = rec(2, ThreadStatus::Done, "C:/p/a", 50);
        child.link = chat_core::ThreadLink {
            parent_thread_id: Some(ThreadId(1)),
            depth: 1,
            delegated_by: Some("mcp".into()),
            ..Default::default()
        };
        let other = rec(3, ThreadStatus::Done, "C:/p/a", 60);
        let items = build_items(&[other, child, parent], GroupMode::Status, &HashSet::new());
        let rows: Vec<(i64, bool)> = items
            .iter()
            .filter_map(|i| match i {
                ListItem::Thread(t) => Some((t.id.0, false)),
                ListItem::Nested(t, _) => Some((t.id.0, true)),
                ListItem::Header { .. } => None,
            })
            .collect();
        assert_eq!(rows, vec![(3, false), (1, false), (2, true)]);
        assert!(
            subtitle(
                &match &items[3] {
                    ListItem::Nested(t, _) => t.clone(),
                    _ => unreachable!(),
                },
                false
            )
            .contains("Delegado")
        );
    }

    #[test]
    fn history_buckets_follow_the_calendar() {
        use chrono::TimeZone as _;
        let at = |y, m, d, h| {
            chrono::Local
                .with_ymd_and_hms(y, m, d, h, 0, 0)
                .single()
                .unwrap()
                .timestamp_millis()
        };
        let now = at(2026, 3, 12, 12); // a Thursday
        assert_eq!(date_bucket(at(2026, 3, 12, 9), now), DateBucket::Today);
        assert_eq!(date_bucket(at(2026, 3, 11, 9), now), DateBucket::Yesterday);
        assert_eq!(date_bucket(at(2026, 3, 10, 9), now), DateBucket::ThisWeek);
        assert_eq!(date_bucket(at(2026, 3, 8, 9), now), DateBucket::Earlier);

        let hit = |id: i64, ms: i64| ThreadSearchHit {
            thread: rec(id, ThreadStatus::Done, "C:\\p\\a", ms),
            message_count: 2,
        };
        let sections = history_sections(
            &[
                hit(1, at(2026, 3, 12, 11)),
                hit(2, at(2026, 3, 11, 8)),
                hit(3, at(2026, 1, 1, 8)),
            ],
            now,
        );
        assert_eq!(
            sections.iter().map(|(b, _)| *b).collect::<Vec<_>>(),
            [
                DateBucket::Today,
                DateBucket::Yesterday,
                DateBucket::Earlier
            ]
        );
        assert_eq!(sections[0].1.len(), 1);
    }

    #[test]
    fn history_age_is_relative_then_a_date() {
        assert_eq!(history_age(0, 0), "ahora");
        assert_eq!(history_age(0, 3 * 3_600_000), "3h");
        // Older than a week: a date, never a raw timestamp.
        assert!(history_age(0, 30 * 86_400_000).contains('/'));
    }

    #[test]
    fn subtitles_say_what_matters() {
        let mut t = rec(1, ThreadStatus::Working, "C:\\p\\terminal", 0);
        assert_eq!(subtitle(&t, false), "Working · Opus 5.6");
        assert_eq!(subtitle(&t, true), "Working · terminal · Opus 5.6");
        t.effort = Some("high".into());
        assert_eq!(subtitle(&t, false), "Working · Opus 5.6 · Alto");
        t.effort = None;
        t.status = ThreadStatus::Done;
        t.model = None;
        t.worktree_path = Some(PathBuf::from("C:\\p\\terminal-wt"));
        assert_eq!(subtitle(&t, false), "Claude Code · terminal-wt");
    }

    fn preview(wt: Option<WorktreePreview>) -> DeletePreview {
        DeletePreview {
            thread: rec(9, ThreadStatus::Done, "C:\\p\\a", 0),
            message_count: 3,
            worktree: wt,
        }
    }

    fn worktree(dirty: Option<bool>, requires: bool) -> WorktreePreview {
        WorktreePreview {
            path: PathBuf::from("C:\\p\\a-wt"),
            exists: true,
            branch: Some("selachi/x".into()),
            dirty,
            warnings: if requires {
                vec!["2 archivos sin guardar".into()]
            } else {
                vec![]
            },
            diff_stat: Some(" a.rs | 2 +-".into()),
            requires_confirmation: requires,
        }
    }

    #[test]
    fn deleting_a_plain_thread_needs_no_extra_ack() {
        let d = DeleteDialog::new(preview(None));
        assert!(d.can_confirm());
        assert_eq!(d.options(), DeleteOptions::default());
        assert!(d.lines()[0].contains("3 mensajes"));
    }

    #[test]
    fn worktree_is_kept_unless_asked_and_dirty_ones_need_force() {
        let mut d = DeleteDialog::new(preview(Some(worktree(Some(true), true))));
        // default: only the thread goes
        assert!(d.can_confirm());
        assert_eq!(
            d.options(),
            DeleteOptions {
                remove_worktree: false,
                force: false
            }
        );
        // asking for the dirty worktree to go is blocked until the user acknowledges
        d.remove_worktree = true;
        assert!(d.needs_force());
        assert!(!d.can_confirm(), "dirty worktree removal must be gated");
        d.force = true;
        assert!(d.can_confirm());
        assert_eq!(
            d.options(),
            DeleteOptions {
                remove_worktree: true,
                force: true
            }
        );
        let text = d.lines().join("\n");
        assert!(
            text.contains("cambios sin guardar")
                && text.contains("selachi/x")
                && text.contains("2 archivos"),
            "{text}"
        );
    }

    #[test]
    fn clean_worktree_can_be_removed_without_force() {
        let mut d = DeleteDialog::new(preview(Some(worktree(Some(false), false))));
        d.remove_worktree = true;
        assert!(!d.needs_force());
        assert!(d.can_confirm());
        assert_eq!(
            d.options(),
            DeleteOptions {
                remove_worktree: true,
                force: false
            }
        );
    }

    #[test]
    fn missing_worktree_directory_is_never_removed() {
        let mut wt = worktree(None, false);
        wt.exists = false;
        let mut d = DeleteDialog::new(preview(Some(wt)));
        d.remove_worktree = true;
        assert!(!d.has_worktree());
        assert_eq!(d.options(), DeleteOptions::default());
        assert!(d.lines().iter().any(|l| l.contains("ya no existe")));
    }

    /// Opens the list with `n` settled threads, all in one project, so nothing collapses and the
    /// rows overflow a short window.
    fn scroll_host(
        cx: &mut TestAppContext,
        n: usize,
        height: f32,
    ) -> (
        tempfile::TempDir,
        Entity<ThreadListView>,
        &mut VisualTestContext,
    ) {
        cx.update(crate::init);
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let store = chat_core::ChatStore::builder()
            .path(dir.path().join("chat.db"))
            .factory(std::sync::Arc::new(crate::fake::FactoryHandle(
                crate::fake::FakeFactory::silent(),
            )))
            .open()
            .unwrap();
        for _ in 0..n {
            let mut spec = chat_core::ThreadSpec::new(project.clone(), AgentKind::ClaudeCode);
            spec.permission = PermissionMode::Ask;
            store.create_thread(spec).unwrap();
        }
        let hub = cx.update(|cx| ChatHub::create(store, Theme::dark(), cx));
        let (view, vcx) = cx.add_window_view(move |_, cx| {
            ThreadListView::new(hub, Theme::dark(), WidthClass::Regular, cx)
        });
        vcx.simulate_resize(gpui::size(px(320.0), px(height)));
        view.update(vcx, |v, cx| v.set_group_mode(GroupMode::Project, cx));
        for _ in 0..20 {
            vcx.run_until_parked();
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
        (dir, view, vcx)
    }

    fn thread_ids(items: &[ListItem]) -> Vec<ThreadId> {
        items
            .iter()
            .filter_map(|i| match i {
                ListItem::Thread(t) | ListItem::Nested(t, _) => Some(t.id),
                _ => None,
            })
            .collect()
    }

    /// The rows used to have `.occlude()`, which sets `HitboxBehavior::BlockMouse`: it hides the
    /// scroll viewport from the hit test, so a wheel over a row did nothing (the list looked
    /// clipped under the "Archivadas" footer and only the scrollbar itself scrolled). With
    /// `.block_mouse_except_scroll()` the wheel over a row reaches the list.
    #[gpui::test]
    fn thread_rows_let_the_wheel_scroll_the_list_to_the_end(cx: &mut TestAppContext) {
        let _r = ui_kit::motion::testing::reduced_motion_override(true);
        let n = 40;
        let (_dir, view, vcx) = scroll_host(cx, n, 420.0);
        let ids = view.read_with(vcx, |v, _| thread_ids(v.items()));
        assert_eq!(ids.len(), n, "all threads are listed");
        let footer = ui_kit::testing::bounds_of(vcx, "threads-archived").expect("footer painted");
        let first = ui_kit::testing::bounds_of(vcx, &format!("thr-row-{}", ids[0].0))
            .expect("first row painted");
        let last_before = ui_kit::testing::bounds_of(vcx, &format!("thr-row-{}", ids[n - 1].0))
            .expect("last row painted");

        // Wheel with the pointer over a row (not over the thin scrollbar rail).
        let over_row = first.center();
        for _ in 0..(n * 4) {
            ui_kit::testing::wheel_at(vcx, over_row, -50.0);
        }
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();

        let first_after = ui_kit::testing::bounds_of(vcx, &format!("thr-row-{}", ids[0].0))
            .expect("first row still painted");
        assert!(
            f32::from(first_after.origin.y) < f32::from(first.origin.y) - 100.0,
            "the wheel over a row must scroll the list: {first:?} -> {first_after:?}"
        );
        // The last row is reachable and fully above the "Archivadas" footer (nothing cut under it).
        let last = ui_kit::testing::bounds_of(vcx, &format!("thr-row-{}", ids[n - 1].0))
            .expect("last row painted after scrolling");
        assert!(
            f32::from(last.origin.y) < f32::from(last_before.origin.y),
            "the list scrolled the last row up into view: {last_before:?} -> {last:?}"
        );
        assert!(
            last.bottom() <= footer.top() + px(0.5),
            "the last row must not be cut under the footer: row {last:?}, footer {footer:?}"
        );
    }

    /// A re-render (a hover change notifies the view) rebuilds the list but must keep the scroll
    /// offset: the `ScrollHandle` lives in keyed window state, not in the frame.
    #[gpui::test]
    fn scrolling_then_hovering_does_not_reset_the_thread_list_offset(cx: &mut TestAppContext) {
        let _r = ui_kit::motion::testing::reduced_motion_override(true);
        let n = 40;
        let (_dir, view, vcx) = scroll_host(cx, n, 420.0);
        let ids = view.read_with(vcx, |v, _| thread_ids(v.items()));
        let first = ui_kit::testing::bounds_of(vcx, &format!("thr-row-{}", ids[0].0))
            .expect("first row painted");
        for _ in 0..(n * 4) {
            ui_kit::testing::wheel_at(vcx, first.center(), -50.0);
        }
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let last_id = ids[n - 1].0;
        let before_hover = ui_kit::testing::bounds_of(vcx, &format!("thr-row-{last_id}"))
            .expect("last row painted");
        // Move the pointer over that row: `on_hover` sets `hovered` and calls `cx.notify()`.
        vcx.simulate_mouse_move(before_hover.center(), None, gpui::Modifiers::none());
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let after_hover = ui_kit::testing::bounds_of(vcx, &format!("thr-row-{last_id}"))
            .expect("last row still painted");
        assert_eq!(
            f32::from(before_hover.origin.y),
            f32::from(after_hover.origin.y),
            "a re-render must not reset the scroll offset"
        );
    }

    /// The archived list ("archived-list") must scroll too: its rows close to the footer with the
    /// same panel layout.
    #[gpui::test]
    fn archived_list_scrolls_with_the_wheel(cx: &mut TestAppContext) {
        let _r = ui_kit::motion::testing::reduced_motion_override(true);
        let n = 40;
        let (_dir, view, vcx) = scroll_host(cx, n, 420.0);
        let hub = view.read_with(vcx, |v, _| v.hub.clone());
        let to_archive = view.read_with(vcx, |v, _| {
            thread_ids(v.items())
                .into_iter()
                .take(30)
                .collect::<Vec<_>>()
        });
        for id in to_archive {
            vcx.update(|_, cx| hub.update(cx, |h, cx| h.archive_thread(id, cx)));
        }
        view.update(vcx, |v, cx| v.refresh_archived(cx, true));
        for _ in 0..40 {
            vcx.run_until_parked();
            vcx.update(|w, _| w.refresh());
            vcx.run_until_parked();
        }
        let ids = view.read_with(vcx, |v, _| {
            v.archived
                .as_ref()
                .map(|l| l.iter().map(|t| t.id).collect::<Vec<_>>())
                .unwrap_or_default()
        });
        assert!(
            ids.len() > 10,
            "archived threads loaded ({} found)",
            ids.len()
        );
        let first = ui_kit::testing::bounds_of(vcx, &format!("archived-restore-{}", ids[0].0))
            .expect("first archived row painted");
        let last_id = ids.last().copied().unwrap().0;
        let last_before = ui_kit::testing::bounds_of(vcx, &format!("archived-restore-{last_id}"))
            .expect("last archived row painted");
        for _ in 0..(ids.len() * 8) {
            ui_kit::testing::wheel_at(vcx, first.center(), -50.0);
        }
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        let last_after = ui_kit::testing::bounds_of(vcx, &format!("archived-restore-{last_id}"))
            .expect("last archived row still painted");
        assert!(
            f32::from(last_after.origin.y) < f32::from(last_before.origin.y),
            "the wheel over an archived row must scroll the list: {last_before:?} -> {last_after:?}"
        );
        assert!(
            last_after.bottom() <= px(420.0),
            "the archived list scrolls to the end: {last_after:?}"
        );
    }
}
