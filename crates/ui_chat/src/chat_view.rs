//! `ChatView`: the body of a chat tab. Header, virtualized conversation (`gpui::list`, variable
//! heights), plan bar + composer, and the "¿Qué construimos?" screen of a new thread.
//!
//! The conversation is *pulled*: a [`ThreadUpdate`] only marks the view dirty and notifies it;
//! the rows are rebuilt from `ThreadState` when the view is painted. A hidden thread is never
//! painted, so it reads nothing. Only the rows whose fingerprint changed are re-measured.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use agents_driver::{AgentKind, PermissionMode};
use chat_core::{
    ApprovalDecision, ChatError, ContextUsage, Plan, ThreadId, ThreadRecord, ThreadRuntime,
    ThreadSpec, ThreadStatus, ThreadUpdate, should_checkpoint,
};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    IntoElement, ListAlignment, ListState, ParentElement as _, PathPromptOptions, Render,
    SharedString, Styled as _, Subscription, Task, Window, div, list, prelude::*, px, relative,
};
use panel_api::WidthClass;
use theme::{Radius, Theme};
use ui_kit::{Button, Icon, Logo, Pill, Placement, Popover, Spinner, agent_icon, icon};

use crate::composer::{CompactInfo, Composer, ComposerEvent, ComposerState, Hygiene};
use crate::hub::{ChatEvent, ChatHub};
use crate::lineage::{DelegationRun, RunState, delegation_line, run_state_label};
use crate::options::{agent_mark, model_label};
use crate::rows::{ChatRow, RowCache, RowKey, build_rows, diff_rows, keys_of};
use crate::util::{format_cost, format_tokens, project_name, read_branch};
use crate::widgets::menu_row;

