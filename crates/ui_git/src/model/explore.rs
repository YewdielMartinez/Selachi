//! The history browser and the branch explorer of the model: paged `git log` with search, the
//! detail of one commit, the branch list and comparisons.
//!
//! # Cost model
//!
//! Nothing here runs until a view asks ([`GitModel::ensure_history`], [`GitModel::ensure_branches`]),
//! and only while the panel is visible. After the first read, history and branches are read again
//! only when the repository says its refs moved (the signature of the last status read changed,
//! see [`RefsSig`]) or one of our own operations finished: no timers, no polling. Every git call
//! runs on the background executor; a newer request cancels the older one (dropping its task) and
//! late results are dropped by a generation number.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use git_svc::{
    Branch, CommitDetail, CompareMode, Comparison, GitAction, LogEntry, LogQuery, RepoStatus,
};
use gpui::{Context, EventEmitter, Task};

use super::{GitModel, GitPanelEvent};
use crate::cmd::GitOp;
use crate::data::{self, DiffTarget};
use crate::graph::{self, GraphRow};

/// Commits fetched per page.
pub const PAGE: usize = 50;
/// The list stops growing here (a graph and a list of this size are plenty to browse).
pub const MAX_LOADED: usize = 20_000;

/// What the host is asked to open that `GitPanelEvent` has no variant for. Subscribe next to
/// `GitPanelEvent` (a second `cx.subscribe` on the same entity); hosts that do not may ignore it:
/// the panel is fully usable without (the diffs open inline).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEvent {
    /// Open the diff of a commit in a review tab (`ui_review::ReviewSource::Commit`), with
    /// `path` selected when given.
    OpenCommitDiff {
        root: PathBuf,
        hash: String,
        path: Option<PathBuf>,
    },
    /// Open a comparison in a review tab (`ui_review::ReviewSource::Compare`).
    OpenCompareDiff {
        root: PathBuf,
        base: String,
        /// `None` = the working tree.
        target: Option<String>,
        mode: CompareMode,
        path: Option<PathBuf>,
    },
}

impl EventEmitter<HistoryEvent> for GitModel {}

/// What the last status read said about the refs: when it changes, history and branches are
/// stale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefsSig {
    head: Option<String>,
    branch: Option<String>,
    upstream: Option<String>,
    ahead: u32,
    behind: u32,
}

impl RefsSig {
    pub fn of(st: &RepoStatus) -> Self {
        Self {
            head: st.head_oid.clone(),
            branch: st.branch.clone(),
            upstream: st.upstream.clone(),
            ahead: st.ahead,
            behind: st.behind,
        }
    }
}

/// Where a lazily loaded list is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Fetch {
    #[default]
    NotLoaded,
    Loading,
    Ready,
    Failed(String),
}

