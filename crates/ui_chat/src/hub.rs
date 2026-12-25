//! `ChatHub`: the one entity every chat view shares. It owns the [`ChatStore`], pumps its
//! `updates()` stream (a waker on the foreground executor: nothing runs while nothing happens),
//! caches the thread list for the sidebar, remembers the open tabs and routes [`ChatEvent`]s to
//! the host.
//!
//! Per-thread updates are re-emitted as [`ThreadUpdate`] events; each `ChatView` / `ChatTab`
//! filters by its own thread id, so a hidden thread costs one comparison per update and never
//! reads its state (the view reads it when it is painted).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agents_driver::{AgentKind, DetectedAgent, PermissionMode};
use chat_core::{
    Archived, ChatStore, DeleteOptions, DeletePreview, DeleteReport, ThreadFilter, ThreadId,
    ThreadRecord, ThreadSearchHit, ThreadUpdate, now_ms,
};
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Task, WeakEntity};
use panel_api::TabHandle;
use theme::Theme;

use crate::columns::MAX_COLUMNS;
use crate::compare::CompareSpec;
use crate::copy::CopySettings;
use crate::lineage::DelegationRun;
use crate::mentions::{MAX_FILES, walk_files};
use crate::options::{AgentOption, ChatStart, default_agents};
use crate::tab::ChatTab;

/// A draft moved from one composer into a new thread: the agent, model and project of the thread
/// it came from, and the text and attachments not yet sent. Nothing is sent by it.
#[derive(Clone, Debug, PartialEq)]
pub struct DraftPrefill {
    pub project: Option<PathBuf>,
    pub agent: AgentKind,
    pub model: Option<String>,
    pub text: String,
    pub attachments: Vec<PathBuf>,
}

/// "Restaurar hasta aquí" waiting for the user's confirmation. Nothing is dropped and no file is
/// touched until the confirm button of the row is pressed.
#[derive(Clone, Debug, PartialEq)]
pub struct RewindConfirm {
    pub thread: ThreadId,
    /// The user message the thread is rewound to.
    pub seq: u32,
    pub prompt: String,
    pub attachments: Vec<PathBuf>,
    /// Messages that will be dropped (that user message and everything after it).
    pub discarded: usize,
}

/// What the chat UI asks the host to do. Subscribe once: `cx.subscribe(&hub, |_, ev: &ChatEvent, cx| ...)`.
#[derive(Clone, Debug, PartialEq)]
pub enum ChatEvent {
    /// A thread row was clicked: open it (`hub.open_thread_tab`) or focus its tab (`hub.tab_for`).
    OpenThread(ThreadId),
    /// "Nuevo hilo": add `hub.new_thread_tab(project)` to the shell.
    NewThread { project: Option<PathBuf> },
    /// "Nuevo hilo con este mensaje": a new thread tab whose composer gets the draft (not sent).
    NewThreadFromDraft(DraftPrefill),
    /// The chat-terminal bridge: show this command, with its real output, in a terminal tab.
    OpenInTerminal {
        thread: ThreadId,
        command: String,
        cwd: PathBuf,
    },
    /// An edit chip was clicked: open `path` (relative to `cwd` or absolute) with its diff.
    OpenDiff {
        thread: ThreadId,
        path: String,
        cwd: PathBuf,
    },
    /// "Probar en API" on a code block: load `text` as a scratch request in the API Runner panel
    /// (nothing is written to disk and nothing is sent).
    OpenInApi { text: String, kind: ApiRequestKind },
    /// «Abrir en Dronte» on a SQL code block: open `sql` in a new Dronte tab through the bridge
    /// (never executes it). `root` is the folder of the chat the block belongs to, when known:
    /// the host uses it to suggest the connection linked to that project.
    OpenInDronte { sql: String, root: Option<PathBuf> },
    /// «Comprobar contra la base (Dronte)» on a code block with a struct/class: compare the entity
    /// (`check_entity`, never executes SQL). The host shows the report as a card in the chat.
    CheckEntity {
        code: String,
        language: String,
        root: Option<PathBuf>,
    },
    /// «Crear tarea con esta query» on a SQL code block: the host saves a task in Selachi's task
    /// panel with the SQL and the connection linked to the project, when known.
    CreateTaskWithQuery { sql: String, root: Option<PathBuf> },
    /// «Crear tarea con esta query» on a Dronte result attachment of the composer: the host reads
    /// the SQL (and alias) from the attachment file and adds the task.
    CreateTaskFromAttachment {
        path: PathBuf,
        root: Option<PathBuf>,
    },
    /// A sent message mentioned `@diagrama:<table>`: the host asks Dronte for the diagram card
    /// and shows it in this chat (D2).
    ShowDiagram {
        table: String,
        root: Option<PathBuf>,
    },
    /// "Restaurar…" on a checkpoint row. The host confirms and restores through `git_svc`.
    RestoreCheckpoint { thread: ThreadId, id: String },
    /// A thread was deleted: close its tab.
    ThreadRemoved(ThreadId),
    /// The first message of a draft created for a task was sent and the thread now exists.
    /// `origin` is the opaque tag the host gave the draft (e.g. a note task); the host can link
    /// the task to `thread`.
    ThreadStarted { thread: ThreadId, origin: String },
    /// "Ver en el mapa" on a "Delegó en…" row: show the subagent map on this delegated thread.
    OpenAgentMap(ThreadId),
    /// A usage limit ended a turn of `thread` (or a window reached 100 %). The host finds the agents
    /// that can take over and answers with [`ChatHub::set_limit_options`] (keyed by `hit.detected_ms`).
    LimitReached {
        thread: ThreadId,
        hit: chat_core::LimitHit,
    },
    /// The user flipped "Ocultar secretos al copiar" in a chat menu: the host saves it to `[chat]`.
    CopySettingsChanged(CopySettings),
    /// The picker's pins, default or recents of an agent changed (`key` = [`agent_key`]): the host
    /// writes `[agents.models.<key>]` to the config.
    ModelPrefsChanged {
        key: String,
        prefs: store::AgentModelPrefs,
    },
    /// The "N programados" chip was clicked: the host opens the "Mensajes programados" list.
    OpenSchedules,
    /// `/taste` without text: the host opens Ajustes › Taste.
    OpenTasteSettings,
    /// The user scheduled a message in a chat thread; the host persists it and arms the timer.
    Schedule {
        thread: ThreadId,
        text: String,
        attachments: Vec<PathBuf>,
        at_ms: i64,
    },
    /// A file path in a message was clicked: open it in the viewer at `line` when known. `path`
    /// is absolute (relative ones were resolved against the thread's project).
    OpenPath { path: String, line: Option<u32> },
    /// Shift+click on a file path: reveal it in the file explorer.
    RevealPath { path: String },
    /// "Abrir con la app de Windows" in the image viewer: open `path` with the OS default app.
    OpenExternally { path: String },
    /// Ctrl+click on a file path: open it in the user's external editor.
    OpenInEditor { path: String, line: Option<u32> },
    /// "Enviar a nota" of a selection or "Guardar como nota" of a reply: create a note under
    /// `root` (the thread's project) with `text`.
    SendToNote { text: String, root: PathBuf },
    /// "Enviar a la terminal": type `text` into the active terminal (the host decides whether
    /// it is typed or run).
    SendToTerminal { text: String },
    /// "Guardar en Quetzal": `message` is one message of `thread`, `None` the whole conversation.
    SaveToQuetzal {
        thread: ThreadId,
        message: Option<String>,
        /// "Guardar como memoria": the note is `type: memory`.
        memory: bool,
    },
    /// "Crear tarea" from a message, a selection or a plan of `thread`: the host shows the
    /// dialog with `text` for the user to edit. Nothing is created from here.
    CreateTask { thread: ThreadId, text: String },
    /// "Abrir en Quetzal" on a note of the memory panel.
    OpenMemoryNote { path: PathBuf, global: bool },
    /// "Nuevo chat igual que este": open a new chat with the agent, model, effort and permission
    /// of `thread` (the host may call [`ChatHub::new_like_tab`]).
    NewLike { thread: ThreadId },
    /// The start configuration remembered in `[chat]` changed (`remember_last`, `default` or
    /// `last`): the host writes it back to the config.
    ChatConfigChanged(store::ChatConfig),
}

