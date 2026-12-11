//! The «Buscar» panel: query field, filters (Aa / palabra / regex + include / exclude globs +
//! ignored files), and a virtualized list of results grouped per file.
//!
//! The panel is the UI half of [`crate::engine`]: it debounces the query (200 ms), cancels the
//! previous walk, streams batches into the list and stops everything when it is dropped. A click
//! or Enter on a hit opens the viewer at that line (`ViewerEvent::OpenFileAt`, the app's existing
//! path); the arrow keys move the cursor and F4 / Shift+F4 jump to the next / previous hit.
//!
//! Zero idle cost: no watcher and no timer while the query is empty or the panel is quiet.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt as _;
use gpui::{
    AnyElement, AnyView, App, ClickEvent, Context, Entity, EventEmitter, IntoElement, KeyBinding,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, WeakEntity,
    Window, actions, div, prelude::*, px,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone, WidthClass};
use theme::{Radius, Theme};
use ui_kit::text_field::act as text_act;
use ui_kit::{
    Chip, GhostButton, IconButton, TextField, TextFieldEvent, UniformListScrollHandle, VirtualList,
    icon,
};

use crate::engine::{self, Batch, FileHits, SearchHit, SearchOptions, SearchOutcome};
use crate::model::{Row, build_rows, first_line, parse_globs, step_hit, total_matches};
use crate::replace::{
    ExpectedLine, FileOutcome, ReplacePattern, Summary, replace_in_file, summarize,
};

/// Panel id stored in `layout.*_panel`.
pub const PANEL_ID: &str = "search";

/// Fixed row height of the results list (px). File headers and hits share it.
pub const ROW_H: f32 = 24.0;

/// Key context of the results list.
pub const SEARCH_CONTEXT: &str = "UiSearch";

/// Pause after the last keystroke before the walk starts.
const DEBOUNCE: Duration = Duration::from_millis(200);

actions!(
    ui_search,
    [
        /// Moves the cursor to the next hit (F4).
        NextHit,
        /// Moves the cursor to the previous hit (Shift+F4).
        PrevHit,
    ]
);

/// Binds the keys of the results (called once by the app, like `ui_viewer::bind_keys`).
pub fn bind_keys(cx: &mut App) {
    let c = Some(SEARCH_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("f4", NextHit, c),
        KeyBinding::new("shift-f4", PrevHit, c),
    ]);
}

type EventHandler = Rc<dyn Fn(&ui_viewer::ViewerEvent, &mut App)>;

/// The search options that survive between panels (the provider shares them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchFlags {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub include_ignored: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Default)]
struct Shared {
    query: String,
    flags: SearchFlags,
    panels: Vec<WeakEntity<SearchPanel>>,
}

/// The `search` panel provider. Clone it before registering to keep a handle for
/// [`SearchProvider::set_query`].
#[derive(Clone, Default)]
pub struct SearchProvider {
    on_event: Option<EventHandler>,
    shared: Rc<std::cell::RefCell<Shared>>,
}

impl SearchProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called for every [`ui_viewer::ViewerEvent`] the built panel emits.
    pub fn on_event(mut self, f: impl Fn(&ui_viewer::ViewerEvent, &mut App) + 'static) -> Self {
        self.on_event = Some(Rc::new(f));
        self
    }

    /// Puts `text` in the query box of every live panel, and remembers it for the next build.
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

    /// Fills the include / exclude glob boxes and re-runs the search.
    pub fn set_filters(&self, include: &[String], exclude: &[String], cx: &mut App) {
        let panels: Vec<_> = {
            let mut shared = self.shared.borrow_mut();
            shared.flags.include = include.to_vec();
            shared.flags.exclude = exclude.to_vec();
            shared.panels.retain(|p| p.upgrade().is_some());
            shared.panels.clone()
        };
        for panel in panels {
            if let Some(panel) = panel.upgrade() {
                panel.update(cx, |panel, cx| panel.set_filters(include, exclude, cx));
            }
        }
    }
}