/// The commit detail under the history list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitState {
    Loading,
    Ready(Arc<CommitDetail>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitView {
    pub hash: String,
    pub state: CommitState,
}

/// The history list.
#[derive(Clone, Debug)]
pub struct HistoryState {
    /// The search text as typed (`@autor`, `ruta:src/x.rs`, message words).
    pub query: String,
    /// Every branch and tag (`git log --all`) instead of the current line of history.
    pub all_refs: bool,
    pub entries: Arc<Vec<LogEntry>>,
    /// Graph lanes of `entries`; empty while a search filter is active (filtered rows are not
    /// contiguous history).
    pub graph: Arc<Vec<GraphRow>>,
    pub fetch: Fetch,
    /// A further page is loading.
    pub loading_more: bool,
    pub has_more: bool,
    pub selected: Option<CommitView>,
    /// Up to two commits marked with Ctrl+clic, for "Comparar seleccionados".
    pub marked: Vec<String>,
}

impl Default for HistoryState {
    fn default() -> Self {
        Self {
            query: String::new(),
            all_refs: true,
            entries: Arc::new(Vec::new()),
            graph: Arc::new(Vec::new()),
            fetch: Fetch::NotLoaded,
            loading_more: false,
            has_more: true,
            selected: None,
            marked: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompareState {
    Loading,
    Ready(Arc<Comparison>),
    Failed(String),
}

/// A comparison open in the branches tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareView {
    pub base: String,
    /// `None` = the working tree.
    pub target: Option<String>,
    pub mode: CompareMode,
    pub state: CompareState,
}

/// The branch list.
#[derive(Clone, Debug, Default)]
pub struct BranchesState {
    pub fetch: Fetch,
    pub list: Arc<Vec<Branch>>,
    /// Tags, for the "Comparar…" reference picker.
    pub tags: Arc<Vec<git_svc::RefLabel>>,
    /// The row whose actions are shown.
    pub selected: Option<String>,
    pub compare: Option<CompareView>,
}

#[derive(Default)]
pub(super) struct Explore {
    pub history: HistoryState,
    pub branches: BranchesState,
    pub sig: Option<RefsSig>,
    /// Bumped when the history list restarts: late pages of the old one are dropped.
    seq: u64,
    compare_seq: u64,
    history_task: Option<Task<()>>,
    detail_task: Option<Task<()>>,
    branches_task: Option<Task<()>>,
    compare_task: Option<Task<()>>,
    file_task: Option<Task<()>>,
    /// `git log` pages read (tests: proves there is no polling).
    pub log_reads: u32,
    /// The host asked for the history browser (palette "Git: ver historial"); the panel that
    /// paints it takes the request once.
    pub view_request: bool,
    /// A comparison was started from outside the branches tab (a commit or branch menu): the
    /// panel switches to it once.
    pub compare_request: bool,
}

impl Explore {
    /// The panel was hidden: nothing keeps running; what is loaded stays.
    pub fn cancel(&mut self) {
        self.history_task = None;
        self.detail_task = None;
        self.branches_task = None;
        self.compare_task = None;
        if self.history.fetch == Fetch::Loading {
            self.history.fetch = Fetch::NotLoaded;
        }
        self.history.loading_more = false;
        if self.branches.fetch == Fetch::Loading {
            self.branches.fetch = Fetch::NotLoaded;
        }
        if matches!(
            self.history.selected,
            Some(CommitView {
                state: CommitState::Loading,
                ..
            })
        ) {
            self.history.selected = None;
        }
        if self
            .branches
            .compare
            .as_ref()
            .is_some_and(|c| c.state == CompareState::Loading)
        {
            self.branches.compare = None;
        }
    }
}

impl GitModel {
    // ----- reads ---------------------------------------------------------------------------

    pub fn history(&self) -> &HistoryState {
        &self.explore.history
    }

    pub fn branches(&self) -> &BranchesState {
        &self.explore.branches
    }

    /// `git log` pages read so far.
    pub fn log_reads(&self) -> u32 {
        self.explore.log_reads
    }

    // ----- history -------------------------------------------------------------------------

    /// The host asks the git panel to show its history browser. The panel takes the request with
    /// [`Self::take_history_request`] when it is built or when this notifies it.
    pub fn request_history_view(&mut self, cx: &mut Context<Self>) {
        self.explore.view_request = true;
        cx.notify();
    }

    /// Consumes a pending [`Self::request_history_view`]: `true` once per request.
    pub fn take_history_request(&mut self) -> bool {
        std::mem::take(&mut self.explore.view_request)
    }

    /// Consumes a pending "a comparison was started": the panel shows the branches tab once.
    pub fn take_compare_request(&mut self) -> bool {
        std::mem::take(&mut self.explore.compare_request)
    }

    /// A view of the history is on screen: reads the first page the first time.
    pub fn ensure_history(&mut self, cx: &mut Context<Self>) {
        if self.explore.history.fetch == Fetch::NotLoaded {
            self.load_history(true, cx);
        }
    }

    /// "Actualizar": reads the first page again.
    pub fn reload_history(&mut self, cx: &mut Context<Self>) {
        self.load_history(true, cx);
    }

    /// The search box changed. Same text = no-op.
    pub fn set_history_query(&mut self, query: &str, cx: &mut Context<Self>) {
        let query = query.trim();
        if self.explore.history.query == query {
            return;
        }
        self.explore.history.query = query.to_string();
        self.load_history(true, cx);
    }

    /// "Todas las ramas".
    pub fn set_history_all(&mut self, all: bool, cx: &mut Context<Self>) {
        if self.explore.history.all_refs != all {
            self.explore.history.all_refs = all;
            self.load_history(true, cx);
        }
    }

    /// The list scrolled near its end: reads the next page.
    pub fn history_more(&mut self, cx: &mut Context<Self>) {
        self.load_history(false, cx);
    }

    fn load_history(&mut self, reset: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if !self.visible {
            return;
        }
        let ex = &mut self.explore;
        if reset {
            ex.seq += 1;
            ex.history.loading_more = false;
            ex.history.has_more = true;
            ex.history.marked.clear();
            // A reload keeps showing the old rows until the new first page arrives.
            if ex.history.fetch == Fetch::NotLoaded {
                ex.history.fetch = Fetch::Loading;
            }
        } else {
            if ex.history.loading_more
                || !ex.history.has_more
                || ex.history.fetch != Fetch::Ready
                || ex.history.entries.len() >= MAX_LOADED
            {
                return;
            }
            ex.history.loading_more = true;
        }
        let mut q = LogQuery::parse_search(&ex.history.query);
        q.all = ex.history.all_refs;
        q.limit = PAGE;
        q.skip = if reset { 0 } else { ex.history.entries.len() };
        let (seq, epoch) = (ex.seq, self.epoch);
        ex.log_reads += 1;
        ex.history_task = Some(cx.spawn(async move |this, cx| {
            let page = cx
                .background_executor()
                .spawn(async move { repo.log_page(&q).map_err(|e| e.to_string()) })
                .await;
            let _ = this.update(cx, |m, cx| m.history_page(epoch, seq, reset, page, cx));
        }));
        cx.notify();
    }

    fn history_page(
        &mut self,
        epoch: u64,
        seq: u64,
        reset: bool,
        page: Result<Vec<LogEntry>, String>,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.epoch || seq != self.explore.seq {
            return;
        }
        let h = &mut self.explore.history;
        h.loading_more = false;
        match page {
            Ok(page) => {
                h.has_more = page.len() >= PAGE;
                if reset {
                    h.entries = Arc::new(page);
                } else {
                    Arc::make_mut(&mut h.entries).extend(page);
                }
                let plain = LogQuery::parse_search(&h.query).is_plain();
                h.graph = Arc::new(if plain {
                    graph::layout(&h.entries)
                } else {
                    Vec::new()
                });
                h.fetch = Fetch::Ready;
            }
            Err(e) => {
                if reset {
                    h.entries = Arc::new(Vec::new());
                    h.graph = Arc::new(Vec::new());
                    h.fetch = Fetch::Failed(e);
                } else {
                    h.has_more = false;
                }
            }
        }
        cx.notify();
    }

    // ----- one commit ----------------------------------------------------------------------

    /// Opens the detail of a commit under (or next to) the list.
    pub fn select_commit(&mut self, hash: &str, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if self
            .explore
            .history
            .selected
            .as_ref()
            .is_some_and(|s| s.hash == hash)
        {
            return;
        }
        self.drop_commit_diff();
        self.explore.history.selected = Some(CommitView {
            hash: hash.to_string(),
            state: CommitState::Loading,
        });
        let (epoch, wanted) = (self.epoch, hash.to_string());
        let rev = wanted.clone();
        self.explore.detail_task = Some(cx.spawn(async move |this, cx| {
            let detail = cx
                .background_executor()
                .spawn(async move { repo.commit_detail(&rev).map_err(|e| e.to_string()) })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                if let Some(sel) = m
                    .explore
                    .history
                    .selected
                    .as_mut()
                    .filter(|s| s.hash == wanted)
                {
                    sel.state = match detail {
                        Ok(d) => CommitState::Ready(Arc::new(d)),
                        Err(e) => CommitState::Failed(e),
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Ctrl+clic on a commit row: marks it for a comparison (up to two; the oldest mark drops).
    pub fn toggle_marked(&mut self, hash: &str, cx: &mut Context<Self>) {
        let marked = &mut self.explore.history.marked;
        if let Some(i) = marked.iter().position(|h| h == hash) {
            marked.remove(i);
        } else {
            if marked.len() == 2 {
                marked.remove(0);
            }
            marked.push(hash.to_string());
        }
        cx.notify();
    }

    /// Clears the Ctrl+clic marks.
    pub fn clear_marked(&mut self, cx: &mut Context<Self>) {
        if !self.explore.history.marked.is_empty() {
            self.explore.history.marked.clear();
            cx.notify();
        }
    }

    /// "Comparar seleccionados": the two marked commits, first marked as A.
    pub fn compare_marked(&mut self, cx: &mut Context<Self>) {
        let (Some(a), Some(b)) = (
            self.explore.history.marked.first().cloned(),
            self.explore.history.marked.get(1).cloned(),
        ) else {
            return;
        };
        self.explore.history.marked.clear();
        self.compare(&a, Some(&b), CompareMode::MergeBase, cx);
    }

    /// "Comparar con la actual": the current branch (as A) against `branch` (as B).
    pub fn compare_branch_with_current(&mut self, branch: &str, cx: &mut Context<Self>) {
        let Some(current) = self.data.as_ref().and_then(|d| d.status.branch.clone()) else {
            return;
        };
        self.compare(&current, Some(branch), CompareMode::MergeBase, cx);
    }

    /// Back to the list.
    pub fn close_commit(&mut self, cx: &mut Context<Self>) {
        if self.explore.history.selected.take().is_some() {
            self.explore.detail_task = None;
            self.drop_commit_diff();
            cx.notify();
        }
    }

    /// The inline diff of a commit or comparison file does not outlive its context.
    fn drop_commit_diff(&mut self) {
        if matches!(
            self.diff,
            Some(super::DiffSlot {
                target: DiffTarget::Commit { .. } | DiffTarget::Compare { .. },
                ..
            })
        ) {
            self.diff = None;
            self.diff_task = None;
        }
    }

    /// "Ir a este commit": `git checkout <hash>` (HEAD separado), through the confirmation card.
    pub fn checkout_commit(&mut self, hash: &str, cx: &mut Context<Self>) {
        self.request(
            GitOp::Action(GitAction::Checkout {
                target: hash.to_string(),
            }),
            cx,
        );
    }

    /// "Crear rama aquí": `git switch -c <name> <start>`.
    pub fn create_branch(&mut self, name: &str, start: Option<&str>, cx: &mut Context<Self>) {
        self.request(
            GitOp::Action(GitAction::CreateBranch {
                name: name.trim().to_string(),
                start: start.map(str::to_string),
            }),
            cx,
        );
    }

    /// "Abrir archivo en esta versión": writes the file as it was at `rev` to a temporary copy and
    /// asks the host to open it ([`GitPanelEvent::OpenFile`]; the viewer needs nothing new).
    pub fn open_file_at(
        &mut self,
        rev: String,
        path: PathBuf,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let epoch = self.epoch;
        self.explore.file_task = Some(cx.spawn(async move |this, cx| {
            let copy = cx
                .background_executor()
                .spawn(async move {
                    repo.materialize_at(&rev, &path, &data::rev_dir())
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                match copy {
                    Ok(path) => cx.emit(GitPanelEvent::OpenFile { path, line }),
                    Err(e) => {
                        m.quiet_error = Some(format!("No se pudo abrir esa versión: {e}"));
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Routes "Abrir" / "Ampliar" of an inline diff of a commit or comparison. Returns `false`
    /// when the open diff is a working-tree one (the caller keeps its own behavior).
    pub(super) fn route_open_file(
        &mut self,
        path: &Path,
        line: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self
            .diff
            .as_ref()
            .map(|d| d.target.clone())
            .filter(|t| t.path() == path)
        else {
            return false;
        };
        if !matches!(
            target,
            DiffTarget::Commit { .. } | DiffTarget::Compare { .. }
        ) {
            return false;
        }
        match data::revision_to_open(&target) {
            Some(rev) => {
                // A deleted file is opened from the side that still had it, at its old path.
                let p = match &target {
                    DiffTarget::Commit {
                        old_path: Some(o), ..
                    }
                    | DiffTarget::Compare {
                        old_path: Some(o), ..
                    } if rev.ends_with('^') => o.clone(),
                    _ => path.to_path_buf(),
                };
                self.open_file_at(rev, p, line, cx);
            }
            None => {
                if let Some(root) = self.root() {
                    cx.emit(GitPanelEvent::OpenFile {
                        path: root.join(path),
                        line,
                    });
                }
            }
        }
        true
    }

    pub(super) fn route_open_diff(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return false;
        };
        let Some(target) = self
            .diff
            .as_ref()
            .map(|d| d.target.clone())
            .filter(|t| t.path() == path)
        else {
            return false;
        };
        match target {
            DiffTarget::Commit { hash, path, .. } => {
                cx.emit(HistoryEvent::OpenCommitDiff {
                    root,
                    hash,
                    path: Some(path),
                });
                true
            }
            DiffTarget::Compare {
                base,
                target,
                mode,
                path,
                ..
            } => {
                cx.emit(HistoryEvent::OpenCompareDiff {
                    root,
                    base,
                    target,
                    mode,
                    path: Some(path),
                });
                true
            }
            _ => false,
        }
    }

    /// "Abrir en revisión": the whole commit in a review tab.
    pub fn open_commit_review(&mut self, hash: &str, cx: &mut Context<Self>) {
        if let Some(root) = self.root().map(Path::to_path_buf) {
            cx.emit(HistoryEvent::OpenCommitDiff {
                root,
                hash: hash.to_string(),
                path: None,
            });
        }
    }

    // ----- commits to the agent ------------------------------------------------------------

    /// "Explicar con agente": sends the commit (metadata and its redacted, capped patch) to the
    /// chat with an explanation prompt.
    pub fn explain_commit(&mut self, hash: &str, cx: &mut Context<Self>) {
        self.ask_commit(hash, CommitAsk::Explain, cx);
    }

    /// "Revisar con agente": same context as [`Self::explain_commit`] with a review prompt.
    pub fn review_commit(&mut self, hash: &str, cx: &mut Context<Self>) {
        self.ask_commit(hash, CommitAsk::Review, cx);
    }

    fn ask_commit(&mut self, hash: &str, action: CommitAsk, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let rev = hash.to_string();
        let epoch = self.epoch;
        cx.spawn(async move |this, cx| {
            let gathered = cx
                .background_executor()
                .spawn(async move {
                    let detail = repo.commit_detail(&rev)?;
                    let patch = repo.commit_patch(&detail.entry.hash)?;
                    Ok::<_, git_svc::Error>((detail, patch))
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                match gathered {
                    Ok((detail, patch)) => cx.emit(GitPanelEvent::AskAgent {
                        context_markdown: commit_markdown(action, &detail, &patch),
                    }),
                    Err(e) => {
                        m.quiet_error = Some(format!("No se pudo preparar el commit: {e}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// "Mencionar en el chat": the host puts `@<hash> <subject>` in the composer without sending.
    pub fn mention_commit(&mut self, hash: &str, summary: &str, cx: &mut Context<Self>) {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        cx.emit(GitPanelEvent::MentionCommit {
            hash: hash.to_string(),
            summary: summary.to_string(),
            root,
        });
    }

    /// "Abrir en revisión": the whole comparison in a review tab.
    pub fn open_compare_review(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(c)) = (
            self.root().map(Path::to_path_buf),
            self.explore.branches.compare.clone(),
        ) else {
            return;
        };
        cx.emit(HistoryEvent::OpenCompareDiff {
            root,
            base: c.base,
            target: c.target,
            mode: c.mode,
            path: None,
        });
    }

    // ----- branches ------------------------------------------------------------------------

    pub fn ensure_branches(&mut self, cx: &mut Context<Self>) {
        if self.explore.branches.fetch == Fetch::NotLoaded {
            self.load_branches(cx);
        }
    }

    pub fn reload_branches(&mut self, cx: &mut Context<Self>) {
        self.load_branches(cx);
    }

    fn load_branches(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if !self.visible {
            return;
        }
        if self.explore.branches.fetch == Fetch::NotLoaded {
            self.explore.branches.fetch = Fetch::Loading;
        }
        let epoch = self.epoch;
        self.explore.branches_task = Some(cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move {
                    let branches = repo.branches().map_err(|e| e.to_string())?;
                    let tags = repo.tags().unwrap_or_default();
                    Ok::<_, String>((branches, tags))
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch {
                    return;
                }
                let b = &mut m.explore.branches;
                match read {
                    Ok((list, tags)) => {
                        b.tags = Arc::new(tags);
                        if *b.list != list || b.fetch != Fetch::Ready {
                            b.list = Arc::new(list);
                            b.fetch = Fetch::Ready;
                            cx.notify();
                        }
                    }
                    Err(e) => {
                        b.fetch = Fetch::Failed(e);
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    /// Picks the row whose actions are shown (click again to unpick).
    pub fn select_branch(&mut self, name: &str, cx: &mut Context<Self>) {
        let b = &mut self.explore.branches;
        b.selected = if b.selected.as_deref() == Some(name) {
            None
        } else {
            Some(name.to_string())
        };
        cx.notify();
    }

    /// "Cambiar": `git switch` through the confirmation card (`[git] confirm_sensitive` applies).
    /// A remote branch is switched to by its local name, which git creates tracking it.
    pub fn switch_to_branch(&mut self, branch: &Branch, cx: &mut Context<Self>) {
        if branch.current {
            return;
        }
        self.request(
            GitOp::Action(GitAction::Switch {
                branch: branch.switch_name().to_string(),
            }),
            cx,
        );
    }

    /// Compares `base` with `target` (`None` = the working tree).
    pub fn compare(
        &mut self,
        base: &str,
        target: Option<&str>,
        mode: CompareMode,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        self.drop_commit_diff();
        let ex = &mut self.explore;
        ex.compare_seq += 1;
        let seq = ex.compare_seq;
        let (base, target) = (base.to_string(), target.map(str::to_string));
        ex.branches.compare = Some(CompareView {
            base: base.clone(),
            target: target.clone(),
            mode,
            state: CompareState::Loading,
        });
        ex.compare_request = true;
        let epoch = self.epoch;
        ex.compare_task = Some(cx.spawn(async move |this, cx| {
            let (b, t) = (base.clone(), target.clone());
            let result = cx
                .background_executor()
                .spawn(async move {
                    repo.compare(&b, t.as_deref(), mode)
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |m, cx| {
                if epoch != m.epoch || seq != m.explore.compare_seq {
                    return;
                }
                if let Some(view) = m.explore.branches.compare.as_mut() {
                    view.state = match result {
                        Ok(c) => CompareState::Ready(Arc::new(c)),
                        Err(e) => CompareState::Failed(e),
                    };
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Changes how the open comparison diffs (`base...target` or `base target`).
    pub fn set_compare_mode(&mut self, mode: CompareMode, cx: &mut Context<Self>) {
        let Some(c) = self.explore.branches.compare.clone() else {
            return;
        };
        if c.mode != mode {
            self.compare(&c.base, c.target.as_deref(), mode, cx);
        }
    }

    /// Swaps the two sides of the open comparison (a working-tree comparison cannot swap).
    pub fn swap_compare(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.explore.branches.compare.clone() else {
            return;
        };
        if let Some(t) = c.target {
            self.compare(&t, Some(&c.base), c.mode, cx);
        }
    }

    /// Back to the branch list.
    pub fn close_compare(&mut self, cx: &mut Context<Self>) {
        if self.explore.branches.compare.take().is_some() {
            self.explore.compare_task = None;
            self.drop_commit_diff();
            cx.notify();
        }
    }

    // ----- invalidation --------------------------------------------------------------------

    /// After a status read: when the refs moved, what is loaded is stale and read again.
    pub(super) fn explore_data_changed(&mut self, cx: &mut Context<Self>) {
        let sig = self.data.as_ref().map(|d| RefsSig::of(&d.status));
        if sig == self.explore.sig {
            return;
        }
        let first = self.explore.sig.is_none();
        self.explore.sig = sig;
        if !first {
            self.explore_stale(cx);
        }
    }

    /// An operation changed the repository (`fetch`, `switch`, `commit`...).
    pub(super) fn explore_stale(&mut self, cx: &mut Context<Self>) {
        if self.explore.history.fetch != Fetch::NotLoaded {
            self.load_history(true, cx);
        }
        if self.explore.branches.fetch != Fetch::NotLoaded {
            self.load_branches(cx);
            // An open comparison compares tips that moved.
            if let Some(c) = self.explore.branches.compare.clone() {
                self.compare(&c.base, c.target.as_deref(), c.mode, cx);
            }
        }
    }
}

/// What the user asked the agent to do with a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommitAsk {
    Explain,
    Review,
}

impl CommitAsk {
    fn title(self) -> &'static str {
        match self {
            Self::Explain => "Explicar commit",
            Self::Review => "Revisar commit",
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Self::Explain => {
                "Explica qué hace este commit y por qué, en lenguaje claro. Señala los archivos \
                 y las funciones clave. No ejecutes comandos ni modifiques el repositorio: todo lo \
                 que necesitas está en este mensaje."
            }
            Self::Review => {
                "Revisa este commit en busca de errores, riesgos de regresión, problemas de \
                 seguridad y pruebas que falten. Sé concreto (archivo y línea). No ejecutes \
                 comandos ni modifiques el repositorio: todo lo que necesitas está en este mensaje."
            }
        }
    }
}

/// Markdown for "Explicar / Revisar con agente": hash, author, date, message, the instruction and
/// the commit patch (capped and with secrets redacted, as the drafts do).
fn commit_markdown(action: CommitAsk, detail: &CommitDetail, patch: &str) -> String {
    let entry = &detail.entry;
    let patch = git_svc::cap_and_redact(patch);
    let short: String = entry.hash.chars().take(8).collect();
    let mut out = format!(
        "## {} `{}`\n\nAutor: {} <{}>\nFecha: {}\n\nMensaje:\n",
        action.title(),
        short,
        entry.author,
        entry.email,
        detail.author_date
    );
    let mut message = entry.subject.trim().to_owned();
    if !detail.body.is_empty() {
        message.push_str("\n\n");
        message.push_str(detail.body.trim());
    }
    for line in message.lines() {
        if line.is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
    out.push_str(action.instruction());
    out.push_str("\n\n```diff\n");
    out.push_str(patch.trim_end());
    out.push_str("\n```\n");
    out
}
