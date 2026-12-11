//! `GitModel`: the entity the app owns and the panel views observe.
//!
//! # Cost model
//!
//! * **Hidden: nothing runs.** No watcher, no refresh, no timer. [`GitModel::set_visible`]`(false)`
//!   (or the last view being dropped) drops the `Repo::watch` handle and cancels the pending
//!   reads. Showing the panel again starts the watcher and takes one fresh read.
//! * **Visible: zero polling.** The repository is read once, then again only when the debounced
//!   OS watcher says something changed or one of our own operations finished. At most one read is
//!   in flight and one more is queued ([`RefreshGate`]); every git call runs on the background
//!   executor and `cx.notify()` fires only when the data actually changed.
//! * **Sensitive operations** (commit, push, pull, restore, remove worktree...) only run after
//!   the [`Gate`] released them with an explicit [`GitModel::confirm`].
//!
//! The host listens to [`GitPanelEvent`] on this entity (see the crate docs).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use git_svc::{CheckpointChange, DraftKind, Editor, GhClient, GitignoreMode, Repo, WatchHandle};
use gpui::{Context, EventEmitter, Task};

use crate::cmd::GitOp;
use crate::data::{self, DiffTarget, GitData};
use crate::diffview::{DiffPreview, agent_markdown};
use crate::gate::{Gate, RefreshGate};
use crate::pr::{PrCreate, PrCreated, PrView};

mod conflicts;
mod explore;
mod ops;
mod pr_ops;
mod project;
mod repos;
mod reviews;
mod stash;
mod watcher;
pub use conflicts::ConflictState;
pub use explore::{
    BranchesState, CommitState, CommitView, CompareState, CompareView, Fetch, HistoryEvent,
    HistoryState, MAX_LOADED, PAGE, RefsSig,
};
pub use project::ProjectRepos;
pub use repos::{FOCUS_REFRESH, RepoEvent, RepoLoad, RepoSources, ReposState};
pub use reviews::ReviewsView;
pub use stash::StashView;

/// Debounce of the file watcher.
pub const WATCH_DEBOUNCE: Duration = Duration::from_millis(300);

/// What the panel asks of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitPanelEvent {
    /// Run this command visibly in a terminal tab (`argv[0]` is `git`).
    RunInTerminal { argv: Vec<String>, cwd: PathBuf },
    /// Open a file (absolute path) in the viewer, at `line` (1-based) when known.
    OpenFile { path: PathBuf, line: Option<usize> },
    /// Open the full diff of a file (absolute path).
    OpenDiff { path: PathBuf },
    /// Send this markdown (a diff and where it comes from) to an agent. The host should redact
    /// secrets first (backlog A13).
    AskAgent { context_markdown: String },
    /// Put this commit in the chat composer without sending it (`@<short hash> <subject>`); the
    /// host may also offer to open it. `root` is the repository the hash belongs to.
    MentionCommit {
        hash: String,
        summary: String,
        root: PathBuf,
    },
    /// The user picked another worktree in the switcher: the host may `cd` the terminal.
    WorktreeSelected { path: PathBuf },
    /// The user (or the single-repository shortcut) picked a repository of the project folder in
    /// the switcher: the host may remember it per project and restore it with
    /// [`GitModel::remember_repo`].
    RepoPicked { project: PathBuf, path: PathBuf },
    /// "Redactar con agente" (backlog B3): the user asked an agent to draft a commit message or
    /// a PR description. **This is the only moment tokens are spent.** The host builds the prompt
    /// ([`GitPanelEvent::draft_prompt`]), runs the chosen agent read-only and answers with
    /// [`GitModel::set_draft`] (or [`GitModel::fail_draft`]). `staged_diff` is already redacted
    /// and capped at 60 KB; for a PR it is the diff of the branch against its base.
    DraftMessage {
        kind: DraftKind,
        diff_stat: String,
        staged_diff: String,
        recent_subjects: Vec<String>,
        /// The agent picked next to the sparkle ([`DraftAgent::key`]); `None` = the host's choice.
        agent: Option<String>,
        /// The model picked for that agent; `None` = the agent's default.
        model: Option<String>,
    },
    /// The agent picker next to the sparkle was opened: the host should answer with
    /// [`GitModel::set_draft_agents`] (the list is asked for only then, never polled).
    DraftAgentsWanted,
}

/// An agent the sparkle can draft with, as the host offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftAgent {
    /// Stable key the host recognises in [`GitPanelEvent::DraftMessage`].
    pub key: String,
    pub label: String,
    /// `(id, label)` of the models it offers; empty = only its default.
    pub models: Vec<(String, String)>,
}

