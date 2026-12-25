//! Host side of the chat mode (wave 5.8): what `chat_core` / `ui_chat` need from the app that they
//! cannot own themselves.
//!
//! * [`ProcHooks`]: `chat_core::ProcessHooks` over the shared `proc_svc` tracker. Every thread gets
//!   a process owner (a Job Object, so the agent and what it spawns show up in the procs panel and
//!   become orphans when the thread closes). The hooks run on `chat_core` worker threads, so the
//!   parts that need the UI thread (watching job events, pruning closed owners) travel as
//!   [`HookMsg`] over a channel the shell drains.
//! * [`open_store`]: the `ChatStore` (`chat.db`), with the scripted [`FakeFactory`] when
//!   `SELACHI_CHAT_FAKE=1` (no processes, no model calls: for screenshots and manual tests).
//! * [`attention_for`]: what a thread's state means for the attention queue.
//! * [`ThreadsProvider`]: the `threads` panel, registered at startup but resolved lazily, so the
//!   chat database is only opened when chat is used.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_driver::{AgentEvent, AgentKind, AgentStatus, DriverError, ThreadConfig, ToolKind};
use chat_core::{
    AgentControl, ApprovalDecision, ChatStore, DriverFactory, JobHandle, OwnerInfo, ProcessHooks,
    SpawnedAgent, ThreadId, ThreadStatus,
};
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EventEmitter, IntoElement, Render,
    SharedString, Subscription, Task, Window, div,
};
use ui_chat::{ChatEvent, ChatHub};

use crate::services::Services;
use panel_api::{PanelCtx, PanelId, PanelProvider, PanelZone};
use ui_kit::Icon;
use ui_procs::SharedTracker;
use ui_review::AttentionKind;

/// Thread owners live above the tab owners (entity ids, small integers) in the shared tracker, so a
/// thread id can never collide with a terminal tab.
pub const OWNER_BASE: u64 = 1 << 40;

/// The tracker owner of a chat thread.
pub fn owner_of(thread: ThreadId) -> u64 {
    OWNER_BASE | thread.owner_id()
}

/// What the hooks hand to the UI thread.
pub enum HookMsg {
    /// A new owner's job events: give them to `ProcsModel::watch_job_events`.
    Events(UnboundedReceiver<proc_svc::JobEvent>),
    /// The thread runtime closed; the owner stays in the tracker until its job is empty.
    Closed(u64),
}

/// `ProcessHooks` over the shared tracker (see the module docs).
pub struct ProcHooks {
    tracker: SharedTracker,
    tx: Mutex<UnboundedSender<HookMsg>>,
}

impl ProcHooks {
    pub fn new(tracker: SharedTracker, tx: UnboundedSender<HookMsg>) -> Self {
        Self {
            tracker,
            tx: Mutex::new(tx),
        }
    }

    fn send(&self, msg: HookMsg) {
        let tx = self.tx.lock().unwrap_or_else(|p| p.into_inner());
        let _ = tx.unbounded_send(msg);
    }
}

impl ProcessHooks for ProcHooks {
    fn open_owner(&self, thread_id: ThreadId, info: &OwnerInfo) -> Option<JobHandle> {
        let label = if info.label.trim().is_empty() {
            format!("Hilo · {}", info.agent)
        } else {
            info.label.clone()
        };
        let meta = proc_svc::OwnerMeta {
            agent: Some(info.agent.clone()),
            label,
            cwd: Some(info.cwd.clone()),
        };
        match ui_procs::open_owner(
            &self.tracker,
            owner_of(thread_id),
            meta,
            proc_svc::JobOptions::default(),
        ) {
            Ok(job) => {
                self.send(HookMsg::Events(job.events));
                Some(job.job_handle as usize)
            }
            Err(e) => {
                log::warn!("could not create the process job of thread {thread_id}: {e}");
                None
            }
        }
    }

    fn register_root(&self, thread_id: ThreadId, pid: u32) {
        let mut t = self.tracker.lock().unwrap_or_else(|p| p.into_inner());
        if let Err(e) = t.register_root(owner_of(thread_id), pid) {
            log::warn!("could not register pid {pid} of thread {thread_id}: {e}");
        }
    }

    fn close_owner(&self, thread_id: ThreadId) {
        self.send(HookMsg::Closed(owner_of(thread_id)));
    }
}

