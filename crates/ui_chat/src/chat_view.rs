//! `ChatView`: the body of a chat tab. Header, virtualized conversation (`gpui::list`, variable
//! heights), plan bar + composer, and the "¿Qué construimos?" screen of a new thread.
//!
//! The conversation is *pulled*: a [`ThreadUpdate`] only marks the view dirty and notifies it;
//! the rows are rebuilt from `ThreadState` when the view is painted. A hidden thread is never
//! painted, so it reads nothing. Only the rows whose fingerprint changed are re-measured.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use agents_driver::{AgentKind, PermissionMode};
use chat_core::{
    ApprovalDecision, ChatError, ContextUsage, Plan, ThreadId, ThreadRecord, ThreadRuntime,
    ThreadSpec, ThreadStatus, ThreadUpdate, should_checkpoint,
};
use chrono::Timelike;
use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, IntoElement, KeyDownEvent, ListAlignment, ListState, MouseButton,
    MouseDownEvent, MouseMoveEvent, ObjectFit, ParentElement as _, PathPromptOptions, Render,
    RenderImage, ScrollDelta, ScrollWheelEvent, SharedString, Styled as _, Subscription, Task,
    Window, div, img, list, prelude::*, px, relative,
};
use panel_api::WidthClass;
use theme::{Radius, Theme};
use ui_kit::{Button, Icon, IconButton, Logo, Menu, MenuItem, Pill, Spinner, agent_icon, icon};

use crate::composer::{CompactInfo, Composer, ComposerEvent, ComposerState, Hygiene};
use crate::hub::{ChatEvent, ChatHub};
use crate::limit_card;
use crate::lineage::{DelegationRun, RunState, delegation_line, run_state_label};
use crate::options::{agent_mark, model_label};
use crate::rows::{ChatRow, RowCache, RowKey, build_rows, diff_rows, keys_of, limit_row};
use crate::util::{format_cost, format_tokens, project_name, read_branch};
use crate::welcome;

mod delegations;
use delegations::delegation_running;

/// Widest reading column at XL (docs/DESIGN.md, Responsive).
/// Where the "¿Qué construimos?" block starts, as a share of the height: a fixed anchor so the
/// composer can grow downward without moving the title or the selectors.
const WELCOME_TOP_SHARE: f32 = 0.2;

pub const READING_WIDTH_XL: f32 = 860.0;
/// Window width from which the reading column is capped.
pub const XL_FROM: f32 = 2560.0;

/// Most decoded screenshot previews kept by a view; older ones are dropped (texture included).
const SHOT_THUMBS_MAX: usize = 32;

/// What a new thread will be created with.
#[derive(Clone, Debug, PartialEq)]
pub struct DraftSpec {
    pub project: Option<PathBuf>,
    pub agent: AgentKind,
    pub model: Option<String>,
    /// Reasoning effort; only kept for agents that have the knob.
    pub effort: Option<String>,
    pub permission: PermissionMode,
    pub use_worktree: bool,
    /// Claude account folder; `None` = follow the active account when the thread is created.
    pub account: Option<Option<String>>,
}

impl DraftSpec {
    pub fn new(project: Option<PathBuf>) -> Self {
        Self {
            project,
            agent: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            permission: PermissionMode::Ask,
            use_worktree: false,
            account: None,
        }
    }

    /// The `ThreadSpec` of this draft, or why it cannot be created yet.
    pub fn to_thread_spec(&self) -> Result<ThreadSpec, &'static str> {
        let project = self
            .project
            .clone()
            .ok_or("Elige un proyecto para empezar el hilo.")?;
        let mut spec = ThreadSpec::new(project, self.agent.clone());
        spec.model = self.model.clone();
        spec.effort = self
            .effort
            .clone()
            .filter(|_| agents_driver::supports_effort(&self.agent));
        spec.config_dir = self
            .account
            .clone()
            .flatten()
            .filter(|_| self.agent == AgentKind::ClaudeCode);
        spec.permission = self.permission;
        spec.use_worktree = self.use_worktree;
        spec.checkpoint_before_turn = should_checkpoint(self.permission);
        Ok(spec)
    }
}

pub enum ViewMode {
    /// Opening an existing thread (loading its messages in the background).
    Loading,
    Failed(String),
    /// "¿Qué construimos?": no thread yet.
    Draft {
        spec: DraftSpec,
        creating: bool,
        error: Option<String>,
    },
    Thread,
}

/// Emitted to the owning tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatViewEvent {
    /// A draft became a thread.
    Bound(ThreadId),
}

/// The slice of `ThreadState` the view shows besides the rows.
#[derive(Clone, Debug, Default)]
pub(crate) struct Meta {
    status: ThreadStatus,
    model: Option<String>,
    context: Option<ContextUsage>,
    plan: Option<Plan>,
    /// Commands, MCP servers, modes and caps the live agent reported.
    pub(crate) info: chat_core::AgentInfo,
    /// Tokens of the last turn and of the thread, for the composer's hygiene (chip, info).
    last_turn: Option<chat_core::TurnTokens>,
    totals: chat_core::UsageTotals,
    turns: usize,
    last_user: Option<String>,
    compacted_at_turn: Option<usize>,
    thread_auto_off: bool,
}

/// Where the hover action bar of a message is painted this frame, shared with its probe.
pub(crate) type BarZone = Rc<RefCell<Option<(RowKey, gpui::Bounds<gpui::Pixels>)>>>;

pub struct ChatView {
    pub(crate) hub: Entity<ChatHub>,
    pub(crate) theme: Theme,
    mode: ViewMode,
    pub(crate) runtime: Option<ThreadRuntime>,
    pub(crate) record: Option<ThreadRecord>,
    pub(crate) meta: Meta,
    pub(crate) composer: Entity<Composer>,
    pub(crate) rows: Vec<Rc<ChatRow>>,
    pub(crate) keys: Vec<(RowKey, u64)>,
    cache: RowCache,
    pub(crate) list: ListState,
    /// Demos only: paint every row in one scroll column instead of the virtualized `list` (its
    /// separate scroll surface is not captured by `PrintWindow` in every driver). Never on in the
    /// app.
    static_rows: bool,
    pub(crate) expanded: HashSet<RowKey>,
    synced_rev: u64,
    dirty: bool,
    pub(crate) snap_bottom: bool,
    pub(crate) cstate_dirty: bool,
    /// Commands found on disk for the agent and folder of this view (until the agent reports its own).
    pub(crate) discovered: Vec<agents_driver::SlashCommand>,
    disc_key: Option<(AgentKind, PathBuf, Option<String>)>,
    title_edit: Option<Entity<ui_kit::TextField>>,
    title_subs: Vec<Subscription>,
    branch: Option<String>,
    pub(crate) pending_perm: Option<PermissionMode>,
    pending_model: Option<Option<String>>,
    pending_effort: Option<Option<String>>,
    /// Claude account folder of the bound thread (`None` = the default account).
    thread_account: Option<String>,
    notice: Option<String>,
    /// Pending schedules for this thread (the "1 programado · 14:30" chip), soonest first.
    scheduled: Vec<store::Schedule>,
    /// Local "¿En qué me quedé?" summary per loaded thread id (`None` = nothing to resume).
    resume_cache: HashMap<ThreadId, Option<Rc<chat_core::resume::ResumeSummary>>>,
    /// Threads whose resume card was dismissed, or that already ran in this view.
    pub(crate) resume_hidden: HashSet<ThreadId>,
    /// The card body is folded to its header.
    pub(crate) resume_collapsed: bool,
    /// The last request is expanded past its preview.
    pub(crate) resume_expanded: bool,
    /// `detected_ms` of the limit the host was last asked about (one lookup per limit).
    limit_asked: Option<i64>,
    /// When the message of the limit was scheduled for the reset (unix ms).
    limit_scheduled: Option<i64>,
    /// The composer chip: a window of this thread is close to its limit.
    near_limit: Option<String>,
    project_menu_open: bool,
    /// Selection group of each selectable block, by `(row, block)` (see `copy_ui`).
    pub(crate) selections: HashMap<(RowKey, u8), ui_kit::SelectionGroup>,
    /// Sort/order of each Dronte mini table, by row and attachment path (computed on click).
    pub(crate) table_states: HashMap<(RowKey, PathBuf), crate::dronte_table::TableState>,
    /// Which file paths of the rows exist (relative ones resolved against the thread's cwd), so a
    /// path is a link only when it is real and the check never runs on the paint path.
    pub(crate) paths: Rc<crate::md::PathCache>,
    /// Rows the list asked for since the last `render` (see [`Self::prune_selections`]).
    pub(crate) frame_rows: HashSet<RowKey>,
    /// When the user last sent a message from the composer: the next new user row is the one
    /// that animates in (expires, so a thread switch never animates old history).
    pub(crate) send_mark: Option<std::time::Instant>,
    /// The user bubble that is animating in (motion-kit's new-message entrance), while it runs.
    pub(crate) send_anim: Option<crate::row_view::SendAnim>,
    pub(crate) hover_row: Option<RowKey>,
    /// Where the bar of `hover_row` is painted (filled by the bar while it is built).
    pub(crate) bar_zone: BarZone,
    /// Hides the bar a moment after the pointer left its row (see `copy_ui`).
    pub(crate) hover_leave: Option<Task<()>>,
    /// The left button is down on a message's text: a selection drag is under way, so the hover
    /// probe is suspended (the bar stays as it was) until the button is released.
    pub(crate) selecting: bool,
    /// Focus scope of each bar that was built: focus inside it keeps it open.
    pub(crate) bar_focus: HashMap<RowKey, gpui::FocusHandle>,
    /// Structured `AskUserQuestion` cards, by approval row (one per open questionnaire).
    pub(crate) qcards: HashMap<RowKey, crate::questions::QuestionCard>,
    /// The row whose action bar was built in the last frame.
    pub(crate) bar_built: Option<RowKey>,
    /// A demo asked for a `⋯` menu: the bar or the header opens it once its button is placed.
    pub(crate) menu: Option<crate::copy_ui::CopyMenu>,
    /// The `⋯` menu of each message bar that was built.
    pub(crate) msg_menus: HashMap<RowKey, crate::widgets::MoreMenu>,
    /// The `⋯` menu of the thread header.
    pub(crate) thread_more: crate::widgets::MoreMenu,
    /// Taste: the consent card, what was sent, saved preferences (see `taste_ui`).
    pub(crate) taste: crate::taste_ui::TasteUi,
    /// Project memory: what was read and its switch (see `memory`).
    pub(crate) memory: crate::memory::MemoryUi,
    pub(crate) toast: Option<crate::copy_ui::Toast>,
    pub(crate) toast_task: Option<Task<()>>,
    /// The message queue card above the composer is expanded (the collapse is a view preference).
    queue_open: bool,
    /// Queue row under the pointer (its actions show only then, the text never hides).
    queue_hover: Option<i64>,
    /// Demos / screenshots: force the hovered look on the first queue row (no synthetic input).
    queue_demo_hover: Option<i64>,
    /// The in-chat image viewer, when open.
    viewer: Option<crate::viewer::Viewer>,
    /// The focus handle of the viewer overlay (`Esc`/arrows close it and walk its images).
    viewer_focus: FocusHandle,
    /// The decode running for the viewer's current image.
    viewer_task: Option<Task<()>>,
    /// An image the UI asked to open; the next paint opens the viewer (it needs the window).
    pub(crate) pending_image: Option<PathBuf>,
    /// Decoded previews of the screenshots the rows show, kept bounded (see [`Self::shot_thumb`]).
    pub(crate) shot_thumbs: HashMap<PathBuf, crate::thumb::Thumb>,
    /// A "send now" was requested while the agent was busy: the id of the message it queued is sent
    /// right away on the next queue update.
    send_now_pending: bool,
    /// Delegation rows that are expanded.
    open_delegations: HashSet<ThreadId>,
    /// The delegation block is folded to its header row.
    delegations_collapsed: bool,
    /// Finished delegations the user removed from the block (the threads themselves stay).
    dismissed_delegations: HashSet<ThreadId>,
    /// Delegation rows painted by the last render (tests only: gpui keeps stale debug bounds).
    #[cfg(test)]
    painted_delegations: Vec<ThreadId>,
    /// Width of the chat zone itself (measured while painting; the window's before that).
    pub(crate) viewport_w: f32,
    /// Width this view was laid out with last render (see `resize_probe`): the conversation gets
    /// that width as a definite constraint, never an indefinite one that collapses to 0 px.
    laid_out_w: Rc<Cell<f32>>,
    /// Width of the window (only the XL reading cap depends on it).
    window_w: f32,
    measured: ui_kit::MeasuredWidth,
    reading_width: Option<Option<f32>>,
    /// "Buscar en el hilo" (`Ctrl+F`) state and its input field (see `find_bar`).
    pub(crate) find: crate::find_bar::FindState,
    pub(crate) find_field: Option<Entity<ui_kit::TextField>>,
    pub(crate) find_subs: Vec<Subscription>,
    /// The "Planes" panel (`/plans`, the header button) and the plan to scroll to.
    pub(crate) plans: crate::plans_panel::PlansState,
    /// The "Compactar" suggestion was already offered (it shows once).
    pub(crate) compact_suggested: bool,
    /// Header label of a chat created by Dronte (`new_chat`): «Desde Dronte · <alias>».
    pub(crate) dronte_origin: Option<SharedString>,
    /// Report of «Comprobar contra la base (Dronte)» shown above the composer.
    pub(crate) dronte_report: Option<crate::dronte::DronteReport>,
    /// Diagram card of a `@diagrama:tabla` mention, rendered as SVG.
    pub(crate) dronte_diagram: Option<crate::dronte::DronteDiagram>,
    /// Zoom of the diagram viewer while it is open (`None` = closed).
    pub(crate) diagram_zoom: Option<f32>,
    thread_sub: Option<Subscription>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ChatViewEvent> for ChatView {}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.read(cx).field().read(cx).focus_handle(cx)
    }
}

