//! `FileViewer`: the read-only file view (PLAN section 13, "ver, no editar").
//!
//! One entity per open file. It owns the `viewer_svc::Document` (dropped with the tab), opens it on
//! the background executor, polls the index / highlight progress with a short timer **only while
//! they run**, and routes the file to a body: code, diff, markdown, structured tree, image or hex.
//! Everything asynchronous ends in `cx.notify()`; when nothing is loading the view costs nothing.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyBinding, ListAlignment, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement as _, Pixels, Point, Render,
    ScrollStrategy, SharedString, Styled as _, Subscription, Task, Window, actions, canvas, div,
    fill, img, list, point, prelude::*, px, size,
};
use theme::{Radius, Theme};
use ui_kit::{
    EnterMode, GhostButton, Icon, IconButton, Menu, Pill, ScrollArea, ScrollAxis, Segment,
    SegmentedControl, Segments, Spinner, TextField, TextFieldEvent, UniformListScrollHandle,
    VirtualList, icon,
};
use viewer_svc::{
    Document, Encoding, FileKind, GitBase, Hunk, Limits, MdBlock, QueryHit, QueryOutcome,
};

use crate::data_tree::DataTree;
use crate::diff_rows::{self, SplitRow, UnifiedRow};
use crate::edit::{self, DiskStamp, EditDoc, MAX_EDIT_BYTES};
use crate::event::ViewerEvent;
use crate::format::{breadcrumb, display_path, find_repo_root, format_bytes};
use crate::image_info::image_dimensions;
use crate::md_view::{self, MdRender};
use crate::minimap::row_at;
use crate::minimap_view::{MinimapShared, MinimapSource, STRIP_W, minimap as minimap_el};
use crate::open_with::file_menu_items;
use crate::rows::{self, DATA_ROW_H, ROW_H};
use crate::selection_actions::{copy_with_path, line_range, locate_lines};
use crate::spans::{LineSpans, MAX_LINE_BYTES, prepare_line};
use crate::state::{
    Body, FindState, PluginHint, body_for_size, default_body, has_minimap, new_cancel, parse_goto,
    plugin_hint, reading_cap, rendered_label, search_document, source_body, source_label,
    supports_diff, tree_allowed,
};

actions!(
    ui_viewer,
    [
        OpenFind,
        OpenGoto,
        CloseBars,
        FindNext,
        FindPrev,
        PageDown,
        PageUp,
        ScrollTop,
        ScrollBottom,
        SaveEdit,
        InsertTab,
        OutdentTab,
        CloseEdit
    ]
);

/// Key context of the viewer (its bindings live in [`bind_keys`]).
pub const CONTEXT: &str = "FileViewer";
/// Key context of the light editor body (the text area keeps its own `MkTextField` inside it).
pub const EDIT_CONTEXT: &str = "FileViewerEdit";

/// Installs the viewer's key bindings, the file tree's arrow keys and the kit's (text fields, Tab).
/// Call once at startup.
pub fn bind_keys(cx: &mut App) {
    ui_kit::init(cx);
    crate::tree_panel::bind_keys(cx);
    crate::search_panel::bind_keys(cx);
    // The editor's Tab inserts a tab instead of moving the focus. The text area binds `tab` under
    // `MkTextField`; this predicate matches only inside our editor and is added later, so it wins
    // for this one and leaves every other text field alone.
    let edit_keys = format!("{EDIT_CONTEXT} > {}", ui_kit::text_field::CONTEXT);
    cx.bind_keys([
        KeyBinding::new("ctrl-f", OpenFind, Some(CONTEXT)),
        KeyBinding::new("ctrl-g", OpenGoto, Some(CONTEXT)),
        KeyBinding::new("escape", CloseBars, Some(CONTEXT)),
        KeyBinding::new("f3", FindNext, Some(CONTEXT)),
        KeyBinding::new("shift-f3", FindPrev, Some(CONTEXT)),
        KeyBinding::new("pagedown", PageDown, Some(CONTEXT)),
        KeyBinding::new("pageup", PageUp, Some(CONTEXT)),
        KeyBinding::new("ctrl-home", ScrollTop, Some(CONTEXT)),
        KeyBinding::new("ctrl-end", ScrollBottom, Some(CONTEXT)),
        KeyBinding::new("ctrl-s", SaveEdit, Some(EDIT_CONTEXT)),
        KeyBinding::new("tab", InsertTab, Some(&edit_keys)),
        KeyBinding::new("shift-tab", OutdentTab, Some(&edit_keys)),
        KeyBinding::new("escape", CloseEdit, Some(&edit_keys)),
    ]);
}

/// Hex rows shown at most (keeps scroll offsets precise in `f32`).
pub const MAX_HEX_ROWS: usize = 800_000;
/// Markdown files above this size open as source (rendering 5 MB of prose is not a use case).
pub const MAX_MARKDOWN_BYTES: u64 = 2 * 1024 * 1024;

/// How to open a file.
#[derive(Clone, Debug)]
pub struct ViewerConfig {
    /// Project (git) root: breadcrumb is relative to it and diffs run in it. Found by walking up
    /// from the file when `None`.
    pub project_root: Option<PathBuf>,
    pub limits: Limits,
    /// Revision "Ver diff" compares against.
    pub diff_base: GitBase,
    /// Text for the base chip, e.g. `checkpoint a1b2c3d` (defaults to `HEAD`).
    pub base_label: Option<SharedString>,
    /// Open straight in diff mode.
    pub open_in_diff: bool,
    /// 1-based line to scroll to after opening.
    pub line: Option<usize>,
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self {
            project_root: None,
            limits: Limits::default(),
            diff_base: GitBase::Head,
            base_label: None,
            open_in_diff: false,
            line: None,
        }
    }
}

#[derive(Debug)]
enum Load {
    Loading,
    Ready,
    Failed(String),
}

struct DiffData {
    added: usize,
    removed: usize,
    digits: usize,
    hunks: usize,
    unified: Rc<Vec<UnifiedRow>>,
    split: Rc<Vec<SplitRow>>,
    unified_mini: MiniRows,
    split_mini: MiniRows,
}

struct MiniRows {
    lens: Rc<Vec<u16>>,
    changed: Rc<Vec<usize>>,
}

enum DiffState {
    Idle,
    Loading,
    Ready(Box<DiffData>),
    Failed(String),
}

enum DataState {
    Idle,
    Loading,
    Ready(Box<DataTree>),
    Failed(String),
}

/// The jq-like filter of a tree body. It runs on Enter (not per key) on the background executor.
enum QueryState {
    /// No filter: the tree itself.
    Idle,
    Running,
    Ready(Box<QueryOutcome>),
    Failed(String),
}

/// Level buttons of the tree toolbar ("1" .. "4").
const TREE_LEVELS: [&str; 4] = ["1", "2", "3", "4"];
/// Level the tree opens at: the root and its children (the default view).
const DEFAULT_TREE_LEVEL: usize = 2;

struct MdState {
    blocks: Option<Rc<Vec<MdBlock>>>,
    /// Everything that only depends on the document, computed once when it loads.
    plan: Option<Rc<md_view::MdPlan>>,
    highlights: Rc<HashMap<usize, Vec<LineSpans>>>,
    /// Copy source of the whole document (the plan hands it over when it loads).
    segments: Option<Rc<Segments>>,
    /// The virtual list of top-level blocks (keeps the scroll while the body repaints).
    list: Option<ListState>,
}

impl Default for MdState {
    fn default() -> Self {
        Self {
            blocks: None,
            plan: None,
            highlights: Rc::new(HashMap::new()),
            segments: None,
            list: None,
        }
    }
}

/// What the editor is asking the user before it saves or closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditPrompt {
    /// Leaving with changes: discard them or keep editing.
    Discard,
    /// The file changed on disk while it was open: overwrite or cancel.
    DiskChanged,
}

/// The open editing session: the text model and the file's stamp when it was opened.
struct EditState {
    doc: EditDoc,
    stamp: DiskStamp,
    dirty: bool,
}

/// The viewer entity.
pub struct FileViewer {
    theme: Theme,
    cfg: ViewerConfig,
    path: PathBuf,
    root: Option<PathBuf>,
    load: Load,
    doc: Option<Document>,
    kind: Option<FileKind>,
    size: u64,
    body: Body,
    image_dims: Option<(u32, u32)>,

    scroll: UniformListScrollHandle,
    data_scroll: UniformListScrollHandle,
    focus: FocusHandle,
    /// The "⋯" menu of the header (file actions: browser, preview, open with) is open.
    more_open: bool,
    /// Text selection of the code and markdown bodies (model coordinates: line / column).
    sel: ui_kit::SelectionGroup,
    /// Width of the viewer's own zone (the window's before the first paint).
    measured: ui_kit::MeasuredWidth,

    // find / go to line
    find: FindState,
    find_open: bool,
    find_field: Entity<TextField>,
    find_cancel: Arc<AtomicBool>,
    goto_open: bool,
    goto_field: Entity<TextField>,

    // light editor (text files under 1 MB)
    editing: bool,
    edit_field: Entity<TextField>,
    edit_state: Option<EditState>,
    edit_prompt: Option<EditPrompt>,

    // minimap
    mini: MinimapShared,
    mini_gen: u64,
    mini_drag: bool,

    // bodies
    diff: DiffState,
    diff_split: bool,
    data: DataState,
    md: MdState,
    image_fit: bool,

    // tree body: jq-like filter, open level, selected row
    tree_field: Entity<TextField>,
    tree_level: usize,
    tree_selected: Option<Vec<usize>>,
    query: QueryState,
    query_scroll: UniformListScrollHandle,

    // background work (dropping a task cancels it)
    load_task: Option<Task<()>>,
    poll_task: Option<Task<()>>,
    diff_task: Option<Task<()>>,
    md_task: Option<Task<()>>,
    data_task: Option<Task<()>>,
    find_task: Option<Task<()>>,
    query_task: Option<Task<()>>,