/// Is the scripted agent requested? (`SELACHI_CHAT_FAKE=1`.)
pub fn fake_requested() -> bool {
    std::env::var_os("SELACHI_CHAT_FAKE").is_some_and(|v| v == "1")
}

/// Opens `chat.db` with the real CLIs, or with the scripted agent when it was asked for.
pub fn open_store(hooks: Arc<ProcHooks>) -> chat_core::Result<ChatStore> {
    let mut b = ChatStore::builder()
        .hooks(hooks)
        .session_note(crate::quetzal_note::session_note());
    if fake_requested() {
        log::warn!(
            "SELACHI_CHAT_FAKE=1: chat threads use a scripted agent (no processes, no model calls)"
        );
        b = b.factory(Arc::new(FakeFactory));
    }
    b.open()
}

/// The agents a usage limit can hand over to: each one with a live reading (Claude, Codex, opencode
/// Go) that `[agents.live_limits]` allows, and whether its CLI is installed. Blocking (HTTP reads
/// with a 10 s timeout each, PATH probes): call it on a background executor. Nothing here is stored
/// or logged with a credential. `claude_dir`: the `CLAUDE_CONFIG_DIR` of the chat that hit the
/// limit (`None`: the default account), whose Claude limits are the ones read.
pub fn limit_candidates(
    live: store::config::LiveLimits,
    claude_dir: Option<&str>,
) -> Vec<chat_core::limit::Candidate> {
    use agents_svc::live_limits::{self, LimitProvider};
    use chat_core::limit::{self, Candidate};
    let installed = agents_driver::detect();
    let now = chat_core::now_ms();
    LimitProvider::ALL
        .into_iter()
        .map(|provider| {
            let agent = limit::kind_of(provider);
            let here = installed.iter().any(|d| d.kind == agent);
            let allowed = match provider {
                LimitProvider::OpenCodeGo => live.opencode,
                LimitProvider::Claude => live.claude,
                LimitProvider::Codex => live.codex,
            };
            if !allowed {
                return Candidate {
                    agent,
                    model: None,
                    ready: false,
                    used_percent: None,
                    limited: false,
                };
            }
            let read = match provider {
                LimitProvider::Claude => {
                    live_limits::fetch_claude_account(claude_dir.map(std::path::Path::new))
                }
                other => live_limits::fetch(other),
            };
            match read {
                Ok(lim) => Candidate {
                    agent,
                    model: None,
                    ready: here,
                    used_percent: limit::max_used_percent(&lim),
                    limited: limit::detect_live(&lim, now).is_some(),
                },
                Err(e) => {
                    log::debug!("usage limits of {agent:?} not read: {}", e.user_message());
                    Candidate {
                        agent,
                        model: None,
                        ready: false,
                        used_percent: None,
                        limited: false,
                    }
                }
            }
        })
        .collect()
}

/// What a thread's state asks of the user. `approval` is the first pending approval's
/// `(tool, detail)`. `Done` and `Idle` ask nothing (the sidebar row shows the check).
pub fn attention_for(
    status: ThreadStatus,
    approval: Option<(String, String)>,
) -> Option<AttentionKind> {
    if let Some((tool, detail)) = approval {
        return Some(AttentionKind::Approval { tool, detail });
    }
    match status {
        ThreadStatus::WaitingForInput => Some(AttentionKind::WaitingInput),
        ThreadStatus::Error => Some(AttentionKind::AgentError),
        ThreadStatus::Idle | ThreadStatus::Working | ThreadStatus::Done => None,
    }
}

/// Like [`attention_for`] but also knows whether a usage window ran out and whether a finished
/// turn is still unread (the inbox shows those; the plain queue did not).
pub fn attention_for_thread(
    status: ThreadStatus,
    approval: Option<(String, String)>,
    rate_limited: bool,
    done_unread: bool,
) -> Option<AttentionKind> {
    if approval.is_none() {
        if rate_limited {
            return Some(AttentionKind::RateLimited);
        }
        if status == ThreadStatus::Done && done_unread {
            return Some(AttentionKind::FinishedUnread);
        }
    }
    attention_for(status, approval)
}