impl ChatView {
    fn base(hub: Entity<ChatHub>, theme: Theme, mode: ViewMode, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| Composer::new(hub.clone(), theme, cx));
        let subs = vec![
            cx.subscribe(&composer, |this, _c, ev: &ComposerEvent, cx| {
                this.on_composer(ev.clone(), cx)
            }),
            cx.observe(&hub, |this, _h, cx| {
                this.cstate_dirty = true;
                cx.notify();
            }),
            cx.subscribe(&hub, |this, _h, _: &crate::hub::SchedulesChanged, cx| {
                this.cstate_dirty = true;
                cx.notify();
            }),
            // the next render reads the project memory again
            cx.subscribe(&hub, |_, _h, _: &crate::hub::MemoryChanged, cx| cx.notify()),
            cx.subscribe(&hub, |this, _h, _: &crate::hub::LimitOptionsChanged, cx| {
                this.dirty = true;
                cx.notify();
            }),
        ];
        Self {
            hub,
            theme,
            mode,
            runtime: None,
            record: None,
            meta: Meta::default(),
            composer,
            rows: Vec::new(),
            keys: Vec::new(),
            cache: RowCache::default(),
            list: ListState::new(0, ListAlignment::Bottom, px(1200.0)),
            static_rows: false,
            expanded: HashSet::new(),
            synced_rev: u64::MAX,
            dirty: true,
            snap_bottom: false,
            cstate_dirty: true,
            discovered: Vec::new(),
            disc_key: None,
            title_edit: None,
            title_subs: Vec::new(),
            branch: None,
            pending_perm: None,
            pending_model: None,
            pending_effort: None,
            thread_account: None,
            notice: None,
            scheduled: Vec::new(),
            resume_cache: HashMap::new(),
            resume_hidden: HashSet::new(),
            resume_collapsed: false,
            resume_expanded: false,
            limit_asked: None,
            limit_scheduled: None,
            near_limit: None,
            project_menu_open: false,
            selections: HashMap::new(),
            table_states: HashMap::new(),
            paths: Rc::new(crate::md::PathCache::new()),
            frame_rows: HashSet::new(),
            send_mark: None,
            send_anim: None,
            hover_row: None,
            bar_zone: Rc::new(RefCell::new(None)),
            hover_leave: None,
            selecting: false,
            bar_focus: HashMap::new(),
            qcards: HashMap::new(),
            bar_built: None,
            menu: None,
            msg_menus: HashMap::new(),
            thread_more: Default::default(),
            taste: Default::default(),
            memory: Default::default(),
            toast: None,
            toast_task: None,
            queue_open: true,
            queue_hover: None,
            queue_demo_hover: None,
            viewer: None,
            viewer_focus: cx.focus_handle(),
            viewer_task: None,
            pending_image: None,
            shot_thumbs: HashMap::new(),
            send_now_pending: false,
            open_delegations: HashSet::new(),
            delegations_collapsed: false,
            dismissed_delegations: HashSet::new(),
            #[cfg(test)]
            painted_delegations: Vec::new(),
            viewport_w: 1200.0,
            laid_out_w: Rc::new(Cell::new(1200.0)),
            window_w: 1200.0,
            measured: ui_kit::MeasuredWidth::with_breaks(&[WidthClass::COMPACT_BELOW_PX, 640.0]),
            reading_width: None,
            find: crate::find_bar::FindState::default(),
            find_field: None,
            find_subs: Vec::new(),
            plans: Default::default(),
            compact_suggested: false,
            dronte_origin: None,
            dronte_report: None,
            dronte_diagram: None,
            diagram_zoom: None,
            thread_sub: None,
            _subs: subs,
        }
    }

    /// A view that will show an existing thread once [`ChatView::bind_runtime`] is called.
    pub fn loading(hub: Entity<ChatHub>, theme: Theme, cx: &mut Context<Self>) -> Self {
        Self::base(hub, theme, ViewMode::Loading, cx)
    }

    /// A "¿Qué construimos?" view for a thread that does not exist yet.
    pub fn draft(
        hub: Entity<ChatHub>,
        theme: Theme,
        project: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let permission = hub.read(cx).default_permission();
        Self::draft_with(hub, theme, project, permission, cx)
    }

    /// [`ChatView::draft`] with the starting permission given (the hub cannot be read while it is
    /// being updated, which is where tabs are created).
    pub(crate) fn draft_with(
        hub: Entity<ChatHub>,
        theme: Theme,
        project: Option<PathBuf>,
        permission: PermissionMode,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::draft_with_start(
            hub,
            theme,
            project,
            crate::options::ChatStart {
                agent: AgentKind::ClaudeCode,
                model: None,
                effort: None,
                permission,
            },
            cx,
        )
    }

    /// [`ChatView::draft`] with the configuration a new chat starts with (remembered or pinned).
    pub(crate) fn draft_with_start(
        hub: Entity<ChatHub>,
        theme: Theme,
        project: Option<PathBuf>,
        start: crate::options::ChatStart,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut spec = DraftSpec::new(project);
        spec.agent = start.agent;
        spec.model = start.model;
        spec.effort = start.effort;
        spec.permission = start.permission;
        Self::base(
            hub,
            theme,
            ViewMode::Draft {
                spec,
                creating: false,
                error: None,
            },
            cx,
        )
    }

    // ----- accessors -----------------------------------------------------------------------

    pub fn mode(&self) -> &ViewMode {
        &self.mode
    }

    #[cfg(test)]
    pub(crate) fn mode_mut(&mut self) -> &mut ViewMode {
        &mut self.mode
    }

    pub fn is_draft(&self) -> bool {
        matches!(self.mode, ViewMode::Draft { .. })
    }

    pub fn composer(&self) -> &Entity<Composer> {
        &self.composer
    }

    pub fn runtime(&self) -> Option<&ThreadRuntime> {
        self.runtime.as_ref()
    }

    /// The last turn's context occupancy, for the header meter (see `context_meter`).
    pub(crate) fn context_usage(&self) -> Option<ContextUsage> {
        self.meta.context
    }

    pub fn thread_id(&self) -> Option<ThreadId> {
        self.runtime.as_ref().map(ThreadRuntime::id)
    }

    /// The thread's metadata as of the last paint.
    pub fn record(&self) -> Option<&ThreadRecord> {
        self.record.as_ref()
    }

    pub fn draft_spec(&self) -> Option<&DraftSpec> {
        match &self.mode {
            ViewMode::Draft { spec, .. } => Some(spec),
            _ => None,
        }
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Directory the agent runs in (or the draft's project).
    pub fn cwd(&self) -> PathBuf {
        match (&self.record, &self.mode) {
            (Some(r), _) => r.cwd().to_path_buf(),
            (None, ViewMode::Draft { spec, .. }) => spec.project.clone().unwrap_or_default(),
            _ => PathBuf::new(),
        }
    }

    /// The rows currently shown.
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The start configuration this view shows (a draft's spec, or the thread with its pending
    /// agent/model/effort/permission changes).
    pub fn start_config(&self) -> Option<crate::options::ChatStart> {
        match (&self.mode, &self.record) {
            (ViewMode::Draft { spec, .. }, _) => Some(crate::options::ChatStart {
                agent: spec.agent.clone(),
                model: spec.model.clone(),
                effort: spec.effort.clone(),
                permission: spec.permission,
            }),
            (_, Some(r)) => Some(crate::options::ChatStart {
                agent: r.agent.clone(),
                model: match &self.pending_model {
                    Some(m) => m.clone(),
                    None => r.model.clone(),
                },
                effort: self
                    .pending_effort
                    .clone()
                    .unwrap_or_else(|| r.effort.clone()),
                permission: self.pending_perm.unwrap_or(r.permission),
            }),
            _ => None,
        }
    }

    /// Remembers what this chat uses (`[chat] last`) so the next new chat starts the same way.
    fn note_start_used(&self, cx: &mut Context<Self>) {
        if let Some(start) = self.start_config() {
            self.hub.update(cx, |h, cx| h.note_start_used(start, cx));
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.composer.update(cx, |c, cx| c.set_theme(theme, cx));
        // Colors changed under cached measurements only through text (never size): repaint.
        cx.notify();
    }

    /// Overrides the reading column cap (`None` = full width, default: 860 px from XL).
    pub fn set_reading_width(&mut self, width: Option<f32>, cx: &mut Context<Self>) {
        self.reading_width = Some(width);
        self.list.reset(self.rows.len());
        cx.notify();
    }

    /// Invisible child of the (relative) root: when the room this view got differs from the width
    /// it rendered with, ask for one more frame so `viewport_w` (and the definite width the
    /// conversation is laid out with) follows the real box. Without it a drag ends on a frame laid
    /// out for the previous width. One request per new width, never a frame at rest.
    fn resize_probe(&self) -> impl IntoElement + use<> {
        let laid_out = self.laid_out_w.clone();
        let asked = Rc::new(Cell::new(-1.0_f32));
        gpui::canvas(
            move |bounds, window, cx| {
                let w = f32::from(bounds.size.width);
                if (w - laid_out.get()).abs() > 0.5 && (w - asked.get()).abs() > 0.5 {
                    asked.set(w);
                    window.defer(cx, |window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
    }

    pub(crate) fn column_max(&self) -> Option<f32> {
        match self.reading_width {
            Some(w) => w,
            // A deliberate window-level decision (docs/DESIGN.md, `WindowClass::Xl`): on a very wide
            // monitor lines are capped no matter how the zones are split. Everything else here uses
            // the measured width of the chat column.
            None if ui_kit::WindowClass::from_width(self.window_w) == ui_kit::WindowClass::Xl => {
                Some(READING_WIDTH_XL)
            }
            None => None,
        }
    }

    /// Opens a composer menu by name (see `Composer::open_popup_named`): demos and screenshots.
    pub fn open_composer_popup(&mut self, name: &str, cx: &mut Context<Self>) {
        if name == "slash" {
            // Demos: the palette as if "/" had just been typed.
            self.composer.update(cx, |c, cx| c.set_text("/", cx));
            return;
        }
        self.composer
            .update(cx, |c, cx| c.open_popup_named(name, cx));
    }

    /// Demos and screenshots: selects text in the last assistant text row, from `from` to `to`
    /// as `(segment, byte offset)` (no mouse needed), and optionally shows its hover action bar
    /// and its `⋯` menu. Needs one painted frame first (the group exists after painting).
    pub fn debug_select(
        &mut self,
        from: (usize, usize),
        to: (usize, usize),
        menu: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self
            .rows
            .iter()
            .rev()
            .find(|r| matches!(r.kind, crate::rows::RowKind::Text { .. }))
            .map(|r| r.key.clone())
        else {
            return;
        };
        if let Some(g) = self.selections.get(&(key.clone(), 0)) {
            g.set_selection(
                ui_kit::SelPos::new(from.0, from.1),
                ui_kit::SelPos::new(to.0, to.1),
            );
        }
        if menu {
            self.hover_row = Some(key.clone());
            self.menu = Some(crate::copy_ui::CopyMenu::Message(key));
        }
        cx.notify();
    }

    /// Demos and memory benches: reveals row `ix` (as scrolling there would). Returns `false`
    /// when `ix` is past the last row.
    pub fn debug_reveal(&mut self, ix: usize, cx: &mut Context<Self>) -> bool {
        if ix >= self.rows.len() {
            return false;
        }
        self.list.scroll_to_reveal_item(ix);
        cx.notify();
        true
    }

    /// Demos only: paint the conversation as one scroll column (see [`Self::static_rows`]).
    pub fn debug_static_rows(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.static_rows != on {
            self.static_rows = on;
            cx.notify();
        }
    }

    /// Demos and memory benches: expands every expandable row (as clicking each would).
    pub fn debug_expand_all(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<RowKey> = self
            .rows
            .iter()
            .filter(|r| r.kind.is_expandable())
            .map(|r| r.key.clone())
            .collect();
        self.expanded.extend(keys);
        self.list.reset(self.rows.len());
        cx.notify();
    }

    /// Demos and memory benches: attaches files to the composer (as a drop would).
    pub fn debug_attach(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |c, cx| c.add_attachments(paths, cx));
    }

    /// Demos: types `text` into the composer (as a paste would), to show the advice hints.
    pub fn debug_compose(&mut self, text: &str, cx: &mut Context<Self>) {
        self.composer.update(cx, |c, cx| c.set_text(text, cx));
    }

    /// "Nuevo hilo con este mensaje": a draft takes the agent, model, text and attachments of the
    /// thread the message came from, and its field is focused. Nothing is sent.
    pub fn prefill_draft(
        &mut self,
        draft: crate::hub::DraftPrefill,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let ViewMode::Draft { spec, .. } = &mut self.mode {
            spec.agent = draft.agent;
            spec.model = draft.model;
            spec.effort = None;
            self.cstate_dirty = true;
        }
        self.composer.update(cx, |c, cx| {
            c.set_text(&draft.text, cx);
            c.add_attachments(draft.attachments, cx);
            c.focus(window, cx);
        });
        cx.notify();
    }

    /// Number of live selection groups (memory regression checks).
    pub fn selection_group_count(&self) -> usize {
        self.selections.len()
    }

    pub fn width_class(&self) -> WidthClass {
        WidthClass::from_width(self.viewport_w)
    }

    // ----- lifecycle -----------------------------------------------------------------------

    /// The thread finished loading (or was created): show it.
    pub fn bind_runtime(&mut self, rt: ThreadRuntime, cx: &mut Context<Self>) {
        let id = rt.id();
        self.taste_on_bind(rt.with_state(|st| st.messages.len()));
        self.record = Some(rt.record());
        self.thread_account = rt.config_dir();
        self.memory_on_bind(&rt);
        self.runtime = Some(rt);
        self.mode = ViewMode::Thread;
        self.cache = RowCache::default();
        self.rows.clear();
        self.keys.clear();
        self.list.reset(0);
        self.close_find(cx);
        self.compact_suggested = false;
        self.synced_rev = u64::MAX;
        self.dirty = true;
        self.cstate_dirty = true;
        self.pending_perm = None;
        self.pending_model = None;
        self.pending_effort = None;
        self.thread_sub = Some(
            cx.subscribe(&self.hub, move |this, _h, u: &ThreadUpdate, cx| {
                if u.thread_id == id {
                    this.on_update(u, cx);
                }
            }),
        );
        // A thread that is already working has nothing to "resume"; hide it for this view.
        if self
            .runtime
            .as_ref()
            .is_some_and(|rt| rt.with_state(|st| st.status.is_busy()))
        {
            self.resume_hidden.insert(id);
        }
        self.load_resume_summary(cx);
        self.refresh_branch(cx);
        // A plan picked in the plans panel while this thread was not open: scroll to it.
        self.plans.reveal = self.hub.update(cx, |h, _| h.take_pending_plan(id));
        // A limit that ended a turn before this view existed still needs its alternatives.
        self.announce_limit(cx);
        cx.emit(ChatViewEvent::Bound(id));
        cx.notify();
    }

    /// Opening the thread failed.
    pub fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.mode = ViewMode::Failed(message);
        cx.notify();
    }

    /// Drops everything that is still listening (the tab was closed).
    pub fn release(&mut self) {
        self.selections.clear();
        self.menu = None;
        self.msg_menus.clear();
        self.qcards.clear();
        self.thread_sub = None;
        self.find.reset();
        self.find_subs.clear();
        self.find_field = None;
        self.plans.panel = None;
        self.title_edit = None;
        self.title_subs.clear();
    }

    /// Computes the "¿En qué me quedé?" summary of a restored thread once, off the UI thread, and
    /// caches it per thread id.
    fn load_resume_summary(&mut self, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        let id = rt.id();
        if self.resume_cache.contains_key(&id) {
            return;
        }
        let task = cx.background_spawn(async move {
            rt.with_state(|st| chat_core::resume::resume_summary(&st.messages, st.plan.as_ref()))
        });
        cx.spawn(async move |this, cx| {
            let summary = task.await;
            let _ = this.update(cx, |this, cx| {
                this.resume_cache.insert(id, summary.map(Rc::new));
                cx.notify();
            });
        })
        .detach();
    }

    /// The resume card of an idle thread with something to tell (never while the agent runs).
    fn resume_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.thread_id()?;
        if self.meta.status.is_busy() || self.resume_hidden.contains(&id) {
            return None;
        }
        let summary = self.resume_cache.get(&id)?.as_ref()?.clone();
        Some(self.resume_card_el(&summary, cx))
    }

    /// Tests: whether the resume card would be painted.
    #[cfg(test)]
    pub(crate) fn resume_visible(&self) -> bool {
        let Some(id) = self.thread_id() else {
            return false;
        };
        !self.meta.status.is_busy()
            && !self.resume_hidden.contains(&id)
            && self.resume_cache.get(&id).is_some_and(|s| s.is_some())
    }

    /// The user continued in this thread (sent a message, prefill, or dismissed the card).
    fn hide_resume(&mut self) {
        if let Some(id) = self.thread_id() {
            self.resume_hidden.insert(id);
        }
    }

    fn on_update(&mut self, u: &ThreadUpdate, cx: &mut Context<Self>) {
        if u.changed.status && u.status.is_busy() {
            // The agent is running: the "where did I stop" card belongs to idle threads only, and
            // it does not come back for this view once the thread has moved on.
            self.resume_hidden.insert(u.thread_id);
        }
        if u.changed.list {
            self.dirty = true;
        }
        if u.changed.status || u.changed.rate_limits {
            self.announce_limit(cx);
        }
        if u.changed.queue
            && self.send_now_pending
            && let Some(rt) = self.runtime.clone()
            && let Some(last) = rt.queued().last()
        {
            self.send_now_pending = false;
            let id = last.id;
            if let Err(e) = rt.send_queued_now(id) {
                self.hub
                    .update(cx, |h, cx| h.report_error("no se pudo enviar ahora", e, cx));
            }
        }
        if u.changed.messages {
            self.send_now_pending = false;
        }
        if u.changed.status && u.status == ThreadStatus::Done {
            self.refresh_branch(cx);
        }
        cx.notify();
    }

    fn refresh_branch(&mut self, cx: &mut Context<Self>) {
        let cwd = self.cwd();
        if cwd.as_os_str().is_empty() {
            return;
        }
        let task = cx.background_spawn(async move { read_branch(&cwd) });
        cx.spawn(async move |this, cx| {
            let branch = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.branch != branch {
                    this.branch = branch;
                    this.cstate_dirty = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads the commands and skills on disk once per (agent, folder): the palette has something
    /// to show before the agent process exists.
    fn refresh_discovered(&mut self, cx: &mut Context<Self>) {
        // The Claude account's folder decides which user-level skills and commands exist.
        let key = match (&self.mode, &self.record) {
            (ViewMode::Draft { spec, .. }, _) => spec.project.clone().map(|p| {
                let account = match &spec.account {
                    Some(dir) => dir.clone(),
                    None => self.hub.read(cx).active_account_dir(),
                };
                (spec.agent.clone(), p, account)
            }),
            (_, Some(r)) => Some((
                r.agent.clone(),
                r.cwd().to_path_buf(),
                self.thread_account.clone(),
            )),
            _ => None,
        };
        let Some(key) = key else { return };
        if self.disc_key.as_ref() == Some(&key) {
            return;
        }
        self.disc_key = Some(key.clone());
        self.discovered.clear();
        let (kind, cwd, account) = key;
        let task = cx.background_spawn(async move {
            let dir = account.as_deref().map(std::path::Path::new);
            agents_driver::commands::discover_for(&kind, &cwd, dir)
        });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                this.discovered = found;
                this.cstate_dirty = true;
                cx.notify();
            });
        })
        .detach();
    }

    // ----- sync ----------------------------------------------------------------------------

    /// Brings rows, list and composer in line with the thread. Cheap when nothing changed.
    pub(crate) fn sync(&mut self, cx: &mut Context<Self>) {
        if let Some(rt) = self.runtime.clone() {
            let rev = rt.revision();
            let force = std::mem::take(&mut self.dirty);
            if rev != self.synced_rev || force {
                self.synced_rev = rev;
                let cache = &mut self.cache;
                let options = self.hub.read(cx).limit_options(rt.id()).cloned();
                let scheduled = self.limit_scheduled;
                let mut no_limit = false;
                let (rows, meta) = rt.with_state(|st| {
                    let mut rows = build_rows(st, cache);
                    match &st.limit {
                        Some(hit) => {
                            // The card replaces the error text of the turn that hit the limit.
                            rows.retain(|r| r.key != RowKey::Error);
                            let alts = options
                                .as_ref()
                                .filter(|o| o.detected_ms == hit.detected_ms)
                                .map(|o| o.alternatives.as_slice());
                            let can_wait = st
                                .messages
                                .iter()
                                .rev()
                                .any(|m| m.role == chat_core::Role::User);
                            let card = limit_card::card(
                                hit,
                                chat_core::now_ms(),
                                alts,
                                scheduled,
                                can_wait,
                            );
                            rows.push(limit_row(card));
                        }
                        None => no_limit = true,
                    }
                    (
                        rows,
                        Meta {
                            status: st.status,
                            model: st.model.clone(),
                            context: st.context,
                            plan: st.plan.clone(),
                            info: st.info.clone(),
                            last_turn: st.last_turn_tokens(),
                            totals: st.usage,
                            turns: st.turn_count(),
                            last_user: st
                                .messages
                                .iter()
                                .rev()
                                .find(|m| m.role == chat_core::Role::User)
                                .map(|m| m.plain_text()),
                            compacted_at_turn: st.compacted_at_turn,
                            thread_auto_off: st.auto_compact_off,
                        },
                    )
                });
                self.meta = meta;
                if no_limit {
                    self.limit_scheduled = None;
                }
                let record = rt.record();
                self.near_limit = rt.with_state(|st| limit_card::near_limit(&st.rate_limits));
                if self.pending_perm == Some(record.permission) {
                    self.pending_perm = None;
                }
                if self
                    .pending_model
                    .as_ref()
                    .is_some_and(|m| *m == record.model)
                {
                    self.pending_model = None;
                }
                if self
                    .pending_effort
                    .as_ref()
                    .is_some_and(|e| *e == record.effort)
                {
                    self.pending_effort = None;
                }
                self.record = Some(record);
                let new_keys = keys_of(&rows);
                if let Some(sp) = diff_rows(&self.keys, &new_keys) {
                    self.list.splice(sp.old, sp.new_len);
                }
                self.start_send_anim(&new_keys);
                self.rows = rows;
                self.keys = new_keys;
                // The conversation changed: refresh the open find bar against the new text.
                self.find_refresh();
                self.reveal_plan();
                if std::mem::take(&mut self.snap_bottom) {
                    // Jump to the end and follow it again.
                    self.list.reset(self.rows.len());
                }
                self.cstate_dirty = true;
            }
        }
        self.refresh_discovered(cx);
        // Read-only: the app owns the list. Hosts without the global (demos, tests) show no chip.
        let scheduled = match (
            self.record.as_ref(),
            cx.try_global::<crate::hub::ScheduleGlobal>(),
        ) {
            (Some(r), Some(global)) => crate::hub::pending_for_thread(&global.0, r.id),
            _ => Vec::new(),
        };
        if scheduled != self.scheduled {
            self.scheduled = scheduled;
            cx.notify();
        }
        if std::mem::take(&mut self.cstate_dirty) {
            let state = self.composer_state(cx);
            self.composer.update(cx, |c, cx| {
                c.set_state(state, cx);
            });
        }
    }

    /// The context chip, tokens and compaction switches of a live thread (see `Hygiene`).
    fn hygiene(&self, id: chat_core::ThreadId, agent: &AgentKind, hub: &ChatHub) -> Hygiene {
        let setting = hub.compact_setting(agent);
        let native = chat_core::compact::native_compact(agent);
        let facts = chat_core::compact::CompactFacts {
            busy: self.meta.status.is_busy(),
            percent: self.meta.context.map(|c| c.percent),
            turns: self.meta.turns,
            compacted_at_turn: self.meta.compacted_at_turn,
            native,
            setting,
            thread_off: self.meta.thread_auto_off,
        };
        Hygiene {
            thread: Some(id),
            chip: chat_core::compact::chip(&facts),
            turns: self.meta.turns,
            last_user: self.meta.last_user.clone(),
            last_turn: self.meta.last_turn,
            totals: self.meta.totals,
            compact: Some(CompactInfo {
                native,
                enabled: setting.enabled,
                at_percent: setting.at_percent,
                thread_on: !self.meta.thread_auto_off,
            }),
        }
    }

    pub(crate) fn composer_state(&self, cx: &App) -> ComposerState {
        let hub = self.hub.read(cx);
        let agents = hub.agents().to_vec();
        let palette = |agent: &AgentKind, info: &chat_core::AgentInfo| {
            crate::slash::palette(agent, &info.commands, &self.discovered)
        };
        match (&self.mode, &self.record) {
            (ViewMode::Draft { spec, .. }, _) => ComposerState {
                working: false,
                context: None,
                permission: spec.permission,
                can_edit_permission: true,
                agent: spec.agent.clone(),
                model: spec.model.clone(),
                effort: spec.effort.clone(),
                account: spec
                    .account
                    .clone()
                    .unwrap_or_else(|| hub.active_account_dir()),
                agents,
                project_root: spec.project.clone(),
                branch: None,
                path: None,
                plan: None,
                placeholder: "Escribe lo que quieres hacer…".into(),
                commands: palette(&spec.agent, &chat_core::AgentInfo::default()),
                info: chat_core::AgentInfo::default(),
                can_schedule: false,
                hygiene: Hygiene::default(),
            },
            (_, Some(r)) => ComposerState {
                working: self.meta.status.is_busy(),
                context: self.meta.context,
                permission: self.pending_perm.unwrap_or(r.permission),
                can_edit_permission: !self.meta.status.is_busy(),
                agent: r.agent.clone(),
                model: match &self.pending_model {
                    Some(m) => m.clone(),
                    None => r.model.clone().or_else(|| self.meta.model.clone()),
                },
                effort: match &self.pending_effort {
                    Some(e) => e.clone(),
                    None => r.effort.clone(),
                },
                account: self.thread_account.clone(),
                agents,
                project_root: Some(r.cwd().to_path_buf()),
                branch: self.branch.clone(),
                path: Some(r.cwd().to_path_buf()),
                plan: self.meta.plan.clone(),
                placeholder: "Escribe un mensaje…  (@ archivos, / comandos)".into(),
                commands: palette(&r.agent, &self.meta.info),
                info: self.meta.info.clone(),
                can_schedule: true,
                hygiene: self.hygiene(r.id, &r.agent, hub),
            },
            _ => ComposerState {
                agents,
                ..ComposerState::default()
            },
        }
    }

    // ----- actions -------------------------------------------------------------------------

    /// Expands or collapses a row, re-measuring only that item.
    pub fn toggle(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.clone());
        }
        if let Some(ix) = self.keys.iter().position(|(k, _)| k == key) {
            self.list.splice(ix..ix + 1, 1);
        }
        cx.notify();
    }

    pub(crate) fn set_notice(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        cx.notify();
    }

    /// Re-measures the list item of `key` (the card of a structured question changed).
    pub(crate) fn refresh_row(&mut self, key: &RowKey, cx: &mut Context<Self>) {
        if let Some(ix) = self.keys.iter().position(|(k, _)| k == key) {
            self.list.splice(ix..ix + 1, 1);
        }
        cx.notify();
    }

    /// Answers an approval row (Permitir / Rechazar / Siempre).
    pub fn approve(
        &mut self,
        request_id: &str,
        decision: ApprovalDecision,
        cx: &mut Context<Self>,
    ) {
        let Some(rt) = &self.runtime else { return };
        if let Err(e) = rt.approve(request_id, decision) {
            let msg = format!("No se pudo responder al permiso: {e}");
            self.set_notice(msg, cx);
        }
    }

    /// Sends a message right away: when the agent is busy, it is queued and immediately promoted
    /// with `send_queued_now` (which interrupts the current turn); otherwise it is a normal send.
    pub fn send_now(&mut self, text: String, attachments: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.hide_resume();
        let Some(rt) = self.runtime.clone() else {
            self.send(text, attachments, cx);
            return;
        };
        let busy = rt.with_state(|st| st.status.is_busy());
        self.notice = None;
        if self.handle_slash(&text, cx) {
            return;
        }
        if !busy {
            self.send(text, attachments, cx);
            return;
        }
        self.send_now_pending = true;
        if let Err(e) = rt.send(text, attachments) {
            self.send_now_pending = false;
            self.set_notice(format!("No se pudo enviar: {e}"), cx);
        }
        cx.notify();
    }

    /// Sends a message to the thread (or creates it first, for a draft).
    pub fn send(&mut self, text: String, attachments: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.notice = None;
        if self.handle_slash(&text, cx) {
            return;
        }
        // `@diagrama:<tabla>`: ask the host for Dronte's diagram card (only when Dronte is there).
        if crate::dronte::present(cx) {
            let tables = crate::dronte::diagram_mentions(&text);
            if !tables.is_empty() {
                let root = Some(self.cwd());
                self.hub.update(cx, |h, cx| {
                    for table in tables {
                        h.emit_event(
                            crate::hub::ChatEvent::ShowDiagram {
                                table,
                                root: root.clone(),
                            },
                            cx,
                        );
                    }
                });
            }
        }
        if !text.trim().is_empty() || !attachments.is_empty() {
            self.hide_resume();
        }
        if let Some(rt) = self.runtime.clone() {
            self.snap_bottom = true;
            let taste = self.taste_for_first_message(cx);
            let with_taste = taste.is_some();
            if let Some(block) = taste {
                rt.set_next_context(block);
            }
            self.memory_before_send(cx);
            self.memory_apply(&rt);
            match rt.send(text, attachments) {
                Ok(()) => self.taste_sent(with_taste),
                Err(e) => self.set_notice(format!("No se pudo enviar: {e}"), cx),
            }
            cx.notify();
            return;
        }
        // Decided now (the draft is about to become a thread), delivered once the thread exists.
        self.memory_before_send(cx);
        let taste = self.taste_for_first_message(cx);
        let ViewMode::Draft {
            spec,
            creating,
            error,
        } = &mut self.mode
        else {
            return;
        };
        if *creating {
            return;
        }
        if spec.account.is_none() {
            spec.account = Some(self.hub.read(cx).active_account_dir());
        }
        // a draft that picked no model starts with the agent's default the user chose
        if spec.model.is_none() {
            spec.model = self
                .hub
                .read(cx)
                .model_prefs(&spec.agent)
                .default_model()
                .map(str::to_string);
        }
        let thread_spec = match spec.to_thread_spec() {
            Ok(s) => s,
            Err(why) => {
                *error = Some(why.to_string());
                // Put the text back: nothing was sent.
                self.composer.update(cx, |c, cx| c.set_text(&text, cx));
                cx.notify();
                return;
            }
        };
        *creating = true;
        *error = None;
        let store = self.hub.read(cx).store().clone();
        let task = cx.background_spawn(async move {
            let rec = store.create_thread(thread_spec)?;
            store.open(rec.id)
        });
        cx.spawn(async move |this, cx| {
            let res: Result<ThreadRuntime, ChatError> = task.await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(rt) => {
                    let with_taste = taste.is_some();
                    if let Some(block) = taste {
                        rt.set_next_context(block);
                    }
                    this.memory_apply(&rt);
                    let sent = rt.send(text.clone(), attachments);
                    this.snap_bottom = true;
                    this.taste_sent(with_taste && sent.is_ok());
                    this.bind_runtime(rt, cx);
                    if let Err(e) = sent {
                        this.set_notice(format!("No se pudo enviar: {e}"), cx);
                    }
                }
                Err(e) => {
                    if let ViewMode::Draft {
                        creating, error, ..
                    } = &mut this.mode
                    {
                        *creating = false;
                        *error = Some(format!("No se pudo crear el hilo: {e}"));
                    }
                    let t = text.clone();
                    this.composer.update(cx, |c, cx| c.set_text(&t, cx));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Native answers to slash commands the agent cannot run in the chat. `true` when the line
    /// was consumed (nothing is sent to the agent).
    fn handle_slash(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        use chat_core::slash::{Native, SlashAction, classify};
        if self.taste_slash(text, cx) {
            return true;
        }
        let agent = match (&self.mode, &self.record) {
            (ViewMode::Draft { spec, .. }, _) => spec.agent.clone(),
            (_, Some(r)) => r.agent.clone(),
            _ => return false,
        };
        let action = classify(text, &agent, &self.meta.info);
        match action {
            SlashAction::Send | SlashAction::Agent => false,
            SlashAction::Native(Native::Reload) => {
                agents_driver::commands::invalidate();
                self.disc_key = None;
                self.refresh_discovered(cx);
                let msg = "Skills y comandos recargados desde el disco.".to_string();
                match &self.runtime {
                    Some(rt) => rt.note(&msg),
                    None => self.set_notice(msg, cx),
                }
                cx.notify();
                true
            }
            SlashAction::Native(Native::Plans) => {
                self.request_plans(cx);
                true
            }
            SlashAction::Native(n) => {
                self.composer.update(cx, |c, cx| match n {
                    Native::Mcp | Native::Context => c.open_info(cx),
                    Native::Mode => c.open_popup_named("permission", cx),
                    Native::Model => c.open_popup_named("model", cx),
                    Native::Reload | Native::Plans => {}
                });
                true
            }
            SlashAction::Unavailable(why) => {
                match &self.runtime {
                    Some(rt) => rt.note(&why),
                    None => self.set_notice(why, cx),
                }
                cx.notify();
                true
            }
        }
    }

    /// Files or folders dropped on the chat (the conversation, the composer, or the app's file
    /// tree through the shell): `@relative/path` mentions inside the project, images and outside
    /// files attached. The shell calls this for tree drags.
    pub fn drop_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        // The composer learns its project on the first paint (see `sync`). A chat the shell opened
        // a moment ago is not painted yet, and its files would be attached instead of mentioned.
        if std::mem::take(&mut self.cstate_dirty) {
            let state = self.composer_state(cx);
            self.composer.update(cx, |c, cx| {
                c.set_state(state, cx);
            });
        }
        let paths = paths.to_vec();
        self.composer.update(cx, |c, cx| c.add_dropped(&paths, cx));
    }

    /// Interrupts the running turn.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(Err(e)) = self.runtime.as_ref().map(ThreadRuntime::interrupt) {
            let msg = format!("No se pudo detener: {e}");
            self.set_notice(msg, cx);
        }
    }

    fn on_composer(&mut self, ev: ComposerEvent, cx: &mut Context<Self>) {
        match ev {
            ComposerEvent::Send { text, attachments } => {
                self.send_mark = Some(ui_kit::motion::now());
                self.send(text, attachments, cx)
            }
            ComposerEvent::SendNow { text, attachments } => {
                self.send_mark = Some(ui_kit::motion::now());
                self.send_now(text, attachments, cx)
            }
            ComposerEvent::OpenImage(path) => {
                self.pending_image = Some(path);
                cx.notify();
            }
            ComposerEvent::CreateTaskFromAttachment(path) => {
                let root = Some(self.cwd());
                self.hub.update(cx, |h, cx| {
                    h.emit_event(
                        crate::hub::ChatEvent::CreateTaskFromAttachment { path, root },
                        cx,
                    );
                });
            }
            ComposerEvent::Schedule {
                text,
                attachments,
                at_ms,
            } => {
                if let Some(thread) = self.thread_id() {
                    self.hub.update(cx, |h, cx| {
                        h.emit_event(
                            crate::hub::ChatEvent::Schedule {
                                thread,
                                text,
                                attachments,
                                at_ms,
                            },
                            cx,
                        );
                    });
                }
            }
            ComposerEvent::Stop => self.stop(cx),
            ComposerEvent::Control(req) => {
                if let Some(Err(e)) = self.runtime.as_ref().map(|rt| rt.control(req)) {
                    self.set_notice(format!("No se pudo consultar al agente: {e}"), cx);
                }
            }
            ComposerEvent::SetAgentMode(id) => {
                let req = agents_driver::ControlRequest::SetMode(id);
                if let Some(Err(e)) = self.runtime.as_ref().map(|rt| rt.control(req)) {
                    self.set_notice(format!("No se pudo cambiar el modo: {e}"), cx);
                }
            }
            ComposerEvent::SetPermission(mode) => match (&mut self.mode, self.runtime.clone()) {
                (ViewMode::Draft { spec, .. }, _) => {
                    spec.permission = mode;
                    self.cstate_dirty = true;
                    cx.notify();
                }
                (_, Some(rt)) => match rt.set_permission_live(mode) {
                    Ok(()) => {
                        self.pending_perm = Some(mode);
                        self.cstate_dirty = true;
                        cx.notify();
                    }
                    Err(e) => self.set_notice(format!("No se pudo cambiar el permiso: {e}"), cx),
                },
                _ => {}
            },
            ComposerEvent::SetModel(model) => match (&mut self.mode, self.runtime.clone()) {
                (ViewMode::Draft { spec, .. }, _) => {
                    spec.model = model;
                    self.cstate_dirty = true;
                    cx.notify();
                }
                (_, Some(rt)) => {
                    let agent = self
                        .record
                        .as_ref()
                        .map(|r| r.agent.clone())
                        .unwrap_or(AgentKind::ClaudeCode);
                    match rt.switch_agent_or_model(agent, model.clone()) {
                        Ok(()) => {
                            self.pending_model = Some(model);
                            self.cstate_dirty = true;
                            cx.notify();
                        }
                        Err(e) => self.set_notice(format!("No se pudo cambiar el modelo: {e}"), cx),
                    }
                }
                _ => {}
            },
            ComposerEvent::SetEffort(effort) => match (&mut self.mode, self.runtime.clone()) {
                (ViewMode::Draft { spec, .. }, _) => {
                    spec.effort = effort;
                    self.cstate_dirty = true;
                    cx.notify();
                }
                (_, Some(rt)) => {
                    let rec = self.record.clone();
                    let agent = rec
                        .as_ref()
                        .map(|r| r.agent.clone())
                        .unwrap_or(AgentKind::ClaudeCode);
                    let model = match &self.pending_model {
                        Some(m) => m.clone(),
                        None => rec.as_ref().and_then(|r| r.model.clone()),
                    };
                    match rt.switch_with_effort(agent, model, effort.clone()) {
                        Ok(()) => {
                            self.pending_effort = Some(effort);
                            self.cstate_dirty = true;
                            cx.notify();
                        }
                        Err(e) => {
                            self.set_notice(format!("No se pudo cambiar el esfuerzo: {e}"), cx)
                        }
                    }
                }
                _ => {}
            },
            ComposerEvent::SetAccount(dir) => match (&mut self.mode, self.runtime.clone()) {
                (ViewMode::Draft { spec, .. }, _) => {
                    spec.account = Some(dir);
                    self.cstate_dirty = true;
                    self.refresh_discovered(cx);
                    cx.notify();
                }
                (_, Some(rt)) => {
                    let hub = self.hub.read(cx);
                    let acct = dir
                        .as_deref()
                        .and_then(|d| hub.claude_accounts().iter().find(|a| a.config_dir == d));
                    let label = acct.map_or("Predeterminada".to_string(), |a| a.name.clone());
                    let share = acct.is_some_and(|a| a.share_settings);
                    match rt.switch_account(dir.clone(), label, share) {
                        Ok(()) => {
                            self.thread_account = dir;
                            self.cstate_dirty = true;
                            self.refresh_discovered(cx);
                            cx.notify();
                        }
                        Err(e) => self.set_notice(format!("No se pudo cambiar de cuenta: {e}"), cx),
                    }
                }
                _ => {}
            },
            ComposerEvent::PickAgent(kind) => match (&mut self.mode, self.runtime.clone()) {
                (ViewMode::Draft { spec, .. }, _) => {
                    spec.agent = kind;
                    spec.model = None;
                    spec.effort = None;
                    self.cstate_dirty = true;
                    self.composer.update(cx, |c, cx| c.close_popup(cx));
                    cx.notify();
                }
                (_, Some(rt)) => {
                    let target = kind.clone();
                    let task =
                        cx.background_spawn(async move { rt.handoff_preview(&target, None) });
                    cx.spawn(async move |this, cx| {
                        let text = task.await.ok().flatten();
                        let _ = this.update(cx, |this, cx| {
                            this.composer
                                .update(cx, |c, cx| c.set_handoff_preview(&kind, text, cx));
                        });
                    })
                    .detach();
                }
                _ => {}
            },
            ComposerEvent::ConfirmSwitch { agent, model } => {
                if let Some(Err(e)) = self
                    .runtime
                    .as_ref()
                    .map(|rt| rt.switch_agent_or_model(agent, model))
                {
                    let msg = format!("No se pudo cambiar de agente: {e}");
                    self.set_notice(msg, cx);
                }
            }
            ComposerEvent::UseAsDefault(start) => {
                self.hub.update(cx, |h, cx| h.set_default_start(start, cx));
            }
            ComposerEvent::NewLike => {
                if let Some(thread) = self.thread_id() {
                    self.hub
                        .update(cx, |h, cx| h.emit_event(ChatEvent::NewLike { thread }, cx));
                }
            }
        }
        self.note_start_used(cx);
    }

    // ----- title ---------------------------------------------------------------------------

    /// Opens the in-place title editor of the thread header (the host can call it from the tab's
    /// "Renombrar" action). No-op for a draft.
    pub fn begin_rename_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_rename(window, cx);
    }

    fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rec) = &self.record else { return };
        let title = rec.display_title().to_string();
        let theme = self.theme;
        let field = cx.new(|cx| {
            let mut f = ui_kit::TextField::new(theme, cx)
                .bare()
                .placeholder("Título del hilo")
                .font_size(theme.typography.ui_size_lg);
            f.set_text(&title, cx);
            f
        });
        let focus = field.read(cx).focus_handle(cx);
        self.title_subs = vec![
            cx.subscribe(
                &field,
                |this, f, ev: &ui_kit::TextFieldEvent, cx| match ev {
                    ui_kit::TextFieldEvent::Submit => {
                        this.commit_rename(f.read(cx).text().to_string(), cx)
                    }
                    ui_kit::TextFieldEvent::Cancel => this.cancel_rename(cx),
                    _ => {}
                },
            ),
            cx.on_focus_out(&focus, window, |this, _e, _w, cx| {
                if let Some(f) = this.title_edit.clone() {
                    let t = f.read(cx).text().to_string();
                    this.commit_rename(t, cx);
                }
            }),
        ];
        window.focus(&focus);
        self.title_edit = Some(field);
        cx.notify();
    }

    fn commit_rename(&mut self, text: String, cx: &mut Context<Self>) {
        if self.title_edit.take().is_none() {
            return;
        }
        self.title_subs.clear();
        let text = text.trim().to_string();
        if let (Some(id), Some(rec)) = (self.thread_id(), &self.record)
            && !text.is_empty()
            && text != rec.display_title()
        {
            self.hub.update(cx, |h, cx| h.rename_thread(id, text, cx));
        }
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.title_edit.take().is_some() {
            self.title_subs.clear();
            cx.notify();
        }
    }

    // ----- rendering -----------------------------------------------------------------------

    pub(crate) fn column(&self, content: impl IntoElement) -> impl IntoElement {
        let max = self.column_max();
        div()
            .w_full()
            .flex()
            .flex_row()
            .justify_center()
            .px(px(24.0))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .when_some(max, |d, w| d.max_w(px(w)))
                    .child(content),
            )
    }

    fn header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let rec = self.record.clone();
        let title: AnyElement = match (&self.title_edit, &rec) {
            (Some(f), _) => div()
                .w(px(380.0))
                .max_w_full()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(Radius::CONTROL))
                .bg(c.surface_2)
                .child(f.clone())
                .into_any_element(),
            (None, Some(r)) => div()
                .id("chat-title")
                .min_w_0()
                .flex_shrink()
                .max_w(px(520.0))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(Radius::CONTROL))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(ty.ui_size_lg))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.text)
                .cursor_text()
                .hover(move |s| s.bg(c.surface_2))
                .tooltip(ui_kit::Tooltip::text(&t, "Clic para renombrar"))
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.begin_rename(window, cx)),
                )
                .child(SharedString::from(r.display_title().to_string()))
                .into_any_element(),
            _ => div().into_any_element(),
        };
        let crumb = rec.as_ref().map(|r| {
            let project = project_name(&r.project_root);
            match &r.worktree_path {
                Some(w) => format!("{project} › {}", project_name(w)),
                None => match &self.branch {
                    Some(b) => format!("{project} › {b}"),
                    None => project,
                },
            }
        });
        let agent = rec.as_ref().map(|r| {
            let model = match &self.pending_model {
                Some(m) => m.clone(),
                None => r.model.clone().or_else(|| self.meta.model.clone()),
            };
            (agent_mark(&r.agent), model_label(model.as_deref()))
        });
        let cost = self.cost_label(cx);
        // With several Claude accounts, which one this chat runs on (click: the composer's menu).
        let account = rec
            .as_ref()
            .filter(|r| r.agent == AgentKind::ClaudeCode)
            .and_then(|_| {
                let accounts = self.hub.read(cx).claude_accounts();
                (!accounts.is_empty()).then(|| {
                    accounts
                        .iter()
                        .find(|a| Some(&a.config_dir) == self.thread_account.as_ref())
                        .map_or("Predeterminada".to_string(), |a| a.name.clone())
                })
            });
        let menu = rec.is_some().then(|| self.thread_menu(window, cx));
        let plans_button = rec.is_some().then(|| {
            IconButton::new("thread-plans", &t, Icon::List)
                .size(28.0)
                .tooltip("Planes (/plans)")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.request_plans(cx)))
        });
        let narrow = self.viewport_w < 640.0;
        let inner = div()
            .h(px(52.0))
            .w_full()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .font_family(ty.ui_family)
            .child(title)
            .children(self.dronte_origin_chip())
            .when(!narrow, |d| {
                d.children(crumb.map(|b| {
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .child(SharedString::from(b))
                }))
            })
            .child(div().flex_1())
            .children(self.context_meter())
            .children(cost.map(|(text, tip)| {
                div()
                    .id("chat-cost")
                    .flex_none()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .tooltip(ui_kit::Tooltip::text(&t, tip))
                    .child(SharedString::from(text))
            }))
            .children(account.map(|name| {
                div()
                    .id("chat-account")
                    .flex_none()
                    .max_w(px(140.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(Radius::CHIP))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(c.surface_2))
                    .tooltip(ui_kit::Tooltip::text(&t, "Cuenta de Claude de este chat"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.composer.update(cx, |c, cx| c.toggle_account_menu(cx));
                    }))
                    .child(SharedString::from(name))
            }))
            .children(agent.map(|(mark, model)| {
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .child(agent_icon(mark, 16.0, c.muted))
                    .child(model)
            }))
            .children(plans_button)
            .children(menu);
        div()
            .w_full()
            .flex_none()
            .child(self.column(inner))
            .into_any_element()
    }

    fn notice_line(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self.notice.clone()?;
        let t = self.theme;
        let c = t.colors;
        Some(
            div()
                .id("chat-notice")
                .w_full()
                .mb(px(6.0))
                .px(px(14.0))
                .py(px(8.0))
                .rounded(px(Radius::XS))
                .bg(c.surface_1)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(12.5))
                .text_color(c.error)
                .child(icon(Icon::Alert, 16.0, c.error))
                .child(div().flex_1().min_w_0().child(SharedString::from(n)))
                .child(
                    div()
                        .id("chat-notice-x")
                        .size(px(20.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(Radius::CHIP))
                        .cursor_pointer()
                        .hover(move |s| s.bg(c.surface_3))
                        .child(icon(Icon::Close, 10.0, c.muted))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.notice = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// How many pending messages the chip counts (tests).
    #[cfg(test)]
    pub(crate) fn scheduled_len(&self) -> usize {
        self.scheduled.len()
    }

    /// The "1 programado · 14:30" chip over the composer, when this thread has pending messages.
    /// The discreet chip above the composer when a window is close to its limit.
    fn near_limit_chip(&self) -> Option<AnyElement> {
        let text = self.near_limit.clone()?;
        Some(
            div()
                .flex()
                .flex_row()
                .pb(px(6.0))
                .child(
                    ui_kit::Chip::new("chat-near-limit", &self.theme, text)
                        .icon(Icon::Alert)
                        .compact(true),
                )
                .into_any_element(),
        )
    }

    /// A usage limit of this thread is new: the host is asked which agents can take over. Once per
    /// limit (the key is its detection time).
    fn announce_limit(&mut self, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        let Some(hit) = rt.with_state(|st| st.limit.clone()) else {
            return;
        };
        if self.limit_asked == Some(hit.detected_ms) {
            return;
        }
        self.limit_asked = Some(hit.detected_ms);
        let thread = rt.id();
        self.hub.update(cx, |h, cx| {
            h.emit_event(ChatEvent::LimitReached { thread, hit }, cx)
        });
    }

    /// "Continuar con ..." on the limit card: the handoff to that agent (the same path as a switch).
    pub(crate) fn choose_limit_option(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        let alt = self
            .hub
            .read(cx)
            .limit_options(rt.id())
            .and_then(|o| o.alternatives.get(ix).cloned());
        let Some(alt) = alt else {
            return;
        };
        match rt.switch_agent_or_model(alt.agent, alt.model) {
            Ok(()) => {
                self.dirty = true;
                cx.notify();
            }
            Err(e) => self.set_notice(format!("No se pudo cambiar de agente: {e}"), cx),
        }
    }

    /// "Esperar al reinicio" on the limit card: the last message is scheduled for the reset.
    pub(crate) fn wait_for_limit_reset(&mut self, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        let (at, prompt) = rt.with_state(|st| {
            (
                st.limit.as_ref().and_then(|h| h.resets_at_ms),
                st.messages
                    .iter()
                    .rev()
                    .find(|m| m.role == chat_core::Role::User)
                    .map(|m| (m.plain_text(), m.attachments.clone())),
            )
        });
        let prompt = prompt.filter(|(text, files)| !text.trim().is_empty() || !files.is_empty());
        let (Some(at), Some((text, attachments))) = (at, prompt) else {
            return;
        };
        let thread = rt.id();
        self.limit_scheduled = Some(at);
        self.hub.update(cx, |h, cx| {
            h.emit_event(
                ChatEvent::Schedule {
                    thread,
                    text,
                    attachments,
                    at_ms: at,
                },
                cx,
            )
        });
        self.dirty = true;
        cx.notify();
    }

    fn scheduled_chip(&self) -> Option<AnyElement> {
        if self.scheduled.is_empty() {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let count = self.scheduled.len();
        let label = if count == 1 {
            "1 programado".to_string()
        } else {
            format!("{count} programados")
        };
        let when = store::format_when(self.scheduled[0].at_ms, store::now_ms());
        let text = if when.is_empty() {
            label
        } else {
            format!("{label} · {when}")
        };
        let hub = self.hub.clone();
        Some(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .child(
                    div()
                        .id("chat-scheduled")
                        .debug_selector(|| "chat-scheduled".to_string())
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(10.0))
                        .py(px(4.0))
                        .mb(px(6.0))
                        .rounded(px(Radius::PILL))
                        .bg(c.surface_2)
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .hover(|d| d.bg(c.surface_3))
                        .tooltip(ui_kit::Tooltip::text(&t, "Ver los mensajes programados"))
                        .on_click(move |_, _, cx| {
                            hub.update(cx, |h, cx| {
                                h.emit_event(crate::hub::ChatEvent::OpenSchedules, cx)
                            })
                        })
                        .child(icon(Icon::History, 14.0, c.muted))
                        .child(SharedString::from(text)),
                )
                .into_any_element(),
        )
    }

    // ----- message queue -------------------------------------------------------------------

    /// Sends a queued message right now, interrupting the current turn.
    pub fn queue_send_now(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        if let Err(e) = rt.send_queued_now(id) {
            self.hub
                .update(cx, |h, cx| h.report_error("no se pudo enviar ahora", e, cx));
        }
    }

    /// Returns a queued message to the composer and removes it from the queue.
    pub fn queue_edit(&mut self, id: i64, text: String, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        if let Err(e) = rt.remove_queued(id) {
            self.hub.update(cx, |h, cx| {
                h.report_error("no se pudo editar la cola", e, cx)
            });
            return;
        }
        self.composer.update(cx, |c, cx| c.set_text(&text, cx));
        cx.notify();
    }

    /// Drops a queued message.
    pub fn queue_remove(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        if let Err(e) = rt.remove_queued(id) {
            self.hub.update(cx, |h, cx| {
                h.report_error("no se pudo quitar de la cola", e, cx)
            });
        }
    }

    /// Resumes automatic delivery after a failed or interrupted turn.
    pub fn queue_resume(&mut self, cx: &mut Context<Self>) {
        let Some(rt) = self.runtime.clone() else {
            return;
        };
        if let Err(e) = rt.resume_queue() {
            self.hub.update(cx, |h, cx| {
                h.report_error("no se pudo reanudar la cola", e, cx)
            });
        }
    }

    /// The queue card: "En cola [N] Se envía cuando el agente termine", one row per message with
    /// send-now / edit / remove, and a "Reanudar" button while the queue is paused. The actions
    /// show on hover; the message text is always painted and shortens with an ellipsis.
    pub(crate) fn queue_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rt = self.runtime.as_ref()?;
        let queued = rt.queued();
        if queued.is_empty() {
            return None;
        }
        let paused = rt.queue_paused();
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let count = queued.len();
        let mut rows: Vec<AnyElement> = Vec::new();
        if self.queue_open {
            for q in &queued {
                let id = q.id;
                let text = q.text.clone();
                let single = q.text.lines().next().unwrap_or_default().to_string();
                let more = q.text.lines().count() > 1;
                let hovered = self.queue_hover == Some(id) || self.queue_demo_hover == Some(id);
                let actions = div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        IconButton::new(format!("queue-now-{id}"), &t, Icon::Send)
                            .size(24.0)
                            .icon_size(13.0)
                            .passthrough(true)
                            .tooltip("Enviar ahora (interrumpe el turno)")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.queue_send_now(id, cx)
                            })),
                    )
                    .child(
                        IconButton::new(format!("queue-edit-{id}"), &t, Icon::Edit)
                            .size(24.0)
                            .icon_size(13.0)
                            .passthrough(true)
                            .tooltip("Editar: lo devuelve al compositor")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let text = text.clone();
                                this.queue_edit(id, text, cx)
                            })),
                    )
                    .child(
                        IconButton::new(format!("queue-x-{id}"), &t, Icon::Trash)
                            .size(24.0)
                            .icon_size(13.0)
                            .passthrough(true)
                            .tooltip("Quitar de la cola")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.queue_remove(id, cx)
                            })),
                    );
                let actions = if hovered {
                    actions.into_any_element()
                } else {
                    actions.opacity(0.0).invisible().into_any_element()
                };
                rows.push(
                    div()
                        .id(SharedString::from(format!("queue-row-{id}")))
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(Radius::CONTROL))
                        .when(hovered, |d| d.bg(c.surface_2))
                        .on_hover(cx.listener(move |this, inside, _, cx| {
                            let next = if *inside { Some(id) } else { None };
                            if this.queue_hover != next {
                                this.queue_hover = next;
                                cx.notify();
                            }
                        }))
                        .child(
                            div()
                                .debug_selector(move || format!("queue-text-{id}"))
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.text)
                                .child(SharedString::from(if more {
                                    format!("{single} …")
                                } else {
                                    single
                                })),
                        )
                        .child(actions)
                        .into_any_element(),
                );
            }
        }
        let toggle = if self.queue_open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        Some(
            div()
                .id("chat-queue")
                .debug_selector(|| "chat-queue".to_string())
                .w_full()
                .mb(px(6.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(Radius::MD))
                .bg(c.surface_1)
                .border_1()
                .border_color(c.outline_soft)
                .flex()
                .flex_col()
                .gap(px(2.0))
                .font_family(ty.ui_family)
                .child(
                    div()
                        .id("chat-queue-head")
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(2.0))
                        .py(px(2.0))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.queue_open = !this.queue_open;
                            cx.notify();
                        }))
                        .child(div().flex_none().child(icon(toggle, 12.0, c.muted)))
                        .child(
                            div()
                                .debug_selector(|| "queue-label".to_string())
                                .flex_none()
                                .whitespace_nowrap()
                                .text_size(px(ty.ui_size_sm))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(c.text)
                                .child("En cola"),
                        )
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .rounded(px(Radius::PILL))
                                .bg(c.surface_3)
                                .text_size(px(ty.ui_size_xs))
                                .text_color(c.muted)
                                .child(SharedString::from(count.to_string())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.muted)
                                .child(if paused {
                                    "En pausa · el turno falló o se interrumpió"
                                } else {
                                    "Se envía cuando el agente termine"
                                }),
                        )
                        .children(paused.then(|| {
                            Button::tonal("queue-resume", &t, "Reanudar")
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.queue_resume(cx)
                                    }),
                                )
                                .into_any_element()
                        })),
                )
                .children(rows),
        )
        .map(|d| d.into_any_element())
    }

    /// Demos / screenshots: show the action buttons of queue row `id` as if hovered (no input).
    pub fn debug_hover_queue(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        self.queue_demo_hover = id;
        cx.notify();
    }

    /// Demos / screenshots: hover the first queued message (the actions show, the text stays).
    pub fn debug_hover_first_queue(&mut self, cx: &mut Context<Self>) {
        self.queue_demo_hover = self
            .runtime
            .as_ref()
            .and_then(|rt| rt.queued().first().map(|q| q.id));
        cx.notify();
    }

    /// A left press on a message's text starts a possible selection drag. While it lasts the hover
    /// probe is suspended, so no bar appears or disappears under the pointer and the text cannot
    /// move away from the drag.
    pub(crate) fn begin_selection_drag(&mut self, cx: &mut Context<Self>) {
        if !self.selecting {
            self.selecting = true;
            cx.notify();
        }
    }

    /// The left button is up: hover can follow the pointer again.
    pub(crate) fn end_selection_drag(&mut self, cx: &mut Context<Self>) {
        if self.selecting {
            self.selecting = false;
            cx.notify();
        }
    }

    /// Window-level release watcher: ends [`Self::selecting`] wherever the button comes up (also
    /// outside the chat). While selecting, a move with no button covers a release the window
    /// missed. Absolute and hitbox-less: it neither paints nor takes space.
    fn drag_probe(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        let up = this.clone();
        let moved = this;
        let selecting = self.selecting;
        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event(move |ev: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Capture && ev.button == MouseButton::Left {
                        up.update(cx, |v, cx| v.end_selection_drag(cx)).ok();
                    }
                });
                if selecting {
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Capture
                            && ev.pressed_button != Some(MouseButton::Left)
                        {
                            moved.update(cx, |v, cx| v.end_selection_drag(cx)).ok();
                        }
                    });
                }
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    fn render_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ty = self.theme.typography;
        self.sync(cx);
        let t = self.theme;
        let c = t.colors;
        let header = self.header(window, cx);
        let find_bar = self.find.open.then(|| self.render_find_bar(cx));
        let deleg = self.delegation_block(cx);
        let body: AnyElement = if self.rows.is_empty() {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child("Escribe un mensaje para empezar.")
                .into_any_element()
        } else if self.static_rows {
            // The tail of the conversation (the last reply and its footer) fits without a scroll
            // surface, so `PrintWindow` captures it.
            let start = self.rows.len().saturating_sub(3);
            let rows: Vec<AnyElement> = (start..self.rows.len())
                .map(|ix| self.render_static_row(ix, window, cx))
                .collect();
            div()
                .w(px(self.viewport_w))
                .h_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .justify_end()
                .overflow_hidden()
                .child(
                    div()
                        .id("static-rows")
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .children(rows),
                )
                .into_any_element()
        } else {
            list(
                self.list.clone(),
                cx.processor(|this, ix: usize, w, cx| this.render_row(ix, w, cx)),
            )
            .size_full()
            .into_any_element()
        };
        let compact_hint = self.compact_suggestion(cx);
        let taste_card = self.taste_card(cx);
        let memory_chip = self.memory_chip(cx);
        let dronte_report = self.dronte_report_card(cx);
        let dronte_diagram = self.dronte_diagram_card(cx);
        let composer = div().w_full().flex_none().pt(px(8.0)).pb(px(14.0)).child(
            self.column(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .children(deleg)
                    .children(compact_hint)
                    .children(self.notice_line(cx))
                    .children(self.toast_line())
                    .children(self.queue_card(cx))
                    .children(self.scheduled_chip())
                    .children(self.near_limit_chip())
                    .children(dronte_report)
                    .children(dronte_diagram)
                    .children(taste_card)
                    .children(memory_chip)
                    .child(self.composer.clone()),
            ),
        );
        let resume = self.resume_card(cx);
        let resume = resume.map(|card| {
            div()
                .w_full()
                .flex_none()
                .pt(px(10.0))
                .child(self.column(card))
                .into_any_element()
        });
        div()
            .w(px(self.viewport_w.max(1.0)))
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(header)
            .children(find_bar)
            .child({
                let cost = self.cost_label(cx);
                crate::status_bar::thread_bar(
                    crate::status_bar::BarData {
                        theme: self.theme,
                        thread: self.thread_id().map(|t| t.0),
                        branch: self.branch.clone(),
                        worktree: self.record.as_ref().and_then(|r| r.worktree_path.clone()),
                        cwd: self.cwd(),
                        updated_ms: self.record.as_ref().map_or(0, |r| r.updated_ms),
                        created_ms: self.record.as_ref().map_or(0, |r| r.created_ms),
                        cost,
                    },
                    cx,
                )
            })
            .child(
                div()
                    .debug_selector(|| "thread-body".to_string())
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .relative()
                    .flex()
                    .flex_col()
                    .children(resume)
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .relative()
                            .child(body),
                    )
                    .child({
                        let this = cx.entity();
                        ui_kit::DropZone::new("thread-drop", &t, "Soltar para mencionar en el chat")
                            .radius(Radius::LG)
                            .on_drop(move |paths, _, cx| {
                                this.update(cx, |v, cx| v.drop_paths(paths, cx))
                            })
                    }),
            )
            .child(composer)
            .children(self.viewer_overlay(cx))
            .into_any_element()
    }

    // ----- export --------------------------------------------------------------------------

    fn export_text(&self, format: crate::hub::ExportFormat) -> Option<String> {
        let rt = self.runtime.as_ref()?;
        Some(match format {
            crate::hub::ExportFormat::Markdown => rt.export_markdown(),
            crate::hub::ExportFormat::Handoff => rt.export_handoff_pack(),
            crate::hub::ExportFormat::Json => rt.export_json(),
        })
    }

    /// "Copiar como Markdown" / "Copiar para otro agente" / JSON to the clipboard.
    pub fn export_copy(&mut self, format: crate::hub::ExportFormat, cx: &mut Context<Self>) {
        let Some(text) = self.export_text(format) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_toast("Copiado".into(), false, cx);
    }

    /// "Guardar como Markdown…" / "Guardar como JSON…": system save dialog, written off-thread.
    pub fn export_save(&mut self, format: crate::hub::ExportFormat, cx: &mut Context<Self>) {
        let Some(text) = self.export_text(format) else {
            return;
        };
        let dir = {
            let cwd = self.cwd();
            if cwd.as_os_str().is_empty() {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            } else {
                cwd
            }
        };
        let name = match format {
            crate::hub::ExportFormat::Markdown | crate::hub::ExportFormat::Handoff => {
                "conversacion.md"
            }
            crate::hub::ExportFormat::Json => "conversacion.json",
        };
        let rx = cx.prompt_for_new_path(&dir, Some(name));
        cx.spawn(async move |this, cx| {
            let picked = rx.await.ok().and_then(|r| r.ok()).flatten();
            let Some(path) = picked else { return };
            let write = cx
                .background_executor()
                .spawn(async move { std::fs::write(path, text) })
                .await;
            let _ = this.update(cx, |this, cx| match write {
                Ok(()) => this.show_toast("Guardado".into(), false, cx),
                Err(e) => this
                    .hub
                    .update(cx, |h, cx| h.report_error("no se pudo guardar", e, cx)),
            });
        })
        .detach();
    }

    /// Opens the thread's export menu (demos / tests).
    pub fn debug_open_export(&mut self, cx: &mut Context<Self>) {
        self.menu = Some(crate::copy_ui::CopyMenu::Export);
        cx.notify();
    }

    // ----- images --------------------------------------------------------------------------

    /// The decoded preview of `path`, starting its decode off the UI thread the first time it is
    /// asked for. Bounded: at [`SHOT_THUMBS_MAX`] entries an older preview is dropped, texture
    /// included, so a long conversation of screenshots does not pin all their pixels.
    pub(crate) fn shot_thumb(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        use crate::thumb::Thumb;
        match self.shot_thumbs.get(path) {
            Some(Thumb::Ready(img)) => return Some(img.clone()),
            Some(Thumb::Loading | Thumb::Failed) => return None,
            None => {}
        }
        if self.shot_thumbs.len() >= SHOT_THUMBS_MAX {
            let victim = self
                .shot_thumbs
                .iter()
                .find(|(p, t)| p.as_path() != path && matches!(t, Thumb::Ready(_)))
                .or_else(|| self.shot_thumbs.iter().find(|(p, _)| p.as_path() != path))
                .map(|(p, _)| p.clone());
            if let Some(p) = victim
                && let Some(Thumb::Ready(img)) = self.shot_thumbs.remove(&p)
            {
                let _ = window.drop_image(img);
            }
        }
        let p = path.to_path_buf();
        self.shot_thumbs.insert(p.clone(), Thumb::Loading);
        cx.spawn(async move |this, cx| {
            let thumb = cx
                .background_executor()
                .spawn({
                    let p = p.clone();
                    async move { crate::thumb::load_thumb_sized(&p, crate::thumb::SHOT_PX) }
                })
                .await;
            let _ = this.update(cx, |c, cx| {
                c.shot_thumbs
                    .insert(p, thumb.map_or(Thumb::Failed, Thumb::Ready));
                cx.notify();
            });
        })
        .detach();
        None
    }

    /// Every image of this thread that the viewer can walk with ←/→: the composer attachments,
    /// the attachments of the sent messages and local paths used as images in Markdown.
    pub(crate) fn thread_images(&self, cx: &App) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let cwd = self.cwd();
        let mut push = |p: PathBuf| {
            if p.exists() && crate::composer::is_image_path(&p) && !out.contains(&p) {
                out.push(p);
            }
        };
        for p in self.composer.read(cx).attachments() {
            push(p.clone());
        }
        if let Some(rt) = &self.runtime {
            let st = rt.snapshot();
            for m in &st.messages {
                for p in &m.attachments {
                    push(p.clone());
                }
                let text = m.plain_text();
                if text.contains("![") {
                    let parsed = crate::md::parse_markdown(&text);
                    for p in crate::md::local_images(&parsed, &cwd) {
                        push(p);
                    }
                }
                // The screenshots the turn's tools wrote or read (the Images row).
                for p in crate::rows::message_images(m) {
                    push(p);
                }
            }
        }
        out
    }

    /// Opens the image viewer on `path` (the first image of the thread when it is not one of them).
    pub fn open_image(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.open_image_at(path, window, cx);
    }

    fn open_image_at(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let mut images = self.thread_images(cx);
        let index = images.iter().position(|p| p == &path);
        let index = match index {
            Some(ix) => ix,
            None => {
                images.insert(0, path);
                0
            }
        };
        let bounds = window.bounds();
        let scale = window.scale_factor();
        // Decode for the chat zone (not the whole window: the sidebar is not painted by the
        // overlay) and leave room for the viewer's top bar.
        let area = (
            self.viewport_w.max(240.0),
            (f32::from(bounds.size.height) - 220.0).max(160.0),
        );
        let limit = crate::viewer::DecodeLimit::new(area.0, area.1, scale);
        self.viewer = Some(crate::viewer::Viewer::new(images, index, limit, area));
        window.focus(&self.viewer_focus);
        self.spawn_viewer_decode(cx);
        cx.notify();
    }

    fn spawn_viewer_decode(&mut self, cx: &mut Context<Self>) {
        let Some(v) = &self.viewer else { return };
        let Some(path) = v.current().cloned() else {
            return;
        };
        let (limit, area) = (v.limit, v.area);
        let decode_path = path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { crate::viewer::load_view_image(&decode_path, limit) });
        self.viewer_task = Some(cx.spawn(async move |this, cx| {
            let decoded = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = &mut this.viewer
                    && v.current() == Some(&path)
                    && let Some((image, size)) = decoded
                {
                    v.image_size = (size.0 as f32, size.1 as f32);
                    v.fit = crate::viewer::fit_zoom(v.image_size, area);
                    v.zoom = 1.0;
                    v.image = Some(image);
                }
                cx.notify();
            });
        }));
    }

    /// Closes the viewer and releases its decoded bitmap.
    pub fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer_task = None;
        if let Some(mut v) = self.viewer.take()
            && let Some(image) = v.image.take()
        {
            let _ = window.drop_image(image);
        }
        cx.notify();
    }

    fn viewer_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = &mut self.viewer else { return };
        let changed = if forward { v.next() } else { v.prev() };
        if !changed {
            return;
        }
        if let Some(image) = v.image.take() {
            let _ = window.drop_image(image);
        }
        self.spawn_viewer_decode(cx);
        cx.notify();
    }

    fn viewer_mouse_down(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        if let Some(v) = &mut self.viewer {
            v.dragging = Some((f32::from(ev.position.x), f32::from(ev.position.y)));
            cx.notify();
        }
    }

    fn viewer_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some(v) = &mut self.viewer
            && let Some((lx, ly)) = v.dragging
            && ev.pressed_button == Some(MouseButton::Left)
        {
            let (x, y) = (f32::from(ev.position.x), f32::from(ev.position.y));
            v.pan.0 += x - lx;
            v.pan.1 += y - ly;
            v.dragging = Some((x, y));
            cx.notify();
        }
    }

    fn viewer_mouse_up(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = &mut self.viewer
            && v.dragging.take().is_some()
        {
            cx.notify();
        }
    }

    fn viewer_scroll(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 40.0,
        };
        if let Some(v) = &mut self.viewer {
            v.zoom_by(dy);
            cx.notify();
        }
    }

    fn viewer_copy_path(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self
            .viewer
            .as_ref()
            .and_then(crate::viewer::Viewer::current)
            && let Some(text) = path.to_str()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        }
    }

    fn viewer_reveal(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self
            .viewer
            .as_ref()
            .and_then(crate::viewer::Viewer::current)
            && let Some(text) = path.to_str()
        {
            self.hub.update(cx, |h, cx| {
                h.emit_event(
                    ChatEvent::RevealPath {
                        path: text.to_string(),
                    },
                    cx,
                )
            });
        }
    }

    fn viewer_open_external(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self
            .viewer
            .as_ref()
            .and_then(crate::viewer::Viewer::current)
            && let Some(text) = path.to_str()
        {
            self.hub.update(cx, |h, cx| {
                h.emit_event(
                    ChatEvent::OpenExternally {
                        path: text.to_string(),
                    },
                    cx,
                )
            });
        }
    }

    /// Opens the viewer at `index` of the thread's images (demos and tests, no pointer needed).
    pub fn debug_open_viewer(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let images = self.thread_images(cx);
        if images.is_empty() {
            return;
        }
        let path = images[index.min(images.len() - 1)].clone();
        self.open_image_at(path, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn viewer_is_open(&self) -> bool {
        self.viewer.is_some()
    }

    #[cfg(test)]
    pub(crate) fn viewer_has_image(&self) -> bool {
        self.viewer.as_ref().is_some_and(|v| v.image.is_some())
    }

    /// Size of the decoded viewer bitmap (physical pixels), for the memory test.
    #[cfg(test)]
    pub(crate) fn viewer_image_px(&self) -> Option<(f32, f32)> {
        self.viewer.as_ref().and_then(|v| {
            v.image.as_ref().map(|i| {
                let s = i.size(0);
                (s.width.0 as f32, s.height.0 as f32)
            })
        })
    }

    fn viewer_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let v = self.viewer.as_ref()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (dw, dh) = v.display_size();
        let pan = v.pan;
        let name = v
            .current()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Imagen".into());
        let counter = format!("{} / {}", v.index + 1, v.len());
        let image_el: AnyElement = match &v.image {
            Some(image) => img(image.clone())
                .w(px(dw))
                .h(px(dh))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            None => div()
                .size(px(48.0))
                .flex()
                .items_center()
                .justify_center()
                .child(Spinner::new(c.muted))
                .into_any_element(),
        };
        let bar_button = |id: &'static str, label: &'static str| Button::ghost(id, &t, label);
        Some(
            div()
                .id("image-viewer")
                .debug_selector(|| "image-viewer".to_string())
                .absolute()
                .size_full()
                .occlude()
                .bg(c.scrim)
                .track_focus(&self.viewer_focus)
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    match ev.keystroke.key.as_str() {
                        "escape" => this.close_viewer(window, cx),
                        "left" => this.viewer_step(false, window, cx),
                        "right" => this.viewer_step(true, window, cx),
                        _ => {}
                    }
                }))
                .on_mouse_move(
                    cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.viewer_mouse_move(ev, cx)),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| this.viewer_mouse_up(cx)),
                )
                .on_scroll_wheel(
                    cx.listener(|this, ev: &ScrollWheelEvent, _, cx| this.viewer_scroll(ev, cx)),
                )
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.close_viewer(window, cx)),
                )
                .child(
                    div()
                        .id("viewer-surface")
                        .w_full()
                        .h_full()
                        .flex()
                        .flex_col()
                        .font_family(ty.ui_family)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                this.viewer_mouse_down(ev, cx)
                            }),
                        )
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .w_full()
                                .flex_none()
                                .px(px(14.0))
                                .py(px(8.0))
                                .bg(c.surface_1)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(ty.ui_size_sm))
                                .text_color(c.text)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(SharedString::from(name)),
                                )
                                .child(div().text_color(c.muted).child(SharedString::from(counter)))
                                .child(
                                    IconButton::new("viewer-prev", &t, Icon::ChevronRight)
                                        .rotate(ui_kit::Rotation::Deg180)
                                        .size(28.0)
                                        .tooltip("Anterior (←)")
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.viewer_step(false, window, cx)
                                            },
                                        )),
                                )
                                .child(
                                    IconButton::new("viewer-next", &t, Icon::ChevronRight)
                                        .size(28.0)
                                        .tooltip("Siguiente (→)")
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.viewer_step(true, window, cx)
                                            },
                                        )),
                                )
                                .child(bar_button("viewer-fit", "Ajustar").on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        if let Some(v) = &mut this.viewer {
                                            v.fit_to_window();
                                            cx.notify();
                                        }
                                    },
                                )))
                                .child(bar_button("viewer-100", "100 %").on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        if let Some(v) = &mut this.viewer {
                                            v.actual_size();
                                            cx.notify();
                                        }
                                    },
                                )))
                                .child(bar_button("viewer-copy", "Copiar ruta").on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.viewer_copy_path(cx)
                                    }),
                                ))
                                .child(
                                    bar_button("viewer-reveal", "Mostrar en el explorador")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.viewer_reveal(cx)
                                        })),
                                )
                                .child(bar_button("viewer-open", "Abrir con la app").on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.viewer_open_external(cx)
                                    }),
                                ))
                                .child(
                                    IconButton::new("viewer-close", &t, Icon::Close)
                                        .size(28.0)
                                        .tooltip("Cerrar (Esc)")
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.close_viewer(window, cx)
                                            },
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .w_full()
                                .min_h_0()
                                .overflow_hidden()
                                .bg(c.bg)
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(pan.0))
                                        .top(px(pan.1))
                                        .size_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(image_el),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn project_pill(&self, spec: &DraftSpec, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let this = cx.entity();
        let label = spec
            .project
            .as_deref()
            .map(project_name)
            .unwrap_or_else(|| "Elegir proyecto".to_string());
        let pill = Pill::new("draft-project", &t)
            .icon(Icon::Folder)
            .label(label)
            .child(icon(Icon::ChevronDown, 14.0, c.muted))
            .tooltip(
                spec.project
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Carpeta donde trabajará el agente".into()),
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.project_menu_open = !this.project_menu_open;
                cx.notify();
            }));
        let projects = self.hub.read(cx).projects();
        let current = spec.project.clone();
        let mut items: Vec<MenuItem> = projects
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let path = p.clone();
                let selected = current.as_deref() == Some(p.as_path());
                let this = this.clone();
                MenuItem::action(format!("project-{i}"), project_name(p))
                    .icon(Icon::Folder)
                    .checked(selected)
                    .on_select(move |_, cx| {
                        this.update(cx, |v, cx| v.set_project(Some(path.clone()), cx))
                    })
            })
            .collect();
        items.push(MenuItem::separator());
        items.push(
            MenuItem::action("project-pick", "Elegir carpeta…")
                .icon(Icon::FolderOpen)
                .on_select({
                    let this = this.clone();
                    move |_, cx| this.update(cx, |v, cx| v.pick_project(cx))
                }),
        );
        Menu::new("draft-project-pop", &t)
            .open(self.project_menu_open)
            .side(ui_kit::Side::Bottom)
            .align(ui_kit::Align::Start)
            .min_width(280.0)
            .items(items)
            .on_dismiss(move |_, cx| {
                this.update(cx, |v, cx| {
                    v.project_menu_open = false;
                    cx.notify();
                })
            })
            .trigger(pill)
            .into_any_element()
    }

    fn set_project(&mut self, project: Option<PathBuf>, cx: &mut Context<Self>) {
        self.project_menu_open = false;
        if let ViewMode::Draft { spec, error, .. } = &mut self.mode {
            spec.project = project.clone();
            *error = None;
        }
        self.hub.update(cx, |h, _| h.set_default_project(project));
        self.cstate_dirty = true;
        cx.notify();
    }

    fn pick_project(&mut self, cx: &mut Context<Self>) {
        self.project_menu_open = false;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(p) = paths.pop()
            {
                let _ = this.update(cx, |this, cx| this.set_project(Some(p), cx));
            }
        })
        .detach();
        cx.notify();
    }

    fn render_draft(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync(cx);
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let ViewMode::Draft {
            spec,
            creating,
            error,
        } = &self.mode
        else {
            return div().into_any_element();
        };
        let (spec, creating, error) = (spec.clone(), *creating, error.clone());
        let project = self.project_pill(&spec, cx);
        let name = spec.project.as_deref().map(project_name);
        let hour = chrono::Local::now().hour();
        let title = match &name {
            Some(n) => format!("{} · {n}", welcome::greeting(hour)),
            None => welcome::greeting(hour).to_string(),
        };
        let subtitle = match &name {
            Some(n) => format!("Pregunta, revisa o construye algo en {n}"),
            None => "Elige un proyecto para empezar un hilo".to_string(),
        };
        let has_previous = spec
            .project
            .as_deref()
            .is_some_and(|p| self.hub.read(cx).threads().iter().any(|r| r.cwd() == p));
        let suggestions = welcome::suggestions(spec.project.is_some(), has_previous);
        let chips = (!suggestions.is_empty()).then(|| {
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_center()
                .gap(px(6.0))
                .children(
                    suggestions
                        .into_iter()
                        .enumerate()
                        .map(|(i, (label, prompt))| {
                            let composer = self.composer.clone();
                            ui_kit::Chip::new(format!("welcome-suggest-{i}"), &t, label).on_click(
                                move |_, window, cx| {
                                    composer.update(cx, |c, cx| c.set_text(prompt, cx));
                                    composer.read(cx).focus(window, cx);
                                },
                            )
                        }),
                )
        });
        let worktree = Pill::new("draft-worktree", &t)
            .icon(Icon::GitBranch)
            .label("Worktree")
            .active(spec.use_worktree)
            .tooltip("Crea un worktree git propio para este hilo: dos agentes en el mismo repo sin pisarse")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let ViewMode::Draft { spec, .. } = &mut this.mode {
                    spec.use_worktree = !spec.use_worktree;
                }
                cx.notify();
            }));
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            // Anchored at a fixed share of the height, not centered: centering moved the
            // title up whenever the composer grew (it grows downward from its top edge).
            .justify_start()
            .px(px(24.0))
            .gap(px(22.0))
            .font_family(ty.ui_family)
            .child(div().flex_none().h(relative(WELCOME_TOP_SHARE)))
            .child(Logo::new(t.mode).size(64.0))
            .child(
                // one line: a narrow column cuts it with an ellipsis, never between the words
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_center()
                    .text_size(px(30.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.text)
                    .debug_selector(|| "welcome-title".to_string())
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_center()
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.muted)
                    .child(SharedString::from(subtitle)),
            )
            .children(self.dronte_origin_chip())
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .max_w(px(760.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(project)
                            .child(worktree),
                    )
                    .children(self.notice_line(cx))
                    .children(self.toast_line())
                    .children(self.dronte_report_card(cx))
                    .children(self.dronte_diagram_card(cx))
                    .children(self.taste_card(cx))
                    .children(self.memory_chip(cx))
                    .child(self.composer.clone())
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .text_size(px(ty.ui_size_sm))
                            .text_color(c.muted)
                            .child("@ para mencionar archivos · / para comandos"),
                    )
                    .children(chips)
                    .children(error.map(|e| {
                        div()
                            .px(px(8.0))
                            .text_size(px(12.5))
                            .text_color(c.error)
                            .child(SharedString::from(e))
                    }))
                    .children(creating.then(|| {
                        div()
                            .px(px(8.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.5))
                            .text_color(c.muted)
                            .child(Spinner::new(c.accent))
                            .child("Creando el hilo…")
                    })),
            )
            .into_any_element()
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_w = f32::from(window.viewport_size().width);
        if let Some(path) = self.pending_image.take() {
            self.open_image_at(path, window, cx);
        }
        self.prune_selections(window, cx);
        if std::mem::take(&mut self.plans.pending_open) {
            self.open_plans(window, cx);
        }
        if std::mem::take(&mut self.plans.pending_close) {
            self.close_plans(window, cx);
        }
        self.viewport_w = self.measured.width().unwrap_or(self.window_w);
        self.laid_out_w.set(self.viewport_w);
        // `Esc` inside the find field asks for the close: do it with the window at hand so the
        // focus returns to the composer.
        if std::mem::take(&mut self.find.pending_close) {
            self.close_find(cx);
            let handle = self.composer.read(cx).field().read(cx).focus_handle(cx);
            window.focus(&handle);
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let content: AnyElement = match &self.mode {
            ViewMode::Loading => div()
                .size_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .text_size(px(ty.ui_size_md))
                .text_color(c.muted)
                .child(Spinner::new(c.accent))
                .child("Abriendo el hilo…")
                .into_any_element(),
            ViewMode::Failed(msg) => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .text_color(c.muted)
                .child(icon(Icon::Alert, 16.0, c.error))
                .child(
                    div()
                        .text_color(c.error)
                        .child(SharedString::from(msg.clone())),
                )
                .into_any_element(),
            ViewMode::Draft { .. } => self.render_draft(cx),
            ViewMode::Thread => self.render_thread(window, cx),
        };
        let main = div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .relative()
            .key_context(crate::find_bar::KEY_CONTEXT)
            .on_action(
                cx.listener(|this, _: &crate::FindInThread, window, cx| this.open_find(window, cx)),
            )
            .font_family(ty.ui_family)
            .text_color(c.text)
            .line_height(relative(1.4))
            .child(self.measured.probe())
            .child(self.resize_probe())
            .child(self.drag_probe(cx))
            .child(content)
            .children(self.diagram_overlay(cx))
            .into_any_element();
        self.with_plans_panel(main, cx)
    }
}