    // perf probes
    opened_at: Instant,
    load_time: Option<Duration>,
    first_rows_at: Cell<Option<Instant>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ViewerEvent> for FileViewer {}

impl Focusable for FileViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FileViewer {
    /// Starts opening `path`; the view shows a spinner until the document is ready.
    pub fn new(path: PathBuf, cfg: ViewerConfig, theme: Theme, cx: &mut Context<Self>) -> Self {
        // The bars draw their own box (`bar`): the fields are bare.
        let find_field = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Buscar en el archivo")
        });
        let goto_field = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Ir a la linea (42 o 42:7)")
        });
        let tree_field = cx.new(|cx| {
            TextField::new(theme, cx)
                .bare()
                .placeholder("Filtro: .items[] | select(.ok == true)")
        });
        let edit_field = cx.new(|cx| {
            TextField::area(theme, cx)
                .bare()
                .monospace(true)
                .font_size(theme.typography.mono_size)
                .enter_mode(EnterMode::Newline)
                .lines(1, 40)
        });
        let subs = vec![
            cx.subscribe(
                &tree_field,
                |this, field, ev: &TextFieldEvent, cx| match ev {
                    TextFieldEvent::Submit | TextFieldEvent::SubmitReverse => {
                        let text = field.read(cx).text().to_owned();
                        this.run_query(&text, cx);
                    }
                    // Clearing the field shows the tree again; typing alone runs nothing.
                    TextFieldEvent::Changed => {
                        if field.read(cx).text().trim().is_empty() {
                            this.clear_query(cx);
                        }
                    }
                    TextFieldEvent::Cancel => {
                        this.clear_query(cx);
                        this.tree_field.update(cx, |f, cx| f.set_text("", cx));
                    }
                    TextFieldEvent::Blur | TextFieldEvent::Nav(_) => {}
                },
            ),
            cx.subscribe(
                &find_field,
                |this, field, ev: &TextFieldEvent, cx| match ev {
                    TextFieldEvent::Changed => {
                        let q = field.read(cx).text().to_owned();
                        this.run_find(&q, cx);
                    }
                    // Enter = next match, Shift+Enter = previous.
                    TextFieldEvent::Submit => this.step_find(false, cx),
                    TextFieldEvent::SubmitReverse => this.step_find(true, cx),
                    TextFieldEvent::Cancel => this.close_bars(cx),
                    TextFieldEvent::Blur | TextFieldEvent::Nav(_) => {}
                },
            ),
            cx.subscribe(
                &goto_field,
                |this, field, ev: &TextFieldEvent, cx| match ev {
                    TextFieldEvent::Submit | TextFieldEvent::SubmitReverse => {
                        let text = field.read(cx).text().to_owned();
                        this.goto_text(&text, cx);
                    }
                    TextFieldEvent::Cancel => this.close_bars(cx),
                    TextFieldEvent::Changed | TextFieldEvent::Blur | TextFieldEvent::Nav(_) => {}
                },
            ),
            cx.subscribe(
                &edit_field,
                |this, field, ev: &TextFieldEvent, cx| match ev {
                    TextFieldEvent::Changed => {
                        let text = field.read(cx).text().to_owned();
                        if let Some(state) = &mut this.edit_state {
                            state.doc.set_text(&text);
                            state.dirty = state.doc.is_dirty();
                        }
                        cx.notify();
                    }
                    // Esc: leave, asking first when there are unsaved changes.
                    TextFieldEvent::Cancel => this.request_close_edit(cx),
                    TextFieldEvent::Submit
                    | TextFieldEvent::SubmitReverse
                    | TextFieldEvent::Blur
                    | TextFieldEvent::Nav(_) => {}
                },
            ),
        ];
        let root = cfg.project_root.clone().or_else(|| find_repo_root(&path));
        let mut v = Self {
            theme,
            cfg,
            path,
            root,
            load: Load::Loading,
            doc: None,
            kind: None,
            size: 0,
            body: Body::Code,
            image_dims: None,
            scroll: UniformListScrollHandle::new(),
            data_scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            more_open: false,
            sel: ui_kit::SelectionGroup::with_tab_stop(false, cx),
            measured: ui_kit::MeasuredWidth::with_breaks(&[720.0, crate::state::XL_FROM_PX]),
            find: FindState::default(),
            find_open: false,
            find_field,
            find_cancel: new_cancel(),
            goto_open: false,
            goto_field,
            editing: false,
            edit_field,
            edit_state: None,
            edit_prompt: None,
            mini: MinimapShared::default(),
            mini_gen: 0,
            mini_drag: false,
            diff: DiffState::Idle,
            diff_split: false,
            data: DataState::Idle,
            md: MdState::default(),
            image_fit: true,
            tree_field,
            tree_level: DEFAULT_TREE_LEVEL,
            tree_selected: None,
            query: QueryState::Idle,
            query_scroll: UniformListScrollHandle::new(),
            load_task: None,
            poll_task: None,
            diff_task: None,
            md_task: None,
            data_task: None,
            find_task: None,
            query_task: None,
            opened_at: Instant::now(),
            load_time: None,
            first_rows_at: Cell::new(None),
            _subs: subs,
        };
        v.begin_load(cx);
        v
    }

    // ---- accessors ---------------------------------------------------------------------------

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn body(&self) -> Body {
        self.body
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.load, Load::Loading)
    }

    pub fn load_error(&self) -> Option<&str> {
        match &self.load {
            Load::Failed(e) => Some(e),
            _ => None,
        }
    }

    pub fn document(&self) -> Option<&Document> {
        self.doc.as_ref()
    }

    pub fn find_state(&self) -> &FindState {
        &self.find
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Time the background `Document::open` took (index + highlight keep running after it).
    pub fn load_time(&self) -> Option<Duration> {
        self.load_time
    }

    /// Time from `new` until the first rows of the file were built for painting.
    pub fn first_screen_time(&self) -> Option<Duration> {
        self.first_rows_at
            .get()
            .map(|t| t.duration_since(self.opened_at))
    }

    /// The plugin banner, when the source view should show one.
    pub fn plugin_hint(&self) -> Option<PluginHint> {
        let doc = self.doc.as_ref()?;
        if self.body != Body::Code {
            return None;
        }
        let kind = self.kind?;
        let lang_ok = kind.lang().is_some_and(viewer_svc::Lang::has_grammar);
        let ext = self.path.extension().and_then(|e| e.to_str());
        plugin_hint(
            kind,
            ext,
            doc.grammar_id().as_deref(),
            doc.highlight_warning().as_deref(),
            lang_ok,
        )
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.find_field.update(cx, |f, cx| f.set_theme(theme, cx));
        self.goto_field.update(cx, |f, cx| f.set_theme(theme, cx));
        self.tree_field.update(cx, |f, cx| f.set_theme(theme, cx));
        self.edit_field.update(cx, |f, cx| f.set_theme(theme, cx));
        cx.notify();
    }

    /// Drops the document and every background task (called when the tab closes).
    pub fn release(&mut self) {
        self.doc = None;
        self.load_task = None;
        self.poll_task = None;
        self.diff_task = None;
        self.md_task = None;
        self.data_task = None;
        self.find_task = None;
        self.diff = DiffState::Idle;
        self.data = DataState::Idle;
        self.md = MdState::default();
        self.find.set_query("");
        self.editing = false;
        self.edit_state = None;
        self.edit_prompt = None;
        self.find_cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    // ---- loading -----------------------------------------------------------------------------

    fn begin_load(&mut self, cx: &mut Context<Self>) {
        self.load = Load::Loading;
        let path = self.path.clone();
        let limits = self.cfg.limits.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let t0 = Instant::now();
            let result = cx
                .background_executor()
                .spawn(async move { Document::open(&path, limits).map_err(|e| e.to_string()) })
                .await;
            let elapsed = t0.elapsed();
            this.update(cx, |this, cx| this.finish_load(result, elapsed, cx))
                .ok();
        }));
        cx.notify();
    }

    fn finish_load(
        &mut self,
        result: Result<Document, String>,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) {
        self.load_time = Some(elapsed);
        match result {
            Err(e) => self.load = Load::Failed(e),
            Ok(doc) => {
                let kind = doc.kind();
                self.size = doc.len();
                self.image_dims = matches!(kind, FileKind::Image { .. })
                    .then(|| {
                        image_dimensions(&doc.raw_bytes()[..doc.raw_bytes().len().min(64 * 1024)])
                    })
                    .flatten();
                self.kind = Some(kind);
                self.doc = Some(doc);
                self.load = Load::Ready;
                self.body = if self.cfg.open_in_diff && supports_diff(kind) {
                    Body::Diff
                } else {
                    default_body(kind)
                };
                // Over the tree limit a JSON / NDJSON file opens as text only.
                self.body = body_for_size(self.body, self.size);
                self.ensure_body(cx);
                self.start_poll(cx);
                if let Some(line) = self.cfg.line {
                    self.scroll
                        .scroll_to_item(line.saturating_sub(1), ScrollStrategy::Center);
                }
            }
        }
        cx.notify();
    }

    /// Re-renders while the line index or the highlight parse are still running, then stops.
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else { return };
        self.poll_task = Some(cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                let wait = if tick < 25 { 30 } else { 120 };
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let done =
                    doc.is_indexed() && (doc.grammar_id().is_none() || doc.highlight_ready());
                if this.update(cx, |_, cx| cx.notify()).is_err() || done || tick > 400 {
                    break;
                }
                tick += 1;
            }
        }));
    }

    /// Starts the background work the current body needs.
    fn ensure_body(&mut self, cx: &mut Context<Self>) {
        match self.body {
            Body::Diff if matches!(self.diff, DiffState::Idle) => self.start_diff(cx),
            Body::Markdown if self.md.blocks.is_none() => self.start_markdown(cx),
            Body::Tree(_) if matches!(self.data, DataState::Idle) => self.start_data(cx),
            _ => {}
        }
    }

    // ---- body switching ----------------------------------------------------------------------

    pub fn set_body(&mut self, body: Body, cx: &mut Context<Self>) {
        if self.editing || self.body == body || self.doc.is_none() {
            return;
        }
        self.body = body;
        self.sel.clear();
        self.scroll = UniformListScrollHandle::new();
        self.mini_gen += 1;
        self.ensure_body(cx);
        cx.notify();
    }

    /// "Ver diff vs HEAD" toggle: diff <-> the file's default body.
    pub fn toggle_diff(&mut self, cx: &mut Context<Self>) {
        let Some(kind) = self.kind else { return };
        if !supports_diff(kind) {
            return;
        }
        let next = if self.body == Body::Diff {
            default_body(kind)
        } else {
            Body::Diff
        };
        self.set_body(next, cx);
    }

    /// Rendered <-> source (markdown, JSON/TOML/YAML, SVG).
    pub fn toggle_source(&mut self, cx: &mut Context<Self>) {
        let Some(kind) = self.kind else { return };
        let Some(source) = source_body(kind) else {
            return;
        };
        let next = if self.body == source {
            default_body(kind)
        } else {
            source
        };
        self.set_body(next, cx);
    }

    pub fn set_diff_split(&mut self, split: bool, cx: &mut Context<Self>) {
        if self.diff_split != split {
            self.diff_split = split;
            self.scroll = UniformListScrollHandle::new();
            self.mini_gen += 1;
            cx.notify();
        }
    }

    pub fn set_image_fit(&mut self, fit: bool, cx: &mut Context<Self>) {
        if self.image_fit != fit {
            self.image_fit = fit;
            cx.notify();
        }
    }

    // ---- light editing -----------------------------------------------------------------------

    /// Whether "Editar" is offered: a small UTF-8 text file, not in diff mode.
    pub fn can_edit(&self) -> bool {
        matches!(self.load, Load::Ready)
            && !self.editing
            && self.body != Body::Diff
            && self.size <= MAX_EDIT_BYTES
            && self.kind.is_some_and(|k| k.is_textual())
            && self
                .doc
                .as_ref()
                .is_some_and(|d| matches!(d.encoding(), Encoding::Utf8 | Encoding::Utf8Bom))
    }

    /// The editor's dirty flag (the header's "● sin guardar").
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    /// Whether the editor has unsaved changes.
    pub fn has_unsaved_changes(&self) -> bool {
        self.edit_state.as_ref().is_some_and(|s| s.dirty)
    }

    /// "Editar": loads the file's text into the editor body and focuses it.
    fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let line_h = f32::from(window.line_height()).max(14.0);
        let visible = ((f32::from(window.viewport_size().height) - 140.0) / line_h) as usize;
        self.begin_edit(visible.max(6), cx);
        if self.editing {
            self.edit_field.read(cx).focus(window);
        }
    }

    /// Starts the session without a window (also the entry point of the tests).
    fn begin_edit(&mut self, lines: usize, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let Some(kind) = self.kind else {
            return;
        };
        if kind == FileKind::TooLarge {
            return;
        }
        let Ok(stamp) = DiskStamp::capture(&self.path) else {
            cx.emit(ViewerEvent::Hint {
                message: "No se pudo leer el archivo para editarlo".into(),
            });
            return;
        };
        let model = EditDoc::new(doc.raw_bytes(), &doc.to_text());
        let text = model.text().to_owned();
        self.edit_field.update(cx, |f, cx| {
            f.set_text(&text, cx);
            f.set_lines(1, lines.max(1));
        });
        self.edit_state = Some(EditState {
            doc: model,
            stamp,
            dirty: false,
        });
        self.edit_prompt = None;
        self.editing = true;
        self.find_open = false;
        self.goto_open = false;
        cx.notify();
    }

    /// Leaves the editor without saving (only when there is nothing to lose).
    fn exit_edit(&mut self, cx: &mut Context<Self>) {
        self.editing = false;
        self.edit_state = None;
        self.edit_prompt = None;
        cx.notify();
    }

    /// Esc / "Cancelar": asks before throwing away unsaved changes.
    fn request_close_edit(&mut self, cx: &mut Context<Self>) {
        if !self.editing {
            return;
        }
        if self.has_unsaved_changes() {
            self.edit_prompt = Some(EditPrompt::Discard);
            cx.notify();
        } else {
            self.exit_edit(cx);
        }
    }

    /// Back to the viewer's own focus once the editor is gone (its text area is not painted).
    fn reclaim_focus(&self, window: &mut Window) {
        if !self.editing {
            window.focus(&self.focus);
        }
    }

    /// Ctrl+S / "Guardar": writes the file and returns to the read-only view.
    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(state) = &self.edit_state else {
            return;
        };
        if !state.dirty {
            self.exit_edit(cx);
            return;
        }
        // The file changed on disk since it was opened: ask before overwriting.
        if let Ok(now) = DiskStamp::capture(&self.path)
            && now.changed_since(&state.stamp)
        {
            self.edit_prompt = Some(EditPrompt::DiskChanged);
            cx.notify();
            return;
        }
        self.write_edit(cx);
    }

    /// "Sobrescribir": save even though the file changed on disk.
    fn overwrite_edit(&mut self, cx: &mut Context<Self>) {
        self.write_edit(cx);
    }

    fn write_edit(&mut self, cx: &mut Context<Self>) {
        let Some(state) = &self.edit_state else {
            return;
        };
        let bytes = state.doc.to_bytes();
        let path = self.path.clone();
        if let Err(e) = edit::write_atomic(&path, &bytes) {
            self.edit_prompt = None;
            cx.emit(ViewerEvent::Hint {
                message: format!("No se pudo guardar {}: {e}", path.display()),
            });
            cx.notify();
            return;
        }
        self.editing = false;
        self.edit_state = None;
        self.edit_prompt = None;
        cx.emit(ViewerEvent::Saved { path });
        self.reload_after_save(cx);
    }

    /// Drops the old index / markdown / tree state and reads the file again after a save.
    fn reload_after_save(&mut self, cx: &mut Context<Self>) {
        self.diff = DiffState::Idle;
        self.data = DataState::Idle;
        self.md = MdState::default();
        self.query = QueryState::Idle;
        self.query_task = None;
        self.diff_task = None;
        self.md_task = None;
        self.data_task = None;
        self.find.set_query("");
        self.sel.clear();
        self.scroll = UniformListScrollHandle::new();
        self.mini_gen += 1;
        self.begin_load(cx);
    }

    /// Tab inside the editor: a tab character at the caret / selection.
    fn insert_tab(&mut self, cx: &mut Context<Self>) {
        self.edit_field.update(cx, |f, cx| f.insert("\t", cx));
    }

    /// Shift+Tab: removes the line's leading tab or up to four spaces.
    fn outdent(&mut self, cx: &mut Context<Self>) {
        self.edit_field.update(cx, |f, cx| {
            let range = edit::outdent_range(f.text(), f.caret());
            if !range.is_empty() {
                f.replace_range(range, "", cx);
            }
        });
    }

    // ---- diff --------------------------------------------------------------------------------

    fn base_label(&self) -> SharedString {
        self.cfg.base_label.clone().unwrap_or_else(|| "HEAD".into())
    }

    fn start_diff(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.diff =
                DiffState::Failed("Este archivo no esta dentro de un repositorio git".into());
            return;
        };
        self.diff = DiffState::Loading;
        let (path, base) = (self.path.clone(), self.cfg.diff_base.clone());
        self.diff_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    viewer_svc::diff_against_git(&root, &path, base).map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |this, cx| {
                this.diff = match result {
                    Ok(hunks) => DiffState::Ready(Box::new(build_diff(&hunks))),
                    Err(e) => DiffState::Failed(e),
                };
                this.mini_gen += 1;
                cx.notify();
            })
            .ok();
        }));
    }

    // ---- markdown / data trees ---------------------------------------------------------------

    fn start_markdown(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.clone() else { return };
        if doc.len() > MAX_MARKDOWN_BYTES {
            self.body = Body::Code;
            return;
        }
        let base_dir = self.path.parent().map(Path::to_path_buf);
        self.md_task = Some(cx.spawn(async move |this, cx| {
            let (blocks, highlights, plan) = cx
                .background_executor()
                .spawn(async move {
                    let blocks = viewer_svc::markdown_blocks(&doc.to_text());
                    let hl: HashMap<usize, Vec<LineSpans>> = md_view::code_blocks(&blocks)
                        .into_iter()
                        .map(|(i, lang, text)| (i, crate::snippet::highlight_snippet(&lang, &text)))
                        .collect();
                    // Segments, ordinals and image paths, away from the paint path.
                    let plan = md_view::MdPlan::build(&blocks, base_dir);
                    (blocks, hl, plan)
                })
                .await;
            this.update(cx, |this, cx| {
                let mut plan = plan;
                let segments = Rc::new(std::mem::take(&mut plan.segments));
                let list = ListState::new(plan.block_count(), ListAlignment::Top, px(1200.0));
                this.md = MdState {
                    blocks: Some(Rc::new(blocks)),
                    plan: Some(Rc::new(plan)),
                    highlights: Rc::new(highlights),
                    segments: Some(segments),
                    list: Some(list),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    fn start_data(&mut self, cx: &mut Context<Self>) {
        let (Some(doc), Body::Tree(format)) = (self.doc.clone(), self.body) else {
            return;
        };
        self.data = DataState::Loading;
        self.data_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { DataTree::parse(format, doc.raw_bytes()) })
                .await;
            this.update(cx, |this, cx| {
                this.data = match result {
                    Ok(t) => {
                        // The toolbar shows the level that is really open: root and children (2) when the
                        // parser opened the children (small roots), else just the root (1).
                        this.tree_level = if t.rows().iter().any(|r| r.depth == 1 && r.expanded) {
                            2
                        } else {
                            1
                        };
                        DataState::Ready(Box::new(t))
                    }
                    Err(e) => DataState::Failed(e),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    fn toggle_data(&mut self, path: &[usize], cx: &mut Context<Self>) {
        if let DataState::Ready(t) = &mut self.data {
            t.toggle(path);
            cx.notify();
        }
    }

    fn more_data(&mut self, path: &[usize], cx: &mut Context<Self>) {
        if let DataState::Ready(t) = &mut self.data {
            t.load_more(path);
            cx.notify();
        }
    }

    /// Toolbar "1..4": open the tree down to `level`.
    pub fn set_tree_level(&mut self, level: usize, cx: &mut Context<Self>) {
        if let DataState::Ready(t) = &mut self.data {
            t.expand_to_level(level);
            self.tree_level = level;
            cx.notify();
        }
    }

    /// Toolbar "Expandir": open every container that is loaded.
    fn expand_tree_all(&mut self, cx: &mut Context<Self>) {
        if let DataState::Ready(t) = &mut self.data {
            t.expand_all();
            cx.notify();
        }
    }

    /// Toolbar "Plegar": close everything under the root.
    fn collapse_tree_all(&mut self, cx: &mut Context<Self>) {
        if let DataState::Ready(t) = &mut self.data {
            t.collapse_all();
            self.tree_level = 1;
            cx.notify();
        }
    }

    /// Selects the tree row at `path` (the demo's `--select`; a click does the same).
    pub fn select_tree_row(&mut self, path: Vec<usize>, cx: &mut Context<Self>) {
        self.tree_selected = Some(path);
        cx.notify();
    }

    /// Copies the selected row's path (`$.items[2].name`) to the clipboard.
    pub fn copy_tree_path(&self, cx: &mut Context<Self>) {
        if let (DataState::Ready(t), Some(p)) = (&self.data, &self.tree_selected) {
            cx.write_to_clipboard(ClipboardItem::new_string(t.path_text(p)));
        }
    }

    /// Copies the selected row's full value as pretty JSON.
    pub fn copy_tree_value(&self, cx: &mut Context<Self>) {
        if let (DataState::Ready(t), Some(p)) = (&self.data, &self.tree_selected)
            && let Some(text) = t.value_text(p)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    // ---- text selection actions --------------------------------------------------------------

    /// 1-based, inclusive line range covered by the current text selection. In the code body a
    /// segment is a file line; in rendered Markdown the segments are text runs, so the range is
    /// resolved against the source text.
    pub fn selection_lines(&self) -> Option<(u32, u32)> {
        let sel = self.sel.selection()?;
        match self.body {
            Body::Code | Body::Diff => Some(line_range(sel)),
            _ => {
                let text = self.sel.selected_text()?;
                let doc = self.doc.as_ref()?;
                locate_lines(&doc.to_text(), &text)
            }
        }
    }

    /// The line range and text of the current selection.
    fn selection_parts(&self) -> Option<((u32, u32), String)> {
        let lines = self.selection_lines()?;
        let text = self.sel.selected_text()?;
        Some((lines, text))
    }

    /// Selects every segment of the current body (demo / tests; the pointer does it by dragging).
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.sel.select_all();
        cx.notify();
    }

    /// "Enviar al agente": the host quotes `@path:first-last` plus the text in the active chat.
    pub fn send_selection_to_agent(&mut self, cx: &mut Context<Self>) {
        if let Some((lines, text)) = self.selection_parts() {
            cx.emit(ViewerEvent::SendSelection {
                path: self.path.clone(),
                lines,
                text,
                root: self.root.clone(),
            });
        }
    }

    /// "Enviar a nota": the host appends the selection to a note.
    pub fn send_selection_to_note(&mut self, cx: &mut Context<Self>) {
        if let Some((lines, text)) = self.selection_parts() {
            cx.emit(ViewerEvent::SendToNote {
                path: self.path.clone(),
                lines,
                text,
            });
        }
    }

    /// "Copiar con ruta": the text plus `ruta:línea-línea`, ready to paste in a prompt.
    pub fn copy_selection_with_path(&mut self, cx: &mut Context<Self>) {
        if let Some((lines, text)) = self.selection_parts() {
            let payload = copy_with_path(self.root.as_deref(), &self.path, lines, &text);
            cx.write_to_clipboard(ClipboardItem::new_string(payload));
        }
    }

    /// "Buscar en el proyecto": the host searches the project for the selected text.
    pub fn search_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.sel.selected_text() {
            cx.emit(ViewerEvent::SearchText { text });
        }
    }

    /// Runs the jq-like filter over the document in the background. An empty filter shows the tree.
    pub fn run_query(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.trim().to_owned();
        let (Body::Tree(format), Some(doc)) = (self.body, self.doc.clone()) else {
            return;
        };
        if text.is_empty() {
            self.clear_query(cx);
            return;
        }
        self.query = QueryState::Running;
        self.query_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { viewer_svc::query_bytes(format, doc.raw_bytes(), &text) })
                .await;
            this.update(cx, |this, cx| {
                this.query = match result {
                    Ok(out) => QueryState::Ready(Box::new(out)),
                    Err(e) => QueryState::Failed(e),
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Back to the tree. Dropping the task cancels a filter still running.
    fn clear_query(&mut self, cx: &mut Context<Self>) {
        self.query = QueryState::Idle;
        self.query_task = None;
        cx.notify();
    }

    // ---- scrolling, go to line, find ---------------------------------------------------------

    /// First visible line of the code / diff body (0-based).
    pub fn top_line(&self) -> usize {
        let y = f32::from(self.scroll.0.borrow().base_handle.offset().y);
        ((-y).max(0.0) / ROW_H) as usize
    }

    /// Scrolls the code body to `line` (0-based) and centers it.
    pub fn goto_line(&mut self, line: usize, cx: &mut Context<Self>) {
        if self.body != Body::Code {
            if self.kind.is_some_and(|k| k.is_textual()) {
                self.set_body(Body::Code, cx);
            } else {
                return;
            }
        }
        self.scroll.scroll_to_item(line, ScrollStrategy::Center);
        cx.notify();
    }

    fn goto_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let total = self
            .doc
            .as_ref()
            .map_or(0, |d| d.line_count().max(d.estimated_line_count()));
        if let Some(target) = parse_goto(text, total) {
            self.goto_line(target.line, cx);
            self.goto_open = false;
        }
        cx.notify();
    }

    fn close_bars(&mut self, cx: &mut Context<Self>) {
        self.find_open = false;
        self.goto_open = false;
        cx.notify();
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.body != Body::Code || self.editing {
            return;
        }
        self.find_open = true;
        self.goto_open = false;
        self.find_field.read(cx).focus(window);
        cx.notify();
    }

    /// Opens the find bar with `query` already searched (used by "find in file" entry points).
    pub fn show_find(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.body != Body::Code || self.editing {
            return;
        }
        self.find_open = true;
        self.goto_open = false;
        self.find_field.update(cx, |f, cx| f.set_text(query, cx));
        self.find_field.read(cx).focus(window);
        self.run_find(query, cx);
    }

    fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing || self.doc.is_none() || !self.kind.is_some_and(|k| k.is_textual()) {
            return;
        }
        self.goto_open = true;
        self.find_open = false;
        self.goto_field.update(cx, |f, cx| f.set_text("", cx));
        self.goto_field.read(cx).focus(window);
        cx.notify();
    }

    fn run_find(&mut self, query: &str, cx: &mut Context<Self>) {
        use std::sync::atomic::Ordering;
        self.find_cancel.store(true, Ordering::Relaxed);
        self.find_cancel = new_cancel();
        self.find.set_query(query);
        cx.notify();
        let Some(doc) = self.doc.clone() else { return };
        if query.is_empty() {
            self.find_task = None;
            return;
        }
        let (q, cancel, from) = (query.to_owned(), self.find_cancel.clone(), self.top_line());
        self.find_task = Some(cx.spawn(async move |this, cx| {
            let q2 = q.clone();
            let (hits, capped) = cx
                .background_executor()
                .spawn(async move { search_document(&doc, &q2, &cancel) })
                .await;
            this.update(cx, |this, cx| {
                if this.find.query == q {
                    this.find.set_matches(hits, capped, from);
                    if let Some(line) = this.find.current_line() {
                        this.scroll.scroll_to_item(line, ScrollStrategy::Center);
                    }
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn step_find(&mut self, reverse: bool, cx: &mut Context<Self>) {
        let line = if reverse {
            self.find.prev_match()
        } else {
            self.find.next_match()
        };
        if let Some(line) = line {
            self.scroll.scroll_to_item(line, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn scroll_by_pages(&mut self, pages: f32, cx: &mut Context<Self>) {
        let st = self.scroll.0.borrow();
        let Some(item) = st.last_item_size else {
            return;
        };
        let (viewport, contents) = (f32::from(item.item.height), f32::from(item.contents.height));
        let y = f32::from(st.base_handle.offset().y);
        let target = (y - pages * viewport * 0.9).clamp(-(contents - viewport).max(0.0), 0.0);
        st.base_handle.set_offset(point(px(0.0), px(target)));
        drop(st);
        cx.notify();
    }

    fn scroll_to_edge(&mut self, bottom: bool, cx: &mut Context<Self>) {
        let st = self.scroll.0.borrow();
        let Some(item) = st.last_item_size else {
            return;
        };
        let max = (f32::from(item.contents.height) - f32::from(item.item.height)).max(0.0);
        st.base_handle
            .set_offset(point(px(0.0), px(if bottom { -max } else { 0.0 })));
        drop(st);
        cx.notify();
    }

    // ---- minimap interaction -----------------------------------------------------------------

    fn minimap_total(&self) -> usize {
        match (self.body, &self.diff, &self.doc) {
            (Body::Diff, DiffState::Ready(d), _) => {
                if self.diff_split {
                    d.split.len()
                } else {
                    d.unified.len()
                }
            }
            (Body::Code, _, Some(doc)) => doc.line_count().max(doc.estimated_line_count()),
            _ => 0,
        }
    }

    fn minimap_pointer(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let bounds: Bounds<Pixels> = self.mini.bounds.get();
        let total = self.minimap_total();
        if total == 0 {
            return;
        }
        let y = f32::from(position.y - bounds.origin.y);
        let row = row_at(y, f32::from(bounds.size.height), total);
        let st = self.scroll.0.borrow();
        let Some(item) = st.last_item_size else {
            return;
        };
        let (viewport, contents) = (f32::from(item.item.height), f32::from(item.contents.height));
        let target =
            (row as f32 * ROW_H - viewport / 2.0).clamp(0.0, (contents - viewport).max(0.0));
        st.base_handle.set_offset(point(px(0.0), px(-target)));
        drop(st);
        cx.notify();
    }

    // ---- row building (called from the virtual lists while painting) -------------------------

    fn code_rows(&self, range: std::ops::Range<usize>) -> Vec<AnyElement> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        if self.first_rows_at.get().is_none() {
            self.first_rows_at.set(Some(Instant::now()));
        }
        let lines = doc.lines(range.clone());
        let spans = doc.highlight_lines(range.clone());
        let total = doc.line_count().max(doc.estimated_line_count());
        let digits = total.max(1).to_string().len().max(3);
        let query = (!self.find.query.is_empty()).then_some(self.find.query.as_str());
        let current = self.find.current_line();
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let ix = range.start + i;
                let empty = Vec::new();
                let raw = spans.get(i).unwrap_or(&empty);
                let p = prepare_line(line, raw, MAX_LINE_BYTES);
                rows::code_row(
                    &self.theme,
                    ix + 1,
                    digits,
                    &p.text,
                    &p.spans,
                    query,
                    current == Some(ix),
                    Some((&self.sel, ix)),
                )
            })
            .collect()
    }

    // ---- painting pieces ---------------------------------------------------------------------

    fn chip(&self, text: impl Into<SharedString>) -> gpui::Div {
        let c = self.theme.colors;
        div()
            .flex_none()
            .h(px(22.0))
            .px(px(9.0))
            .flex()
            .items_center()
            .rounded(px(Radius::CONTROL))
            .bg(c.surface_3)
            .text_size(px(self.theme.typography.ui_size_sm))
            .text_color(c.muted)
            .child(text.into())
    }

    fn language_label(&self) -> SharedString {
        match self.kind {
            None => "...".into(),
            Some(FileKind::Binary) => "Binario".into(),
            Some(FileKind::TooLarge) => "Demasiado grande".into(),
            Some(FileKind::Svg) => "SVG".into(),
            Some(FileKind::Ndjson) => "NDJSON".into(),
            Some(FileKind::Image { format }) => format.name().into(),
            Some(k) => k.lang().map_or("Texto", |l| l.name()).into(),
        }
    }

    fn header(&self, this: &Entity<Self>, compact: bool) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let shown = display_path(self.root.as_deref(), &self.path);
        let crumbs = breadcrumb(&shown);
        let last = crumbs.len().saturating_sub(1);
        let mut crumb_row = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .overflow_hidden();
        // On narrow panes only the last two segments fit.
        let skip = if compact { last.saturating_sub(1) } else { 0 };
        for (i, seg) in crumbs.iter().enumerate().skip(skip) {
            if i > skip {
                crumb_row = crumb_row.child(icon(Icon::ChevronRight, 12.0, c.outline));
            }
            crumb_row = crumb_row.child(
                div()
                    .flex_none()
                    .text_size(px(ty.ui_size_lg))
                    .font_weight(if i == last {
                        gpui::FontWeight::MEDIUM
                    } else {
                        gpui::FontWeight::NORMAL
                    })
                    .text_color(if i == last { c.text } else { c.muted })
                    .child(SharedString::from(seg.clone())),
            );
        }

        let mut chips = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        chips = chips.child(self.chip(self.language_label()));
        if self.kind.is_some() {
            chips = chips.child(self.chip(format_bytes(self.size)));
        }
        if let Some((w, h)) = self.image_dims {
            chips = chips.child(self.chip(format!("{w} x {h}")));
        }
        if self.editing {
            let dirty = self.has_unsaved_changes();
            chips = chips.child(
                self.chip(if dirty { "● sin guardar" } else { "Editando" })
                    .text_color(if dirty { theme.colors.accent } else { theme.colors.muted }),
            );
        }
        if let (Some(doc), Some(k)) = (&self.doc, self.kind) {
            if k.is_textual() && self.body != Body::Diff && !self.editing {
                let n = doc.line_count().max(doc.estimated_line_count());
                let label = if doc.is_indexed() {
                    format!("{n} lineas")
                } else {
                    format!("~{n} lineas")
                };
                chips = chips.child(self.chip(label));
            }
            if doc.encoding() != viewer_svc::Encoding::Utf8 && k.is_textual() {
                chips = chips.child(self.chip(doc.encoding().label()));
            }
        }
        if self.body == Body::Diff {
            chips = chips.child(self.chip(format!("vs {}", self.base_label())));
            if let DiffState::Ready(d) = &self.diff {
                chips = chips
                    .child(
                        self.chip(format!("+{}", d.added))
                            .text_color(theme.colors.success),
                    )
                    .child(
                        self.chip(format!("-{}", d.removed))
                            .text_color(theme.colors.error),
                    );
            }
        }

        let mut actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .justify_end();
        if !self.editing
            && let Some(k) = self.kind
        {
            // Over the tree limit the Árbol side is gone: no toggle, the banner says why.
            if source_body(k).is_some() && !self.too_big_for_tree() {
                let on_source = self.body == source_body(k).unwrap_or(Body::Code);
                let t = this.clone();
                actions = actions.child(
                    SegmentedControl::new(
                        "viewer-source",
                        &theme,
                        [
                            Segment::new(rendered_label(k)),
                            Segment::new(source_label(k)),
                        ],
                    )
                    .selected(usize::from(on_source))
                    .on_change(move |ix, _, cx| {
                        let want_source = ix == 1;
                        t.update(cx, |v, cx| {
                            let is_source = v.body == source_body(k).unwrap_or(Body::Code);
                            if want_source != is_source {
                                v.toggle_source(cx);
                            }
                        });
                    }),
                );
            }
            if self.body == Body::Diff {
                let t = this.clone();
                actions = actions.child(
                    SegmentedControl::new("viewer-split", &theme, ["Unificado", "Lado a lado"])
                        .selected(usize::from(self.diff_split))
                        .on_change(move |ix, _, cx| {
                            t.update(cx, |v, cx| v.set_diff_split(ix == 1, cx));
                        }),
                );
            }
            if matches!(k, FileKind::Image { .. } | FileKind::Svg) && self.body == Body::Image {
                let t = this.clone();
                actions = actions.child(
                    SegmentedControl::new("viewer-zoom", &theme, ["Ajustar", "1:1"])
                        .selected(usize::from(!self.image_fit))
                        .on_change(move |ix, _, cx| {
                            t.update(cx, |v, cx| v.set_image_fit(ix == 0, cx));
                        }),
                );
            }
            if supports_diff(k) {
                let t = this.clone();
                actions = actions.child(
                    Pill::new("viewer-diff", &theme)
                        .icon(Icon::GitBranch)
                        .label(format!("Ver diff vs {}", self.base_label()))
                        .active(self.body == Body::Diff)
                        .on_click(move |_, _, cx| {
                            t.update(cx, |v, cx| v.toggle_diff(cx));
                        }),
                );
            }
        }
        if self.editing {
            let save = this.clone();
            let cancel = this.clone();
            actions = actions
                .child(
                    GhostButton::new("viewer-edit-save", &theme, "Guardar")
                        .icon(Icon::Check)
                        .on_click(move |_, window, cx| {
                            save.update(cx, |v, cx| {
                                v.save_edit(cx);
                                v.reclaim_focus(window);
                            });
                        }),
                )
                .child(
                    GhostButton::new("viewer-edit-cancel", &theme, "Cancelar").on_click(
                        move |_, window, cx| {
                            cancel.update(cx, |v, cx| {
                                v.request_close_edit(cx);
                                v.reclaim_focus(window);
                            });
                        },
                    ),
                );
        } else {
            if self.can_edit() {
                let t = this.clone();
                actions = actions.child(
                    GhostButton::new("viewer-edit", &theme, "Editar").on_click(
                        move |_, window, cx| {
                            t.update(cx, |v, cx| v.start_edit(window, cx));
                        },
                    ),
                );
            }
            let t = this.clone();
            actions = actions.child(
                GhostButton::new("viewer-editor", &theme, "Abrir en editor").on_click(
                    move |_, _, cx| {
                        t.update(cx, |v, cx| {
                            let line = (v.body == Body::Code).then(|| v.top_line() + 1);
                            cx.emit(ViewerEvent::OpenInEditor {
                                path: v.path.clone(),
                                line,
                            });
                        });
                    },
                ),
            );
        }
        // "⋯": the file in the browser, its Markdown preview, "Abrir con" and the default app.
        let t = this.clone();
        let toggle = this.clone();
        let dismiss = this.clone();
        let more = IconButton::new("viewer-more", &theme, Icon::Dots).on_click(move |_, _, cx| {
            toggle.update(cx, |v, cx| {
                v.more_open = !v.more_open;
                cx.notify();
            });
        });
        actions = actions.child(
            Menu::new("viewer-more-menu", &theme)
                .open(self.more_open)
                .on_dismiss(move |_, cx| {
                    dismiss.update(cx, |v, cx| {
                        v.more_open = false;
                        cx.notify();
                    });
                })
                .trigger(more)
                .items(file_menu_items(&self.path, theme, &t)),
        );

        div()
            .flex_none()
            .px(px(16.0))
            .pt(px(12.0))
            .pb(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .bg(c.surface_1)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(crumb_row),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(chips)
                    .child(actions),
            )
            .into_any_element()
    }

    /// JSON / NDJSON / TOML / YAML over the tree limit: opened as text, and this says why.
    fn too_big_for_tree(&self) -> bool {
        matches!(
            self.kind,
            Some(FileKind::Json | FileKind::Ndjson | FileKind::Toml | FileKind::Yaml)
        ) && !tree_allowed(self.size)
    }

    fn size_banner(&self) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        div()
            .flex_none()
            .mx(px(12.0))
            .mt(px(8.0))
            .px(px(12.0))
            .py(px(4.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::PILL))
            .bg(c.surface_1)
            .text_size(px(theme.typography.ui_size_sm))
            .text_color(c.muted)
            .child(icon(Icon::Alert, 14.0, c.outline))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(format!(
                        "Archivo de {} (el límite para el árbol es 20 MB): solo texto, sin árbol ni filtro.",
                        format_bytes(self.size)
                    ))),
            )
            .into_any_element()
    }

    fn banner(&self, this: &Entity<Self>) -> Option<AnyElement> {
        if self.too_big_for_tree() {
            return Some(self.size_banner());
        }
        let hint = self.plugin_hint()?;
        let theme = self.theme;
        let c = theme.colors;
        let t = this.clone();
        let id = hint.id.clone();
        Some(
            div()
                .flex_none()
                .mx(px(12.0))
                .mt(px(8.0))
                .px(px(12.0))
                .py(px(4.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .rounded(px(Radius::PILL))
                .bg(c.surface_1)
                .text_size(px(theme.typography.ui_size_sm))
                .text_color(if hint.failed { c.error } else { c.muted })
                .child(icon(
                    Icon::Alert,
                    14.0,
                    if hint.failed { c.error } else { c.outline },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(SharedString::from(hint.message)),
                )
                .child(
                    GhostButton::new(
                        "viewer-install-grammar",
                        &theme,
                        if hint.failed {
                            "Reinstalar"
                        } else {
                            "Instalar"
                        },
                    )
                    .on_click(move |_, _, cx| {
                        let id = id.clone();
                        t.update(cx, |_, cx| cx.emit(ViewerEvent::InstallGrammar { id }));
                    }),
                )
                .into_any_element(),
        )
    }

    /// The floating actions of a text selection (code or rendered Markdown): send to the agent /
    /// to a note, copy with its `path:line`, search the project. A popover, so the 1 px
    /// `outline_soft` edge is allowed.
    fn selection_bar(&self, this: &Entity<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        // The code body knows its lines without touching the document; a rendered body would have
        // to scan the source every frame, so its chip just says "Selección".
        let lines = match self.body {
            Body::Code | Body::Diff => self
                .sel
                .selection()
                .map(|s| crate::selection_actions::line_span(line_range(s)))
                .unwrap_or_default(),
            _ => "Selección".to_owned(),
        };
        let (t1, t2, t3, t4) = (this.clone(), this.clone(), this.clone(), this.clone());
        div()
            .absolute()
            .bottom(px(16.0))
            .left(px(0.0))
            .right(px(0.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .p(px(4.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_2)
                    .border_1()
                    .border_color(c.outline_soft)
                    .child(
                        div()
                            .flex_none()
                            .px(px(8.0))
                            .text_size(px(theme.typography.ui_size_sm))
                            .text_color(c.muted)
                            .child(SharedString::from(lines)),
                    )
                    .child(
                        GhostButton::new("sel-send-agent", &theme, "Enviar al agente")
                            .icon(Icon::Send)
                            .on_click(move |_, _, cx| {
                                t1.update(cx, |v, cx| v.send_selection_to_agent(cx));
                            }),
                    )
                    .child(
                        GhostButton::new("sel-send-note", &theme, "Enviar a nota")
                            .icon(Icon::Note)
                            .on_click(move |_, _, cx| {
                                t2.update(cx, |v, cx| v.send_selection_to_note(cx));
                            }),
                    )
                    .child(
                        GhostButton::new("sel-copy-path", &theme, "Copiar con ruta")
                            .icon(Icon::Copy)
                            .on_click(move |_, _, cx| {
                                t3.update(cx, |v, cx| v.copy_selection_with_path(cx));
                            }),
                    )
                    .child(
                        GhostButton::new("sel-search", &theme, "Buscar en el proyecto")
                            .icon(Icon::Search)
                            .on_click(move |_, _, cx| {
                                t4.update(cx, |v, cx| v.search_selection(cx));
                            }),
                    ),
            )
            .into_any_element()
    }

    /// The floating find / go-to-line bar (a popover: the one place a 1 px `outline_soft` is allowed).
    fn bar(&self, this: &Entity<Self>) -> Option<AnyElement> {
        let theme = self.theme;
        let c = theme.colors;
        let (field, status, find) = if self.find_open {
            (self.find_field.clone(), self.find.status(), true)
        } else if self.goto_open {
            (self.goto_field.clone(), String::new(), false)
        } else {
            return None;
        };
        let mut row = div()
            .absolute()
            .top(px(8.0))
            .right(px(16.0))
            .w(px(if find { 380.0 } else { 300.0 }))
            .max_w_full()
            .h(px(40.0))
            .px(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_2)
            .border_1()
            .border_color(c.outline_soft)
            .child(icon(
                if find {
                    Icon::Search
                } else {
                    Icon::ChevronRight
                },
                14.0,
                c.muted,
            ))
            .child(field);
        if find {
            let (t1, t2, t3) = (this.clone(), this.clone(), this.clone());
            row = row
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme.typography.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(status)),
                )
                .child(
                    GhostButton::new("find-prev", &theme, "Ant.").on_click(move |_, _, cx| {
                        t1.update(cx, |v, cx| v.step_find(true, cx));
                    }),
                )
                .child(
                    GhostButton::new("find-next", &theme, "Sig.").on_click(move |_, _, cx| {
                        t2.update(cx, |v, cx| v.step_find(false, cx));
                    }),
                )
                .child(
                    ui_kit::IconButton::new("find-close", &theme, Icon::Close)
                        .size(28.0)
                        .icon_size(12.0)
                        .on_click(move |_, _, cx| {
                            t3.update(cx, |v, cx| v.close_bars(cx));
                        }),
                );
        }
        Some(row.into_any_element())
    }

    fn message_view(&self, icon_kind: Icon, text: impl Into<SharedString>) -> AnyElement {
        let c = self.theme.colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .text_size(px(self.theme.typography.ui_size_md))
            .text_color(c.muted)
            .child(icon(icon_kind, 16.0, c.outline))
            .child(text.into())
            .into_any_element()
    }

    fn loading_view(&self) -> AnyElement {
        let c = self.theme.colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .text_size(px(self.theme.typography.ui_size_md))
            .text_color(c.muted)
            .child(Spinner::new(c.accent))
            .child("Abriendo...")
            .into_any_element()
    }

    // ---- bodies ------------------------------------------------------------------------------

    fn code_body(&self, this: &Entity<Self>) -> AnyElement {
        let Some(doc) = &self.doc else {
            return div().into_any_element();
        };
        let total = doc.line_count().max(doc.estimated_line_count());
        if total == 0 || doc.is_empty() {
            return self.message_view(Icon::Files, "Archivo vacio");
        }
        let t = this.clone();
        self.sel
            .set_source(std::rc::Rc::new(crate::selection::DocLines::new(
                doc.clone(),
            )));
        let list = VirtualList::new("viewer-code", total, ROW_H, move |range, _, cx| {
            t.read(cx).code_rows(range)
        })
        .track_scroll(self.scroll.clone())
        .size_full()
        .py(px(6.0));
        self.sel
            .container("viewer-code-sel", &self.theme)
            .size_full()
            .child(list)
            .into_any_element()
    }

    fn diff_body(&self) -> AnyElement {
        let theme = self.theme;
        match &self.diff {
            DiffState::Idle | DiffState::Loading => self.loading_view(),
            DiffState::Failed(e) => self.message_view(Icon::Alert, e.clone()),
            DiffState::Ready(d) => {
                if d.hunks == 0 {
                    return self.message_view(
                        Icon::Check,
                        format!("Sin cambios respecto a {}", self.base_label()),
                    );
                }
                let digits = d.digits;
                if self.diff_split {
                    let rows = d.split.clone();
                    VirtualList::new(
                        "viewer-diff-split",
                        rows.len(),
                        ROW_H,
                        move |range, _, _| {
                            range
                                .filter_map(|i| rows.get(i))
                                .map(|r| match r {
                                    SplitRow::Hunk(h) => rows::hunk_row(&theme, h),
                                    SplitRow::Pair { left, right } => rows::split_row(
                                        &theme,
                                        left.as_ref(),
                                        right.as_ref(),
                                        digits,
                                    ),
                                })
                                .collect()
                        },
                    )
                    .track_scroll(self.scroll.clone())
                    .size_full()
                    .into_any_element()
                } else {
                    let rows = d.unified.clone();
                    VirtualList::new("viewer-diff", rows.len(), ROW_H, move |range, _, _| {
                        range
                            .filter_map(|i| rows.get(i))
                            .map(|r| match r {
                                UnifiedRow::Hunk(h) => rows::hunk_row(&theme, h),
                                UnifiedRow::Line(l) => rows::unified_row(&theme, l, digits),
                            })
                            .collect()
                    })
                    .track_scroll(self.scroll.clone())
                    .size_full()
                    .into_any_element()
                }
            }
        }
    }

    fn markdown_body(&self) -> AnyElement {
        let theme = self.theme;
        let (Some(blocks), Some(plan), Some(segments), Some(list_state)) = (
            self.md.blocks.clone(),
            self.md.plan.clone(),
            self.md.segments.clone(),
            self.md.list.clone(),
        ) else {
            return self.loading_view();
        };
        let base_dir = self.path.parent().map(Path::to_path_buf);
        let group = self.sel.clone();
        // The copy source is the whole document; the list only paints the visible blocks.
        group.set_source(segments);
        let highlights = self.md.highlights.clone();
        let body = list(
            list_state,
            move |ix, _, _| {
                let Some(block) = blocks.get(ix) else {
                    return div().into_any_element();
                };
                let render = MdRender::new(theme, base_dir.clone(), highlights.as_ref())
                    .with_group(group.clone())
                    .for_block(&plan, ix, ix.wrapping_mul(1 << 16));
                // A list row is laid out as a root: wrap the block in a full-width flex column so
                // flex-root blocks (lists, tables, code) stretch to the viewport instead of
                // shrinking/growing to their max-content width.
                md_view::block_row(block, &render)
            },
        )
        .size_full();
        self.sel
            .container("viewer-md-sel", &theme)
            .size_full()
            .child(
                div()
                    .size_full()
                    .px(px(32.0))
                    .py(px(20.0))
                    .font_family(theme.typography.ui_family)
                    .text_color(theme.colors.text)
                    .child(body),
            )
            .into_any_element()
    }

    /// The tree body: toolbar (filter, levels, copy), the selected row's path, then either the
    /// tree or the filter's results.
    fn data_body(&self, this: &Entity<Self>) -> AnyElement {
        if !matches!(self.data, DataState::Ready(_)) {
            return self.tree_body(this);
        }
        let mut col = div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(self.tree_toolbar(this));
        if let Some(line) = self.selected_path_line() {
            col = col.child(line);
        }
        match self.query {
            QueryState::Idle => col
                .child(div().flex_1().min_h_0().child(self.tree_body(this)))
                .into_any_element(),
            _ => col
                .child(div().flex_1().min_h_0().child(self.query_body(this)))
                .into_any_element(),
        }
    }

    fn tree_toolbar(&self, this: &Entity<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let has_selection = self.tree_selected.is_some();
        let level_ix = self.tree_level.clamp(1, TREE_LEVELS.len()) - 1;
        let (t_level, t_expand, t_collapse) = (this.clone(), this.clone(), this.clone());
        let (t_path, t_value) = (this.clone(), this.clone());
        div()
            .flex_none()
            .w_full()
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.0))
                    .h(px(28.0))
                    .px(px(8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(Radius::SM))
                    .bg(c.surface_2)
                    .child(icon(Icon::Search, 12.0, c.muted))
                    .child(self.tree_field.clone()),
            )
            .child(
                SegmentedControl::new("viewer-tree-level", &theme, TREE_LEVELS)
                    .selected(level_ix)
                    .on_change(move |ix, _, cx| {
                        t_level.update(cx, |v, cx| v.set_tree_level(ix + 1, cx));
                    }),
            )
            .child(
                GhostButton::new("viewer-tree-expand", &theme, "Expandir").on_click(
                    move |_, _, cx| {
                        t_expand.update(cx, |v, cx| v.expand_tree_all(cx));
                    },
                ),
            )
            .child(
                GhostButton::new("viewer-tree-collapse", &theme, "Plegar").on_click(
                    move |_, _, cx| {
                        t_collapse.update(cx, |v, cx| v.collapse_tree_all(cx));
                    },
                ),
            )
            .child(
                GhostButton::new("viewer-tree-copy-path", &theme, "Copiar ruta")
                    .disabled(!has_selection)
                    .on_click(move |_, _, cx| {
                        t_path.update(cx, |v, cx| v.copy_tree_path(cx));
                    }),
            )
            .child(
                GhostButton::new("viewer-tree-copy-value", &theme, "Copiar valor")
                    .disabled(!has_selection)
                    .on_click(move |_, _, cx| {
                        t_value.update(cx, |v, cx| v.copy_tree_value(cx));
                    }),
            )
            .into_any_element()
    }

    /// The selected row's path, one line under the toolbar (ellipsized, so it never leaves its box).
    fn selected_path_line(&self) -> Option<AnyElement> {
        let (DataState::Ready(t), Some(p)) = (&self.data, &self.tree_selected) else {
            return None;
        };
        let theme = self.theme;
        Some(
            div()
                .flex_none()
                .w_full()
                .min_w_0()
                .px(px(12.0))
                .py(px(4.0))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .font_family(theme.typography.mono_family)
                .text_size(px(theme.typography.mono_size))
                .text_color(theme.colors.muted)
                .child(SharedString::from(t.path_text(p)))
                .into_any_element(),
        )
    }

    /// The filter's results: a summary line, then one row per match (path and value preview).
    /// A click copies the path.
    fn query_body(&self, this: &Entity<Self>) -> AnyElement {
        let theme = self.theme;
        match &self.query {
            QueryState::Idle => self.tree_body(this),
            QueryState::Running => self.loading_view(),
            QueryState::Failed(e) => {
                self.message_view(Icon::Alert, format!("Filtro no válido: {e}"))
            }
            QueryState::Ready(out) if out.hits.is_empty() => {
                self.message_view(Icon::Search, "Ningún valor cumple el filtro")
            }
            QueryState::Ready(out) => {
                let n = out.hits.len();
                let summary = if out.total > n {
                    format!("{} resultados; se muestran los primeros {n}", out.total)
                } else {
                    format!("{} resultados", out.total)
                };
                let this = this.clone();
                let list = VirtualList::new("viewer-query", n, DATA_ROW_H, move |range, _, cx| {
                    let me = this.read(cx);
                    let QueryState::Ready(out) = &me.query else {
                        return Vec::new();
                    };
                    let theme = me.theme;
                    range
                        .filter_map(|i| out.hits.get(i).map(|h| (i, h.clone())))
                        .map(|(i, hit): (usize, QueryHit)| {
                            let path = hit.path.clone();
                            rows::query_row(&theme, &hit)
                                .id(SharedString::from(format!("query-row-{i}")))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.colors.surface_1))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                                })
                                .into_any_element()
                        })
                        .collect()
                })
                .track_scroll(self.query_scroll.clone())
                .size_full()
                .py(px(8.0));
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .child(
                        div()
                            .flex_none()
                            .px(px(12.0))
                            .py(px(4.0))
                            .text_size(px(theme.typography.ui_size_sm))
                            .text_color(theme.colors.muted)
                            .whitespace_nowrap()
                            .child(SharedString::from(summary)),
                    )
                    .child(div().flex_1().min_h_0().child(list))
                    .into_any_element()
            }
        }
    }

    fn tree_body(&self, this: &Entity<Self>) -> AnyElement {
        let theme = self.theme;
        match &self.data {
            DataState::Idle | DataState::Loading => self.loading_view(),
            DataState::Failed(e) => {
                let source = source_body(self.kind.unwrap_or(FileKind::Binary)).is_some();
                self.message_view(
                    Icon::Alert,
                    format!(
                        "No se pudo leer como arbol: {e}{}",
                        if source {
                            " (usa Fuente para ver el texto)"
                        } else {
                            ""
                        }
                    ),
                )
            }
            DataState::Ready(t) => {
                let n = t.len();
                let this = this.clone();
                VirtualList::new("viewer-data", n, DATA_ROW_H, move |range, _, cx| {
                    let me = this.read(cx);
                    let DataState::Ready(t) = &me.data else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|i| t.rows().get(i).map(|r| (i, r.clone())))
                        .map(|(_, row)| {
                            let path = row.path.clone();
                            // A row is its path in the document ("0.2.1"), plus the "more" marker.
                            let path_key = format!(
                                "{}{}",
                                path.iter()
                                    .map(usize::to_string)
                                    .collect::<Vec<_>>()
                                    .join("."),
                                if row.more.is_some() { "+" } else { "" }
                            );
                            let more = row.more.is_some();
                            let expandable = row.expandable;
                            let handle = this.clone();
                            let selected = me.tree_selected.as_deref() == Some(path.as_slice());
                            rows::data_row(&theme, &row)
                                .id(SharedString::from(format!("data-row-{}", path_key)))
                                .when(expandable || more, |d| d.cursor_pointer())
                                .hover(|s| s.bg(theme.colors.surface_1))
                                .when(selected, |d| d.bg(theme.colors.surface_2))
                                .on_click(move |_, _, cx| {
                                    let path = path.clone();
                                    handle.update(cx, |v, cx| {
                                        if !more {
                                            v.tree_selected = Some(path.clone());
                                            cx.notify();
                                        }
                                        if more {
                                            v.more_data(&path, cx);
                                        } else if expandable {
                                            v.toggle_data(&path, cx);
                                        }
                                    });
                                })
                                .into_any_element()
                        })
                        .collect()
                })
                .track_scroll(self.data_scroll.clone())
                .size_full()
                .py(px(8.0))
                .into_any_element()
            }
        }
    }

    fn image_body(&self) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let checker = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                paint_checker(bounds, window, c.surface_1, c.surface_3, 10.0)
            },
        )
        .absolute()
        .size_full();
        let content: AnyElement = if self.image_fit {
            div()
                .absolute()
                .size_full()
                .p(px(20.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(self.path.clone())
                        .max_w_full()
                        .max_h_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element()
        } else {
            let mut image = img(self.path.clone())
                .object_fit(ObjectFit::None)
                .flex_none();
            if let Some((w, h)) = self.image_dims {
                image = image.w(px(w as f32)).h(px(h as f32));
            }
            ScrollArea::new("viewer-image-scroll", &theme)
                .axis(ScrollAxis::Both)
                .absolute()
                .size_full()
                .child(div().p(px(20.0)).child(image))
                .into_any_element()
        };
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(checker)
            .child(content)
            .into_any_element()
    }

    fn hex_body(&self) -> AnyElement {
        let Some(doc) = self.doc.clone() else {
            return div().into_any_element();
        };
        let len = usize::try_from(doc.len()).unwrap_or(usize::MAX);
        let total_rows = len.div_ceil(viewer_svc::HEX_ROW);
        let n = total_rows.min(MAX_HEX_ROWS);
        if n == 0 {
            return self.message_view(Icon::Files, "Archivo vacio");
        }
        let theme = self.theme;
        let note = match self.kind {
            Some(FileKind::TooLarge) => {
                format!(
                    "Archivo demasiado grande ({}): solo vista hex",
                    format_bytes(self.size)
                )
            }
            _ => format!("Archivo binario ({}): vista hex", format_bytes(self.size)),
        };
        let c = theme.colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .mx(px(12.0))
                    .mt(px(8.0))
                    .mb(px(4.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(Radius::PILL))
                    .bg(c.surface_1)
                    .text_size(px(theme.typography.ui_size_sm))
                    .text_color(c.muted)
                    .child(SharedString::from(note)),
            )
            .child(
                VirtualList::new("viewer-hex", n, ROW_H, move |range, _, _| {
                    let start = range.start * viewer_svc::HEX_ROW;
                    let count = range.len() * viewer_svc::HEX_ROW;
                    doc.hex_preview(start as u64, count)
                        .iter()
                        .map(|l| rows::hex_row(&theme, l))
                        .collect()
                })
                .track_scroll(self.scroll.clone())
                .flex_1()
                .py(px(4.0)),
            )
            .into_any_element()
    }

    fn minimap_source(&self) -> Option<MinimapSource> {
        match (self.body, &self.diff, &self.doc) {
            (Body::Code, _, Some(doc)) => Some(MinimapSource::Doc(doc.clone())),
            (Body::Diff, DiffState::Ready(d), _) if d.hunks > 0 => {
                let m = if self.diff_split {
                    &d.split_mini
                } else {
                    &d.unified_mini
                };
                Some(MinimapSource::Rows {
                    lens: m.lens.clone(),
                    changed: m.changed.clone(),
                })
            }
            _ => None,
        }
    }

    /// The inline question the editor shows before saving or discarding.
    fn edit_prompt_bar(&self, this: &Entity<Self>) -> AnyElement {
        let Some(prompt) = self.edit_prompt else {
            return div().into_any_element();
        };
        let theme = self.theme;
        let c = theme.colors;
        let (message, primary) = match prompt {
            EditPrompt::Discard => ("Hay cambios sin guardar.", "Descartar cambios"),
            EditPrompt::DiskChanged => ("El archivo cambió en disco.", "Sobrescribir"),
        };
        let secondary = match prompt {
            EditPrompt::Discard => "Seguir editando",
            EditPrompt::DiskChanged => "Cancelar",
        };
        let t1 = this.clone();
        let t2 = this.clone();
        div()
            .flex_none()
            .mx(px(12.0))
            .mt(px(8.0))
            .px(px(12.0))
            .py(px(6.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .rounded(px(Radius::SM))
            .bg(c.surface_2)
            .border_1()
            .border_color(c.outline_soft)
            .text_size(px(theme.typography.ui_size_sm))
            .text_color(c.text)
            .child(icon(Icon::Alert, 14.0, c.outline))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(message)),
            )
            .child(
                GhostButton::new("viewer-edit-primary", &theme, primary).on_click(
                    move |_, window, cx| {
                        t1.update(cx, |v, cx| {
                            match prompt {
                                EditPrompt::Discard => v.exit_edit(cx),
                                EditPrompt::DiskChanged => v.overwrite_edit(cx),
                            }
                            v.reclaim_focus(window);
                        });
                    },
                ),
            )
            .child(
                GhostButton::new("viewer-edit-secondary", &theme, secondary).on_click(
                    move |_, window, cx| {
                        t2.update(cx, |v, cx| {
                            v.edit_prompt = None;
                            v.edit_field.read(cx).focus(window);
                            cx.notify();
                        });
                    },
                ),
            )
            .into_any_element()
    }

    /// The editor body: the inline prompt (when any), then the mono text area.
    fn edit_body(&self, this: &Entity<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let t_save = this.clone();
        let t_tab = this.clone();
        let t_outdent = this.clone();
        let t_close = this.clone();
        div()
            .key_context(EDIT_CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(c.surface_0)
            .on_action(move |_: &SaveEdit, window, cx| {
                t_save.update(cx, |v, cx| {
                    v.save_edit(cx);
                    v.reclaim_focus(window);
                });
            })
            .on_action(move |_: &InsertTab, _, cx| {
                t_tab.update(cx, |v, cx| v.insert_tab(cx));
            })
            .on_action(move |_: &OutdentTab, _, cx| {
                t_outdent.update(cx, |v, cx| v.outdent(cx));
            })
            .on_action(move |_: &CloseEdit, window, cx| {
                t_close.update(cx, |v, cx| {
                    v.request_close_edit(cx);
                    v.reclaim_focus(window);
                });
            })
            .children(
                self.edit_prompt
                    .is_some()
                    .then(|| self.edit_prompt_bar(this)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(16.0))
                    .py(px(8.0))
                    .overflow_hidden()
                    .child(self.edit_field.clone()),
            )
            .into_any_element()
    }

    fn body_view(&self, this: &Entity<Self>) -> AnyElement {
        if self.editing {
            return self.edit_body(this);
        }
        match self.body {
            Body::Code => self.code_body(this),
            Body::Diff => self.diff_body(),
            Body::Markdown => self.markdown_body(),
            Body::Tree(_) => self.data_body(this),
            Body::Image => self.image_body(),
            Body::Hex => self.hex_body(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pure-ish helpers
// ---------------------------------------------------------------------------------------------

fn build_diff(hunks: &[Hunk]) -> DiffData {
    let unified = diff_rows::unified_rows(hunks);
    let split = diff_rows::split_rows(hunks);
    let (ulens, uchanged) = diff_rows::unified_minimap_source(&unified);
    let (slens, schanged) = diff_rows::split_minimap_source(&split);
    let (added, removed) = diff_rows::totals(hunks);
    DiffData {
        added,
        removed,
        digits: diff_rows::gutter_digits(hunks),
        hunks: hunks.len(),
        unified: Rc::new(unified),
        split: Rc::new(split),
        unified_mini: MiniRows {
            lens: Rc::new(ulens),
            changed: Rc::new(uchanged),
        },
        split_mini: MiniRows {
            lens: Rc::new(slens),
            changed: Rc::new(schanged),
        },
    }
}

/// Number of cells of the "dark" tone in a `w` x `h` checkerboard of `cell`-px squares (the
/// light tone is the background, so only these are painted).
pub fn checker_dark_cells(w: f32, h: f32, cell: f32) -> usize {
    if cell <= 0.0 || w <= 0.0 || h <= 0.0 {
        return 0;
    }
    let (cols, rows) = ((w / cell).ceil() as usize, (h / cell).ceil() as usize);
    (cols * rows) / 2
}

/// The dither checkerboard behind images: one fill for the light tone, one quad per dark cell.
fn paint_checker(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    light: theme::Rgba,
    dark: theme::Rgba,
    cell: f32,
) {
    window.paint_quad(fill(bounds, light));
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let (cols, rows) = ((w / cell).ceil() as usize, (h / cell).ceil() as usize);
    for r in 0..rows {
        for col in 0..cols {
            if (r + col) % 2 == 1 {
                let x = bounds.origin.x + px(col as f32 * cell);
                let y = bounds.origin.y + px(r as f32 * cell);
                let cw = px(cell).min(bounds.size.width - px(col as f32 * cell));
                let ch = px(cell).min(bounds.size.height - px(r as f32 * cell));
                window.paint_quad(fill(Bounds::new(point(x, y), size(cw, ch)), dark));
            }
        }
    }
}

impl Render for FileViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let c = theme.colors;
        let this = cx.entity();
        // The width of this pane's zone (a sidebar or a right panel make it narrower than the window).
        let zone_w = self
            .measured
            .width()
            .unwrap_or_else(|| f32::from(window.viewport_size().width));

        let body: AnyElement = match &self.load {
            Load::Loading => self.loading_view(),
            Load::Failed(e) => self.message_view(Icon::Alert, e.clone()),
            Load::Ready => {
                let inner = self.body_view(&this);
                let capped = match reading_cap(zone_w, self.body) {
                    Some(cap) => div()
                        .size_full()
                        .flex()
                        .justify_center()
                        .child(div().w_full().max_w(px(cap)).h_full().child(inner))
                        .into_any_element(),
                    None => inner,
                };
                let mini = (!self.editing && has_minimap(self.body))
                    .then(|| self.minimap_source())
                    .flatten();
                match mini {
                    Some(source) => {
                        let scroll = self.scroll.clone();
                        let strip =
                            minimap_el(theme, source, scroll, ROW_H, &self.mini, self.mini_gen);
                        div()
                            .size_full()
                            .flex()
                            .flex_row()
                            .child(div().flex_1().min_w_0().h_full().child(capped))
                            .child(
                                div()
                                    .id("viewer-minimap")
                                    .flex_none()
                                    .w(px(STRIP_W))
                                    .h_full()
                                    .py(px(6.0))
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                            this.mini_drag = true;
                                            this.minimap_pointer(e.position, cx);
                                        }),
                                    )
                                    .on_mouse_move(cx.listener(
                                        |this, e: &MouseMoveEvent, _, cx| {
                                            if this.mini_drag && e.dragging() {
                                                this.minimap_pointer(e.position, cx);
                                            }
                                        },
                                    ))
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseUpEvent, _, _| {
                                            this.mini_drag = false
                                        }),
                                    )
                                    .on_mouse_up_out(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseUpEvent, _, _| {
                                            this.mini_drag = false
                                        }),
                                    )
                                    .child(strip),
                            )
                            .into_any_element()
                    }
                    None => capped,
                }
            }
        };

        let compact = self.measured.narrow(window);
        div()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &OpenFind, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &OpenGoto, window, cx| this.open_goto(window, cx)))
            .on_action(cx.listener(|this, _: &CloseBars, _, cx| this.close_bars(cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.step_find(false, cx)))
            .on_action(cx.listener(|this, _: &FindPrev, _, cx| this.step_find(true, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.scroll_by_pages(1.0, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.scroll_by_pages(-1.0, cx)))
            .on_action(cx.listener(|this, _: &ScrollTop, _, cx| this.scroll_to_edge(false, cx)))
            .on_action(cx.listener(|this, _: &ScrollBottom, _, cx| this.scroll_to_edge(true, cx)))
            .on_mouse_down(
                MouseButton::Left,
                // A press on selectable text keeps the focus the text just took (Ctrl+C / Ctrl+A).
                cx.listener(|this, _: &MouseDownEvent, window, _| {
                    if !this.sel.focus_handle().is_focused(window) {
                        window.focus(&this.focus)
                    }
                }),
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
            .child(self.header(&this, compact))
            .children(self.banner(&this))
            .child(div().flex_1().min_h_0().child(body))
            .children(
                (matches!(self.body, Body::Code | Body::Markdown)
                    && self.sel.has_selection()
                    && !self.editing)
                    .then(|| self.selection_bar(&this)),
            )
            .children(self.bar(&this))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::fs;

    fn open(cx: &mut TestAppContext, path: &Path, cfg: ViewerConfig) -> Entity<FileViewer> {
        let path = path.to_path_buf();
        let v = cx.update(|cx| cx.new(|cx| FileViewer::new(path, cfg, Theme::dark(), cx)));
        cx.executor().run_until_parked();
        v
    }

    fn numbered(dir: &Path, name: &str, n: usize) -> PathBuf {
        let p = dir.join(name);
        let body: String = (1..=n)
            .map(|i| {
                if i % 100 == 0 {
                    format!("needle {i}\n")
                } else {
                    format!("line {i}\n")
                }
            })
            .collect();
        fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn checker_cell_count() {
        assert_eq!(checker_dark_cells(100.0, 100.0, 10.0), 50);
        assert_eq!(checker_dark_cells(0.0, 100.0, 10.0), 0);
        assert_eq!(checker_dark_cells(100.0, 100.0, 0.0), 0);
        // partial cells at the edge still count as cells
        assert_eq!(checker_dark_cells(25.0, 10.0, 10.0), 1);
    }

    #[test]
    fn default_config_compares_against_head() {
        let c = ViewerConfig::default();
        assert_eq!(c.diff_base, GitBase::Head);
        assert!(!c.open_in_diff);
        assert!(c.line.is_none());
    }

    #[gpui::test]
    async fn text_opens_as_code_and_goes_to_a_line(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = numbered(dir.path(), "a.txt", 1_000);
        let v = open(cx, &path, ViewerConfig::default());
        v.read_with(cx, |v, _| {
            assert!(!v.is_loading());
            assert_eq!(v.body(), Body::Code);
            let doc = v.document().unwrap();
            doc.wait_indexed();
            assert_eq!(doc.line_count(), 1_000);
        });
        v.update(cx, |v, cx| v.goto_text("250", cx));
        let target = v.read_with(cx, |v, _| {
            v.scroll
                .0
                .borrow()
                .deferred_scroll_to_item
                .map(|d| d.item_index)
        });
        assert_eq!(target, Some(249));
        // past the end clamps to the last line
        v.update(cx, |v, cx| v.goto_text("99999", cx));
        let target = v.read_with(cx, |v, _| {
            v.scroll
                .0
                .borrow()
                .deferred_scroll_to_item
                .map(|d| d.item_index)
        });
        assert_eq!(target, Some(999));
    }

    #[gpui::test]
    async fn find_collects_matching_lines_and_steps(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = numbered(dir.path(), "a.txt", 1_000);
        let v = open(cx, &path, ViewerConfig::default());
        v.update(cx, |v, cx| v.run_find("NEEDLE", cx));
        cx.executor().run_until_parked();
        v.read_with(cx, |v, _| {
            assert_eq!(v.find_state().matches.len(), 10);
            assert_eq!(v.find_state().current_line(), Some(99));
            assert_eq!(v.find_state().status(), "1 / 10");
        });
        v.update(cx, |v, cx| v.step_find(false, cx));
        assert_eq!(
            v.read_with(cx, |v, _| v.find_state().current_line()),
            Some(199)
        );
        v.update(cx, |v, cx| v.step_find(true, cx));
        v.update(cx, |v, cx| v.step_find(true, cx));
        assert_eq!(
            v.read_with(cx, |v, _| v.find_state().current_line()),
            Some(999),
            "wraps backwards"
        );
        v.update(cx, |v, cx| v.run_find("zzz-not-there", cx));
        cx.executor().run_until_parked();
        assert_eq!(
            v.read_with(cx, |v, _| v.find_state().status()),
            "sin resultados"
        );
    }

    /// A viewer in a (test) window, focused, with the viewer's and the kit's key bindings.
    fn window_viewer<'a>(
        cx: &'a mut TestAppContext,
        path: &Path,
    ) -> (Entity<FileViewer>, &'a mut gpui::VisualTestContext) {
        cx.update(bind_keys);
        let path = path.to_path_buf();
        let (v, vcx) = ui_kit::testing::open_window(cx, move |_, cx| {
            FileViewer::new(path, ViewerConfig::default(), Theme::dark(), cx)
        });
        vcx.run_until_parked();
        v.update_in(vcx, |v, window, _| window.focus(&v.focus));
        (v, vcx)
    }

    #[gpui::test]
    async fn find_bar_keys_enter_next_shift_enter_previous_escape_closes(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};
        let dir = tempfile::tempdir().unwrap();
        let path = numbered(dir.path(), "a.txt", 1_000);
        let (v, vcx) = window_viewer(cx, &path);

        press(vcx, "ctrl-f");
        assert!(
            v.read_with(vcx, |v, _| v.find_open),
            "Ctrl+F opens the find bar"
        );
        type_text(vcx, "needle");
        vcx.run_until_parked();
        assert_eq!(v.read_with(vcx, |v, _| v.find_state().status()), "1 / 10");
        let line =
            |vcx: &gpui::VisualTestContext| v.read_with(vcx, |v, _| v.find_state().current_line());
        assert_eq!(line(vcx), Some(99));

        press(vcx, "enter");
        assert_eq!(line(vcx), Some(199), "Enter goes to the next match");
        press(vcx, "enter");
        assert_eq!(line(vcx), Some(299));
        press(vcx, "shift-enter");
        assert_eq!(line(vcx), Some(199), "Shift+Enter goes back");
        press(vcx, "shift-enter shift-enter");
        assert_eq!(line(vcx), Some(999), "and wraps");

        press(vcx, "escape");
        assert!(!v.read_with(vcx, |v, _| v.find_open), "Esc closes the bar");
    }

    #[gpui::test]
    async fn goto_bar_enter_jumps_to_the_line(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};
        let dir = tempfile::tempdir().unwrap();
        let path = numbered(dir.path(), "a.txt", 1_000);
        let (v, vcx) = window_viewer(cx, &path);
        press(vcx, "ctrl-g");
        assert!(v.read_with(vcx, |v, _| v.goto_open));
        type_text(vcx, "250");
        press(vcx, "enter");
        assert!(
            !v.read_with(vcx, |v, _| v.goto_open),
            "the bar closes after jumping"
        );
        vcx.run_until_parked();
        // The window drew a frame: line 250 (index 249) is centred, so the top line is a bit above it.
        let top = v.read_with(vcx, |v, _| v.top_line());
        assert!(
            (150..249).contains(&top),
            "scrolled to line 250, top line is {top}"
        );
    }

    #[gpui::test]
    async fn kinds_route_to_their_bodies(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path().join("a.md");
        fs::write(&md, "# Title\n\nSome *text*.\n").unwrap();
        let json = dir.path().join("a.json");
        fs::write(&json, r#"{"a":{"b":[1,2,3]}}"#).unwrap();
        let bin = dir.path().join("a.bin");
        fs::write(&bin, [0u8, 1, 2, 3, 0, 255, 254, 0]).unwrap();
        let mut png = vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
        ];
        png.extend(8u32.to_be_bytes());
        png.extend(4u32.to_be_bytes());
        png.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let img = dir.path().join("a.png");
        fs::write(&img, png).unwrap();

        let v = open(cx, &md, ViewerConfig::default());
        v.read_with(cx, |v, _| {
            assert_eq!(v.body(), Body::Markdown);
            assert!(v.md.blocks.as_ref().is_some_and(|b| !b.is_empty()));
        });
        // rendered <-> source
        v.update(cx, |v, cx| v.toggle_source(cx));
        assert_eq!(v.read_with(cx, |v, _| v.body()), Body::Code);
        v.update(cx, |v, cx| v.toggle_source(cx));
        assert_eq!(v.read_with(cx, |v, _| v.body()), Body::Markdown);

        let v = open(cx, &json, ViewerConfig::default());
        v.read_with(cx, |v, _| {
            assert_eq!(v.body(), Body::Tree(viewer_svc::Format::Json));
            assert!(matches!(&v.data, DataState::Ready(t) if t.len() >= 3));
        });

        let v = open(cx, &bin, ViewerConfig::default());
        assert_eq!(v.read_with(cx, |v, _| v.body()), Body::Hex);
        // binaries cannot be diffed
        v.update(cx, |v, cx| v.toggle_diff(cx));
        assert_eq!(v.read_with(cx, |v, _| v.body()), Body::Hex);

        let v = open(cx, &img, ViewerConfig::default());
        v.read_with(cx, |v, _| {
            assert_eq!(v.body(), Body::Image);
            assert_eq!(v.image_dims, Some((8, 4)));
        });
    }

    #[gpui::test]
    async fn missing_file_reports_an_error(cx: &mut TestAppContext) {
        let v = open(
            cx,
            Path::new("C:/definitely/not/here.rs"),
            ViewerConfig::default(),
        );
        v.read_with(cx, |v, _| assert!(v.load_error().is_some()));
    }

    #[gpui::test]
    async fn plugin_banner_for_a_language_without_grammar(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let cs = dir.path().join("Program.cs");
        fs::write(&cs, "class A {}\n").unwrap();
        let v = open(cx, &cs, ViewerConfig::default());
        let hint = v.read_with(cx, |v, _| v.plugin_hint());
        let hint = hint.expect("C# is not in the vanilla build");
        assert_eq!(hint.id, "csharp");
        let txt = dir.path().join("a.txt");
        fs::write(&txt, "hello\n").unwrap();
        let v = open(cx, &txt, ViewerConfig::default());
        assert!(v.read_with(cx, |v, _| v.plugin_hint()).is_none());
    }

    #[gpui::test]
    async fn release_drops_the_document(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = numbered(dir.path(), "a.txt", 100);
        let v = open(cx, &path, ViewerConfig::default());
        v.update(cx, |v, _| v.release());
        assert!(v.read_with(cx, |v, _| v.document().is_none()));
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[gpui::test]
    async fn diff_mode_runs_git_and_counts_changes(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "one\ntwo\nthree\n").unwrap();
        if !(git(dir.path(), &["init", "-q"])
            && git(dir.path(), &["add", "."])
            && git(dir.path(), &["commit", "-q", "-m", "init"]))
        {
            return; // no git on this machine
        }
        fs::write(&file, "one\nTWO\nthree\nfour\n").unwrap();
        let cfg = ViewerConfig {
            project_root: Some(dir.path().to_path_buf()),
            open_in_diff: true,
            ..ViewerConfig::default()
        };
        let v = open(cx, &file, cfg);
        // git runs on the background executor: give it real time.
        for _ in 0..50 {
            if v.read_with(cx, |v, _| {
                matches!(v.diff, DiffState::Ready(_) | DiffState::Failed(_))
            }) {
                break;
            }
            cx.executor().allow_parking();
            std::thread::sleep(Duration::from_millis(50));
            cx.executor().run_until_parked();
        }
        v.read_with(cx, |v, _| {
            assert_eq!(v.body(), Body::Diff);
            let DiffState::Ready(d) = &v.diff else {
                panic!("diff not ready")
            };
            assert_eq!((d.added, d.removed), (2, 1));
            assert!(!d.unified.is_empty() && !d.split.is_empty());
        });
        // Toggling back returns to the file's own body.
        v.update(cx, |v, cx| v.toggle_diff(cx));
        assert_eq!(v.read_with(cx, |v, _| v.body()), Body::Code);
    }

    #[gpui::test]
    async fn diff_outside_a_repository_explains_itself(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = numbered(dir.path(), "a.txt", 10);
        // The temp dir may itself sit inside a repo on a dev machine: only assert when it does not.
        if find_repo_root(&path).is_some() {
            return;
        }
        let v = open(cx, &path, ViewerConfig::default());
        v.update(cx, |v, cx| v.toggle_diff(cx));
        assert!(v.read_with(cx, |v, _| matches!(v.diff, DiffState::Failed(_))));
    }

    #[gpui::test]
    async fn tab_wraps_the_viewer_and_closes_it(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = numbered(dir.path(), "main.rs", 20);
        let handle = cx.update(|cx| {
            crate::tab::open_tab(path.clone(), ViewerConfig::default(), Theme::dark(), cx)
        });
        cx.executor().run_until_parked();
        let info = cx.update(|cx| handle.info(cx));
        assert_eq!(info.title.as_ref(), "main.rs");
        assert_eq!(info.cwd.as_deref(), Some(dir.path()));
        let tab = handle.downcast::<crate::tab::ViewerTab>().unwrap();
        let viewer = tab.read_with(cx, |t, _| t.viewer().clone());
        assert!(viewer.read_with(cx, |v, _| v.document().is_some()));
        cx.update(|cx| handle.close(cx));
        assert!(
            viewer.read_with(cx, |v, _| v.document().is_none()),
            "closing the tab drops the document"
        );
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, point};
    use std::cell::RefCell;
    use std::fs;
    use std::rc::Rc;
    use ui_kit::SelPos;

    fn open_window<'a>(
        cx: &'a mut gpui::TestAppContext,
        path: &Path,
    ) -> (Entity<FileViewer>, &'a mut gpui::VisualTestContext) {
        let p = path.to_path_buf();
        let (v, vcx) = ui_kit::testing::open_window(cx, move |_, cx| {
            FileViewer::new(p, ViewerConfig::default(), Theme::dark(), cx)
        });
        for _ in 0..20 {
            vcx.run_until_parked();
            if !v.read_with(vcx, |v, _| v.is_loading()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        (v, vcx)
    }

    fn at(g: &ui_kit::SelectionGroup, line: usize, col: usize) -> Point<Pixels> {
        let p = g.position_of(SelPos::new(line, col)).expect("line painted");
        point(p.x, p.y + px(6.0))
    }

    fn down(vcx: &mut gpui::VisualTestContext, p: Point<Pixels>, mods: Modifiers) {
        vcx.simulate_event(MouseDownEvent {
            position: p,
            modifiers: mods,
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
    }

    fn up(vcx: &mut gpui::VisualTestContext, p: Point<Pixels>) {
        vcx.simulate_event(MouseUpEvent {
            position: p,
            modifiers: Modifiers::none(),
            button: MouseButton::Left,
            click_count: 1,
        });
    }

    fn scroll_to_line(v: &Entity<FileViewer>, vcx: &mut gpui::VisualTestContext, line: usize) {
        v.read_with(vcx, |v, _| {
            v.scroll
                .0
                .borrow()
                .base_handle
                .set_offset(point(px(0.0), px(-(line as f32) * ROW_H)));
        });
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
    }

    #[gpui::test]
    fn a_code_selection_is_in_line_and_column_and_survives_scrolling(
        cx: &mut gpui::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let body: String = (1..=2_000).map(|i| format!("line {i}\n")).collect();
        let path = dir.path().join("big.txt");
        fs::write(&path, body).unwrap();
        let (v, vcx) = open_window(cx, &path);
        let g = v.read_with(vcx, |v, _| v.sel.clone());
        assert!(g.painted_segments().contains(&4), "first rows are painted");

        // Drag from line 2 col 0 to line 5 col 4.
        let (a, b) = (at(&g, 1, 0), at(&g, 4, 4));
        down(vcx, a, Modifiers::none());
        vcx.simulate_mouse_move(b, MouseButton::Left, Modifiers::none());
        up(vcx, b);
        assert_eq!(
            g.selected_text().as_deref(),
            Some("line 2\nline 3\nline 4\nline")
        );

        // Scroll far away: the selected rows are no longer painted, the selection is intact and
        // Ctrl+C still copies it.
        scroll_to_line(&v, vcx, 1_200);
        let painted = g.painted_segments();
        assert!(
            !painted.contains(&1) && painted.iter().all(|l| *l > 1_000),
            "{painted:?}"
        );
        assert_eq!(
            g.selected_text().as_deref(),
            Some("line 2\nline 3\nline 4\nline")
        );
        ui_kit::testing::press(vcx, "ctrl-c");
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("line 2\nline 3\nline 4\nline"));

        // Shift+click far below extends the model selection across everything in between.
        let far = *painted.get(5).unwrap();
        let p = at(&g, far, 3);
        down(vcx, p, Modifiers::shift());
        up(vcx, p);
        let text = g.selected_text().unwrap();
        assert!(text.starts_with("line 2\nline 3\n"), "{}", &text[..30]);
        assert!(text.ends_with("lin"), "{}", &text[text.len() - 12..]);
        assert_eq!(
            text.lines().count(),
            far,
            "one line per file line from 2 to {}",
            far + 1
        );

        // Back on top the rows paint their selection again.
        scroll_to_line(&v, vcx, 0);
        assert!(!g.selection_rects(2).is_empty());
    }

    #[gpui::test]
    fn the_markdown_view_selects_across_blocks(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.md");
        fs::write(
            &path,
            "# Title\n\nHello **bold** world.\n\n- a\n- b\n\n```\ncode line\n```\n",
        )
        .unwrap();
        let (v, vcx) = open_window(cx, &path);
        for _ in 0..200 {
            vcx.run_until_parked();
            vcx.update(|w, _| w.refresh());
            if v.read_with(vcx, |v, _| v.md.blocks.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        vcx.run_until_parked();
        let g = v.read_with(vcx, |v, _| v.sel.clone());
        let n = g.painted_segments().len();
        assert_eq!(n, 5, "title, paragraph, two items, one code line");
        let (a, b) = (at(&g, 0, 0), at(&g, 4, "code line".len()));
        down(vcx, a, Modifiers::none());
        vcx.simulate_mouse_move(b, MouseButton::Left, Modifiers::none());
        up(vcx, b);
        assert_eq!(
            g.selected_text().as_deref(),
            Some("Title\n\nHello bold world.\n\na\nb\n\ncode line")
        );
        // The rendered segments are not lines: the source range comes from the text.
        assert_eq!(
            v.read_with(vcx, |v, _| v.selection_lines()),
            Some((1, 9)),
            "from `# Title` down to `code line`"
        );
        // Ctrl+A copies the whole document, including blocks the virtual list did not paint.
        g.select_all();
        assert_eq!(
            g.selected_text().as_deref(),
            Some("Title\n\nHello bold world.\n\na\nb\n\ncode line")
        );
    }

    #[gpui::test]
    fn selection_actions_use_the_line_range_and_the_path(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let body: String = (1..=10).map(|i| format!("line {i}\n")).collect();
        let path = dir.path().join("big.txt");
        fs::write(&path, body).unwrap();
        let (v, vcx) = open_window(cx, &path);
        v.update(vcx, |v, _| v.root = Some(dir.path().to_path_buf()));
        let g = v.read_with(vcx, |v, _| v.sel.clone());
        g.set_selection(SelPos::new(1, 0), SelPos::new(2, 3));
        assert_eq!(v.read_with(vcx, |v, _| v.selection_lines()), Some((2, 3)));

        let events = Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        let _sub = vcx.update(|_, cx| {
            cx.subscribe(&v, move |_, ev: &ViewerEvent, _| {
                sink.borrow_mut().push(ev.clone())
            })
        });
        v.update(vcx, |v, cx| v.send_selection_to_agent(cx));
        assert_eq!(
            events.borrow().as_slice(),
            [ViewerEvent::SendSelection {
                path: path.clone(),
                lines: (2, 3),
                text: "line 2\nlin".to_string(),
                root: Some(dir.path().to_path_buf()),
            }]
        );

        v.update(vcx, |v, cx| v.send_selection_to_note(cx));
        assert!(matches!(
            events.borrow().last(),
            Some(ViewerEvent::SendToNote { lines: (2, 3), .. })
        ));
        v.update(vcx, |v, cx| v.search_selection(cx));
        assert_eq!(
            events.borrow().last(),
            Some(&ViewerEvent::SearchText {
                text: "line 2\nlin".to_string()
            })
        );

        v.update(vcx, |v, cx| v.copy_selection_with_path(cx));
        let copied = vcx.read_from_clipboard().and_then(|c| c.text()).unwrap();
        assert!(copied.starts_with("line 2\nlin"), "{copied}");
        let rel = Path::new("big.txt").display().to_string();
        assert!(copied.ends_with(&format!("{rel}:2-3")), "{copied}");
    }
}

#[cfg(test)]
mod tree_tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use std::fs;
    use std::time::Duration;
    use ui_kit::testing::{press, type_text};

    const EVENTS: &str = "{\"level\":\"info\",\"msg\":\"start\"}\n{\"level\":\"error\",\"msg\":\"disk\"}\n{\"level\":\"error\",\"msg\":\"net\"}\n";

    fn open_window<'a>(
        cx: &'a mut TestAppContext,
        path: &Path,
    ) -> (Entity<FileViewer>, &'a mut VisualTestContext) {
        cx.update(bind_keys);
        let p = path.to_path_buf();
        let (v, vcx) = ui_kit::testing::open_window(cx, move |_, cx| {
            FileViewer::new(p, ViewerConfig::default(), Theme::dark(), cx)
        });
        settle(vcx, &v, |v| !v.is_loading());
        (v, vcx)
    }

    /// Lets the background work (load, tree parse, filter) finish; fails after a few seconds.
    fn settle(
        vcx: &mut VisualTestContext,
        v: &Entity<FileViewer>,
        done: impl Fn(&FileViewer) -> bool,
    ) {
        for _ in 0..600 {
            vcx.run_until_parked();
            if v.read_with(vcx, |v, _| done(v)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the viewer did not settle");
    }

    fn tree_rows(v: &FileViewer) -> usize {
        match &v.data {
            DataState::Ready(t) => t.len(),
            _ => 0,
        }
    }

    #[gpui::test]
    async fn ndjson_opens_as_a_tree_and_the_filter_runs_in_the_background(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        fs::write(&path, EVENTS).unwrap();
        let (v, vcx) = open_window(cx, &path);
        settle(vcx, &v, |v| matches!(v.data, DataState::Ready(_)));
        assert_eq!(
            v.read_with(vcx, |v, _| v.body()),
            Body::Tree(viewer_svc::Format::Ndjson)
        );
        assert_eq!(
            v.read_with(vcx, |v, _| tree_rows(v)),
            1 + 3 + 6,
            "root, the three lines and their keys (default level)"
        );

        v.update_in(vcx, |v, window, cx| v.tree_field.read(cx).focus(window));
        type_text(vcx, ".[] | select(.level == \"error\")");
        press(vcx, "enter");
        settle(vcx, &v, |v| {
            matches!(v.query, QueryState::Ready(_) | QueryState::Failed(_))
        });
        v.read_with(vcx, |v, _| match &v.query {
            QueryState::Ready(out) => {
                assert_eq!(out.total, 2);
                assert_eq!(out.hits[0].path, "$[1]");
                assert_eq!(out.hits[1].path, "$[2]");
                assert!(out.hits[0].preview.contains("disk"));
            }
            QueryState::Failed(e) => panic!("the filter failed: {e}"),
            _ => panic!("the filter did not finish"),
        });
    }

    #[gpui::test]
    async fn a_bad_filter_says_so_and_an_empty_one_returns_to_the_tree(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        fs::write(&path, EVENTS).unwrap();
        let (v, vcx) = open_window(cx, &path);
        settle(vcx, &v, |v| matches!(v.data, DataState::Ready(_)));

        v.update(vcx, |v, cx| v.run_query("map(.level)", cx));
        settle(vcx, &v, |v| matches!(v.query, QueryState::Failed(_)));
        v.read_with(vcx, |v, _| match &v.query {
            QueryState::Failed(e) => assert!(e.contains("no soportada"), "{e}"),
            _ => unreachable!(),
        });

        v.update(vcx, |v, cx| v.run_query("   ", cx));
        assert!(v.read_with(vcx, |v, _| matches!(v.query, QueryState::Idle)));
    }

    #[gpui::test]
    async fn levels_selection_and_copy_of_path_and_value(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, r#"{"a":{"b":{"c":1}},"d":[1,2]}"#).unwrap();
        let (v, vcx) = open_window(cx, &path);
        settle(vcx, &v, |v| matches!(v.data, DataState::Ready(_)));
        assert_eq!(
            v.read_with(vcx, |v, _| v.body()),
            Body::Tree(viewer_svc::Format::Json)
        );

        // Level 3 opens root, a, a.b and d: root + a + b + c + d + d[0] + d[1].
        v.update(vcx, |v, cx| v.set_tree_level(3, cx));
        assert_eq!(
            v.read_with(vcx, |v, _| (v.tree_level, tree_rows(v))),
            (3, 7)
        );
        v.update(vcx, |v, cx| v.collapse_tree_all(cx));
        assert_eq!(
            v.read_with(vcx, |v, _| (v.tree_level, tree_rows(v))),
            (1, 3)
        );
        v.update(vcx, |v, cx| v.expand_tree_all(cx));
        assert_eq!(v.read_with(vcx, |v, _| tree_rows(v)), 7);

        // Copy the path of a.b and the full value of a.b.
        v.update(vcx, |v, _| v.tree_selected = Some(vec![0, 0]));
        assert!(v.read_with(vcx, |v, _| v.selected_path_line().is_some()));
        v.update(vcx, |v, cx| v.copy_tree_path(cx));
        let copied = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert_eq!(copied.as_deref(), Some("$.a.b"));
        v.update(vcx, |v, cx| v.copy_tree_value(cx));
        let copied = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
        assert!(copied.is_some_and(|t| t.contains("\"c\": 1")));
    }

    #[gpui::test]
    async fn files_over_20_mb_open_as_text_only(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.json");
        let big = format!("[\"{}\"]", "a".repeat(21 * 1024 * 1024));
        fs::write(&path, big).unwrap();
        let (v, vcx) = open_window(cx, &path);
        assert_eq!(v.read_with(vcx, |v, _| v.body()), Body::Code);
        assert!(v.read_with(vcx, |v, _| v.too_big_for_tree()));
        assert!(
            v.read_with(vcx, |v, _| matches!(v.data, DataState::Idle)),
            "no tree is parsed"
        );
    }
}

#[cfg(test)]
mod edit_tests {
    use super::*;
    use gpui::TestAppContext;
    use std::fs;

    fn open(cx: &mut TestAppContext, path: &Path) -> Entity<FileViewer> {
        let path = path.to_path_buf();
        let v = cx.update(|cx| cx.new(|cx| FileViewer::new(path, ViewerConfig::default(), Theme::dark(), cx)));
        cx.executor().run_until_parked();
        v
    }

    fn replace_text(v: &Entity<FileViewer>, cx: &mut TestAppContext, text: &str) {
        v.update(cx, |v, cx| {
            v.edit_field.update(cx, |f, cx| {
                f.select_all(cx);
                f.insert(text, cx);
            });
        });
        cx.executor().run_until_parked();
    }

    #[gpui::test]
    async fn saving_keeps_crlf_and_the_bom(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.env");
        fs::write(&path, b"\xEF\xBB\xBFA=1\r\nB=2\r\n").unwrap();
        let v = open(cx, &path);
        v.update(cx, |v, cx| v.begin_edit(20, cx));
        assert!(v.read_with(cx, |v, _| v.is_editing()));
        replace_text(&v, cx, "A=1\r\nB=3\r\n");
        assert!(v.read_with(cx, |v, _| v.has_unsaved_changes()));
        v.update(cx, |v, cx| v.save_edit(cx));
        assert_eq!(fs::read(&path).unwrap(), b"\xEF\xBB\xBFA=1\r\nB=3\r\n");
        assert!(!v.read_with(cx, |v, _| v.is_editing()));
    }

    #[gpui::test]
    async fn leaving_with_changes_asks_first_and_discarding_keeps_the_file(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "one\n").unwrap();
        let v = open(cx, &path);
        v.update(cx, |v, cx| v.begin_edit(20, cx));
        replace_text(&v, cx, "mine\n");
        v.update(cx, |v, cx| v.request_close_edit(cx));
        assert_eq!(
            v.read_with(cx, |v, _| v.edit_prompt),
            Some(EditPrompt::Discard)
        );
        assert!(v.read_with(cx, |v, _| v.is_editing()), "still editing");
        v.update(cx, |v, cx| v.exit_edit(cx));
        assert!(!v.read_with(cx, |v, _| v.is_editing()));
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
    }

    #[gpui::test]
    async fn a_file_changed_on_disk_asks_before_overwriting(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "one\n").unwrap();
        let v = open(cx, &path);
        v.update(cx, |v, cx| v.begin_edit(20, cx));
        fs::write(&path, "changed elsewhere\n").unwrap();
        replace_text(&v, cx, "mine\n");
        v.update(cx, |v, cx| v.save_edit(cx));
        assert_eq!(
            v.read_with(cx, |v, _| v.edit_prompt),
            Some(EditPrompt::DiskChanged)
        );
        assert_eq!(fs::read(&path).unwrap(), b"changed elsewhere\n");
        v.update(cx, |v, cx| v.overwrite_edit(cx));
        assert_eq!(fs::read(&path).unwrap(), b"mine\n");
        assert!(!v.read_with(cx, |v, _| v.is_editing()));
    }

    #[gpui::test]
    async fn tab_inserts_a_tab_and_ctrl_s_saves(cx: &mut TestAppContext) {
        use ui_kit::testing::{press, type_text};
        cx.update(bind_keys);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "a
").unwrap();
        let p = path.clone();
        let (v, vcx) = ui_kit::testing::open_window(cx, move |_, cx| {
            FileViewer::new(p, ViewerConfig::default(), Theme::dark(), cx)
        });
        vcx.run_until_parked();
        v.update_in(vcx, |v, window, cx| {
            v.start_edit(window, cx);
            window.refresh();
        });
        vcx.run_until_parked();
        assert!(v.read_with(vcx, |v, _| v.is_editing()));

        type_text(vcx, "b");
        press(vcx, "tab");
        type_text(vcx, "c");
        vcx.run_until_parked();
        assert_eq!(
            v.read_with(vcx, |v, cx| v.edit_field.read(cx).text().to_owned()),
            "a
b	c"
        );

        press(vcx, "ctrl-s");
        vcx.run_until_parked();
        assert_eq!(fs::read(&path).unwrap(), b"a
b	c");
        assert!(!v.read_with(vcx, |v, _| v.is_editing()));
        // The viewer gets the keyboard back: Ctrl+F still opens the find bar.
        press(vcx, "ctrl-f");
        assert!(v.read_with(vcx, |v, _| v.find_open));
        press(vcx, "escape");

        // Esc leaves a clean editor and gives the keyboard back too.
        v.update_in(vcx, |v, window, cx| {
            v.start_edit(window, cx);
            window.refresh();
        });
        vcx.run_until_parked();
        assert!(v.read_with(vcx, |v, _| v.is_editing()));
        press(vcx, "escape");
        vcx.run_until_parked();
        assert!(!v.read_with(vcx, |v, _| v.is_editing()));
        press(vcx, "ctrl-f");
        assert!(v.read_with(vcx, |v, _| v.find_open));
    }

    #[gpui::test]
    async fn only_small_utf8_text_files_are_editable(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let txt = dir.path().join("a.txt");
        fs::write(&txt, "hello\n").unwrap();
        let v = open(cx, &txt);
        assert!(v.read_with(cx, |v, _| v.can_edit()));

        let bin = dir.path().join("a.bin");
        fs::write(&bin, [0u8, 1, 2, 255]).unwrap();
        let v = open(cx, &bin);
        assert!(!v.read_with(cx, |v, _| v.can_edit()));
    }
}