/// How the text of a "Probar en API" block is read: as an `.http` / `.rest` request or a `curl`
/// command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiRequestKind {
    Http,
    Curl,
}

/// Which file a "Exportar…" action produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// Readable transcript as Markdown.
    Markdown,
    /// Context pack to paste into another agent.
    Handoff,
    /// `selachi-chat/1` JSON (re-importable).
    Json,
}

/// Which action a click on a file path asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathAction {
    /// Plain click: the viewer.
    Open,
    /// Shift+click: the file explorer.
    Reveal,
    /// Ctrl+click: the external editor.
    OpenInEditor,
}

/// Retired: a file path click is now [`ChatEvent::OpenPath`]. Kept internally so the old
/// `EventEmitter` impl does not change other bounds; it is no longer exported nor emitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFile {
    pub thread: ThreadId,
    pub path: String,
    pub line: Option<u32>,
    pub cwd: PathBuf,
}

/// The schedule list changed (added, fired, cancelled); chat views re-read it for their chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedulesChanged;

/// The gpui global that holds the app's schedule list (`store::Schedules`). The app sets it once
/// at startup; chat views read it and the app is the single writer.
#[derive(Clone)]
pub struct ScheduleGlobal(pub store::Schedules);

impl gpui::Global for ScheduleGlobal {}

/// The hub every chat view shares, available to renders that have no `ChatHub` at hand (the code
/// blocks of Markdown emit [`ChatEvent::OpenInApi`] from a click without threading the hub down).
#[derive(Clone)]
pub struct ChatEventBus(pub WeakEntity<ChatHub>);

impl gpui::Global for ChatEventBus {}

impl ChatEventBus {
    /// Emits `event` through the hub, if it is still alive.
    pub fn emit(&self, event: ChatEvent, cx: &mut App) {
        let _ = self.0.update(cx, |hub, cx| hub.emit_event(event, cx));
    }
}

/// Pending schedules targeting `thread`, soonest first.
pub fn pending_for_thread(schedules: &store::Schedules, thread: ThreadId) -> Vec<store::Schedule> {
    let mut v: Vec<store::Schedule> = schedules
        .lock()
        .schedules()
        .iter()
        .filter(|s| {
            s.destination.thread_id() == Some(thread.0) && s.state == store::ScheduleState::Pending
        })
        .cloned()
        .collect();
    v.sort_by_key(|s| s.at_ms);
    v
}

/// The file list of a project finished loading (for the `@` picker).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilesReady {
    pub root: PathBuf,
}

enum FileSlot {
    Loading,
    Ready(Arc<Vec<String>>),
}

/// See the module docs.
pub struct ChatHub {
    store: ChatStore,
    theme: Theme,
    threads: Vec<ThreadRecord>,
    loaded: bool,
    refreshing: bool,
    refresh_pending: bool,
    active: Option<ThreadId>,
    /// "Restaurar hasta aquí" waiting for confirmation (one at a time).
    rewind: Option<RewindConfirm>,
    tabs: HashMap<ThreadId, WeakEntity<ChatTab>>,
    /// Threads whose tab was closed, newest last (ctrl-shift-t reopens the last one). Bounded.
    recently_closed: Vec<ThreadId>,
    /// Threads whose tab is being closed on purpose (archive/delete): do not remember them.
    suppress_recent: std::collections::HashSet<ThreadId>,
    agents: Vec<AgentOption>,
    projects: Vec<PathBuf>,
    default_project: Option<PathBuf>,
    /// Permission a new thread starts with (`[agents] permission_default`); existing threads keep
    /// their own.
    default_permission: PermissionMode,
    files: HashMap<String, FileSlot>,
    /// What the harness run registry says about each delegated thread (fed by the host).
    runs: HashMap<ThreadId, DelegationRun>,
    /// The agents a usage limit of a thread leaves as alternatives (fed by the host).
    limit_options: HashMap<ThreadId, LimitOptions>,
    /// Agents a thread's session launched outside Selachi (fed by the host from the map's feed).
    externals: HashMap<ThreadId, crate::lineage::ExternalNote>,
    /// Models each agent told us (`agents_driver::probe_models`), by [`agent_key`].
    models: HashMap<String, Vec<agents_driver::ModelInfo>>,
    /// When the list of each agent was read, whether it is being read now, and why it failed.
    model_status: HashMap<String, ModelsStatus>,
    /// The model picker's pins, default and recents per agent ([`agent_key`]), from `[agents.models]`.
    model_prefs: HashMap<String, store::AgentModelPrefs>,
    probe_models: bool,
    /// "Ocultar secretos al copiar" (`[chat]` in config.toml; the host loads it and hears changes).
    copy: CopySettings,
    /// New chats start with [`Self::chat_last`] (`[chat] remember_last`).
    remember_last: bool,
    /// Configuration pinned by the user (`[chat] default`); it wins over `remember_last`.
    chat_default: Option<ChatStart>,
    /// Configuration last used in a chat (`[chat] last`).
    chat_last: Option<ChatStart>,
    /// Automatic compaction per agent key ([`compact_key`]); missing = the defaults.
    compact: HashMap<String, chat_core::compact::CompactSetting>,
    /// `[[agents.claude_accounts]]` and the one new Claude chats use (`active_claude_account`).
    claude_accounts: Vec<store::ClaudeAccount>,
    active_claude_account: String,
    /// Threads shown side by side per project ([`path_key`]), in memory only for now.
    columns: HashMap<String, Vec<ThreadId>>,
    /// Threads whose "Abrir al lado" is waiting for their tab to finish loading, with the page to
    /// open (the project's remembered columns plus the clicked thread).
    pending_columns: HashMap<ThreadId, Vec<ThreadId>>,
    /// Plan version a thread's tab scrolls to once it has loaded (a click in the plans panel on a
    /// plan of a thread that was not open).
    pending_plan: HashMap<ThreadId, u32>,
    /// The chat tab in front (the host of "Abrir al lado" and "Comparar agentes").
    active_tab: Option<WeakEntity<ChatTab>>,
    /// The user's taste files (`~/.selachi`). `None` without a home, and in tests, which give
    /// their own with [`Self::set_taste_store`] (a test never reads the real home).
    taste: Option<chat_core::taste::TasteStore>,
    /// Where the project memory is read from (see [`crate::memory`]); set by the host.
    memory_source: Option<crate::memory::MemorySource>,
    /// Bumped when the notes change: views read them again.
    memory_epoch: u64,
    /// Watches the note folders of the memory; started by the first view that reads it.
    memory_watch: Option<(store::NotesWatcher, Task<()>)>,
    error: Option<String>,
    _pump: Task<()>,
}

/// Config key of an agent for `[agents.auto_compact.<key>]`.
pub fn compact_key(kind: &AgentKind) -> String {
    match kind {
        AgentKind::Acp { .. } => "acp".to_string(),
        other => crate::options::agent_name(other).to_string(),
    }
}

impl EventEmitter<ChatEvent> for ChatHub {}
impl EventEmitter<MemoryChanged> for ChatHub {}
impl EventEmitter<ThreadUpdate> for ChatHub {}
impl EventEmitter<FilesReady> for ChatHub {}
impl EventEmitter<OpenFile> for ChatHub {}
impl EventEmitter<ModelsReady> for ChatHub {}
impl EventEmitter<SchedulesChanged> for ChatHub {}
impl EventEmitter<LimitOptionsChanged> for ChatHub {}

/// The notes of the project memory may have changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryChanged;

/// The agents a usage limit of a thread leaves as alternatives: what the host found when the limit
/// was reported. Only the lookup of `detected_ms` is shown; an older one is ignored.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitOptions {
    pub detected_ms: i64,
    /// The agents that can take over, the least used first (see `chat_core::limit`).
    pub alternatives: Vec<chat_core::limit::Alternative>,
}

/// The limit options of a thread changed; the chat views re-read them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitOptionsChanged(pub ThreadId);

/// Fired when [`ChatHub::ensure_models`] or [`ChatHub::refresh_models`] learned (or failed to learn)
/// the models of an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelsReady;