// ---------------------------------------------------------------------------------------------
// Delegations (PLAN section 20): "Delegó en Codex · título · 2 min · 3 archivos"
// ---------------------------------------------------------------------------------------------

/// Most delegation rows listed under a conversation (older ones fold into "+N anteriores").
const MAX_DELEGATION_ROWS: usize = 5;

impl ChatView {
    /// Cost of this thread's own turns plus everything it delegated: `(own, delegated)`.
    fn cost_with_delegations(&self, cx: &App) -> (f64, f64) {
        let own = self
            .runtime
            .as_ref()
            .map_or(0.0, |rt| rt.with_state(|s| s.usage.cost_usd()));
        let delegated = self
            .record
            .as_ref()
            .map_or(0.0, |r| self.hub.read(cx).delegation_cost(r.id));
        (own, delegated)
    }

    /// The header's cost label: the thread's total, "incluye delegaciones" when children cost something.
    pub(crate) fn cost_label(&self, cx: &App) -> Option<(String, String)> {
        let (own, delegated) = self.cost_with_delegations(cx);
        let total = own + delegated;
        if total <= 0.0 {
            return None;
        }
        let tip = if delegated > 0.0 {
            format!(
                "Hilo {} · Delegaciones {}",
                format_cost(own),
                format_cost(delegated)
            )
        } else {
            "Coste de este hilo".to_string()
        };
        let text = if delegated > 0.0 {
            format!("{} · incluye delegaciones", format_cost(total))
        } else {
            format_cost(total)
        };
        Some((text, tip))
    }