/// Widest reading column at XL (docs/DESIGN.md, Responsive).
pub const READING_WIDTH_XL: f32 = 860.0;
/// Window width from which the reading column is capped.
pub const XL_FROM: f32 = 2560.0;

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
struct Meta {
    status: ThreadStatus,
    model: Option<String>,
    context: Option<ContextUsage>,
    plan: Option<Plan>,
    /// Commands, MCP servers, modes and caps the live agent reported.
    info: chat_core::AgentInfo,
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
    runtime: Option<ThreadRuntime>,
    record: Option<ThreadRecord>,
    meta: Meta,
    composer: Entity<Composer>,
    pub(crate) rows: Vec<Rc<ChatRow>>,
    keys: Vec<(RowKey, u64)>,
    cache: RowCache,
    list: ListState,
    pub(crate) expanded: HashSet<RowKey>,
    synced_rev: u64,
    dirty: bool,
    snap_bottom: bool,
    cstate_dirty: bool,
    /// Commands found on disk for the agent and folder of this view (until the agent reports its own).
    discovered: Vec<agents_driver::SlashCommand>,
    disc_key: Option<(AgentKind, PathBuf)>,
    title_edit: Option<Entity<ui_kit::TextField>>,
    title_subs: Vec<Subscription>,
    branch: Option<String>,
    pending_perm: Option<PermissionMode>,
    pending_model: Option<Option<String>>,
    pending_effort: Option<Option<String>>,
    notice: Option<String>,
    /// Pending schedules for this thread (the "1 programado · 14:30" chip), soonest first.
    scheduled: Vec<store::Schedule>,
    project_menu_open: bool,
    /// Selection group of each selectable block, by `(row, block)` (see `copy_ui`).
    pub(crate) selections: HashMap<(RowKey, u8), ui_kit::SelectionGroup>,
    /// Rows the list asked for since the last `render` (see [`Self::prune_selections`]).
    pub(crate) frame_rows: HashSet<RowKey>,
    pub(crate) hover_row: Option<RowKey>,
    /// Where the bar of `hover_row` is painted (filled by the bar while it is built).
    pub(crate) bar_zone: BarZone,
    /// Hides the bar a moment after the pointer left its row (see `copy_ui`).
    pub(crate) hover_leave: Option<Task<()>>,
    /// Focus scope of each bar that was built: focus inside it keeps it open.
    pub(crate) bar_focus: HashMap<RowKey, gpui::FocusHandle>,
    /// The row whose action bar was built in the last frame.
    pub(crate) bar_built: Option<RowKey>,
    pub(crate) menu: Option<crate::copy_ui::CopyMenu>,
    pub(crate) toast: Option<crate::copy_ui::Toast>,
    pub(crate) toast_task: Option<Task<()>>,
    /// Delegation rows that are expanded.
    open_delegations: HashSet<ThreadId>,
    /// Width of the chat zone itself (measured while painting; the window's before that).
    viewport_w: f32,
    /// Width of the window (only the XL reading cap depends on it).
    window_w: f32,
    measured: ui_kit::MeasuredWidth,
    reading_width: Option<Option<f32>>,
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
            notice: None,
            scheduled: Vec::new(),
            project_menu_open: false,
            selections: HashMap::new(),
            frame_rows: HashSet::new(),
            hover_row: None,
            bar_zone: Rc::new(RefCell::new(None)),
            hover_leave: None,
            bar_focus: HashMap::new(),
            bar_built: None,
            menu: None,
            toast: None,
            toast_task: None,
            open_delegations: HashSet::new(),
            viewport_w: 1200.0,
            window_w: 1200.0,
            measured: ui_kit::MeasuredWidth::with_breaks(&[WidthClass::COMPACT_BELOW_PX, 640.0]),
            reading_width: None,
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
        // A new thread starts with the permission the user picked in Ajustes → Agentes.
        let mut spec = DraftSpec::new(project);
        spec.permission = permission;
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
        self.record = Some(rt.record());
        self.runtime = Some(rt);
        self.mode = ViewMode::Thread;
        self.cache = RowCache::default();
        self.rows.clear();
        self.keys.clear();
        self.list.reset(0);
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
        self.refresh_branch(cx);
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
        self.thread_sub = None;
        self.title_edit = None;
        self.title_subs.clear();
    }

    fn on_update(&mut self, u: &ThreadUpdate, cx: &mut Context<Self>) {
        if u.changed.list {
            self.dirty = true;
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
        let key = match (&self.mode, &self.record) {
            (ViewMode::Draft { spec, .. }, _) => {
                spec.project.clone().map(|p| (spec.agent.clone(), p))
            }
            (_, Some(r)) => Some((r.agent.clone(), r.cwd().to_path_buf())),
            _ => None,
        };
        let Some(key) = key else { return };
        if self.disc_key.as_ref() == Some(&key) {
            return;
        }
        self.disc_key = Some(key.clone());
        self.discovered.clear();
        let (kind, cwd) = key;
        let task =
            cx.background_spawn(async move { agents_driver::commands::discover(&kind, &cwd) });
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
                let (rows, meta) = rt.with_state(|st| {
                    (
                        build_rows(st, cache),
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
                let record = rt.record();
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
                self.rows = rows;
                self.keys = new_keys;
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
                agents,
                project_root: spec.project.clone(),
                branch: None,
                path: None,
                plan: None,
                placeholder:
                    "¿Qué quieres construir?  (@ para mencionar archivos, / para comandos)".into(),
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

    fn set_notice(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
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

    /// Sends a message to the thread (or creates it first, for a draft).
    pub fn send(&mut self, text: String, attachments: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.notice = None;
        if self.handle_slash(&text, cx) {
            return;
        }
        if let Some(rt) = self.runtime.clone() {
            self.snap_bottom = true;
            if let Err(e) = rt.send(text, attachments) {
                self.set_notice(format!("No se pudo enviar: {e}"), cx);
            }
            cx.notify();
            return;
        }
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
                    let sent = rt.send(text.clone(), attachments);
                    this.snap_bottom = true;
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
            SlashAction::Native(n) => {
                self.composer.update(cx, |c, cx| match n {
                    Native::Mcp | Native::Context => c.open_info(cx),
                    Native::Mode => c.open_popup_named("permission", cx),
                    Native::Model => c.open_popup_named("model", cx),
                    Native::Reload => {}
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
            ComposerEvent::Send { text, attachments } => self.send(text, attachments, cx),
            ComposerEvent::Schedule { text, at_ms } => {
                if let Some(thread) = self.thread_id() {
                    self.hub.update(cx, |h, cx| {
                        h.emit_event(
                            crate::hub::ChatEvent::Schedule {
                                thread,
                                text,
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
        }
    }

    // ----- title ---------------------------------------------------------------------------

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

    fn column(&self, content: impl IntoElement) -> impl IntoElement {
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

    fn header(&mut self, cx: &mut Context<Self>) -> AnyElement {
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
        let menu = rec.is_some().then(|| self.thread_menu(cx));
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
            .children(cost.map(|(text, tip)| {
                div()
                    .id("chat-cost")
                    .flex_none()
                    .text_size(px(ty.ui_size_sm))
                    .text_color(c.muted)
                    .tooltip(ui_kit::Tooltip::text(&t, tip))
                    .child(SharedString::from(text))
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

    fn render_thread(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let ty = self.theme.typography;
        self.sync(cx);
        let t = self.theme;
        let c = t.colors;
        let header = self.header(cx);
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
        } else {
            list(
                self.list.clone(),
                cx.processor(|this, ix: usize, w, cx| this.render_row(ix, w, cx)),
            )
            .size_full()
            .into_any_element()
        };
        let composer = div().w_full().flex_none().pt(px(8.0)).pb(px(14.0)).child(
            self.column(
                div()
                    .flex()
                    .flex_col()
                    .children(deleg)
                    .children(self.notice_line(cx))
                    .children(self.toast_line())
                    .children(self.scheduled_chip())
                    .child(self.composer.clone()),
            ),
        );
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .debug_selector(|| "thread-body".to_string())
                    .flex_1()
                    .w_full()
                    .min_w_0()
                    .min_h_0()
                    .relative()
                    .child(body)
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
            .into_any_element()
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
        let mut rows: Vec<AnyElement> = projects
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let path = p.clone();
                let selected = current.as_deref() == Some(p.as_path());
                menu_row(
                    ("project", i),
                    &t,
                    Some(icon(Icon::Folder, 16.0, c.muted).into_any_element()),
                    project_name(p),
                    Some(p.display().to_string().into()),
                    selected,
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_project(Some(path.clone()), cx)
                    }),
                )
                .into_any_element()
            })
            .collect();
        rows.push(
            menu_row(
                "project-pick",
                &t,
                Some(icon(Icon::FolderOpen, 16.0, c.muted).into_any_element()),
                "Elegir carpeta…",
                None,
                false,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| this.pick_project(cx)),
            )
            .into_any_element(),
        );
        Popover::new("draft-project-pop", &t)
            .open(self.project_menu_open)
            .placement(Placement::BottomStart)
            .width(340.0)
            .padding(6.0)
            .on_dismiss(move |_, cx| {
                this.update(cx, |v, cx| {
                    v.project_menu_open = false;
                    cx.notify();
                })
            })
            .trigger(pill)
            .children(rows)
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
            .justify_center()
            .px(px(24.0))
            .gap(px(22.0))
            .font_family(ty.ui_family)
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
                    .child("¿Qué construimos?"),
            )
            .child(
                div()
                    .w_full()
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
                    .child(self.composer.clone())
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
        self.prune_selections(window, cx);
        self.viewport_w = self.measured.width().unwrap_or(self.window_w);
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
            ViewMode::Thread => self.render_thread(cx),
        };
        div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .relative()
            .font_family(ty.ui_family)
            .text_color(c.text)
            .line_height(relative(1.4))
            .child(self.measured.probe())
            .child(content)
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
                .collect()
        };
        let external = self.hub.read(cx).external_note(parent).cloned();
        if kids.is_empty() && external.is_none() {
            return None;
        }
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let hidden = kids.len().saturating_sub(MAX_DELEGATION_ROWS);
        let mut col = div().w_full().flex().flex_col().pb(px(6.0));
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