/// Title and first line of the toast of an attention kind (`agent`: "Claude Code").
pub fn toast_title(kind: &AttentionKind, agent: &str) -> String {
    match kind {
        AttentionKind::Approval { .. } => format!("{agent} pide tu aprobación"),
        AttentionKind::WaitingInput => format!("{agent} espera tu respuesta"),
        AttentionKind::AgentError => format!("{agent} terminó con un error"),
        AttentionKind::Failed { .. }
        | AttentionKind::LongCommandDone
        | AttentionKind::FinishedUnread
        | AttentionKind::RateLimited => {
            format!("{agent} necesita tu atención")
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The `threads` panel, resolved lazily
// ---------------------------------------------------------------------------------------------

/// Stand-in view until the chat hub exists (the shell creates it before it builds the panel).
struct Pending;

impl Render for Pending {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}

/// `PanelProvider` `"threads"`. The real provider needs the `ChatHub`, which opens `chat.db`;
/// that is deferred to the first use so a session without chat pays nothing at startup.
pub struct ThreadsProvider;

impl ThreadsProvider {
    fn inner(cx: &App) -> Option<ui_chat::ThreadsPanelProvider> {
        let services = cx.try_global::<crate::services::Services>()?;
        let hub = services.chat.borrow().clone()?;
        Some(ui_chat::ThreadsPanelProvider::new(hub))
    }
}

impl PanelProvider for ThreadsProvider {
    fn id(&self) -> PanelId {
        PanelId::new(ui_chat::THREADS_PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Hilos".into()
    }

    fn icon(&self) -> Icon {
        Icon::Agents
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[PanelZone::Right, PanelZone::Sidebar]
    }

    fn build(&self, ctx: PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
        match Self::inner(cx) {
            Some(p) => p.build(ctx, window, cx),
            None => cx.new(|_| Pending).into(),
        }
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        Self::inner(cx).is_some_and(|p| p.context_changed(view, ctx, window, cx))
    }
}

// ---------------------------------------------------------------------------------------------
// The hub's lifecycle: `ChatHost`
// ---------------------------------------------------------------------------------------------

/// Chat work that needs the hub and was asked before it was ready.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatIntent {
    /// A thread row was clicked: its tab, opened or brought forward.
    OpenThread(ThreadId),
    /// "Nuevo chat" (the project to start in, if any).
    NewThread(Option<PathBuf>),
    /// "Explicar error": a new thread of the project with the redacted prompt prefilled.
    ExplainError {
        project: Option<PathBuf>,
        markdown: String,
    },
    /// `SELACHI_DEMO=chat`.
    Demo,
    /// A request of the ecosystem link that arrived before the hub was ready.
    Link(crate::eco::LinkAction),
}

/// Where the hub is: `chat.db` is opened off the UI thread, so there is a loading state.
#[derive(Clone)]
enum ChatPhase {
    /// Nobody used chat yet: nothing was opened.
    Idle,
    Loading,
    Ready(Entity<ChatHub>),
    /// `chat.db` could not be opened (never retried).
    Failed,
}

/// What the host tells the shell.
pub enum ChatHostEvent {
    Ready,
    Failed(String),
    /// An event of the hub (open a thread, new thread, restore a checkpoint...).
    Chat(ChatEvent),
    /// A thread changed (status, approvals...).
    Thread(chat_core::ThreadUpdate),
    /// A thread runtime closed: its process owner can be pruned by the shell.
    OwnerClosed(u64),
}

/// Owns the chat hub's lifecycle and what travels with it: the hooks bridge, the projects last
/// given to the hub, what each thread last asked of the user, and the work queued while the
/// database loads. Created with the shell, but the hub (and `chat.db`) only the first time chat is
/// used, so a terminal-only session pays nothing.
pub struct ChatHost {
    phase: ChatPhase,
    theme: theme::Theme,
    pending: Vec<ChatIntent>,
    /// Projects last given to the hub (it only hears about changes).
    projects: Vec<PathBuf>,
    /// What each chat thread last asked of the user (a toast fires when it changes).
    attn: HashMap<ThreadId, AttentionKind>,
    subs: Vec<Subscription>,
    _open: Option<Task<()>>,
    _hooks: Option<Task<()>>,
}

impl EventEmitter<ChatHostEvent> for ChatHost {}

impl ChatHost {
    pub fn new(theme: theme::Theme) -> Self {
        Self {
            phase: ChatPhase::Idle,
            theme,
            pending: Vec::new(),
            projects: Vec::new(),
            attn: HashMap::new(),
            subs: Vec::new(),
            _open: None,
            _hooks: None,
        }
    }

    /// The hub, once it is ready.
    pub fn hub(&self) -> Option<Entity<ChatHub>> {
        match &self.phase {
            ChatPhase::Ready(h) => Some(h.clone()),
            _ => None,
        }
    }

    /// Is the database opening right now?
    #[cfg(test)]
    pub fn loading(&self) -> bool {
        matches!(self.phase, ChatPhase::Loading)
    }

    pub fn failed(&self) -> bool {
        matches!(self.phase, ChatPhase::Failed)
    }

    pub fn set_theme(&mut self, theme: theme::Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        if let Some(hub) = self.hub() {
            hub.update(cx, |h, cx| h.set_theme(theme, cx));
        }
    }

    /// Queues `intent` and starts loading when nobody did. `false`: chat is unavailable.
    pub fn queue(&mut self, intent: ChatIntent, cx: &mut Context<Self>) -> bool {
        if self.failed() {
            return false;
        }
        self.pending.push(intent);
        self.ensure(cx);
        true
    }

    pub fn take_pending(&mut self) -> Vec<ChatIntent> {
        std::mem::take(&mut self.pending)
    }

    /// Starts opening `chat.db` on the background executor (once). The hub appears through
    /// [`ChatHostEvent::Ready`]; a failure through [`ChatHostEvent::Failed`].
    pub fn ensure(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, ChatPhase::Idle) {
            return;
        }
        let Some(services) = cx.try_global::<Services>().cloned() else {
            self.phase = ChatPhase::Failed;
            self.pending.clear();
            cx.emit(ChatHostEvent::Failed("sin servicios".into()));
            return;
        };
        self.phase = ChatPhase::Loading;
        let (tx, mut rx) = unbounded::<HookMsg>();
        let hooks = Arc::new(ProcHooks::new(services.tracker.clone(), tx));
        // The hooks run on chat worker threads; what needs the UI thread arrives here. Without the
        // procs panel there is no model to feed: the channel is still drained (nothing polls).
        let procs = services.procs();
        self._hooks = Some(cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let model = procs.clone();
                let done = this.update(cx, |_, cx| match msg {
                    HookMsg::Events(events) => {
                        if let Some(procs) = &model {
                            procs.update(cx, |m, cx| m.watch_job_events(events, cx));
                        }
                    }
                    HookMsg::Closed(owner) => cx.emit(ChatHostEvent::OwnerClosed(owner)),
                });
                if done.is_err() {
                    break;
                }
            }
        }));
        self._open = Some(cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { open_store(hooks) })
                .await;
            this.update(cx, |host, cx| host.finish(res, cx)).ok();
        }));
    }

    /// The store was opened (or not): create the hub on the UI thread and wire its events.
    fn finish(&mut self, res: chat_core::Result<ChatStore>, cx: &mut Context<Self>) {
        let store = match res {
            Ok(s) => s,
            Err(e) => {
                log::warn!("chat is unavailable: {e}");
                self.phase = ChatPhase::Failed;
                self.pending.clear();
                cx.emit(ChatHostEvent::Failed(e.to_string()));
                cx.notify();
                return;
            }
        };
        let Some(services) = cx.try_global::<Services>().cloned() else {
            self.phase = ChatPhase::Failed;
            self.pending.clear();
            cx.emit(ChatHostEvent::Failed("sin servicios".into()));
            return;
        };
        let hub = ChatHub::create(store, self.theme, cx);
        *services.chat.borrow_mut() = Some(hub.clone());
        hub.update(cx, |h, cx| h.detect_agents(cx));
        // Scripted agents (`SELACHI_CHAT_FAKE`) start no processes, not even to list models.
        hub.update(cx, |h, _| h.set_probe_models(!fake_requested()));
        self.subs
            .push(cx.subscribe(&hub, |_, _, ev: &ChatEvent, cx| {
                cx.emit(ChatHostEvent::Chat(ev.clone()))
            }));
        self.subs
            .push(cx.subscribe(&hub, |_, _, u: &chat_core::ThreadUpdate, cx| {
                cx.emit(ChatHostEvent::Thread(u.clone()))
            }));
        self.phase = ChatPhase::Ready(hub.clone());
        self.projects.clear();
        cx.emit(ChatHostEvent::Ready);
        cx.notify();
    }

    /// The projects the new-thread picker offers and the default one. Told to the hub only when
    /// they changed.
    pub fn sync_projects(
        &mut self,
        projects: Vec<PathBuf>,
        default: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(hub) = self.hub() else { return };
        hub.update(cx, |h, _| h.set_default_project(default));
        if projects != self.projects {
            self.projects.clone_from(&projects);
            hub.update(cx, |h, cx| h.set_projects(projects, cx));
        }
    }

    /// What `thread` last asked of the user.
    pub fn attention_of(&self, thread: ThreadId) -> Option<&AttentionKind> {
        self.attn.get(&thread)
    }

    pub fn set_attention(&mut self, thread: ThreadId, kind: Option<AttentionKind>) {
        match kind {
            Some(k) => {
                self.attn.insert(thread, k);
            }
            None => {
                self.attn.remove(&thread);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The scripted agent (SELACHI_CHAT_FAKE=1)
// ---------------------------------------------------------------------------------------------

/// A `DriverFactory` whose agents are a script: no process, no model. Every message gets the same
/// short session (a thinking block, an explored group, streamed Markdown with inline code, usage).
pub struct FakeFactory;

struct FakeControl {
    tx: UnboundedSender<AgentEvent>,
}

const FAKE_TEXT: &str = "Revisé el módulo: el problema está en `skip_comment`, que cierra el comentario en el primer `*/`.\n\nEl arreglo es contar la profundidad:\n\n```rust\nfn skip_comment(&mut self) {\n    let mut depth = 1;\n    while depth > 0 {\n        match (self.bump(), self.peek()) {\n            ('/', '*') => depth += 1,\n            ('*', '/') => depth -= 1,\n            _ => {}\n        }\n    }\n}\n```\n\nNo ejecuté nada: esto es el agente de pruebas de Selachi (`SELACHI_CHAT_FAKE=1`), sin modelo ni procesos.";

fn fake_session() -> Vec<(u64, AgentEvent)> {
    let call =
        |id: &str, kind: ToolKind, title: &str, input: serde_json::Value| AgentEvent::ToolCall {
            id: id.into(),
            kind,
            title: title.into(),
            input_json: input,
        };
    let res = |id: &str, summary: &str| AgentEvent::ToolResult {
        id: id.into(),
        ok: true,
        summary: summary.into(),
    };
    let mut s = vec![
        (
            0,
            AgentEvent::SessionStarted {
                session_id: "fake-session".into(),
                model: Some("claude-opus-5-5".into()),
            },
        ),
        (0, AgentEvent::Status(AgentStatus::Working)),
        (
            250,
            AgentEvent::Thinking {
                text: "Miro cómo se cierran hoy los comentarios del lexer.".into(),
                delta: false,
            },
        ),
        (
            250,
            call(
                "f1",
                ToolKind::Search,
                "fn skip_comment",
                serde_json::json!({"pattern": "fn skip_comment"}),
            ),
        ),
        (150, res("f1", "crates/parser/src/lexer.rs:88")),
        (
            200,
            call(
                "f2",
                ToolKind::Read,
                "crates/parser/src/lexer.rs",
                serde_json::json!({"file_path": "crates/parser/src/lexer.rs"}),
            ),
        ),
        (150, res("f2", "212 líneas")),
    ];
    let chars: Vec<char> = FAKE_TEXT.chars().collect();
    s.extend(chars.chunks(12).map(|c| {
        (
            14,
            AgentEvent::Text {
                text: c.iter().collect(),
                delta: true,
            },
        )
    }));
    s.push((
        100,
        AgentEvent::Usage {
            input: 4200,
            output: 610,
            cache_create: 0,
            cache_read: 18_000,
            cost_usd: None,
            context_window: Some(1_000_000),
        },
    ));
    s.push((0, AgentEvent::Status(AgentStatus::Done)));
    s
}

impl AgentControl for FakeControl {
    fn send(&mut self, _text: &str) -> agents_driver::Result<()> {
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("selachi-fake-agent".into())
            .spawn(move || {
                for (delay, ev) in fake_session() {
                    if delay > 0 {
                        std::thread::sleep(Duration::from_millis(delay));
                    }
                    if tx.unbounded_send(ev).is_err() {
                        break;
                    }
                }
            })
            .map(|_| ())
            .map_err(DriverError::Io)
    }

    fn interrupt(&mut self) -> agents_driver::Result<()> {
        let _ = self
            .tx
            .unbounded_send(AgentEvent::Status(AgentStatus::Done));
        Ok(())
    }

    fn approve(&mut self, _id: &str, _decision: ApprovalDecision) -> agents_driver::Result<()> {
        Ok(())
    }

    fn shutdown(&mut self) {
        let _ = self.tx.unbounded_send(AgentEvent::Exited { code: Some(0) });
    }
}

impl DriverFactory for FakeFactory {
    fn spawn(
        &self,
        _kind: &AgentKind,
        _cfg: &ThreadConfig,
        _job: Option<JobHandle>,
    ) -> agents_driver::Result<SpawnedAgent> {
        let (tx, events) = unbounded();
        Ok(SpawnedAgent {
            control: Box::new(FakeControl { tx }),
            events,
            pid: None,
        })
    }
}

/// `[processes] auto_stop_on_thread_close`: what happens to the processes a thread started when it
/// closes (PLAN section 15). Only the closed thread's own Job Object is ever touched.
pub mod thread_close {
    use std::time::Duration;

    use proc_svc::TerminateOptions;
    use store::config::AutoStop;
    use ui_procs::SharedTracker;

    /// Leftovers are counted this long after the close: the agent itself needs a moment to exit and
    /// must not be reported as something the thread "left running".
    pub const KEEP_CHECK_DELAY: Duration = Duration::from_millis(1500);

    /// What to do when a thread closes.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum OnClose {
        /// Stop everything the thread started, now.
        Stop,
        /// Leave it running and say so (`offer_stop`: with a "Detener" button).
        Keep { offer_stop: bool },
    }

    pub fn on_close(setting: AutoStop) -> OnClose {
        match setting {
            AutoStop::Always => OnClose::Stop,
            AutoStop::Never => OnClose::Keep { offer_stop: false },
            AutoStop::Ask => OnClose::Keep { offer_stop: true },
        }
    }

    /// What [`apply`] did.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Outcome {
        /// The thread had no processes left (or no owner): nothing to do or to say.
        Nothing,
        /// Stopped `n` processes of the thread.
        Stopped { label: String, n: usize },
        /// Left `n` processes running.
        Left {
            label: String,
            n: usize,
            offer_stop: bool,
        },
        /// The stop failed; the owner stays attributed so the leftovers show in the panel.
        Failed { label: String, why: String },
    }

    /// Blocking (a graceful stop waits for seconds): call it off the UI thread. Never holds the
    /// tracker lock while waiting, and never reaches a process outside `owner`'s job.
    pub fn apply(tracker: &SharedTracker, owner: u64, setting: AutoStop) -> Outcome {
        apply_with(tracker, owner, setting, &TerminateOptions::default())
    }

    pub fn apply_with(
        tracker: &SharedTracker,
        owner: u64,
        setting: AutoStop,
        opts: &TerminateOptions,
    ) -> Outcome {
        let lock = || tracker.lock().unwrap_or_else(|p| p.into_inner());
        match on_close(setting) {
            OnClose::Keep { offer_stop } => {
                let t = lock();
                let n = t.job(owner).map_or(0, |j| j.members().len());
                if n == 0 {
                    return Outcome::Nothing;
                }
                let label = t.meta(owner).map(|m| m.label.clone()).unwrap_or_default();
                Outcome::Left {
                    label,
                    n,
                    offer_stop,
                }
            }
            OnClose::Stop => stop(tracker, owner, opts),
        }
    }

    /// Stops everything in `owner`'s job (the "Detener" button and `Always`).
    pub fn stop(tracker: &SharedTracker, owner: u64, opts: &TerminateOptions) -> Outcome {
        let Some(detached) = tracker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .detach_for_stop(owner)
        else {
            return Outcome::Nothing;
        };
        let label = detached.label().to_string();
        let before = detached.live_members().len();
        if before == 0 {
            return Outcome::Nothing; // the job is empty: dropping the owner is all there is
        }
        match detached.terminate(opts) {
            Ok(out) if out.failed.is_empty() => Outcome::Stopped {
                label,
                n: out.targeted.len(),
            },
            Ok(out) => {
                let why = out
                    .failed
                    .iter()
                    .map(|(pid, e)| format!("{pid}: {e}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                tracker
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .reattach(detached);
                Outcome::Failed { label, why }
            }
            Err(e) => {
                tracker
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .reattach(detached);
                Outcome::Failed {
                    label,
                    why: e.to_string(),
                }
            }
        }
    }

    /// The text of the notice for an [`Outcome`] (`None` = say nothing).
    pub fn notice(outcome: &Outcome) -> Option<String> {
        let procs = |n: usize| {
            if n == 1 {
                "1 proceso".to_string()
            } else {
                format!("{n} procesos")
            }
        };
        let name = |l: &str| {
            if l.trim().is_empty() {
                "El hilo".to_string()
            } else {
                format!("«{}»", l.trim())
            }
        };
        match outcome {
            Outcome::Nothing => None,
            Outcome::Stopped { label, n } => Some(format!(
                "{} se cerró: se detuvieron {}.",
                name(label),
                procs(*n)
            )),
            Outcome::Left {
                label,
                n,
                offer_stop,
            } => Some(format!(
                "{} dejó {} en marcha{}",
                name(label),
                procs(*n),
                if *offer_stop {
                    ". Siguen en el panel Procesos."
                } else {
                    ": siguen en el panel Procesos como huérfanos."
                }
            )),
            Outcome::Failed { label, why } => Some(format!(
                "No se pudieron detener los procesos de {}: {why}",
                name(label)
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_owners_never_collide_with_tab_owners() {
        // Tab owners are entity ids: small integers.
        assert!(owner_of(ThreadId(1)) > u64::from(u32::MAX));
        assert_ne!(owner_of(ThreadId(1)), owner_of(ThreadId(2)));
        assert_eq!(owner_of(ThreadId(5)) & (OWNER_BASE - 1), 5);
    }

    #[test]
    fn attention_follows_the_thread_state() {
        use ThreadStatus as S;
        assert_eq!(attention_for(S::Working, None), None);
        assert_eq!(attention_for(S::Done, None), None);
        assert_eq!(attention_for(S::Idle, None), None);
        assert_eq!(
            attention_for(S::WaitingForInput, None),
            Some(AttentionKind::WaitingInput)
        );
        assert_eq!(
            attention_for(S::Error, None),
            Some(AttentionKind::AgentError)
        );
        // A pending approval wins, whatever the status says.
        let k = attention_for(S::WaitingForInput, Some(("Bash".into(), "ls".into())));
        assert_eq!(
            k,
            Some(AttentionKind::Approval {
                tool: "Bash".into(),
                detail: "ls".into()
            })
        );
        // The inbox adds the two reasons the queue did not have.
        assert_eq!(
            attention_for_thread(S::Working, None, true, false),
            Some(AttentionKind::RateLimited)
        );
        assert_eq!(
            attention_for_thread(S::Done, None, false, true),
            Some(AttentionKind::FinishedUnread)
        );
        assert_eq!(attention_for_thread(S::Done, None, false, false), None);
        // An approval still wins over a limit.
        assert_eq!(
            attention_for_thread(S::Error, Some(("Bash".into(), "ls".into())), true, false),
            Some(AttentionKind::Approval {
                tool: "Bash".into(),
                detail: "ls".into()
            })
        );
    }

    #[test]
    fn toasts_name_the_agent_and_the_need() {
        assert_eq!(
            toast_title(&AttentionKind::WaitingInput, "Claude Code"),
            "Claude Code espera tu respuesta"
        );
        assert!(
            toast_title(
                &AttentionKind::Approval {
                    tool: String::new(),
                    detail: String::new()
                },
                "Codex"
            )
            .contains("aprobación")
        );
    }

    #[test]
    fn the_scripted_session_ends_done_and_streams_text() {
        let s = fake_session();
        assert!(matches!(
            s.last(),
            Some((_, AgentEvent::Status(AgentStatus::Done)))
        ));
        let text: String = s
            .iter()
            .filter_map(|(_, e)| match e {
                AgentEvent::Text { text, delta: true } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, FAKE_TEXT);
    }

    // ---- `[processes] auto_stop_on_thread_close` (real processes, real Job Objects) -----------

    mod thread_close_tests {
        use std::os::windows::process::CommandExt as _;
        use std::process::{Child, Command, Stdio};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        use proc_svc::{JobOptions, OwnerMeta, TerminateOptions, Tracker};
        use store::config::AutoStop;

        use super::super::thread_close::{OnClose, Outcome, apply_with, notice, on_close};
        use super::*;

        fn alive(pid: u32) -> bool {
            proc_svc::snapshot().iter().any(|p| p.pid == pid)
        }

        fn wait_until(mut f: impl FnMut() -> bool) -> bool {
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end {
                if f() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            f()
        }

        /// A tracker with two thread owners, each running `cmd /c ping` (cmd + ping in its job).
        fn two_threads() -> (SharedTracker, [(u64, Child); 2]) {
            let tracker: SharedTracker = Arc::new(Mutex::new(Tracker::new()));
            let mut kids = Vec::new();
            for (n, label) in [(1u64, "primero"), (2, "segundo")] {
                let owner = owner_of(ThreadId(n as i64));
                let mut t = tracker.lock().unwrap();
                t.create_owner(
                    owner,
                    OwnerMeta {
                        agent: Some("claude".into()),
                        label: label.into(),
                        cwd: None,
                    },
                    JobOptions {
                        kill_on_close: true,
                        ..Default::default()
                    },
                )
                .unwrap();
                let mut c = Command::new("cmd");
                c.args(["/c", "ping", "-n", "40", "127.0.0.1"])
                    .creation_flags(0x0800_0000)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                kids.push((owner, t.spawn(owner, &mut c).unwrap()));
            }
            for (owner, _) in &kids {
                assert!(wait_until(|| {
                    tracker.lock().unwrap().job(*owner).unwrap().members().len() >= 2
                }));
            }
            let b = kids.pop().unwrap();
            let a = kids.pop().unwrap();
            (tracker, [a, b])
        }

        fn members(t: &SharedTracker, owner: u64) -> Vec<u32> {
            t.lock().unwrap().job(owner).map_or(vec![], |j| j.members())
        }

        #[test]
        fn the_setting_picks_stop_or_keep() {
            assert_eq!(on_close(AutoStop::Always), OnClose::Stop);
            assert_eq!(
                on_close(AutoStop::Never),
                OnClose::Keep { offer_stop: false }
            );
            assert_eq!(on_close(AutoStop::Ask), OnClose::Keep { offer_stop: true });
        }

        #[test]
        fn always_stops_the_threads_own_processes_and_nobody_elses() {
            let (tracker, [(a, mut ca), (b, mut cb)]) = two_threads();
            let a_members = members(&tracker, a);
            let opts = TerminateOptions {
                grace: Duration::from_millis(300),
                ..Default::default()
            };
            let out = apply_with(&tracker, a, AutoStop::Always, &opts);
            assert!(
                matches!(out, Outcome::Stopped { ref label, n } if label == "primero" && n >= 2),
                "{out:?}"
            );
            assert!(wait_until(|| a_members.iter().all(|p| !alive(*p))));
            assert!(alive(cb.id()), "the other thread's process keeps running");
            assert!(!members(&tracker, b).is_empty());
            assert!(
                tracker.lock().unwrap().job(a).is_none(),
                "the stopped owner is gone from the tracker"
            );
            let _ = ca.wait();
            let _ = cb.kill();
            let _ = cb.wait();
        }

        #[test]
        fn never_and_ask_leave_the_processes_running_and_say_so() {
            let (tracker, [(a, mut ca), (b, mut cb)]) = two_threads();
            for (setting, offer) in [(AutoStop::Never, false), (AutoStop::Ask, true)] {
                let out = apply_with(&tracker, a, setting, &TerminateOptions::default());
                assert!(
                    matches!(out, Outcome::Left { n, offer_stop, .. } if n >= 2 && offer_stop == offer),
                    "{setting:?}: {out:?}"
                );
                assert!(alive(ca.id()), "{setting:?} must not stop anything");
                let text = notice(&out).unwrap();
                assert!(
                    text.contains("primero") && text.contains("en marcha"),
                    "{text}"
                );
            }
            assert!(alive(cb.id()));
            let _ = ca.kill();
            let _ = cb.kill();
            let _ = ca.wait();
            let _ = cb.wait();
            let _ = b;
        }

        #[test]
        fn a_thread_without_processes_says_nothing() {
            let tracker: SharedTracker = Arc::new(Mutex::new(Tracker::new()));
            for s in [AutoStop::Always, AutoStop::Never, AutoStop::Ask] {
                assert_eq!(
                    apply_with(
                        &tracker,
                        owner_of(ThreadId(9)),
                        s,
                        &TerminateOptions::default()
                    ),
                    Outcome::Nothing
                );
            }
            assert_eq!(notice(&Outcome::Nothing), None);
        }
    }
}