impl PanelProvider for SearchProvider {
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
        let panel = cx.new(|cx| SearchPanel::new(ctx, cx));
        let (query, flags) = {
            let shared = self.shared.borrow();
            (shared.query.clone(), shared.flags.clone())
        };
        panel.update(cx, |panel, cx| {
            panel.flags = flags.clone();
            if !flags.include.is_empty() || !flags.exclude.is_empty() {
                panel.set_filters(&flags.include, &flags.exclude, cx);
            }
            if !query.is_empty() {
                panel.set_query_text(&query, cx);
            }
        });
        self.shared.borrow_mut().panels.push(panel.downgrade());
        if let Some(handler) = self.on_event.clone() {
            cx.subscribe(&panel, move |_, ev: &ui_viewer::ViewerEvent, cx| {
                handler(ev, cx)
            })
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
        let Ok(panel) = view.clone().downcast::<SearchPanel>() else {
            return false;
        };
        panel.update(cx, |panel, cx| panel.retarget(ctx.clone(), cx));
        true
    }
}

/// What a replace touches: one line, one file, or every listed file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Line { file: usize, hit: usize },
    File(usize),
    All,
}

/// The lines of one file to replace, as the search recorded them.
struct FileJob {
    path: PathBuf,
    rel: String,
    expected: Vec<ExpectedLine>,
}

/// The replace preview of the results: the compiled replacement, and whether the row buttons work.
struct Preview {
    pattern: ReplacePattern,
    actions: bool,
}

/// Runs on the background executor: one write per file, each re-checked before it is written.
fn run_jobs(pattern: &ReplacePattern, jobs: Vec<FileJob>) -> Vec<(String, FileOutcome)> {
    jobs.into_iter()
        .map(|job| {
            let outcome = replace_in_file(&job.path, pattern, &job.expected);
            (job.rel, outcome)
        })
        .collect()
}

/// The line under the header after a replace: what was written and what was left alone.
fn replace_notice(summary: &Summary) -> String {
    let mut text = if summary.count == 0 && summary.skipped.is_empty() {
        "No había coincidencias que reemplazar".to_owned()
    } else {
        format!(
            "Reemplazadas {} en {}",
            plural(summary.count, "coincidencia", "coincidencias"),
            plural(summary.files, "archivo", "archivos")
        )
    };
    if !summary.skipped.is_empty() {
        let shown: Vec<String> = summary
            .skipped
            .iter()
            .take(3)
            .map(|(rel, why)| format!("{rel} ({why})"))
            .collect();
        text.push_str(" · omitidos: ");
        text.push_str(&shown.join(", "));
        if summary.skipped.len() > 3 {
            text.push_str(&format!(" y {} más", summary.skipped.len() - 3));
        }
    }
    text
}

/// What the panel shows below the query.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Empty,
    Searching,
    Done(SearchOutcome),
    /// The query does not compile (shown inline, under the field).
    Invalid(String),
}

/// The search panel view.
pub struct SearchPanel {
    ctx: PanelCtx,
    query: Entity<TextField>,
    include: Entity<TextField>,
    exclude: Entity<TextField>,
    show_filters: bool,
    /// The «Reemplazar» row is open (hidden by default).
    replace_open: bool,
    replace: Entity<TextField>,
    /// «Reemplazar todo» was pressed: the confirmation row waits for «Confirmar».
    confirm_all: bool,
    /// Writes are running on the background executor; the actions wait for them.
    busy: bool,
    /// What the last replace did (kept while the search runs again).
    notice: Option<String>,
    flags: SearchFlags,
    files: Vec<FileHits>,
    collapsed: HashSet<PathBuf>,
    rows: Vec<Row>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    epoch: u64,
    cancel: Arc<AtomicBool>,
    state: State,
    /// Ignore the `Changed` of the fields while the code fills them.
    quiet: bool,
    /// The pending debounce; dropping it cancels it.
    debounce: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ui_viewer::ViewerEvent> for SearchPanel {}

impl Drop for SearchPanel {
    fn drop(&mut self) {
        // Closing the panel stops the walk of the background thread.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl SearchPanel {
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
        let replace = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Reemplazar por (p. ej. $1)")
                .monospace(false)
        });