    /// Is the delegation row of `child` expanded?
    #[cfg(test)]
    pub(crate) fn delegation_open(&self, child: ThreadId) -> bool {
        self.open_delegations.contains(&child)
    }

    /// "Lanzó agy fuera de Selachi · 3 procesos" with "Ver en el mapa": agent CLIs this session's
    /// agent started with its own shell tool, as the host saw them while the map was open. Muted,
    /// one line, no expansion.
    fn external_row(
        &mut self,
        note: &crate::lineage::ExternalNote,
        parent: ThreadId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mark = ui_kit::AgentMark::from_name(note.agents.first().map_or("", String::as_str));
        div()
            .id(("deleg-external", parent.0 as usize))
            .debug_selector(|| "deleg-external".to_string())
            .w_full()
            .h(px(32.0))
            .px(px(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(agent_icon(mark, 16.0, c.outline))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.outline)
                    .child(SharedString::from(crate::lineage::external_note_line(note))),
            )
            .child(
                Button::ghost("deleg-external-map", &t, "Ver en el mapa").on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.hub.update(cx, |h, cx| {
                            h.emit_event(ChatEvent::OpenAgentMap(parent), cx)
                        });
                    },
                )),
            )
            .into_any_element()
    }

    /// One row per delegated child, between the conversation and the composer.
    fn delegation_block(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let parent = self.record.as_ref()?.id;
        let now = chat_core::now_ms();
        let kids: Vec<(ThreadRecord, Option<DelegationRun>)> = {
            let hub = self.hub.read(cx);
            hub.children_of(parent)
                .into_iter()
                .map(|t| (t.clone(), hub.delegation_run(t.id).cloned()))
                .filter(|(t, run)| {
                    !self.dismissed_delegations.contains(&t.id) || delegation_running(t, run.as_ref())
                })
                .collect()
        };
        let external = self.hub.read(cx).external_note(parent).cloned();
        if kids.is_empty() && external.is_none() {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let mut col = div().w_full().flex().flex_col().pb(px(6.0));
        if !kids.is_empty() {
            col = col.child(self.delegation_header(&kids, cx));
        }
        let kids = if self.delegations_collapsed {
            Vec::new()
        } else {
            kids
        };
        let hidden = kids.len().saturating_sub(MAX_DELEGATION_ROWS);
        #[cfg(test)]
        {
            self.painted_delegations = kids.iter().skip(hidden).map(|(t, _)| t.id).collect();
        }
        if hidden > 0 {
            col = col.child(
                div()
                    .px(px(10.0))
                    .pb(px(2.0))
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.outline)
                    .child(SharedString::from(format!(
                        "+{hidden} delegaciones anteriores"
                    ))),
            );
        }
        for (child, run) in kids.into_iter().skip(hidden) {
            let id = child.id;
            let open = self.open_delegations.contains(&id);
            let line = delegation_line(&child, run.as_ref(), now);
            let status = match run.as_ref().map(|r| r.state) {
                Some(RunState::Running) => Some(ui_kit::RowStatus::Working),
                Some(RunState::Done) => Some(ui_kit::RowStatus::Done),
                Some(RunState::Failed) => Some(ui_kit::RowStatus::Error),
                Some(RunState::Cancelled) => None,
                None => match child.status {
                    ThreadStatus::Working => Some(ui_kit::RowStatus::Working),
                    ThreadStatus::WaitingForInput => Some(ui_kit::RowStatus::Waiting),
                    ThreadStatus::Error => Some(ui_kit::RowStatus::Error),
                    ThreadStatus::Done => Some(ui_kit::RowStatus::Done),
                    ThreadStatus::Idle => None,
                },
            };
            let head = div()
                .id(("deleg", id.0 as usize))
                .debug_selector(move || format!("deleg-{}", id.0))
                .w_full()
                .h(px(32.0))
                .px(px(10.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .rounded(px(Radius::CONTROL))
                .cursor_pointer()
                .hover(move |s| s.bg(c.surface_2))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !this.open_delegations.remove(&id) {
                        this.open_delegations.insert(id);
                    }
                    cx.notify();
                }))
                .child(agent_icon(agent_mark(&child.agent), 16.0, c.muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(ty.ui_size_md))
                        .text_color(c.muted)
                        .child(SharedString::from(line)),
                )
                .children(status.map(|s| ui_kit::StatusGlyph::new(&t, s)))
                .when(!delegation_running(&child, run.as_ref()), |d| {
                    d.child(
                        IconButton::new(format!("deleg-x-{}", id.0), &t, Icon::Close)
                            .size(22.0)
                            .icon_size(10.0)
                            .tooltip("Quitar de la lista")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.dismiss_delegation(id, cx);
                            })),
                    )
                })
                .child(ui_kit::icon_rotated(
                    Icon::ChevronRight,
                    if open {
                        ui_kit::Rotation::Deg90
                    } else {
                        ui_kit::Rotation::None
                    },
                    12.0,
                    c.muted,
                ));
            let mut row = div().w_full().flex().flex_col().child(head);
            if open {
                let state = run_state_label(&child, run.as_ref());
                let mut meta = vec![state.to_string()];
                if let Some(r) = &run {
                    if r.cost_usd > 0.0 {
                        meta.push(format_cost(r.cost_usd));
                    }
                    if r.tokens > 0 {
                        meta.push(format!("{} tokens", format_tokens(r.tokens)));
                    }
                }
                let summary = run
                    .as_ref()
                    .map(|r| r.summary.trim().to_string())
                    .filter(|s| !s.is_empty());
                row = row.child(
                    div()
                        .pl(px(36.0))
                        .pr(px(10.0))
                        .pb(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .text_size(px(ty.ui_size_sm))
                        .text_color(c.muted)
                        .children(summary.map(|s| {
                            div()
                                .max_h(px(96.0))
                                .overflow_hidden()
                                .text_color(c.text)
                                .child(SharedString::from(s))
                        }))
                        .child(SharedString::from(meta.join(" · ")))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(
                                    Button::ghost(format!("deleg-open-{}", id.0), &t, "Abrir hilo")
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.hub.update(cx, |h, cx| {
                                                    h.emit_event(ChatEvent::OpenThread(id), cx)
                                                });
                                            },
                                        )),
                                )
                                .child(
                                    Button::ghost(
                                        format!("deleg-map-{}", id.0),
                                        &t,
                                        "Ver en el mapa",
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _, cx| {
                                            this.hub.update(cx, |h, cx| {
                                                h.emit_event(ChatEvent::OpenAgentMap(id), cx)
                                            });
                                        },
                                    )),
                                ),
                        ),
                );
            }
            col = col.child(row);
        }
        if let Some(note) = external {
            col = col.child(self.external_row(&note, parent, cx));
        }
        Some(col.into_any_element())
    }
}