impl GitPanelEvent {
    /// The prompt for a [`GitPanelEvent::DraftMessage`] (Spanish or English following the
    /// language of the repository history); `None` for any other event.
    pub fn draft_prompt(&self) -> Option<String> {
        match self {
            GitPanelEvent::DraftMessage {
                kind,
                diff_stat,
                staged_diff,
                recent_subjects,
                ..
            } => Some(git_svc::draft_prompt(
                *kind,
                diff_stat,
                staged_diff,
                recent_subjects,
            )),
            _ => None,
        }
    }
}

/// The agent's draft arrived ([`GitModel::set_draft`]): the commit box / PR form fill themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftReady {
    pub kind: DraftKind,
    pub text: String,
}

/// An operation ended (for the panel to clear its inputs, for the host to refresh its own state).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpFinished {
    pub op: GitOp,
    pub ok: bool,
}

impl EventEmitter<GitPanelEvent> for GitModel {}
impl EventEmitter<OpFinished> for GitModel {}
impl EventEmitter<DraftReady> for GitModel {}
impl EventEmitter<PrCreated> for GitModel {}

/// Where the model is in discovering and reading the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load {
    /// No directory was given.
    NoRoot,
    /// A directory is set; nothing was read yet (the panel has not been shown).
    Idle,
    Discovering,
    NotARepo,
    /// Repository found, first read pending.
    Loading,
    Ready,
    Failed(String),
}

/// How sensitive operations are executed once confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ExecMode {
    /// Through `git_svc` / `git` without a window, the result shown inline.
    #[default]
    Direct,
    /// Emit [`GitPanelEvent::RunInTerminal`] and let the host run it visibly (PLAN section 7).
    Terminal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffState {
    Loading,
    Ready(Arc<DiffPreview>),
    Failed(String),
}

/// The diff open under a file row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffSlot {
    pub target: DiffTarget,
    pub state: DiffState,
}

/// "Ver cambios desde aquí" of a checkpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointView {
    pub id: String,
    pub state: CheckpointFiles,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointFiles {
    Loading,
    Ready(Vec<CheckpointChange>),
    Failed(String),
}

/// Counters for tests and the doctor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub reads: u32,
    pub watcher_starts: u32,
}

/// A file that is already tracked: before adding it to `.gitignore` the panel asks whether it
/// should also be removed from the index (`git rm --cached`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitignoreConfirm {
    /// Absolute path (or folder) the user asked to ignore.
    pub path: PathBuf,
    pub mode: GitignoreMode,
}

pub struct GitModel {
    host_root: Option<PathBuf>,
    /// The repositories of the project folder and the choice made among them.
    project: ProjectRepos,
    override_root: Option<PathBuf>,
    repo: Option<Repo>,
    load: Load,
    data: Option<Arc<GitData>>,
    visible: bool,
    viewers: usize,
    /// Bumped whenever the target repository changes: late results of the old one are dropped.
    epoch: u64,
    watch: Option<WatchHandle>,
    watch_task: Option<Task<()>>,
    watch_pending: bool,
    refresh: RefreshGate,
    refresh_task: Option<Task<()>>,
    gate: Gate,
    gate_epoch: u64,
    queue: VecDeque<GitOp>,
    exec_busy: bool,
    quiet_error: Option<String>,
    diff: Option<DiffSlot>,
    diff_task: Option<Task<()>>,
    checkpoint_view: Option<CheckpointView>,
    exec_mode: ExecMode,
    /// `[git] confirm_sensitive`: `false` lets the non-destructive sensitive operations (commit,
    /// push, pull, publish, switch) run without the card. Destructive ones always confirm.
    confirm_sensitive: bool,
    read_only: bool,
    editor: Editor,
    stats: Stats,
    // ----- pull request / CI (B1) and drafts (B3) -----
    /// `None` = the PR integration is off (the default).
    gh: Option<GhClient>,
    /// `gh` was proven installed and logged in (skips the auth probe on later queries).
    gh_ok: bool,
    pr_view: PrView,
    /// Branch the last query was started for (branch-change detection).
    pr_branch: Option<String>,
    pr_queried: Option<Instant>,
    pr_inflight: bool,
    pr_again: bool,
    pr_task: Option<Task<()>>,
    pr_queries: u32,
    /// Bumped when the target or the client changes: late results are dropped.
    pr_epoch: u64,
    pr_sending: bool,
    pr_create: PrCreate,
    drafting: Option<DraftKind>,
    drafts: Vec<(DraftKind, String)>,
    /// What the host offers for drafting and what the user picked (`agent key`, `model id`).
    draft_agents: Vec<DraftAgent>,
    draft_pick: (Option<String>, Option<String>),
    /// History browser and branch explorer (see [`explore`]).
    explore: explore::Explore,
    /// The "Repositorios" view (see [`repos`]).
    repos: repos::ReposState,
    /// The open "Resolver conflictos" view (see [`conflicts`]).
    conflict: Option<conflicts::ConflictState>,
    /// "Añadir a .gitignore" waiting for the untrack confirmation.
    gitignore_confirm: Option<GitignoreConfirm>,
    /// Comments of the PR shown (see [`reviews`]) and the stash list (see [`stash`]): both are
    /// read only when their section is opened or refreshed.
    reviews: reviews::ReviewsState,
    reviews_task: Option<Task<()>>,
    reviews_queries: u32,
    stash: StashView,
    stash_task: Option<Task<()>>,
    stash_reads: u32,
}