        let query_sub = cx.subscribe(&query, |this, field, ev: &TextFieldEvent, cx| {
            if this.quiet {
                return;
            }
            match ev {
                TextFieldEvent::Changed => this.schedule(cx),
                TextFieldEvent::Submit => this.run_now(cx),
                TextFieldEvent::Cancel => {
                    field.update(cx, |f, cx| f.set_text("", cx));
                    this.clear_results(cx);
                }
                TextFieldEvent::SubmitReverse | TextFieldEvent::Blur | TextFieldEvent::Nav(_) => {}
            }
        });
        let include_sub = cx.subscribe(&include, |this, _, ev: &TextFieldEvent, cx| {
            if !this.quiet && matches!(ev, TextFieldEvent::Changed | TextFieldEvent::Submit) {
                this.schedule(cx);
            }
        });
        let exclude_sub = cx.subscribe(&exclude, |this, _, ev: &TextFieldEvent, cx| {
            if !this.quiet && matches!(ev, TextFieldEvent::Changed | TextFieldEvent::Submit) {
                this.schedule(cx);
            }
        });
        // Editing the replacement changes the preview only; a pending «Reemplazar todo» is stale.
        let replace_sub = cx.subscribe(&replace, |this, _, ev: &TextFieldEvent, cx| {
            if matches!(ev, TextFieldEvent::Changed) {
                this.confirm_all = false;
                cx.notify();
            }
        });

        Self {
            ctx,
            query,
            include,
            exclude,
            show_filters: false,
            replace_open: false,
            replace,
            confirm_all: false,
            busy: false,
            notice: None,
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
            debounce: None,
            _subs: vec![query_sub, include_sub, exclude_sub, replace_sub],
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
            self.clear_results(cx);
            if !self.query.read(cx).text().trim().is_empty() {
                self.schedule(cx);
            }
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
    /// ends in). Also used by [`SearchProvider::set_query`].
    pub fn set_query_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = first_line(text);
        self.quiet = true;
        self.query.update(cx, |field, cx| field.set_text(&text, cx));
        self.quiet = false;
        self.run_now(cx);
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
        self.run_now(cx);
    }

    fn options(&self, cx: &mut Context<Self>) -> SearchOptions {
        SearchOptions {
            text: self.query.read(cx).text().trim().to_owned(),
            case_sensitive: self.flags.case_sensitive,
            whole_word: self.flags.whole_word,
            regex: self.flags.regex,
            include: parse_globs(self.include.read(cx).text()),
            exclude: parse_globs(self.exclude.read(cx).text()),
            include_ignored: self.flags.include_ignored,
            ..SearchOptions::default()
        }
    }

