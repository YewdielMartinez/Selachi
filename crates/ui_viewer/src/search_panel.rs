//! `ProjectSearchPanel`: project-wide text search as a `PanelProvider` with id `search`.
//!
//! The panel is the UI half of [`viewer_svc::search_project`]: it keeps the query and the filters,
//! runs the walk on the background executor (one task per query; the previous one is cancelled),
//! and streams the hits into the motion-kit `TreeView` (one expandable node per file, its matches
//! as children). A click opens the file at its line (`ViewerEvent::OpenFileAt`); the result menu
//! mentions it in the chat or copies it.
//!
//! Zero idle cost: nothing runs while the query is empty, and a finished search leaves no timer.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, EventEmitter, IntoElement,
    KeyBinding, ParentElement as _, Render, SharedString, Subscription, WeakEntity, Window,
    actions, div, prelude::*, px,
};
use panel_api::{PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::Radius;
use ui_kit::text_field::act as text_act;
use ui_kit::{
    Chip, ContextMenu, GhostButton, Icon, MenuItem, TextField, TextFieldEvent, TreeNode, TreeView,
    UniformListScrollHandle, icon,
};

use crate::event::ViewerEvent;

/// Panel id for the registry.
pub const PANEL_ID: &str = "search";

/// Fixed row height of the results tree (px). File nodes and hits share it.
pub const ROW_H: f32 = 24.0;

/// Key context of the results list.
pub const SEARCH_CONTEXT: &str = "ProjectSearch";

actions!(
    ui_viewer_search,
    [
        /// Moves the result cursor up one row.
        ResultUp,
        /// Moves the result cursor down one row.
        ResultDown,
        /// Opens the file of the result under the cursor (or toggles a file group).
        ResultOpen,
    ]
);

/// Binds the results list keys (called by `ui_viewer::bind_keys`).
pub fn bind_keys(cx: &mut App) {
    let c = Some(SEARCH_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", ResultUp, c),
        KeyBinding::new("down", ResultDown, c),
        KeyBinding::new("enter", ResultOpen, c),
    ]);
}

type EventHandler = Rc<dyn Fn(&ViewerEvent, &mut App)>;

/// The search options that survive between panels (the provider shares them):
/// `case_sensitive` / `whole_word` / `regex`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchFlags {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

#[derive(Default)]
struct Shared {
    query: String,
    flags: SearchFlags,
    panels: Vec<WeakEntity<ProjectSearchPanel>>,
}

/// The `search` panel provider. Clone it before registering to keep a handle for
/// [`ProjectSearchProvider::set_query`].
#[derive(Clone, Default)]
pub struct ProjectSearchProvider {
    on_event: Option<EventHandler>,
    shared: Rc<RefCell<Shared>>,
}

impl ProjectSearchProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called for every [`ViewerEvent`] the built panel emits.
    pub fn on_event(mut self, f: impl Fn(&ViewerEvent, &mut App) + 'static) -> Self {
        self.on_event = Some(Rc::new(f));
        self
    }

    /// Puts `text` in the query box of every live panel, and remembers it for the next build.
    /// Setting the same text again re-runs the search (it is useful after files change).
    pub fn set_query(&self, text: impl Into<String>, cx: &mut App) {
        let text = text.into();
        let panels: Vec<_> = {
            let mut shared = self.shared.borrow_mut();
            shared.query = text.clone();
            shared.panels.retain(|p| p.upgrade().is_some());
            shared.panels.clone()
        };
        for panel in panels {
            if let Some(panel) = panel.upgrade() {
                panel.update(cx, |panel, cx| panel.set_query_text(&text, cx));
            }
        }
    }

    /// Opens every live panel with all the filters filled (`include` / `exclude` are glob lists).
    pub fn set_filters(&self, include: &[String], exclude: &[String], cx: &mut App) {
        let panels: Vec<_> = self
            .shared
            .borrow()
            .panels
            .iter()
            .filter_map(WeakEntity::upgrade)
            .collect();
        for panel in panels {
            panel.update(cx, |panel, cx| panel.set_filters(include, exclude, cx));
        }
    }
}