impl Default for GitModel {
    fn default() -> Self {
        Self::new()
    }
}

impl GitModel {
    pub fn new() -> Self {
        Self {
            host_root: None,
            project: ProjectRepos::default(),
            override_root: None,
            repo: None,
            load: Load::NoRoot,
            data: None,
            visible: false,
            viewers: 0,
            epoch: 0,
            watch: None,
            watch_task: None,
            watch_pending: false,
            refresh: RefreshGate::default(),
            refresh_task: None,
            gate: Gate::Idle,
            gate_epoch: 0,
            queue: VecDeque::new(),
            exec_busy: false,
            quiet_error: None,
            diff: None,
            diff_task: None,
            checkpoint_view: None,
            exec_mode: ExecMode::Direct,
            confirm_sensitive: true,
            read_only: false,
            editor: Editor::VsCode,
            stats: Stats::default(),
            gh: None,
            gh_ok: false,
            pr_view: PrView::Idle,
            pr_branch: None,
            pr_queried: None,
            pr_inflight: false,
            pr_again: false,
            pr_task: None,
            pr_queries: 0,
            pr_epoch: 0,
            pr_sending: false,
            pr_create: PrCreate::Idle,
            drafting: None,
            drafts: Vec::new(),
            draft_agents: Vec::new(),
            draft_pick: (None, None),
            explore: explore::Explore::default(),
            repos: repos::ReposState::default(),
            conflict: None,
            gitignore_confirm: None,
            reviews: reviews::ReviewsState::default(),
            reviews_task: None,
            reviews_queries: 0,
            stash: StashView::Idle,
            stash_task: None,
            stash_reads: 0,
        }
    }

    // ----- configuration -----------------------------------------------------------------