    /// Debounces the current query (a new keystroke replaces the pending walk).
    fn schedule(&mut self, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.epoch += 1;
        let epoch = self.epoch;
        // Validate now so the inline error shows as the user types.
        let options = self.options(cx);
        if let Err(e) = options.matcher() {
            self.files.clear();
            self.rows.clear();
            self.selected = None;
            self.state = if options.text.is_empty() {
                State::Empty
            } else {
                State::Invalid(e.to_string())
            };
            cx.notify();
            return;
        }
        self.state = State::Searching;
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            this.update(cx, |this, cx| {
                if this.epoch == epoch {
                    this.start_search(cx);
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// Cancels the running walk and starts a new one for the current query, immediately.
    fn run_now(&mut self, cx: &mut Context<Self>) {
        self.debounce = None;
        self.cancel.store(true, Ordering::Relaxed);
        self.epoch += 1;
        self.start_search(cx);
    }

    fn start_search(&mut self, cx: &mut Context<Self>) {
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
        if let Err(e) = options.matcher() {
            self.state = State::Invalid(e.to_string());
            cx.notify();
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.state = State::Searching;
        let epoch = self.epoch;
        let mut rx = engine::spawn(root, options, cancel);
        cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.next().await {
                let stale = this
                    .update(cx, |this, cx| {
                        if this.epoch != epoch {
                            return true;
                        }
                        this.apply(batch, cx);
                        false
                    })
                    .unwrap_or(true);
                if stale {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn apply(&mut self, batch: Batch, cx: &mut Context<Self>) {
        if let Some(error) = batch.error {
            self.files.clear();
            self.rows.clear();
            self.selected = None;
            self.state = State::Invalid(error);
            cx.notify();
            return;
        }
        if !batch.files.is_empty() {
            self.files.extend(batch.files);
            self.files.sort_by(|a, b| a.rel.cmp(&b.rel));
            self.rebuild_rows();
        }
        if let Some(outcome) = batch.outcome {
            self.state = State::Done(outcome);
            self.rebuild_rows();
        }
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
        self.rows = build_rows(&self.files, &self.collapsed);
        if self.selected.is_some_and(|s| s >= self.rows.len()) {
            self.selected = (!self.rows.is_empty()).then(|| self.rows.len() - 1);
        }
    }

    fn set_flag(&mut self, kind: Flag, on: bool, cx: &mut Context<Self>) {
        match kind {
            Flag::Case => self.flags.case_sensitive = on,
            Flag::Word => self.flags.whole_word = on,
            Flag::Regex => self.flags.regex = on,
            Flag::Ignored => self.flags.include_ignored = on,
        }
        self.run_now(cx);
    }

    fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.rows.len();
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

    /// F4 / Shift+F4: moves the cursor to the next / previous hit (skipping file headers).
    fn step_hit(&mut self, dir: isize, cx: &mut Context<Self>) {
        let Some(next) = step_hit(&self.rows, self.selected, dir) else {
            return;
        };
        self.selected = Some(next);
        self.scroll.scroll_to_item(
            next,
            if dir >= 0 {
                gpui::ScrollStrategy::Bottom
            } else {
                gpui::ScrollStrategy::Top
            },
        );
        cx.notify();
    }

    fn toggle_file(&mut self, file: usize, cx: &mut Context<Self>) {
        let Some(group) = self.files.get(file) else {
            return;
        };
        let path = group.path.clone();
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn open_hit(&mut self, file: usize, hit: usize, cx: &mut Context<Self>) {
        let Some(group) = self.files.get(file) else {
            return;
        };
        let Some(hit) = group.hits.get(hit) else {
            return;
        };
        cx.emit(ui_viewer::ViewerEvent::OpenFileAt {
            path: group.path.clone(),
            line: hit.line,
        });
    }

    fn activate_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = Some(row);
        match self.rows.get(row).copied() {
            Some(Row::File(file)) => self.toggle_file(file, cx),
            Some(Row::Hit { file, hit }) => self.open_hit(file, hit, cx),
            None => {}
        }
        cx.notify();
    }

    fn open_cursor(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.selected {
            self.activate_row(row, cx);
        }
    }

    fn toggle_replace(&mut self, cx: &mut Context<Self>) {
        self.replace_open = !self.replace_open;
        self.confirm_all = false;
        cx.notify();
    }

    /// The replacement compiled against the current search options. `None` when the pattern does
    /// not compile (then the results are not shown either).
    fn replacer(&self, cx: &mut Context<Self>) -> Option<ReplacePattern> {
        let options = self.options(cx);
        let replacement = self.replace.read(cx).text().to_owned();
        ReplacePattern::new(&options, &replacement).ok()
    }

    /// The replace buttons work on finished results only: never during a walk or a write.
    fn can_act(&self) -> bool {
        self.replace_open
            && !self.busy
            && !self.files.is_empty()
            && matches!(self.state, State::Done(_))
    }

    /// «Reemplazar todo» asks first; the confirmation row shows the numbers.
    fn ask_replace_all(&mut self, cx: &mut Context<Self>) {
        if self.can_act() {
            self.confirm_all = true;
            cx.notify();
        }
    }

    fn confirm_text(&self) -> String {
        let matches: usize = self.files.iter().map(total_matches).sum();
        let mut text = format!(
            "¿Reemplazar {} en {}?",
            plural(matches, "coincidencia", "coincidencias"),
            plural(self.files.len(), "archivo", "archivos")
        );
        if matches!(self.state, State::Done(outcome) if outcome.truncated) {
            text.push_str(" Solo las coincidencias mostradas (límite de 10 000).");
        }
        text
    }

    /// The lines of `scope` as write jobs, one per file.
    fn jobs(&self, scope: Scope) -> Vec<FileJob> {
        let job = |group: &FileHits, hits: &[SearchHit]| FileJob {
            path: group.path.clone(),
            rel: group.rel.clone(),
            expected: hits
                .iter()
                .map(|h| ExpectedLine {
                    line: h.line,
                    digest: h.digest,
                })
                .collect(),
        };
        match scope {
            Scope::Line { file, hit } => self
                .files
                .get(file)
                .and_then(|group| group.hits.get(hit..hit + 1).map(|hits| job(group, hits)))
                .into_iter()
                .collect(),
            Scope::File(file) => self
                .files
                .get(file)
                .map(|group| job(group, &group.hits))
                .into_iter()
                .collect(),
            Scope::All => self
                .files
                .iter()
                .map(|group| job(group, &group.hits))
                .collect(),
        }
    }

    /// Writes the matches of `scope` on the background executor, then runs the search again so
    /// the results show what is left.
    fn replace_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if !self.can_act() {
            return;
        }
        let jobs = self.jobs(scope);
        if jobs.is_empty() {
            return;
        }
        let Some(pattern) = self.replacer(cx) else {
            return;
        };
        self.confirm_all = false;
        self.busy = true;
        self.notice = Some("Reemplazando…".to_owned());
        let work = cx
            .background_executor()
            .spawn(async move { run_jobs(&pattern, jobs) });
        cx.spawn(async move |this, cx| {
            let results = work.await;
            this.update(cx, |this, cx| this.finish_replace(results, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    fn finish_replace(&mut self, results: Vec<(String, FileOutcome)>, cx: &mut Context<Self>) {
        self.busy = false;
        self.notice = Some(replace_notice(&summarize(&results)));
        self.run_now(cx);
    }

    fn status(&self, cx: &mut Context<Self>) -> String {
        match &self.state {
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
                        "Buscando… {} en {}",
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
                        text.push_str(" · límite de 10 000 alcanzado");
                    }
                    text
                }
            }
            State::Invalid(message) => message.clone(),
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

    // ---- painting -------------------------------------------------------------------------

    /// The small «apply» button at the end of a file or hit row (replace mode, results done).
    fn apply_button(
        &self,
        id: String,
        tooltip: &'static str,
        scope: Scope,
        this: &Entity<Self>,
        theme: &Theme,
    ) -> AnyElement {
        let this = this.clone();
        IconButton::new(SharedString::from(id), theme, Icon::Check)
            .size(20.0)
            .icon_size(12.0)
            .tooltip(tooltip)
            .on_click(move |_, _, cx| {
                this.update(cx, |panel, cx| panel.replace_scope(scope, cx));
                // The row also opens the file on click: the button does not.
                cx.stop_propagation();
            })
            .into_any_element()
    }

    fn file_row(&self, file: usize, this: &Entity<Self>, preview: Option<&Preview>) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let Some(group) = self.files.get(file) else {
            return div().into_any_element();
        };
        let open = !self.collapsed.contains(&group.path);
        let name = group
            .rel
            .rsplit('/')
            .next()
            .unwrap_or(&group.rel)
            .to_owned();
        let apply = preview.filter(|p| p.actions).map(|_| {
            self.apply_button(
                format!("search-file-replace-{file}"),
                "Reemplazar en este archivo",
                Scope::File(file),
                this,
                &theme,
            )
        });
        let click = this.clone();
        div()
            .id(SharedString::from(format!("search-file-{file}")))
            .h(px(ROW_H))
            .w_full()
            .px(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .rounded(px(Radius::XS))
            .cursor_pointer()
            .hover(move |s| s.bg(c.surface_2))
            .on_click(move |_: &ClickEvent, _, cx| {
                click.update(cx, |panel, cx| panel.toggle_file(file, cx));
            })
            .child(icon(
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                12.0,
                c.muted,
            ))
            .child(ui_kit::file_icon(
                ui_kit::FileIcon::for_name(&name),
                16.0,
                c.muted,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .child(SharedString::from(group.rel.clone())),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(SharedString::from(total_matches(group).to_string())),
            )
            .children(apply)
            .into_any_element()
    }

    fn hit_row(
        &self,
        row: usize,
        file: usize,
        hit: usize,
        this: &Entity<Self>,
        preview: Option<&Preview>,
    ) -> AnyElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let Some(group) = self.files.get(file) else {
            return div().into_any_element();
        };
        let Some(line) = group.hits.get(hit) else {
            return div().into_any_element();
        };
        let selected = self.selected == Some(row);
        let click = this.clone();
        // A line the preview cannot plan (or no preview at all) shows its plain highlights.
        let plan = preview.and_then(|p| {
            p.pattern
                .plan_line(&line.text, line.line)
                .ok()
                .filter(|edits| !edits.is_empty())
        });
        let spans = match &plan {
            Some(edits) => self.fragment_preview(line, edits, &theme),
            None => self.fragment(line, &theme),
        };
        let apply = preview.filter(|p| p.actions).map(|_| {
            self.apply_button(
                format!("search-hit-replace-{file}-{hit}"),
                "Reemplazar esta línea",
                Scope::Line { file, hit },
                this,
                &theme,
            )
        });
        div()
            .id(SharedString::from(format!("search-hit-{file}-{hit}")))
            .h(px(ROW_H))
            .w_full()
            .px(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::XS))
            .cursor_pointer()
            .when(selected, |d| d.bg(c.surface_3))
            .when(!selected, |d| d.hover(move |s| s.bg(c.surface_2)))
            .on_click(move |_: &ClickEvent, _, cx| {
                click.update(cx, |panel, cx| {
                    panel.selected = Some(row);
                    panel.open_hit(file, hit, cx);
                    cx.notify();
                });
            })
            .child(
                div()
                    .flex_none()
                    .w(px(42.0))
                    .text_size(px(ty.ui_size_xs))
                    .text_color(c.muted)
                    .child(SharedString::from(line.line.to_string())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .flex()
                    .flex_row()
                    .items_center()
                    .font_family(ty.mono_family)
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.text)
                    .children(spans),
            )
            .children(apply)
            .into_any_element()
    }

    /// Replace preview of a hit line: each match struck through (the removed color), then the text
    /// that replaces it (the added color), next to it.
    fn fragment_preview(
        &self,
        hit: &SearchHit,
        edits: &[(Range<usize>, String)],
        theme: &Theme,
    ) -> Vec<AnyElement> {
        let c = theme.colors;
        let mut spans = Vec::new();
        let mut pos = 0usize;
        for (range, new) in edits {
            if range.start > pos {
                spans.push(
                    div()
                        .child(SharedString::from(
                            hit.text.get(pos..range.start).unwrap_or("").to_owned(),
                        ))
                        .into_any_element(),
                );
            }
            spans.push(
                div()
                    .text_color(c.error)
                    .line_through()
                    .child(SharedString::from(
                        hit.text.get(range.clone()).unwrap_or("").to_owned(),
                    ))
                    .into_any_element(),
            );
            if !new.is_empty() {
                spans.push(
                    div()
                        .text_color(c.success)
                        .child(SharedString::from(new.clone()))
                        .into_any_element(),
                );
            }
            pos = pos.max(range.end);
        }
        if pos < hit.text.len() {
            spans.push(
                div()
                    .child(SharedString::from(
                        hit.text.get(pos..).unwrap_or("").to_owned(),
                    ))
                    .into_any_element(),
            );
        }
        spans
    }

    /// Splits a hit line into plain and highlighted spans (the accent token marks the match).
    fn fragment(&self, hit: &crate::engine::SearchHit, theme: &Theme) -> Vec<AnyElement> {
        let c = theme.colors;
        let mut spans = Vec::new();
        let mut pos = 0usize;
        for range in &hit.ranges {
            if range.start > pos {
                spans.push(
                    div()
                        .child(SharedString::from(
                            hit.text.get(pos..range.start).unwrap_or("").to_owned(),
                        ))
                        .into_any_element(),
                );
            }
            spans.push(
                div()
                    .rounded(px(2.0))
                    .bg(c.accent)
                    .text_color(c.on_accent)
                    .child(SharedString::from(
                        hit.text.get(range.clone()).unwrap_or("").to_owned(),
                    ))
                    .into_any_element(),
            );
            pos = pos.max(range.end);
        }
        if pos < hit.text.len() {
            spans.push(
                div()
                    .child(SharedString::from(
                        hit.text.get(pos..).unwrap_or("").to_owned(),
                    ))
                    .into_any_element(),
            );
        }
        spans
    }
}

/// Which toggle a chip flips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flag {
    Case,
    Word,
    Regex,
    Ignored,
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

impl Render for SearchPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.ctx.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let this = cx.entity();
        let status = self.status(cx);
        let compact = self.ctx.width_class == WidthClass::Compact;
        let invalid = matches!(self.state, State::Invalid(_));
        let can_act = self.can_act();
        let confirm_text = self.confirm_text();
        let preview = if self.replace_open {
            self.replacer(cx).map(|pattern| Preview {
                pattern,
                actions: can_act,
            })
        } else {
            None
        };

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
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child({
                        let this = this.clone();
                        IconButton::new(
                            "search-replace-toggle",
                            &theme,
                            if self.replace_open {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                        )
                        .size(20.0)
                        .icon_size(12.0)
                        .tooltip("Reemplazar")
                        .on_click(move |_, _, cx| {
                            this.update(cx, |panel, cx| panel.toggle_replace(cx))
                        })
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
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
                    ),
            )
            .when(self.replace_open, |d| {
                let this = this.clone();
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        // Under the query text, past the chevron.
                        .child(div().flex_none().w(px(20.0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h(px(32.0))
                                .px(px(10.0))
                                .flex()
                                .flex_row()
                                .items_center()
                                .rounded(px(Radius::PILL))
                                .bg(c.surface_2)
                                .child(self.replace.clone()),
                        )
                        .child(
                            GhostButton::new("search-replace-all", &theme, "Reemplazar todo")
                                .disabled(!can_act)
                                .on_click(move |_, _, cx| {
                                    this.update(cx, |panel, cx| panel.ask_replace_all(cx))
                                }),
                        ),
                )
            })
            .when(self.confirm_all, |d| {
                let confirm = this.clone();
                let cancel = this.clone();
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.text)
                                .child(SharedString::from(confirm_text.clone())),
                        )
                        .child(
                            GhostButton::new("search-replace-confirm", &theme, "Confirmar")
                                .on_click(move |_, _, cx| {
                                    confirm
                                        .update(cx, |panel, cx| panel.replace_scope(Scope::All, cx))
                                }),
                        )
                        .child(
                            GhostButton::new("search-replace-cancel", &theme, "Cancelar").on_click(
                                move |_, _, cx| {
                                    cancel.update(cx, |panel, cx| {
                                        panel.confirm_all = false;
                                        cx.notify();
                                    })
                                },
                            ),
                        ),
                )
            })
            .when_some(self.notice.clone(), |d, notice| {
                d.child(
                    div()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.muted)
                        .child(SharedString::from(notice)),
                )
            })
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
                    .child({
                        let this = this.clone();
                        Chip::filter(
                            "search-ignored",
                            &theme,
                            "Incluir ignorados",
                            self.flags.include_ignored,
                        )
                        .compact(true)
                        .tooltip("Buscar también en archivos que git ignora")
                        .on_toggle(move |on, _, cx| {
                            this.update(cx, |panel, cx| panel.set_flag(Flag::Ignored, on, cx))
                        })
                    })
                    .when(compact, |d| d.child(div().flex_1()))
                    .when(!compact && !invalid, |d| {
                        d.child(div().flex_1()).child(
                            div()
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from(status.clone())),
                        )
                    }),
            )
            .when(invalid, |d| {
                d.child(
                    div()
                        .text_size(px(ty.ui_size_xs))
                        .text_color(c.error)
                        .child(SharedString::from(status.clone())),
                )
            })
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
                        .text_color(if invalid { c.error } else { c.muted })
                        .child(SharedString::from(status.clone())),
                )
            })
            // The field keeps the focus; these move the list cursor from inside it.
            .capture_action(cx.listener(|this, _: &text_act::Up, _, cx| {
                if !this.rows.is_empty() {
                    this.move_cursor(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Down, _, cx| {
                if !this.rows.is_empty() {
                    this.move_cursor(1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_act::Enter, _, cx| {
                if !this.rows.is_empty() {
                    this.open_cursor(cx);
                    cx.stop_propagation();
                }
            }));

        let body: AnyElement = if self.rows.is_empty() {
            self.message(&status)
        } else {
            let n = self.rows.len();
            let list_this = this;
            VirtualList::new("search-results", n, ROW_H, move |range, _, cx| {
                let me = list_this.read(cx);
                range
                    .filter_map(|i| match me.rows.get(i).copied() {
                        Some(Row::File(file)) => {
                            Some(me.file_row(file, &list_this, preview.as_ref()))
                        }
                        Some(Row::Hit { file, hit }) => {
                            Some(me.hit_row(i, file, hit, &list_this, preview.as_ref()))
                        }
                        None => None,
                    })
                    .collect()
            })
            .theme(&theme)
            .flex_1()
            .min_h_0()
            .track_scroll(self.scroll.clone())
            .px(px(6.0))
            .into_any_element()
        };

        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .font_family(ty.ui_family)
            .text_color(c.text)
            .key_context(SEARCH_CONTEXT)
            .capture_action(cx.listener(|this, _: &NextHit, _, cx| this.step_hit(1, cx)))
            .capture_action(cx.listener(|this, _: &PrevHit, _, cx| this.step_hit(-1, cx)))
            .child(header)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_notice_says_what_was_written_and_what_was_skipped() {
        use crate::replace::Skip;
        let done = Summary {
            count: 3,
            files: 2,
            skipped: Vec::new(),
        };
        assert_eq!(
            replace_notice(&done),
            "Reemplazadas 3 coincidencias en 2 archivos"
        );

        let skipped = Summary {
            count: 1,
            files: 1,
            skipped: (1..=4)
                .map(|i| (format!("f{i}.rs"), Skip::Changed))
                .collect(),
        };
        assert_eq!(
            replace_notice(&skipped),
            "Reemplazadas 1 coincidencia en 1 archivo · omitidos: f1.rs (cambió desde la búsqueda), \
             f2.rs (cambió desde la búsqueda), f3.rs (cambió desde la búsqueda) y 1 más"
        );
        assert_eq!(
            replace_notice(&Summary::default()),
            "No había coincidencias que reemplazar"
        );
    }

    #[test]
    fn provider_is_the_search_panel_in_its_zones() {
        let provider = SearchProvider::new();
        assert_eq!(provider.id(), PanelId::new(PANEL_ID));
        assert_eq!(provider.title(), SharedString::from("Buscar"));
        assert_eq!(provider.icon(), Icon::Search);
        assert_eq!(
            provider.allowed_zones(),
            &[PanelZone::Right, PanelZone::Sidebar, PanelZone::Bottom]
        );
    }
}