/// How the list of one agent is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelsStatus {
    /// Unix ms of the list the picker shows (0 = never read).
    pub fetched_ms: i64,
    /// The agent is being asked right now.
    pub busy: bool,
    /// Why the last attempt failed (the list shown is the previous one).
    pub error: Option<String>,
}

/// Quiet time after the last change of a memory note before it is read again.
const MEMORY_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);
/// How long the picker trusts the list it shows before asking again (in the background).
const MODELS_SOFT_TTL: std::time::Duration = agents_driver::catalog::SOFT_TTL;
/// Longest one ask of the agent may take.
const MODELS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);

/// Cache key of an agent kind.
fn agent_key(kind: &AgentKind) -> String {
    match kind {
        AgentKind::Acp { command } => format!("acp:{command}"),
        other => crate::options::agent_name(other).to_string(),
    }
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

impl ChatHub {
    /// Creates the hub entity. Starts the update pump and loads the thread list in the background.
    pub fn create(store: ChatStore, theme: Theme, cx: &mut App) -> Entity<Self> {
        let hub = cx.new(|cx| Self::new(store, theme, cx));
        cx.set_global(ChatEventBus(hub.downgrade()));
        hub
    }

    pub fn new(store: ChatStore, theme: Theme, cx: &mut Context<Self>) -> Self {
        let mut rx = store.updates();
        let pump = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                // Everything already queued goes in one go.
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                if this.update(cx, |hub, cx| hub.apply(batch, cx)).is_err() {
                    break;
                }
            }
        });
        let mut hub = Self {
            store,
            theme,
            threads: Vec::new(),
            loaded: false,
            refreshing: false,
            refresh_pending: false,
            active: None,
            rewind: None,
            tabs: HashMap::new(),
            recently_closed: Vec::new(),
            suppress_recent: std::collections::HashSet::new(),
            agents: default_agents(),
            projects: Vec::new(),
            default_project: None,
            default_permission: PermissionMode::Ask,
            files: HashMap::new(),
            runs: HashMap::new(),
            limit_options: HashMap::new(),
            externals: HashMap::new(),
            // Claude Code cannot list its models: seed its fixed catalogue so the picker shows it.
            models: HashMap::from([(
                agent_key(&AgentKind::ClaudeCode),
                crate::options::claude_catalog(),
            )]),
            model_status: HashMap::new(),
            model_prefs: HashMap::new(),
            probe_models: true,
            copy: CopySettings::default(),
            remember_last: true,
            chat_default: None,
            chat_last: None,
            compact: HashMap::new(),
            claude_accounts: Vec::new(),
            active_claude_account: String::new(),
            columns: HashMap::new(),
            pending_columns: HashMap::new(),
            pending_plan: HashMap::new(),
            active_tab: None,
            taste: if cfg!(test) {
                None
            } else {
                chat_core::taste::TasteStore::user()
            },
            memory_source: None,
            memory_epoch: 0,
            memory_watch: None,
            error: None,
            _pump: pump,
        };
        hub.refresh(cx);
        hub
    }

    // ----- accessors -----------------------------------------------------------------------

    pub fn store(&self) -> &ChatStore {
        &self.store
    }

    /// Where the user's taste lives (`~/.selachi`), if the app knows a home.
    pub fn taste(&self) -> Option<&chat_core::taste::TasteStore> {
        self.taste.as_ref()
    }

    /// Replaces the taste folder (tests; a host with a different home).
    pub fn set_taste_store(&mut self, store: Option<chat_core::taste::TasteStore>) {
        self.taste = store;
    }

    pub fn memory_source(&self) -> Option<&crate::memory::MemorySource> {
        self.memory_source.as_ref()
    }

    /// Sets where memory comes from (at startup and on a config reload).
    pub fn set_memory_source(
        &mut self,
        source: Option<crate::memory::MemorySource>,
        cx: &mut Context<Self>,
    ) {
        let key = |s: &Option<crate::memory::MemorySource>| {
            s.as_ref().map(|s| (s.global_dir.clone(), s.cap_bytes))
        };
        let changed = key(&self.memory_source) != key(&source);
        self.memory_source = source;
        if changed {
            self.memory_watch = None;
            self.notes_changed(cx);
        }
    }

    /// The notes changed: the chat views read their memory again.
    pub fn notes_changed(&mut self, cx: &mut Context<Self>) {
        self.memory_epoch += 1;
        cx.emit(MemoryChanged);
    }

    pub(crate) fn memory_epoch(&self) -> u64 {
        self.memory_epoch
    }

    /// Watches the global notes and those of `project`, so notes edited outside (Quetzal) are
    /// read again. Event driven: nothing runs while they do not change.
    pub(crate) fn watch_memory(&mut self, project: Option<&Path>, cx: &mut Context<Self>) {
        let Some(source) = self.memory_source.as_ref().filter(|s| s.cap_bytes > 0) else {
            return;
        };
        if self.memory_watch.is_none() {
            let (watcher, mut changes) = match store::NotesWatcher::start(MEMORY_DEBOUNCE) {
                Ok(started) => started,
                Err(e) => {
                    log::warn!("cannot watch the memory notes: {e}");
                    return;
                }
            };
            watcher.watch(&source.global_dir, 1);
            let task = cx.spawn(async move |this, cx| {
                while changes.next().await.is_some() {
                    if this.update(cx, |hub, cx| hub.notes_changed(cx)).is_err() {
                        break;
                    }
                }
            });
            self.memory_watch = Some((watcher, task));
        }
        if let (Some((watcher, _)), Some(root)) = (&self.memory_watch, project) {
            // Two parents: `<root>/.selachi/notes` may not exist yet.
            watcher.watch(&notes_core::project_notes_dir(root), 2);
        }
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }

    /// Non-archived threads, newest first (live status).
    pub fn threads(&self) -> &[ThreadRecord] {
        &self.threads
    }

    /// The list finished loading at least once.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn thread(&self, id: ThreadId) -> Option<&ThreadRecord> {
        self.threads.iter().find(|t| t.id == id)
    }

    pub fn agents(&self) -> &[AgentOption] {
        &self.agents
    }

    /// Replaces the agents offered by the pickers (for example from the onboarding detection).
    pub fn set_agents(&mut self, agents: Vec<AgentOption>, cx: &mut Context<Self>) {
        self.agents = agents;
        cx.notify();
    }

    /// Projects for the new-thread picker, plus the roots of existing threads.
    pub fn projects(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for p in self
            .projects
            .iter()
            .chain(self.threads.iter().map(|t| &t.project_root))
        {
            if seen.insert(path_key(p)) {
                out.push(p.clone());
            }
        }
        out
    }
    /// The "Ocultar secretos al copiar" toggles (command output on, text off by default).
    pub fn copy_settings(&self) -> CopySettings {
        self.copy
    }

    /// Changes the copy toggles and refreshes the open chats. The host calls it from the config
    /// loader and on hot-reload; a change made in a chat menu comes back as
    /// [`ChatEvent::CopySettingsChanged`] (this setter itself emits nothing).
    pub fn set_copy_settings(&mut self, settings: CopySettings, cx: &mut Context<Self>) {
        if self.copy != settings {
            self.copy = settings;
            cx.notify();
        }
    }

    /// Loads the whole `[chat]` section: the copy toggles and the remembered start configuration.
    /// The host calls it from the config loader and on hot-reload.
    pub fn set_chat_config(&mut self, cfg: &store::ChatConfig, cx: &mut Context<Self>) {
        let next_copy = CopySettings {
            redact_commands: cfg.redact_copy_commands,
            redact_text: cfg.redact_copy_text,
        };
        let next_default = cfg.default.as_ref().and_then(ChatStart::from_store);
        let next_last = cfg.last.as_ref().and_then(ChatStart::from_store);
        let mut changed = false;
        if self.copy != next_copy {
            self.copy = next_copy;
            changed = true;
        }
        if self.remember_last != cfg.remember_last {
            self.remember_last = cfg.remember_last;
            changed = true;
        }
        if self.chat_default != next_default {
            self.chat_default = next_default;
            changed = true;
        }
        if self.chat_last != next_last {
            self.chat_last = next_last;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// The current `[chat]` section (copy toggles + remembered start configuration).
    pub fn chat_config(&self) -> store::ChatConfig {
        store::ChatConfig {
            redact_copy_commands: self.copy.redact_commands,
            redact_copy_text: self.copy.redact_text,
            remember_last: self.remember_last,
            default: self.chat_default.as_ref().map(ChatStart::to_store),
            last: self.chat_last.as_ref().map(ChatStart::to_store),
        }
    }

    /// The configuration a new chat starts with: the pinned default, else the last used (when
    /// `remember_last`), else the agent's default with the permission of Ajustes → Agentes.
    pub fn effective_start(&self) -> ChatStart {
        if let Some(d) = &self.chat_default {
            return d.clone();
        }
        if self.remember_last
            && let Some(l) = &self.chat_last
        {
            return l.clone();
        }
        ChatStart {
            agent: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            permission: self.default_permission,
        }
    }

    /// Pins `start` as the configuration of every new chat (`[chat] default`) and tells the host
    /// to persist it.
    pub fn set_default_start(&mut self, start: ChatStart, cx: &mut Context<Self>) {
        if self.chat_default.as_ref() != Some(&start) {
            self.chat_default = Some(start);
            cx.emit(ChatEvent::ChatConfigChanged(self.chat_config()));
            cx.notify();
        }
    }

    /// "Nuevo chat igual que este" at hub level: a draft tab with the same agent, model, effort and
    /// permission as `thread`. `None` when the thread is not in the list.
    pub fn new_like_tab(&mut self, thread: ThreadId, cx: &mut Context<Self>) -> Option<TabHandle> {
        let rec = self.thread(thread)?.clone();
        let start = ChatStart {
            agent: rec.agent,
            model: rec.model,
            effort: rec.effort,
            permission: rec.permission,
        };
        Some(self.new_thread_tab_with(Some(rec.project_root), start, cx))
    }

    /// Records the configuration a chat is using as the last one (`[chat] last`) and tells the
    /// host to persist it when `remember_last` is on. No-op when it did not change.
    pub fn note_start_used(&mut self, start: ChatStart, cx: &mut Context<Self>) {
        if self.chat_last.as_ref() != Some(&start) {
            self.chat_last = Some(start);
            if self.remember_last {
                cx.emit(ChatEvent::ChatConfigChanged(self.chat_config()));
            }
            cx.notify();
        }
    }

    pub fn set_projects(&mut self, projects: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.projects = projects;
        cx.notify();
    }

    /// The project a new thread starts in (the active tab's project).
    pub fn default_project(&self) -> Option<&Path> {
        self.default_project
            .as_deref()
            .or_else(|| self.projects.first().map(PathBuf::as_path))
    }

    pub fn set_default_project(&mut self, project: Option<PathBuf>) {
        self.default_project = project;
    }

    /// The permission a new thread starts with.
    pub fn default_permission(&self) -> PermissionMode {
        self.default_permission
    }

    /// Sets the permission new threads start with. Threads that already exist, and drafts that are
    /// already open, are not touched.
    pub fn set_default_permission(&mut self, mode: PermissionMode) {
        self.default_permission = mode;
    }

    // ----- delegation lineage ----------------------------------------------------------------

    /// Replaces what the host knows about delegated runs (from the harness run registry). Views
    /// repaint only when something changed.
    pub fn set_delegation_runs(&mut self, runs: Vec<DelegationRun>, cx: &mut Context<Self>) {
        let map: HashMap<ThreadId, DelegationRun> =
            runs.into_iter().map(|r| (r.thread, r)).collect();
        if map != self.runs {
            self.runs = map;
            cx.notify();
        }
    }

    /// Re-reads the delegated threads that are open here: another process (`selachi-agent`) writes
    /// them. The host calls it when the run registry changes; threads nobody opened cost nothing.
    pub fn sync_delegated(&self, cx: &mut Context<Self>) {
        let ids: Vec<ThreadId> = self
            .runs
            .keys()
            .copied()
            .filter(|id| self.store.loaded(*id).is_some())
            .collect();
        if ids.is_empty() {
            return;
        }
        let store = self.store.clone();
        cx.background_spawn(async move {
            for id in ids {
                if let Err(e) = store.sync_external(id) {
                    log::warn!("chat_ui: cannot re-read delegated thread {id}: {e}");
                }
            }
        })
        .detach();
    }

    /// Replaces what the host saw of agents launched outside Selachi, per parent thread. Views
    /// repaint only when something changed.
    pub fn set_external_notes(
        &mut self,
        notes: HashMap<ThreadId, crate::lineage::ExternalNote>,
        cx: &mut Context<Self>,
    ) {
        if notes != self.externals {
            self.externals = notes;
            cx.notify();
        }
    }

    /// The agents `thread` launched outside Selachi, once the host has seen them.
    pub fn external_note(&self, thread: ThreadId) -> Option<&crate::lineage::ExternalNote> {
        self.externals.get(&thread)
    }

    /// The run record of a delegated thread, when the registry has one.
    pub fn delegation_run(&self, thread: ThreadId) -> Option<&DelegationRun> {
        self.runs.get(&thread)
    }

    /// Every run record, keyed by child thread.
    pub fn delegation_runs(&self) -> &HashMap<ThreadId, DelegationRun> {
        &self.runs
    }

    /// The threads `parent` delegated, oldest first.
    pub fn children_of(&self, parent: ThreadId) -> Vec<&ThreadRecord> {
        crate::lineage::children_of(&self.threads, parent)
    }

    /// Cost of everything `parent` delegated (all levels).
    pub fn delegation_cost(&self, parent: ThreadId) -> f64 {
        crate::lineage::delegation_cost(&self.threads, &self.runs, parent)
    }

    /// The thread whose tab is in front (highlighted in the list).
    pub fn active_thread(&self) -> Option<ThreadId> {
        self.active
    }

    pub fn set_active_thread(&mut self, id: Option<ThreadId>, cx: &mut Context<Self>) {
        if self.active != id {
            self.active = id;
            cx.notify();
        }
    }

    /// Last error of a background operation (rename, archive, delete...), shown by the list.
    pub fn last_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn report_error(
        &mut self,
        what: &str,
        e: impl std::fmt::Display,
        cx: &mut Context<Self>,
    ) {
        log::warn!("ui_chat: {what}: {e}");
        self.error = Some(format!("{what}: {e}"));
        cx.notify();
    }

    // ----- tabs ----------------------------------------------------------------------------

    /// The tab of `id`, creating it (it loads the thread in the background) if it is not open.
    pub fn open_thread_tab(&mut self, id: ThreadId, cx: &mut Context<Self>) -> TabHandle {
        if let Some(tab) = self.tabs.get(&id).and_then(WeakEntity::upgrade) {
            return TabHandle::new(tab);
        }
        let hub = cx.entity();
        let (theme, store) = (self.theme, self.store.clone());
        let tab = cx.new(|cx| ChatTab::open(hub, theme, store, id, cx));
        self.tabs.insert(id, tab.downgrade());
        TabHandle::new(tab)
    }

    /// The threads shown side by side in `project` (in memory; empty when none).
    pub fn columns_for(&self, project: Option<&Path>) -> Vec<ThreadId> {
        project
            .and_then(|p| self.columns.get(&path_key(p)).cloned())
            .unwrap_or_default()
    }

    /// Remembers, in memory, which threads `project` shows side by side (capped, deduplicated).
    pub(crate) fn set_columns(&mut self, project: Option<PathBuf>, ids: Vec<ThreadId>) {
        let Some(project) = project else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        let ids: Vec<ThreadId> = ids
            .into_iter()
            .filter(|id| seen.insert(*id))
            .take(MAX_COLUMNS)
            .collect();
        let key = path_key(&project);
        if ids.is_empty() {
            self.columns.remove(&key);
        } else {
            self.columns.insert(key, ids);
        }
    }

    /// Forgets `id` from every columns page and from the pending "Abrir al lado" pages.
    fn forget_from_columns(&mut self, id: ThreadId) {
        self.pending_columns.remove(&id);
        for ids in self.pending_columns.values_mut() {
            ids.retain(|x| *x != id);
        }
        self.pending_columns.retain(|_, ids| !ids.is_empty());
        for ids in self.columns.values_mut() {
            ids.retain(|x| *x != id);
        }
        self.columns.retain(|_, ids| !ids.is_empty());
    }

    /// The tab a new column or a comparison joins: the one of `hint` (a thread id) when given,
    /// else the front chat, else the last bound one, else any open chat tab.
    fn host_tab(&self, hint: Option<ThreadId>) -> Option<Entity<ChatTab>> {
        let tab_of = |id: ThreadId| self.tabs.get(&id).and_then(WeakEntity::upgrade);
        hint.and_then(tab_of)
            .or_else(|| self.active.and_then(tab_of))
            .or_else(|| self.active_tab.as_ref().and_then(WeakEntity::upgrade))
            .or_else(|| self.tabs.values().find_map(WeakEntity::upgrade))
    }

    /// The chat tab in front changed (the shell focuses it): the host of the next "Abrir al lado".
    pub(crate) fn register_active_tab(&mut self, tab: WeakEntity<ChatTab>) {
        self.active_tab = Some(tab);
    }

    /// "Abrir al lado" on a thread row: adds `id` as a column of the chat in front (or opens it in
    /// columns mode when no chat is open yet). Returns the tab handle when one was already open.
    pub fn open_beside(&mut self, id: ThreadId, cx: &mut Context<Self>) -> Option<TabHandle> {
        let project = self.thread(id).map(|t| t.project_root.clone());
        if let Some(tab) = self.host_tab(self.active) {
            let store = self.store.clone();
            let theme = self.theme;
            tab.update(cx, |t, cx| t.open_beside(id, store, theme, cx));
            let ids = tab.read(cx).deck_threads(cx);
            self.set_columns(project, ids);
            self.set_active_thread(Some(id), cx);
            if let Some(anchor) = tab.read(cx).thread_id() {
                self.emit_event(ChatEvent::OpenThread(anchor), cx);
            }
            return Some(TabHandle::new(tab));
        }
        // No chat open: open this one in columns mode, continuing the project's remembered page
        // (the clicked thread first). It joins on the first bind.
        let mut ids = self.columns_for(project.as_deref());
        ids.retain(|x| *x == id || self.thread(*x).is_some());
        ids.retain(|x| *x != id);
        ids.insert(0, id);
        ids.truncate(MAX_COLUMNS);
        self.pending_columns.insert(id, ids.clone());
        self.set_columns(project, ids);
        self.set_active_thread(Some(id), cx);
        self.emit_event(ChatEvent::OpenThread(id), cx);
        None
    }

    /// The tab of `id` finished binding: which columns should it open ("Abrir al lado" with no
    /// chat open)? Consumes the pending request.
    pub(crate) fn take_pending_columns(&mut self, id: ThreadId) -> Option<Vec<ThreadId>> {
        self.pending_columns.remove(&id)
    }

    /// A plan of thread `id` was picked in the plans panel: bring that thread forward and scroll
    /// to the plan (`version`, 1-based). An open tab scrolls now; a thread that is not open waits
    /// for its tab to bind (see [`Self::take_pending_plan`]).
    pub(crate) fn open_thread_at_plan(
        &mut self,
        id: ThreadId,
        version: u32,
        cx: &mut Context<Self>,
    ) {
        let view = self
            .tabs
            .get(&id)
            .and_then(WeakEntity::upgrade)
            .map(|tab| tab.read(cx).view().clone())
            .filter(|v| v.read(cx).thread_id() == Some(id));
        match view {
            Some(v) => v.update(cx, |v, cx| v.show_plan(version, cx)),
            None => {
                self.pending_plan.insert(id, version);
            }
        }
        self.emit_event(ChatEvent::OpenThread(id), cx);
    }

    /// The view of `id` finished binding: the plan it was opened for, if any (consumed).
    pub(crate) fn take_pending_plan(&mut self, id: ThreadId) -> Option<u32> {
        self.pending_plan.remove(&id)
    }

    /// "Enviar a varios…": creates one worktree-backed thread per agent, sends `spec.prompt` to
    /// each and shows the comparison in the tab of `host` (the chat the composer belongs to).
    /// Returns `false` when it cannot start (bad spec or no chat tab to host the comparison).
    pub fn start_compare(
        &mut self,
        spec: CompareSpec,
        host: Option<ThreadId>,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Err(e) = spec.validate() {
            self.report_error("no se puede comparar", e, cx);
            return false;
        }
        let Some(tab) = self.host_tab(host) else {
            self.report_error(
                "no se puede comparar",
                "abre un chat para ver la comparación",
                cx,
            );
            return false;
        };
        let project = spec.project.clone();
        let prompt = spec.prompt.clone();
        let store = self.store.clone();
        let tab = tab.downgrade();
        let task = cx.background_spawn(async move { crate::compare::prepare_runs(&store, &spec) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |hub, cx| match res {
                Ok(outcome) => {
                    let ids = outcome.threads();
                    hub.set_columns(Some(project.clone()), ids);
                    hub.refresh(cx);
                    let (store, theme) = (hub.store.clone(), hub.theme);
                    if let Some(tab) = tab.upgrade() {
                        tab.update(cx, |t, cx| {
                            t.show_compare(project, prompt, outcome, store, theme, cx)
                        });
                    }
                }
                Err(e) => hub.report_error("no se pudo comparar agentes", e, cx),
            });
        })
        .detach();
        true
    }

    /// A tab showing the "¿Qué construimos?" screen. It becomes a thread on the first message.
    pub fn new_thread_tab(
        &mut self,
        project: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> TabHandle {
        let start = self.effective_start();
        self.new_thread_tab_with(project, start, cx)
    }

    /// [`Self::new_thread_tab`] with an explicit starting configuration.
    pub fn new_thread_tab_with(
        &mut self,
        project: Option<PathBuf>,
        start: ChatStart,
        cx: &mut Context<Self>,
    ) -> TabHandle {
        let hub = cx.entity();
        let project = project.or_else(|| self.default_project().map(Path::to_path_buf));
        let theme = self.theme;
        TabHandle::new(cx.new(|cx| ChatTab::draft_with(hub, theme, project, start, cx)))
    }

    /// [`Self::new_thread_tab_with`] carrying an opaque `origin` tag: when the draft's first
    /// message is sent and the thread exists, the hub emits
    /// [`ChatEvent::ThreadStarted`] with that tag (a note task can then be linked to it).
    pub fn new_tagged_thread_tab_with(
        &mut self,
        project: Option<PathBuf>,
        start: ChatStart,
        origin: String,
        cx: &mut Context<Self>,
    ) -> TabHandle {
        let hub = cx.entity();
        let project = project.or_else(|| self.default_project().map(Path::to_path_buf));
        let theme = self.theme;
        TabHandle::new(
            cx.new(|cx| ChatTab::tagged_draft_with(hub, theme, project, start, origin, cx)),
        )
    }

    /// Called by a tagged draft once it became a thread: tells the host.
    pub(crate) fn note_thread_started(
        &mut self,
        thread: ThreadId,
        origin: String,
        cx: &mut Context<Self>,
    ) {
        cx.emit(ChatEvent::ThreadStarted { thread, origin });
    }

    /// What the agent told us about its models (empty until asked, or when it has none).
    pub fn models_of(&self, kind: &AgentKind) -> &[agents_driver::ModelInfo] {
        self.models.get(&agent_key(kind)).map_or(&[], Vec::as_slice)
    }

    /// Hosts that use scripted agents turn the real probe off (no processes are started).
    pub fn set_probe_models(&mut self, on: bool) {
        self.probe_models = on;
    }

    /// Makes sure the picker's list of `kind` is no older than [`MODELS_SOFT_TTL`]: when it is, the
    /// agent is asked in the background (the list shown meanwhile stays) and [`ModelsReady`] is
    /// emitted. Nothing runs while the list is fresh or already being read. Claude Code needs no
    /// probe (its models are fixed in `options`).
    pub fn ensure_models(
        &mut self,
        kind: &AgentKind,
        cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.load_models(kind, cwd, false, cx);
    }

    /// The "Actualizar" button: asks the agent now (the agent rebuilds its own list first where it
    /// can), in the background. The previous list stays if the ask fails.
    pub fn refresh_models(
        &mut self,
        kind: &AgentKind,
        cwd: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.load_models(kind, cwd, true, cx);
    }

    fn load_models(
        &mut self,
        kind: &AgentKind,
        cwd: Option<PathBuf>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.probe_models || *kind == AgentKind::ClaudeCode {
            return;
        }
        let key = agent_key(kind);
        let now = agents_driver::catalog::now_ms();
        let status = self.model_status.entry(key.clone()).or_default();
        if status.busy {
            return;
        }
        let fresh = status.fetched_ms > 0
            && now.saturating_sub(status.fetched_ms) < MODELS_SOFT_TTL.as_millis() as i64
            && self.models.get(&key).is_some_and(|m| !m.is_empty());
        if fresh && !force {
            return;
        }
        status.busy = true;
        let (kind, cwd) = (
            kind.clone(),
            cwd.or_else(|| std::env::current_dir().ok())
                .unwrap_or_default(),
        );
        // the shared catalog: cached on disk, so a second launch (or the profile editor) does not
        // start the agent again while the cache is fresh
        let task = cx.background_spawn(async move {
            match store::paths::app_data_dir() {
                Ok(dir) => {
                    agents_driver::catalog::picker_models(&dir, &kind, &cwd, MODELS_TIMEOUT, force)
                        .map(|m| {
                            let fetched = m.fetched_ms;
                            (m.models.iter().map(|x| x.to_info()).collect(), fetched)
                        })
                        .map_err(|e| e.to_string())
                }
                Err(_) => {
                    agents_driver::probe_models(kind, cwd, std::time::Duration::from_secs(20))
                        .map(|m| (m, now))
                        .map_err(|e| e.to_string())
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let got: Result<(Vec<agents_driver::ModelInfo>, i64), String> = task.await;
            let _ = this.update(cx, |hub, cx| {
                let status = hub.model_status.entry(key.clone()).or_default();
                status.busy = false;
                match got {
                    Ok((models, fetched)) => {
                        status.fetched_ms = fetched;
                        status.error = None;
                        hub.models.insert(key, models);
                    }
                    Err(e) => {
                        log::debug!("chat: could not list the models of {key}: {e}");
                        status.error = Some(e);
                    }
                }
                cx.emit(ModelsReady);
                cx.notify();
            });
        })
        .detach();
    }

    /// What the picker knows about the list of `kind` (busy, when read, why it failed).
    pub fn models_status(&self, kind: &AgentKind) -> ModelsStatus {
        self.model_status
            .get(&agent_key(kind))
            .cloned()
            .unwrap_or_default()
    }

    /// Hosts and demos: the list of `kind` as if the agent had just answered with it.
    pub fn set_models(
        &mut self,
        kind: &AgentKind,
        models: Vec<agents_driver::ModelInfo>,
        cx: &mut Context<Self>,
    ) {
        let key = agent_key(kind);
        self.model_status.insert(
            key.clone(),
            ModelsStatus {
                fetched_ms: agents_driver::catalog::now_ms(),
                busy: false,
                error: None,
            },
        );
        self.models.insert(key, models);
        cx.emit(ModelsReady);
        cx.notify();
    }

    /// `[agents.models]` as the config holds it (the host loads it and hears changes).
    pub fn set_model_prefs(
        &mut self,
        config: &std::collections::BTreeMap<String, store::AgentModelPrefs>,
    ) {
        self.model_prefs = config.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    }

    /// The Claude accounts of `[agents]` (the host loads them and hears changes).
    pub fn set_claude_accounts(&mut self, agents: &store::config::Agents, cx: &mut Context<Self>) {
        if self.claude_accounts != agents.claude_accounts
            || self.active_claude_account != agents.active_claude_account
        {
            self.claude_accounts = agents.claude_accounts.clone();
            self.active_claude_account = agents.active_claude_account.clone();
            cx.notify();
        }
    }

    pub fn claude_accounts(&self) -> &[store::ClaudeAccount] {
        &self.claude_accounts
    }

    /// Folder of the account new Claude chats use; `None` = the default account.
    pub fn active_account_dir(&self) -> Option<String> {
        self.claude_accounts
            .iter()
            .find(|a| a.id == self.active_claude_account)
            .map(|a| a.config_dir.clone())
    }

    /// The picker's pins, default and recents of `kind`.
    pub fn model_prefs(&self, kind: &AgentKind) -> store::AgentModelPrefs {
        self.model_prefs
            .get(&agent_key(kind))
            .cloned()
            .unwrap_or_default()
    }

    /// Changes the picker's pins, default or recents of `kind` and tells the host, which saves them.
    pub fn update_model_prefs(
        &mut self,
        kind: &AgentKind,
        change: impl FnOnce(&mut store::AgentModelPrefs),
        cx: &mut Context<Self>,
    ) {
        let key = agent_key(kind);
        let prefs = self.model_prefs.entry(key.clone()).or_default();
        change(prefs);
        let prefs = prefs.clone();
        self.emit_event(ChatEvent::ModelPrefsChanged { key, prefs }, cx);
        cx.notify();
    }

    /// The open tab of `id`, if any (to focus it instead of opening a second one).
    pub fn tab_for(&self, id: ThreadId, _cx: &App) -> Option<TabHandle> {
        self.tabs
            .get(&id)
            .and_then(WeakEntity::upgrade)
            .map(TabHandle::new)
    }

    /// The threads with a chat tab open (titles included), in the list's order: the targets of
    /// "Enviar a otro chat…".
    pub fn open_threads(&self, cx: &App) -> Vec<(ThreadId, String)> {
        self.threads
            .iter()
            .filter(|t| {
                self.tabs
                    .get(&t.id)
                    .and_then(WeakEntity::upgrade)
                    .is_some_and(|tab| tab.read(cx).thread_id() == Some(t.id))
            })
            .map(|t| (t.id, t.display_title().to_owned()))
            .collect()
    }

    /// The conversation view of an open chat tab (its composer receives quotes and mentions).
    pub fn open_chat_view(
        &self,
        id: ThreadId,
        cx: &App,
    ) -> Option<Entity<crate::chat_view::ChatView>> {
        let tab = self.tabs.get(&id).and_then(WeakEntity::upgrade)?;
        Some(tab.read(cx).view().clone())
    }

    pub(crate) fn register_tab(&mut self, id: ThreadId, tab: WeakEntity<ChatTab>) {
        self.tabs.insert(id, tab);
    }

    pub(crate) fn unregister_tab(&mut self, id: ThreadId) {
        self.tabs.remove(&id);
        // Archive/delete close the tab too, but they are not the "last closed" the user means.
        if self.suppress_recent.remove(&id) {
            self.recently_closed.retain(|x| *x != id);
            return;
        }
        self.remember_closed(id);
    }

    /// Pushes `id` on top of the recently-closed stack (deduplicated, newest last, capped).
    fn remember_closed(&mut self, id: ThreadId) {
        const MAX: usize = 20;
        self.recently_closed.retain(|x| *x != id);
        self.recently_closed.push(id);
        if self.recently_closed.len() > MAX {
            self.recently_closed.remove(0);
        }
    }

    /// The threads whose tab was closed recently, oldest first (newest last).
    pub fn recently_closed(&self) -> &[ThreadId] {
        &self.recently_closed
    }

    /// The last closed thread, without reopening it.
    pub fn last_closed(&self) -> Option<ThreadId> {
        self.recently_closed.last().copied()
    }

    /// Pops the last closed thread (for the push/pop behavior of the stack).
    pub fn pop_closed(&mut self) -> Option<ThreadId> {
        self.recently_closed.pop()
    }

    /// Reopens the last closed thread: sets it active and asks the host to open its tab (the same
    /// [`ChatEvent::OpenThread`] path as a row click). `None` when nothing was closed.
    pub fn reopen_last_closed(&mut self, cx: &mut Context<Self>) -> Option<ThreadId> {
        let id = self.recently_closed.pop()?;
        self.set_active_thread(Some(id), cx);
        self.emit_event(ChatEvent::OpenThread(id), cx);
        Some(id)
    }

    /// Searches every thread (title and message text) in the background. Empty = all (limit 200).
    pub fn search_threads(
        &self,
        query: String,
        limit: usize,
        cx: &mut Context<Self>,
    ) -> Task<chat_core::Result<Vec<ThreadSearchHit>>> {
        let store = self.store.clone();
        cx.background_spawn(async move { store.search_threads(&query, limit) })
    }

    /// The alternatives the host found for a usage limit of `thread`.
    pub fn set_limit_options(
        &mut self,
        thread: ThreadId,
        options: LimitOptions,
        cx: &mut Context<Self>,
    ) {
        self.limit_options.insert(thread, options);
        cx.emit(LimitOptionsChanged(thread));
    }

    /// The alternatives last set for `thread` (`None` until the host answers).
    pub fn limit_options(&self, thread: ThreadId) -> Option<&LimitOptions> {
        self.limit_options.get(&thread)
    }

    /// Emits a [`ChatEvent`] to the host.
    pub fn emit_event(&mut self, ev: ChatEvent, cx: &mut Context<Self>) {
        cx.emit(ev);
    }

    /// Asks for confirmation before rewinding `thread` to the user message `seq`.
    pub fn request_rewind(&mut self, confirm: RewindConfirm, cx: &mut Context<Self>) {
        self.rewind = Some(confirm);
        cx.notify();
    }

    /// Forgets the pending rewind (cancel, or already done).
    pub fn cancel_rewind(&mut self, cx: &mut Context<Self>) {
        if self.rewind.take().is_some() {
            cx.notify();
        }
    }

    /// The pending rewind of `thread` at `seq`, if that is the one waiting for confirmation.
    pub fn rewind_confirm(&self, thread: Option<ThreadId>, seq: u32) -> Option<&RewindConfirm> {
        self.rewind
            .as_ref()
            .filter(|r| Some(r.thread) == thread && r.seq == seq)
    }

    /// Tells every chat view that the schedule list changed (their chip re-reads it). The app
    /// calls this after it mutates the schedule list (add, fire, cancel, ...).
    pub fn notify_schedules(&mut self, cx: &mut Context<Self>) {
        cx.emit(SchedulesChanged);
    }

    // ----- thread list ---------------------------------------------------------------------

    /// Reloads the list from the store (background). Calls while one is running are folded.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            self.refresh_pending = true;
            return;
        }
        self.refreshing = true;
        let store = self.store.clone();
        let task = cx.background_spawn(async move { store.list_threads(&ThreadFilter::default()) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |hub, cx| {
                hub.refreshing = false;
                match res {
                    Ok(list) => {
                        hub.threads = list;
                        hub.loaded = true;
                    }
                    Err(e) => hub.report_error("no se pudo leer la lista de hilos", e, cx),
                }
                cx.notify();
                if std::mem::take(&mut hub.refresh_pending) {
                    hub.refresh(cx);
                }
            });
        })
        .detach();
    }

    /// Automatic compaction of `[agents.auto_compact]`, read from the config by the host.
    pub fn set_auto_compact(
        &mut self,
        config: &std::collections::BTreeMap<String, store::config::AutoCompact>,
    ) {
        self.compact = config
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    chat_core::compact::CompactSetting {
                        enabled: v.enabled,
                        at_percent: v.at_percent,
                    },
                )
            })
            .collect();
    }

    /// The setting of `kind` (defaults when the config has none).
    pub fn compact_setting(&self, kind: &AgentKind) -> chat_core::compact::CompactSetting {
        self.compact
            .get(&compact_key(kind))
            .copied()
            .unwrap_or_default()
    }

    /// "Compactar ahora": asks the agent to compact the thread's context.
    pub fn compact_thread(&self, id: ThreadId) -> chat_core::Result<()> {
        self.store.open(id)?.compact()
    }

    /// Turns automatic compaction on or off for one thread (kept in the database).
    pub fn set_thread_auto_compact(&self, id: ThreadId, on: bool) -> chat_core::Result<()> {
        self.store.open(id)?.set_auto_compact_off(!on)
    }

    /// Runs the end-of-turn decision for one thread (see `chat_core::compact::decide`).
    fn maybe_auto_compact(&self, id: ThreadId) {
        let Ok(rt) = self.store.open(id) else {
            return;
        };
        let agent = rt.record().agent;
        let facts = rt.with_state(|st| {
            st.compact_facts(
                self.compact_setting(&agent),
                chat_core::compact::native_compact(&agent),
            )
        });
        let auto = chat_core::compact::decide(&facts) == chat_core::compact::CompactDecision::Auto;
        if auto && rt.compact().is_err() {
            log::warn!("chat_ui: auto-compact of {id:?} could not be sent");
        }
    }

    fn apply(&mut self, batch: Vec<ThreadUpdate>, cx: &mut Context<Self>) {
        let mut refresh = false;
        let mut notify = false;
        // Threads whose turn just ended: the auto-compaction decision waits for the end (never
        // in the middle of a turn).
        let mut ended = Vec::new();
        for u in batch {
            // A turn that ended well (not an error, not running): the compaction may run.
            if u.changed.status && !u.status.is_busy() && u.status != chat_core::ThreadStatus::Error
            {
                ended.push(u.thread_id);
            }
            if u.changed.list {
                refresh = true;
            } else if let Some(t) = self.threads.iter_mut().find(|t| t.id == u.thread_id) {
                if u.changed.status && t.status != u.status {
                    t.status = u.status;
                    notify = true;
                }
                if u.changed.messages || u.changed.status {
                    t.updated_ms = now_ms();
                }
            } else if u.changed.status || u.changed.messages {
                // A thread the list does not know yet.
                refresh = true;
            }
            cx.emit(u);
        }
        for id in ended {
            self.maybe_auto_compact(id);
        }
        if refresh {
            self.refresh(cx);
        }
        if notify {
            cx.notify();
        }
    }

    pub fn rename_thread(&mut self, id: ThreadId, title: String, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let task = cx.background_spawn(async move { store.rename_thread(id, &title) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = task.await {
                let _ = this.update(cx, |hub, cx| {
                    hub.report_error("no se pudo renombrar", e, cx)
                });
            }
        })
        .detach();
    }

    pub fn archive_thread(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let task = cx.background_spawn(async move { store.archive_thread(id, true) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |hub, cx| match res {
                Ok(()) => {
                    // The host closes the tab of a removed thread; that is not a "close" to undo.
                    if hub.tabs.contains_key(&id) {
                        hub.suppress_recent.insert(id);
                    }
                    hub.recently_closed.retain(|x| *x != id);
                    hub.forget_from_columns(id);
                    cx.emit(ChatEvent::ThreadRemoved(id));
                }
                Err(e) => hub.report_error("no se pudo archivar", e, cx),
            });
        })
        .detach();
    }

    /// Pins or unpins a thread (pinned threads get their own «Fijadas» group and sort first).
    pub fn pin_thread(&mut self, id: ThreadId, pinned: bool, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let task = cx.background_spawn(async move { store.pin_thread(id, pinned) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |hub, cx| match res {
                Ok(()) => hub.refresh(cx),
                Err(e) => hub.report_error("no se pudo fijar el hilo", e, cx),
            });
        })
        .detach();
    }

    /// Restores an archived thread to the list.
    pub fn restore_thread(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let task = cx.background_spawn(async move { store.archive_thread(id, false) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |hub, cx| match res {
                Ok(()) => hub.refresh(cx),
                Err(e) => hub.report_error("no se pudo restaurar el hilo", e, cx),
            });
        })
        .detach();
    }

    /// The archived threads (the «Archivadas» view).
    pub fn archived_threads(
        &self,
        cx: &mut Context<Self>,
    ) -> Task<chat_core::Result<Vec<ThreadRecord>>> {
        let store = self.store.clone();
        cx.background_spawn(async move {
            store.list_threads(&ThreadFilter {
                archived: Archived::Only,
                ..ThreadFilter::default()
            })
        })
    }

    /// Imports a `selachi-chat/1` JSON as a new thread.
    pub fn import_json(
        &mut self,
        json: String,
        cx: &mut Context<Self>,
    ) -> Task<chat_core::Result<ThreadRecord>> {
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let res = store.import_json(&json);
            if res.is_ok() {
                let _ = this.update(cx, |hub, cx| hub.refresh(cx));
            }
            res
        })
    }

    /// Exports one thread (by id) as Markdown, handoff pack or JSON.
    pub fn export_thread(
        &self,
        id: ThreadId,
        format: ExportFormat,
        cx: &mut Context<Self>,
    ) -> Task<chat_core::Result<String>> {
        let store = self.store.clone();
        cx.background_spawn(async move {
            let rt = store.open(id)?;
            Ok(match format {
                ExportFormat::Markdown => rt.export_markdown(),
                ExportFormat::Handoff => rt.export_handoff_pack(),
                ExportFormat::Json => rt.export_json(),
            })
        })
    }

    /// What deleting `id` involves (message count, worktree state). Runs in the background.
    pub fn delete_preview(
        &self,
        id: ThreadId,
        cx: &mut Context<Self>,
    ) -> Task<chat_core::Result<DeletePreview>> {
        let store = self.store.clone();
        cx.background_spawn(async move { store.delete_preview(id) })
    }

    /// Deletes a thread after the user confirmed (see [`crate::DeleteDialog`]).
    pub fn delete_thread(
        &mut self,
        id: ThreadId,
        opts: DeleteOptions,
        cx: &mut Context<Self>,
    ) -> Task<chat_core::Result<DeleteReport>> {
        let store = self.store.clone();
        let task = cx.background_spawn(async move { store.delete_thread(id, opts) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |hub, cx| match &res {
                Ok(_) => {
                    hub.tabs.remove(&id);
                    hub.recently_closed.retain(|x| *x != id);
                    hub.suppress_recent.remove(&id);
                    hub.forget_from_columns(id);
                    cx.emit(ChatEvent::ThreadRemoved(id));
                }
                Err(e) => hub.report_error("no se pudo eliminar el hilo", e, cx),
            });
            res
        })
    }

    // ----- agents --------------------------------------------------------------------------

    /// Probes the installed agent CLIs (`agents_driver::detect`, blocking: it runs in the
    /// background) and greys out the ones that are not installed.
    pub fn detect_agents(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_spawn(async { agents_driver::detect() });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |hub, cx| hub.merge_detected(&found, cx));
        })
        .detach();
    }

    fn merge_detected(&mut self, found: &[DetectedAgent], cx: &mut Context<Self>) {
        for a in &mut self.agents {
            let hit = found
                .iter()
                .find(|d| std::mem::discriminant(&d.kind) == std::mem::discriminant(&a.kind));
            a.available = hit.is_some();
            a.version = hit.and_then(|d| d.version.clone());
        }
        cx.notify();
    }

    /// The agent option of `kind` (a plain one when the host never listed it).
    pub fn agent_option(&self, kind: &AgentKind) -> AgentOption {
        self.agents
            .iter()
            .find(|a| &a.kind == kind)
            .cloned()
            .unwrap_or_else(|| AgentOption::new(kind.clone()))
    }

    // ----- project files (the @ picker) ----------------------------------------------------

    /// The listed files of `root`, once loaded.
    pub fn files_for(&self, root: &Path) -> Option<Arc<Vec<String>>> {
        match self.files.get(&path_key(root)) {
            Some(FileSlot::Ready(f)) => Some(f.clone()),
            _ => None,
        }
    }

    /// Starts listing `root` (once; emits [`FilesReady`] when done).
    pub fn load_files(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let key = path_key(&root);
        if self.files.contains_key(&key) {
            return;
        }
        self.files.insert(key.clone(), FileSlot::Loading);
        let walk_root = root.clone();
        let task = cx.background_spawn(async move { walk_files(&walk_root, MAX_FILES) });
        cx.spawn(async move |this, cx| {
            let files = task.await;
            let _ = this.update(cx, |hub, cx| {
                hub.files.insert(key, FileSlot::Ready(Arc::new(files)));
                cx.emit(FilesReady { root });
            });
        })
        .detach();
    }

    /// Forgets the listed files of `root` (after the agent changed the tree).
    pub fn invalidate_files(&mut self, root: &Path) {
        self.files.remove(&path_key(root));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FactoryHandle, FakeFactory};

    fn hub(cx: &mut gpui::TestAppContext) -> Entity<ChatHub> {
        cx.update(crate::init);
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::builder()
            .path(dir.path().join("chat.db"))
            .factory(Arc::new(FactoryHandle(FakeFactory::silent())))
            .open()
            .unwrap();
        std::mem::forget(dir);
        cx.update(|cx| ChatHub::create(store, Theme::dark(), cx))
    }

    /// Closing tabs pushes onto the stack (newest last, deduplicated); reopening pops it.
    #[gpui::test]
    fn closing_tabs_feeds_the_recently_closed_stack(cx: &mut gpui::TestAppContext) {
        let hub = hub(cx);
        let (a, b) = (ThreadId(1), ThreadId(2));
        hub.update(cx, |h, _| {
            h.unregister_tab(a);
            h.unregister_tab(b);
            h.unregister_tab(a);
        });
        assert_eq!(
            cx.update(|cx| hub.read(cx).recently_closed().to_vec()),
            vec![b, a],
            "no duplicates and newest last"
        );
        assert_eq!(hub.update(cx, |h, cx| h.reopen_last_closed(cx)), Some(a));
        assert_eq!(cx.update(|cx| hub.read(cx).last_closed()), Some(b));
    }

    #[gpui::test]
    fn a_pending_rewind_is_scoped_to_its_thread_and_message(cx: &mut gpui::TestAppContext) {
        let hub = hub(cx);
        let confirm = RewindConfirm {
            thread: ThreadId(3),
            seq: 4,
            prompt: "arregla el parser".into(),
            attachments: Vec::new(),
            discarded: 2,
        };
        hub.update(cx, |h, cx| h.request_rewind(confirm.clone(), cx));
        assert_eq!(
            cx.update(|cx| hub.read(cx).rewind_confirm(Some(ThreadId(3)), 4).cloned()),
            Some(confirm.clone())
        );
        assert!(
            cx.update(|cx| hub.read(cx).rewind_confirm(Some(ThreadId(3)), 5).cloned())
                .is_none(),
            "another message has no pending rewind"
        );
        assert!(
            cx.update(|cx| hub.read(cx).rewind_confirm(Some(ThreadId(9)), 4).cloned())
                .is_none(),
            "another thread has no pending rewind"
        );
        hub.update(cx, |h, cx| h.cancel_rewind(cx));
        assert!(
            cx.update(|cx| hub.read(cx).rewind_confirm(Some(ThreadId(3)), 4).cloned())
                .is_none()
        );
    }

    /// "Abrir al lado" with no chat open waits for the thread's tab to bind, then consumes it once.
    #[gpui::test]
    fn opening_beside_without_an_open_chat_waits_for_the_tab(cx: &mut gpui::TestAppContext) {
        let hub = hub(cx);
        let id = ThreadId(4);
        let handle = hub.update(cx, |h, cx| h.open_beside(id, cx));
        assert!(
            handle.is_none(),
            "no chat open: nothing to add the column to"
        );
        assert_eq!(
            hub.update(cx, |h, _| h.take_pending_columns(id)),
            Some(vec![id]),
            "the tab joining later consumes the request"
        );
        assert_eq!(
            hub.update(cx, |h, _| h.take_pending_columns(id)),
            None,
            "the request is consumed only once"
        );
    }

    /// The columns set is remembered per project, deduplicated and capped at four.
    #[gpui::test]
    fn columns_are_remembered_per_project_and_capped(cx: &mut gpui::TestAppContext) {
        let hub = hub(cx);
        let project = PathBuf::from("C:/proyectos/uno");
        let ids = vec![
            ThreadId(1),
            ThreadId(1),
            ThreadId(2),
            ThreadId(3),
            ThreadId(4),
            ThreadId(5),
        ];
        hub.update(cx, |h, _| h.set_columns(Some(project.clone()), ids));
        let stored = cx.update(|cx| hub.read(cx).columns_for(Some(project.as_path())));
        assert_eq!(
            stored,
            vec![ThreadId(1), ThreadId(2), ThreadId(3), ThreadId(4)]
        );
        assert_eq!(stored.len(), MAX_COLUMNS);
        assert!(
            cx.update(|cx| hub.read(cx).columns_for(Some(Path::new("C:/otro"))))
                .is_empty(),
            "another project has its own page"
        );
        hub.update(cx, |h, _| h.set_columns(Some(project.clone()), Vec::new()));
        assert!(
            cx.update(|cx| hub.read(cx).columns_for(Some(project.as_path())))
                .is_empty(),
            "an empty page is forgotten"
        );
    }
}