    /// Every mutating operation is refused ("Solo lectura"). For demos on a real repository.
    pub fn set_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        if self.read_only != read_only {
            self.read_only = read_only;
            cx.notify();
        }
    }

    pub fn set_exec_mode(&mut self, mode: ExecMode) {
        self.exec_mode = mode;
    }

    /// `[git] confirm_sensitive` (default `true`). Off: commit, push, pull, publish and switch run
    /// without the card; worktree removal, checkpoint restore and checkout (force push, hard reset,
    /// discard and branch delete, when they exist) always keep it. See
    /// [`GitOp::may_skip_confirmation`].
    pub fn set_confirm_sensitive(&mut self, confirm: bool) {
        self.confirm_sensitive = confirm;
    }

    pub fn confirm_sensitive(&self) -> bool {
        self.confirm_sensitive
    }

    /// Editor for "Abrir en editor" (default VS Code).
    pub fn set_editor(&mut self, editor: Editor) {
        self.editor = editor;
    }

    // ----- reads -------------------------------------------------------------------------

    pub fn data(&self) -> Option<&Arc<GitData>> {
        self.data.as_ref()
    }

    pub fn load_state(&self) -> &Load {
        &self.load
    }

    pub fn gate(&self) -> &Gate {
        &self.gate
    }

    pub fn diff(&self) -> Option<&DiffSlot> {
        self.diff.as_ref()
    }

    pub fn checkpoint_view(&self) -> Option<&CheckpointView> {
        self.checkpoint_view.as_ref()
    }

    /// Error of a quiet operation (stage, unstage...) that could not be shown on a card.
    pub fn quiet_error(&self) -> Option<&str> {
        self.quiet_error.as_deref()
    }

    /// A tracked file waiting for "¿dejar de seguirlo también?" before it goes to `.gitignore`.
    pub fn gitignore_confirm(&self) -> Option<&GitignoreConfirm> {
        self.gitignore_confirm.as_ref()
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// The repository root the panel shows (the worktree picked in the switcher, else the host's).
    pub fn root(&self) -> Option<&Path> {
        self.repo.as_ref().map(|r| r.root.as_path())
    }

    /// The directory the panel was pointed at, before discovery.
    pub fn target_dir(&self) -> Option<&Path> {
        self.override_root.as_deref().or(self.host_root.as_deref())
    }

    /// The host's project folder (what the repository switcher scans), before any pick.
    pub fn target_host(&self) -> Option<&Path> {
        self.host_root.as_deref()
    }

    /// A `Repo::watch` handle is alive (true only while visible).
    pub fn has_watcher(&self) -> bool {
        self.watch.is_some()
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    pub fn refresh_in_flight(&self) -> bool {
        self.refresh.in_flight()
    }

    // ----- target ------------------------------------------------------------------------

    /// The host's project root (or cwd). Same value = no-op; a new one drops the old repo and,
    /// when visible, discovers the new one.
    pub fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.host_root == root {
            return;
        }
        self.override_root = root.as_ref().and_then(|r| self.picked_for(r));
        self.host_root = root;
        self.reset_project_repos();
        self.retarget(cx);
    }

    fn retarget(&mut self, cx: &mut Context<Self>) {
        self.epoch += 1;
        self.repo = None;
        self.data = None;
        self.watch = None;
        self.watch_task = None;
        self.watch_pending = false;
        self.refresh.reset();
        self.refresh_task = None;
        self.gate = Gate::Idle;
        self.queue.clear();
        self.exec_busy = false;
        self.quiet_error = None;
        self.diff = None;
        self.diff_task = None;
        self.checkpoint_view = None;
        self.reset_pr();
        self.reset_stash();
        self.drafting = None;
        self.drafts.clear();
        self.explore = explore::Explore::default();
        self.conflict = None;
        self.gitignore_confirm = None;
        self.load = if self.target_dir().is_some() {
            Load::Idle
        } else {
            Load::NoRoot
        };
        if self.visible {
            self.activate(cx);
        }
        cx.notify();
    }

    /// Picks a worktree of the same repository.
    pub fn switch_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.root().is_some_and(|r| data::same_path(r, &path)) {
            return;
        }
        self.override_root = Some(path.clone());
        self.retarget(cx);
        cx.emit(GitPanelEvent::WorktreeSelected { path });
    }

    // ----- visibility --------------------------------------------------------------------

    /// The shell says the panel is shown / hidden. Showing discovers / reads and starts the
    /// watcher; hiding drops the watcher and cancels pending reads.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            self.activate(cx);
        } else {
            self.deactivate();
        }
    }

    /// Heartbeat: a painted view is a visible panel. Never notifies.
    pub fn touch(&mut self, cx: &mut Context<Self>) {
        if !self.visible {
            self.set_visible(true, cx);
        }
    }

    pub fn attach_view(&mut self) {
        self.viewers += 1;
    }

    /// A view was dropped; the last one hides the panel.
    pub fn detach_view(&mut self, cx: &mut Context<Self>) {
        self.viewers = self.viewers.saturating_sub(1);
        if self.viewers == 0 {
            self.set_visible(false, cx);
        }
    }

    // ----- diff --------------------------------------------------------------------------

    /// Opens (or closes, when it is already open) the inline diff of a file.
    pub fn toggle_diff(&mut self, target: DiffTarget, cx: &mut Context<Self>) {
        if self.diff.as_ref().is_some_and(|d| d.target == target) {
            self.diff = None;
            self.diff_task = None;
            cx.notify();
            return;
        }
        self.load_diff(target, cx);
        cx.notify();
    }

    pub fn close_diff(&mut self, cx: &mut Context<Self>) {
        if self.diff.take().is_some() {
            self.diff_task = None;
            cx.notify();
        }
    }

    fn load_diff(&mut self, target: DiffTarget, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        // Reloading the same file keeps showing the old preview instead of flashing "Cargando".
        let keep = match &self.diff {
            Some(DiffSlot { target: t, state }) if *t == target => Some(state.clone()),
            _ => None,
        };
        self.diff = Some(DiffSlot {
            target: target.clone(),
            state: keep.unwrap_or(DiffState::Loading),
        });
        let epoch = self.epoch;
        let wanted = target.clone();
        self.diff_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { data::load_diff(&repo, &target) })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                let Some(slot) = m.diff.as_mut().filter(|s| s.target == wanted) else {
                    return;
                };
                let state = match result {
                    Ok(p) => DiffState::Ready(Arc::new(p)),
                    Err(e) => DiffState::Failed(e),
                };
                if slot.state != state {
                    slot.state = state;
                    cx.notify();
                }
            });
        }));
    }

    /// "Agente": sends the open diff to an agent.
    pub fn ask_agent(&mut self, cx: &mut Context<Self>) {
        let Some(DiffSlot {
            target,
            state: DiffState::Ready(preview),
        }) = self.diff.clone()
        else {
            return;
        };
        let context = match &target {
            DiffTarget::Working { section, .. } => section.title().to_lowercase(),
            DiffTarget::Checkpoint { id, .. } => {
                let label = self
                    .data
                    .as_ref()
                    .and_then(|d| d.checkpoints.iter().find(|c| &c.id == id))
                    .map_or_else(|| id.clone(), |c| c.label.clone());
                format!("cambios desde el checkpoint «{label}»")
            }
            DiffTarget::Commit { hash, .. } => {
                format!(
                    "cambios del commit {}",
                    hash.chars().take(8).collect::<String>()
                )
            }
            DiffTarget::Compare { base, target, .. } => format!(
                "comparación de {base} con {}",
                target.as_deref().unwrap_or("el árbol de trabajo")
            ),
        };
        cx.emit(GitPanelEvent::AskAgent {
            context_markdown: agent_markdown(&context, &preview),
        });
    }

    /// "Abrir": the file of the open diff, at its first change.
    pub fn open_file(&mut self, path: &Path, line: Option<usize>, cx: &mut Context<Self>) {
        // A commit or comparison diff opens the file as it was at that revision.
        if self.route_open_file(path, line, cx) {
            return;
        }
        if let Some(root) = self.root() {
            cx.emit(GitPanelEvent::OpenFile {
                path: root.join(path),
                line,
            });
        }
    }

    /// "Ampliar": the full diff in the host's viewer.
    pub fn open_diff(&mut self, path: &Path, cx: &mut Context<Self>) {
        // A commit or comparison diff goes to a review tab ([`HistoryEvent`]).
        if self.route_open_diff(path, cx) {
            return;
        }
        if let Some(root) = self.root() {
            cx.emit(GitPanelEvent::OpenDiff {
                path: root.join(path),
            });
        }
    }

    // ----- checkpoints -------------------------------------------------------------------

    /// "Ver cambios desde aquí": lists what changed since the checkpoint (click again to close).
    pub fn toggle_checkpoint_view(&mut self, id: String, cx: &mut Context<Self>) {
        if self.checkpoint_view.as_ref().is_some_and(|v| v.id == id) {
            self.checkpoint_view = None;
            if matches!(
                self.diff,
                Some(DiffSlot {
                    target: DiffTarget::Checkpoint { .. },
                    ..
                })
            ) {
                self.diff = None;
            }
            cx.notify();
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        self.checkpoint_view = Some(CheckpointView {
            id: id.clone(),
            state: CheckpointFiles::Loading,
        });
        let epoch = self.epoch;
        let wanted = id.clone();
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_executor()
                .spawn(async move { repo.changed_files_since(&id).map_err(|e| e.to_string()) })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                if let Some(view) = m.checkpoint_view.as_mut().filter(|v| v.id == wanted) {
                    view.state = match files {
                        Ok(f) => CheckpointFiles::Ready(f),
                        Err(e) => CheckpointFiles::Failed(e),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    // ----- worktrees ---------------------------------------------------------------------

    /// Fills the `dirty` flag of every worktree (one `git status` each). Call it when the
    /// switcher opens.
    pub fn refresh_worktrees(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move { data::load_worktrees_dirty(&repo) })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                if let (Ok(list), Some(data)) = (list, m.data.as_mut()) {
                    let d = Arc::make_mut(data);
                    if *d.worktrees != list {
                        d.worktrees = Arc::new(list);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// "Abrir en editor": spawns the editor on the worktree, detached and without a console.
    pub fn open_in_editor(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let argv = match repo.open_in_editor(path, &self.editor) {
            Ok(a) => a,
            Err(e) => {
                self.quiet_error = Some(format!("No se pudo abrir el editor: {e}"));
                cx.notify();
                return;
            }
        };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { spawn_detached(&argv) })
                .await;
            if let Err(e) = res {
                let _ = this.update(cx, |m, cx| {
                    m.quiet_error = Some(e);
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

fn spawn_detached(argv: &[String]) -> Result<(), String> {
    let (exe, args) = argv.split_first().ok_or("comando vacío")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn()
        .map(drop)
        .map_err(|e| format!("No se pudo abrir el editor ({exe}): {e}"))
}