impl PanelProvider for ProjectSearchProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Buscar".into()
    }

    fn icon(&self) -> Icon {
        Icon::Search
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Right, PanelZone::Sidebar, PanelZone::Bottom]
    }

    fn build(&self, ctx: PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
        let panel = cx.new(|cx| ProjectSearchPanel::new(ctx, cx));
        let (query, flags) = {
            let shared = self.shared.borrow();
            (shared.query.clone(), shared.flags)
        };
        panel.update(cx, |panel, cx| {
            panel.flags = flags;
            if !query.is_empty() {
                panel.set_query_text(&query, cx);
            }
        });
        self.shared.borrow_mut().panels.push(panel.downgrade());
        if let Some(handler) = self.on_event.clone() {
            cx.subscribe(&panel, move |_, ev: &ViewerEvent, cx| handler(ev, cx))
                .detach();
        }
        panel.read(cx).query.read(cx).focus(window);
        panel.into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<ProjectSearchPanel>() else {
            return false;
        };
        panel.update(cx, |panel, cx| panel.retarget(ctx.clone(), cx));
        true
    }
}

/// One row of the (virtualized) results list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    /// The header of a file group (its index in [`ProjectSearchPanel::files`]).
    File(usize),
    /// A match line of a file group.
    Hit { file: usize, hit: usize },
}

/// What the panel shows below the query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Empty,
    Searching,
    Done(viewer_svc::SearchOutcome),
}

/// The search panel view.
pub struct ProjectSearchPanel {
    ctx: PanelCtx,
    query: Entity<TextField>,
    include: Entity<TextField>,
    exclude: Entity<TextField>,
    show_filters: bool,
    flags: SearchFlags,
    files: Vec<viewer_svc::FileHits>,
    collapsed: HashSet<PathBuf>,
    rows: Vec<Row>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    epoch: u64,
    cancel: Arc<AtomicBool>,
    state: State,
    /// Ignore the `Changed` of the fields while the code fills them.
    quiet: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ViewerEvent> for ProjectSearchPanel {}

impl Drop for ProjectSearchPanel {
    fn drop(&mut self) {
        // Closing the panel stops the walk of the background task.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl ProjectSearchPanel {
    pub fn new(ctx: PanelCtx, cx: &mut Context<Self>) -> Self {
        let theme = ctx.theme;
        let query = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar en el proyecto")
                .monospace(false)
        });
        let include = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Incluir (p. ej. src/** , *.rs)")
        });
        let exclude = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Excluir (p. ej. target , *.lock)")
        });

        let query_sub = cx.subscribe(&query, |this, field, ev: &TextFieldEvent, cx| {
            if this.quiet {
                return;
            }
            match ev {
                TextFieldEvent::Changed => this.run_search(cx),
                TextFieldEvent::Submit => this.run_search(cx),
                TextFieldEvent::Cancel => {
                    field.update(cx, |f, cx| f.set_text("", cx));
                    this.clear_results(cx);
                }
                TextFieldEvent::SubmitReverse | TextFieldEvent::Blur | TextFieldEvent::Nav(_) => {}
            }
        });
        let include_sub = cx.subscribe(&include, |this, _, ev: &TextFieldEvent, cx| {
            if !this.quiet && matches!(ev, TextFieldEvent::Changed) {
                this.run_search(cx);
            }
        });
        let exclude_sub = cx.subscribe(&exclude, |this, _, ev: &TextFieldEvent, cx| {
            if !this.quiet && matches!(ev, TextFieldEvent::Changed) {
                this.run_search(cx);
            }
        });

        Self {
            ctx,
            query,
            include,
            exclude,
            show_filters: false,
            flags: SearchFlags::default(),
            files: Vec::new(),
            collapsed: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            epoch: 0,
            cancel: Arc::new(AtomicBool::new(false)),
            state: State::Empty,
            quiet: false,
            _subs: vec![query_sub, include_sub, exclude_sub],
        }
    }

    /// The shell moved to another tab / theme / width.
    pub fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        let theme_changed = ctx.theme != self.ctx.theme;
        let old_root = self.root();
        let new_root = ctx.project_root.clone().or_else(|| ctx.cwd.clone());
        self.ctx = ctx;
        if theme_changed {
            let theme = self.ctx.theme;
            self.query.update(cx, |f, cx| f.set_theme(theme, cx));
            self.include.update(cx, |f, cx| f.set_theme(theme, cx));
            self.exclude.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        if old_root != new_root {
            self.files.clear();
            self.collapsed.clear();
            self.selected = None;
            self.run_search(cx);
        }
        cx.notify();
    }

    fn root(&self) -> Option<PathBuf> {
        self.ctx
            .project_root
            .clone()
            .or_else(|| self.ctx.cwd.clone())
    }

    /// Fills the query box and runs the search (the event a `SearchText` from the viewer / chat
    /// ends in). Also used by [`ProjectSearchProvider::set_query`].
    pub fn set_query_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = first_line(text);
        self.quiet = true;
        self.query.update(cx, |field, cx| field.set_text(&text, cx));
        self.quiet = false;
        self.run_search(cx);
    }

    /// Fills the include / exclude boxes (glob lists) and re-runs the search.
    pub fn set_filters(&mut self, include: &[String], exclude: &[String], cx: &mut Context<Self>) {
        self.show_filters = true;
        self.quiet = true;
        self.include
            .update(cx, |f, cx| f.set_text(&include.join(", "), cx));
        self.exclude
            .update(cx, |f, cx| f.set_text(&exclude.join(", "), cx));
        self.quiet = false;
        self.run_search(cx);
    }

    fn options(&self, cx: &mut Context<Self>) -> viewer_svc::SearchOptions {
        viewer_svc::SearchOptions {
            text: self.query.read(cx).text().trim().to_owned(),
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            regex: self.flags.regex,
            include: parse_globs(self.include.read(cx).text()),
            exclude: parse_globs(self.exclude.read(cx).text()),
            ..viewer_svc::SearchOptions::default()
        }
    }

    /// Cancels the running walk and starts a new one for the current query.
    pub fn run_search(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.epoch += 1;
        self.files.clear();
        self.rows.clear();
        self.selected = None;
        let Some(root) = self.root() else {
            self.state = State::Empty;
            cx.notify();
            return;
        };
        let options = self.options(cx);
        if options.text.is_empty() {
            self.state = State::Empty;
            cx.notify();
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.state = State::Searching;
        let epoch = self.epoch;
        let (tx, rx) = async_channel::unbounded::<Vec<viewer_svc::FileHits>>();
        cx.spawn(async move |this, cx| {
            let worker = cx.background_executor().spawn(async move {
                let mut batch = Vec::new();
                let outcome = viewer_svc::search_project(&root, &options, &cancel, |file| {
                    batch.push(file);
                    if batch.len() >= 16 {
                        let _ = tx.send_blocking(std::mem::take(&mut batch));
                    }
                });
                if !batch.is_empty() {
                    let _ = tx.send_blocking(batch);
                }
                outcome
            });
            while let Ok(batch) = rx.recv().await {
                let stale = this
                    .update(cx, |this, cx| {
                        if this.epoch != epoch {
                            return true;
                        }
                        this.files.extend(batch);
                        this.rebuild_rows();
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);
                if stale {
                    break;
                }
            }
            let outcome = worker.await;
            this.update(cx, |this, cx| {
                if this.epoch != epoch {
                    return;
                }
                this.state = match outcome {
                    Ok(outcome) => State::Done(outcome),
                    Err(e) => {
                        this.files.clear();
                        this.rows.clear();
                        cx.emit(ViewerEvent::Hint {
                            message: format!("No se pudo buscar: {e}"),
                        });
                        State::Empty
                    }
                };
                this.rebuild_rows();
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn clear_results(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.epoch += 1;
        self.files.clear();
        self.rows.clear();
        self.selected = None;
        self.state = State::Empty;
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        for (fi, file) in self.files.iter().enumerate() {
            self.rows.push(Row::File(fi));
            if !self.collapsed.contains(&file.path) {
                for hi in 0..file.hits.len() {
                    self.rows.push(Row::Hit { file: fi, hit: hi });
                }
            }
        }
        if self.selected.is_some_and(|s| s >= self.rows.len()) {
            self.selected = (!self.rows.is_empty()).then(|| self.rows.len() - 1);
        }
    }

    fn set_flag(&mut self, kind: Flag, on: bool, cx: &mut Context<Self>) {
        match kind {
            Flag::Case => self.flags.case_sensitive = on,
            Flag::Word => self.flags.whole_word = on,
            Flag::Regex => self.flags.regex = on,
        }
        self.run_search(cx);
    }

    fn rows_len(&self) -> usize {
        self.rows.len()
    }
}

/// Which toggle a chip flips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flag {
    Case,
    Word,
    Regex,
}

/// Splits a glob field (`src/**, *.rs`) into patterns. Commas and semicolons separate; spaces are
/// kept so folder names with spaces still work.
fn parse_globs(text: &str) -> Vec<String> {
    text.split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// First non-empty line of `text` (a selection can be several lines; the query is one).
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_owned()
}

impl ProjectSearchPanel {
    // ---- keyboard --------------------------------------------------------------------------

    fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.rows_len();
        if n == 0 {
            return;
        }
        let next = match self.selected {
            Some(current) => current
                .saturating_add_signed(delta)
                .min(n.saturating_sub(1)),
            None if delta >= 0 => 0,
            None => n - 1,
        };
        self.selected = Some(next);
        self.scroll.scroll_to_item(
            next,
            if delta >= 0 {
                gpui::ScrollStrategy::Bottom
            } else {
                gpui::ScrollStrategy::Top
            },
        );
        cx.notify();
    }

    fn open_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.selected else {
            return;
        };
        self.activate_row(row, cx);
    }

    fn activate_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = Some(row);
        match self.rows.get(row).copied() {
            Some(Row::File(file)) => {
                if let Some(group) = self.files.get(file) {
                    let path = group.path.clone();
                    if !self.collapsed.remove(&path) {
                        self.collapsed.insert(path);
                    }
                    self.rebuild_rows();
                }
            }
            Some(Row::Hit { file, hit }) => {
                if let Some(group) = self.files.get(file)
                    && let Some(hit) = group.hits.get(hit)
                {
                    cx.emit(ViewerEvent::OpenFileAt {
                        path: group.path.clone(),
                        line: hit.line,
                    });
                }
            }
            None => {}
        }
        cx.notify();
    }

    fn send_hit(&self, file: usize, hit: usize) -> Option<ViewerEvent> {
        let group = self.files.get(file)?;
        let hit = group.hits.get(hit)?;
        Some(ViewerEvent::SendSelection {
            path: group.path.clone(),
            lines: (hit.line, hit.line),
            text: hit.text.clone(),
            root: self.root(),
        })
    }

    fn copy_hit(&self, file: usize, hit: usize, cx: &mut Context<Self>) {
        let Some(group) = self.files.get(file) else {
            return;
        };
        let Some(hit) = group.hits.get(hit) else {
            return;
        };
        let text = format!("{}:{}", group.rel, hit.line);
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    }

    // ---- painting --------------------------------------------------------------------------

    fn result_menu(&self, file: usize, hit: usize, this: &Entity<Self>) -> Vec<MenuItem> {
        let send = this.clone();
        let send_target = (file, hit);
        let copy = this.clone();
        let copy_target = (file, hit);
        vec![
            MenuItem::action("search-send-agent", "Enviar al agente")
                .icon(Icon::Send)
                .on_select(move |_, cx| {
                    send.update(cx, |panel, cx| {
                        if let Some(event) = panel.send_hit(send_target.0, send_target.1) {
                            cx.emit(event);
                        }
                    });
                }),
            MenuItem::action("search-copy-path", "Copiar ruta")
                .icon(Icon::Copy)
                .on_select(move |_, cx| {
                    copy.update(cx, |panel, cx| {
                        panel.copy_hit(copy_target.0, copy_target.1, cx)
                    });
                }),
        ]
    }
}

// The tree rows: one expandable node per file with its matches as children.

impl ProjectSearchPanel {
    fn file_node_id(group: &viewer_svc::FileHits) -> SharedString {
        SharedString::from(format!("file:{}", group.rel))
    }

    fn hit_node_id(group: &viewer_svc::FileHits, hit: usize) -> SharedString {
        SharedString::from(format!("hit:{}:{hit}", group.rel))
    }

    fn node_id_for_row(&self, row: usize) -> Option<SharedString> {
        match self.rows.get(row)? {
            Row::File(f) => self.files.get(*f).map(Self::file_node_id),
            Row::Hit { file, hit } => self.files.get(*file).map(|g| Self::hit_node_id(g, *hit)),
        }
    }

    fn row_for_node_id(&self, id: &str) -> Option<usize> {
        (0..self.rows.len()).find(|&r| self.node_id_for_row(r).is_some_and(|n| n.as_ref() == id))
    }

    /// The ids of the file groups that are open (the tree's `expanded` set).
    fn expanded_set(&self) -> HashSet<SharedString> {
        self.files
            .iter()
            .filter(|g| !self.collapsed.contains(&g.path))
            .map(Self::file_node_id)
            .collect()
    }

    fn selected_node_id(&self) -> Option<SharedString> {
        self.selected.and_then(|row| self.node_id_for_row(row))
    }

    fn tree_nodes(&self) -> Vec<TreeNode> {
        self.files
            .iter()
            .map(|group| {
                let name = group
                    .rel
                    .rsplit('/')
                    .next()
                    .unwrap_or(&group.rel)
                    .to_owned();
                let children = group
                    .hits
                    .iter()
                    .enumerate()
                    .map(|(hit, line)| {
                        let label = line.text.trim_start();
                        let label: SharedString = if label.is_empty() {
                            " ".into()
                        } else {
                            SharedString::from(label.to_owned())
                        };
                        TreeNode::new(Self::hit_node_id(group, hit), label)
                            .meta(SharedString::from(line.line.to_string()))
                    })
                    .collect();
                TreeNode::new(Self::file_node_id(group), group.rel.clone())
                    .file_icon(ui_kit::FileIcon::for_name(&name))
                    .badge(SharedString::from(total_matches(group).to_string()))
                    .children(children)
            })
            .collect()
    }

    /// A tree row was clicked or opened: a hit emits `OpenFileAt`; a file just takes the cursor.
    fn activate_node(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(row) = self.row_for_node_id(id) else {
            return;
        };
        self.selected = Some(row);
        if let Some(Row::Hit { file, hit }) = self.rows.get(row).copied()
            && let Some(group) = self.files.get(file)
            && let Some(line) = group.hits.get(hit)
        {
            cx.emit(ViewerEvent::OpenFileAt {
                path: group.path.clone(),
                line: line.line,
            });
        }
        cx.notify();
    }

    fn toggle_node(&mut self, id: &str, open: bool, cx: &mut Context<Self>) {
        let Some(rel) = id.strip_prefix("file:") else {
            return;
        };
        let Some(path) = self
            .files
            .iter()
            .find(|g| g.rel == rel)
            .map(|g| g.path.clone())
        else {
            return;
        };
        if open {
            self.collapsed.remove(&path);
        } else {
            self.collapsed.insert(path);
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn copy_file(&self, file: usize, cx: &mut Context<Self>) {
        let Some(group) = self.files.get(file) else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(group.rel.clone()));
    }

    /// The context menu of the selected row (a hit: send / copy; a file: copy its path).
    fn selected_menu(&self, this: &Entity<Self>) -> Vec<MenuItem> {
        match self.selected.and_then(|r| self.rows.get(r).copied()) {
            Some(Row::Hit { file, hit }) => self.result_menu(file, hit, this),
            Some(Row::File(file)) => {
                let copy = this.clone();
                vec![
                    MenuItem::action("search-copy-file", "Copiar ruta")
                        .icon(Icon::Copy)
                        .on_select(move |_, cx| {
                            copy.update(cx, |panel, cx| panel.copy_file(file, cx));
                        }),
                ]
            }
            None => Vec::new(),
        }
    }

    fn message(&self, text: &str) -> AnyElement {
        let theme = self.ctx.theme;
        div()
            .w_full()
            .px(px(12.0))
            .py(px(16.0))
            .text_size(px(theme.typography.ui_size_sm))
            .text_color(theme.colors.muted)
            .child(SharedString::from(text.to_owned()))
            .into_any_element()
    }

    fn status(&self, cx: &mut Context<Self>) -> String {
        match self.state {
            State::Empty => {
                if self.query.read(cx).text().trim().is_empty() {
                    "Escribe para buscar en el proyecto".to_owned()
                } else {
                    "Sin coincidencias".to_owned()
                }
            }
            State::Searching => {
                if self.files.is_empty() {
                    "Buscando…".to_owned()
                } else {
                    format!(
                        "Buscando… {} en {} archivos",
                        plural(
                            self.files.iter().map(total_matches).sum(),
                            "coincidencia",
                            "coincidencias"
                        ),
                        plural(self.files.len(), "archivo", "archivos")
                    )
                }
            }
            State::Done(outcome) => {
                if outcome.cancelled {
                    "Búsqueda cancelada".to_owned()
                } else if outcome.matches == 0 {
                    "Sin coincidencias".to_owned()
                } else {
                    let mut text = format!(
                        "{} en {}",
                        plural(outcome.matches, "coincidencia", "coincidencias"),
                        plural(outcome.files, "archivo", "archivos")
                    );
                    if outcome.truncated {
                        text.push_str(" · resultados truncados (límite alcanzado)");
                    }
                    text
                }
            }
        }
    }
}

/// Total matches of a file group (a line with several matches counts several).
fn total_matches(file: &viewer_svc::FileHits) -> usize {
    file.hits.iter().map(|h| h.ranges.len()).sum()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

impl Render for ProjectSearchPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let this = cx.entity();
        let status = self.status(cx);
        let compact = self.ctx.width_class == WidthClass::Compact;

        let filters = this.clone();
        let header = div()
            .flex_none()
            .px(px(12.0))
            .pt(px(10.0))
            .pb(px(6.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ty.ui_size_lg))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(c.text)
                            .child("Buscar"),
                    )
                    .child(
                        GhostButton::new("search-filters", &theme, "Filtros")
                            .icon(Icon::Tune)
                            .on_click(move |_, _, cx| {
                                filters.update(cx, |panel, cx| {
                                    panel.show_filters = !panel.show_filters;
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                div()
                    .h(px(32.0))
                    .px(px(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_2)
                    .child(icon(Icon::Search, 14.0, c.muted))
                    .child(self.query.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child({
                        let this = this.clone();
                        Chip::filter("search-case", &theme, "Aa", self.flags.case_sensitive)
                            .compact(true)
                            .tooltip("Distinguir mayúsculas")
                            .on_toggle(move |on, _, cx| {
                                this.update(cx, |panel, cx| panel.set_flag(Flag::Case, on, cx))
                            })
                    })
                    .child({
                        let this = this.clone();
                        Chip::filter("search-word", &theme, "ab", self.flags.whole_word)
                            .compact(true)
                            .tooltip("Palabra completa")
                            .on_toggle(move |on, _, cx| {
                                this.update(cx, |panel, cx| panel.set_flag(Flag::Word, on, cx))
                            })
                    })
                    .child({
                        let this = this.clone();
                        Chip::filter("search-regex", &theme, ".*", self.flags.regex)
                            .compact(true)
                            .tooltip("Expresión regular")
                            .on_toggle(move |on, _, cx| {
                                this.update(cx, |panel, cx| panel.set_flag(Flag::Regex, on, cx))
                            })
                    })
                    .when(compact, |d| d.child(div().flex_1()))
                    .when(!compact, |d| {
                        d.child(div().flex_1()).child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from(status.clone())),
                        )
                    }),
            )
            .when(self.show_filters, |d| {
                d.child(
                    div()
                        .h(px(30.0))
                        .px(px(10.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(Radius::PILL))
                        .bg(c.surface_2)
                        .child(self.include.clone()),
                )
                .child(
                    div()
                        .h(px(30.0))
                        .px(px(10.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .rounded(px(Radius::PILL))
                        .bg(c.surface_2)
                        .child(self.exclude.clone()),
                )
            })
            .when(compact, |d| {
                d.child(
                    div()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(SharedString::from(status.clone())),
                )
            })
            // The field keeps the focus; these move the tree cursor and scroll it.
            .capture_action(cx.listener(|this, _: &text_act::Up, _, cx| {
                if this.rows_len() > 0 {
                    this.move_cursor(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Down, _, cx| {
                if this.rows_len() > 0 {
                    this.move_cursor(1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Enter, _, cx| {
                if this.rows_len() > 0 {
                    this.open_cursor(cx);
                    cx.stop_propagation();
                }
            }));

        let body: AnyElement = if self.rows.is_empty() {
            self.message(&status)
        } else {
            let groups = self.tree_nodes();
            let expanded = self.expanded_set();
            let selected = self.selected_node_id();
            let tree_this = this.clone();
            let select_this = this.clone();
            // No query: it would filter the tree and force-expand every group, ignoring the
            // user's collapsed folders. The rows already come from the search.
            let tree = TreeView::new("search-results", &theme, groups)
                .expanded(expanded)
                .selected(selected)
                .row_height(ROW_H)
                .mono(true)
                .h_full()
                .track_scroll(self.scroll.clone())
                .focusable(false)
                .empty_label(SharedString::from(status))
                .on_select(move |id, _, cx| {
                    select_this.update(cx, |panel, cx| panel.activate_node(&id, cx));
                })
                .on_toggle(move |id, open, _, cx| {
                    tree_this.update(cx, |panel, cx| panel.toggle_node(&id, open, cx));
                });
            let items = self.selected_menu(&this);
            let body = if items.is_empty() {
                tree.into_any_element()
            } else {
                ContextMenu::new("search-results-ctx", &theme)
                    .fill(true)
                    .items(items)
                    .target(tree)
                    .into_any_element()
            };
            div().flex_1().min_h_0().child(body).into_any_element()
        };

        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .font_family(ty.ui_family)
            .text_color(c.text)
            .child(header)
            .child(body)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::fs;
    use theme::Theme;

    fn ctx(root: &std::path::Path) -> PanelCtx {
        PanelCtx {
            zone: PanelZone::Right,
            width_class: WidthClass::Regular,
            cwd: Some(root.to_path_buf()),
            project_root: Some(root.to_path_buf()),
            theme: Theme::dark(),
        }
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/main.rs"), "fn main() {\n    x\n}\n").unwrap();
        fs::write(dir.path().join("src/lib.rs"), "fn helper() {}\n").unwrap();
        fs::write(dir.path().join("README.md"), "fn in docs\n").unwrap();
        dir
    }

    #[gpui::test]
    async fn searches_and_groups_hits_by_file(cx: &mut TestAppContext) {
        let dir = project();
        let root = dir.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| ProjectSearchPanel::new(ctx(&root), cx)));
        panel.update(cx, |p, cx| p.set_query_text("fn", cx));
        cx.executor().run_until_parked();
        let files: Vec<(String, usize)> = panel.read_with(cx, |p, _| {
            p.files
                .iter()
                .map(|f| (f.rel.clone(), f.hits.len()))
                .collect()
        });
        assert_eq!(
            files,
            [
                ("README.md".to_owned(), 1),
                ("src/lib.rs".to_owned(), 1),
                ("src/main.rs".to_owned(), 1)
            ]
        );
        // one header + one hit per file
        assert_eq!(panel.read_with(cx, |p, _| p.rows.len()), 6);
    }

    #[gpui::test]
    async fn clicking_a_hit_emits_open_file_at_its_line(cx: &mut TestAppContext) {
        let dir = project();
        let root = dir.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| ProjectSearchPanel::new(ctx(&root), cx)));
        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        let _sub = cx.update(|cx| {
            cx.subscribe(&panel, move |_, ev: &ViewerEvent, _| {
                sink.borrow_mut().push(ev.clone())
            })
        });
        panel.update(cx, |p, cx| p.set_query_text("helper", cx));
        cx.executor().run_until_parked();
        // header is row 0, the hit is row 1
        panel.update(cx, |p, cx| p.activate_row(1, cx));
        assert!(matches!(
            events.borrow().first(),
            Some(ViewerEvent::OpenFileAt { line: 1, .. })
        ));
    }

    #[gpui::test]
    async fn the_send_menu_event_quotes_the_line(cx: &mut TestAppContext) {
        let dir = project();
        let root = dir.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| ProjectSearchPanel::new(ctx(&root), cx)));
        panel.update(cx, |p, cx| p.set_query_text("helper", cx));
        cx.executor().run_until_parked();
        let event = panel.read_with(cx, |p, _| p.send_hit(0, 0)).unwrap();
        match event {
            ViewerEvent::SendSelection {
                lines, text, path, ..
            } => {
                assert_eq!(lines, (1, 1));
                assert!(text.contains("helper"));
                assert_eq!(path, root.join("src/lib.rs"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[gpui::test]
    async fn collapsing_a_file_hides_its_lines(cx: &mut TestAppContext) {
        let dir = project();
        let root = dir.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| ProjectSearchPanel::new(ctx(&root), cx)));
        panel.update(cx, |p, cx| p.set_query_text("fn", cx));
        cx.executor().run_until_parked();
        assert_eq!(panel.read_with(cx, |p, _| p.rows.len()), 6);
        panel.update(cx, |p, cx| p.activate_row(0, cx));
        assert_eq!(panel.read_with(cx, |p, _| p.rows.len()), 5);
        panel.update(cx, |p, cx| p.activate_row(0, cx));
        assert_eq!(panel.read_with(cx, |p, _| p.rows.len()), 6);
    }

    #[gpui::test]
    async fn tree_groups_matches_under_their_file_and_collapses(cx: &mut TestAppContext) {
        let dir = project();
        let root = dir.path().to_path_buf();
        let panel = cx.update(|cx| cx.new(|cx| ProjectSearchPanel::new(ctx(&root), cx)));
        panel.update(cx, |p, cx| p.set_query_text("fn", cx));
        cx.executor().run_until_parked();
        let (nodes, expanded) = panel.read_with(cx, |p, _| (p.tree_nodes(), p.expanded_set()));
        assert_eq!(nodes.len(), 3, "one tree node per matching file");
        assert!(nodes.iter().all(|n| n.children.len() == 1));
        assert!(nodes.iter().all(|n| expanded.contains(&n.id)));
        // Collapsing a branch hides its children from the navigation rows.
        let file_id = nodes[0].id.clone();
        panel.update(cx, |p, cx| p.toggle_node(&file_id, false, cx));
        assert_eq!(panel.read_with(cx, |p, _| p.rows.len()), 5);
        assert!(!panel.read_with(cx, |p, _| p.expanded_set().contains(&file_id)));
    }

    #[gpui::test]
    async fn the_flags_change_the_query(cx: &mut TestAppContext) {
        let dir = project();
        let root = dir.path().to_path_buf();
        fs::write(root.join("src/case.rs"), "FN upper\n").unwrap();
        let panel = cx.update(|cx| cx.new(|cx| ProjectSearchPanel::new(ctx(&root), cx)));
        panel.update(cx, |p, cx| p.set_query_text("fn", cx));
        cx.executor().run_until_parked();
        let insensitive = panel.read_with(cx, |p, _| {
            p.files.iter().map(|f| f.hits.len()).sum::<usize>()
        });
        panel.update(cx, |p, cx| p.set_flag(Flag::Case, true, cx));
        cx.executor().run_until_parked();
        let sensitive = panel.read_with(cx, |p, _| {
            p.files.iter().map(|f| f.hits.len()).sum::<usize>()
        });
        assert_eq!(insensitive, sensitive + 1);
    }
}
