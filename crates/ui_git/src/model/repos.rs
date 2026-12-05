//! The "Repositorios" view of the model: the repositories under the open projects and the
//! configured folders, summarized by `git_svc::list_repos` and cached in memory.
//!
//! # Cost model
//!
//! Nothing is scanned until the view is shown. A scan runs on the background executor and a newer
//! one replaces the older one (dropping its task). The cached list is refreshed only when the user
//! asks ("Actualizar", "Fetch todos") or when the window gains focus, at most every
//! [`FOCUS_REFRESH`] and only once the view has been opened. There are no timers. Ahead / behind
//! are read from the last fetch: the network is touched only by "Fetch todos".

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use git_svc::{DEFAULT_SCAN_DEPTH, Repo, RepoFilter, RepoSummary, ScanRoot};
use gpui::{Context, EventEmitter, Task};

use super::GitModel;
use crate::data;

/// Window focus refreshes the list when the last scan is older than this.
pub const FOCUS_REFRESH: Duration = Duration::from_secs(30);

/// Where the repositories are looked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoSources {
    /// The open projects: each folder itself, if it is a repository.
    pub projects: Vec<PathBuf>,
    /// Configured folders, scanned [`DEFAULT_SCAN_DEPTH`] levels deep.
    pub roots: Vec<PathBuf>,
}

impl RepoSources {
    pub fn new(projects: Vec<PathBuf>, roots: Vec<PathBuf>) -> Self {
        Self { projects, roots }
    }

    fn scan_roots(&self) -> Vec<ScanRoot> {
        self.projects
            .iter()
            .map(|p| ScanRoot {
                path: p.clone(),
                depth: 0,
            })
            .chain(self.roots.iter().map(|p| ScanRoot {
                path: p.clone(),
                depth: DEFAULT_SCAN_DEPTH,
            }))
            .collect()
    }
}

/// Where the list is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepoLoad {
    /// Never scanned, or the sources changed since the last scan.
    #[default]
    Idle,
    Scanning,
    Ready,
}

/// What the host is asked to do with a repository of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoEvent {
    /// Add the folder as a project and select it.
    OpenProject { path: PathBuf },
    /// Open a terminal tab in the folder.
    OpenTerminal { path: PathBuf },
    /// Show the folder in the system file explorer.
    RevealInExplorer { path: PathBuf },
}

impl EventEmitter<RepoEvent> for GitModel {}

/// The state of the view. It survives hiding the panel, so the list is shown from the cache.
pub struct ReposState {
    pub sources: RepoSources,
    /// Days without commits after which a repository is inactive.
    pub stale_days: u32,
    pub load: RepoLoad,
    pub rows: Arc<Vec<RepoSummary>>,
    pub filter: RepoFilter,
    pub last_scan: Option<Instant>,
    /// The view has been opened at least once: focus refreshes apply.
    pub wanted: bool,
    /// The host asked to show the view (consumed by [`GitModel::take_repos_request`]).
    pub request: bool,
    pub fetching: bool,
    /// Repositories whose fetch failed in the last "Fetch todos".
    pub fetch_failed: usize,
    task: Option<Task<()>>,
}

impl Default for ReposState {
    fn default() -> Self {
        Self {
            sources: RepoSources::default(),
            stale_days: 30,
            load: RepoLoad::Idle,
            rows: Arc::new(Vec::new()),
            filter: RepoFilter::All,
            last_scan: None,
            wanted: false,
            request: false,
            fetching: false,
            fetch_failed: 0,
            task: None,
        }
    }
}

impl GitModel {
    pub fn repos(&self) -> &ReposState {
        &self.repos
    }

    /// The host asks to show the view: "Git: repositorios". New sources (or a new threshold) make
    /// the cached list stale; it is read again the next time the view is shown.
    pub fn request_repos_view(
        &mut self,
        sources: RepoSources,
        stale_days: u32,
        cx: &mut Context<Self>,
    ) {
        if self.repos.sources != sources || self.repos.stale_days != stale_days {
            self.repos.sources = sources;
            self.repos.stale_days = stale_days;
            if self.repos.load != RepoLoad::Scanning {
                self.repos.load = RepoLoad::Idle;
            }
        }
        self.repos.request = true;
        cx.notify();
    }

    /// Consumes a pending [`Self::request_repos_view`]: `true` once per request.
    pub fn take_repos_request(&mut self) -> bool {
        std::mem::take(&mut self.repos.request)
    }

    pub fn set_repo_filter(&mut self, filter: RepoFilter, cx: &mut Context<Self>) {
        if self.repos.filter != filter {
            self.repos.filter = filter;
            cx.notify();
        }
    }

    /// The view is on screen: scans the first time (and after the sources changed). Afterwards the
    /// cache is shown as it is.
    pub fn ensure_repos(&mut self, cx: &mut Context<Self>) {
        self.repos.wanted = true;
        if self.repos.load == RepoLoad::Idle {
            self.scan_repos(cx);
        }
    }

    /// "Actualizar".
    pub fn reload_repos(&mut self, cx: &mut Context<Self>) {
        self.scan_repos(cx);
    }

    /// The window gained focus: rescans when the view was used and the cache is old.
    pub(super) fn on_repos_focus(&mut self, now: Instant, cx: &mut Context<Self>) {
        let old = self
            .repos
            .last_scan
            .is_none_or(|t| now.saturating_duration_since(t) >= FOCUS_REFRESH);
        if self.repos.wanted && self.visible && self.repos.load != RepoLoad::Scanning && old {
            self.scan_repos(cx);
        }
    }

    fn scan_repos(&mut self, cx: &mut Context<Self>) {
        let roots = self.repos.sources.scan_roots();
        self.repos.load = RepoLoad::Scanning;
        self.repos.task = Some(cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move { git_svc::list_repos(&roots) })
                .await;
            let _ = this.update(cx, |m, cx| m.finish_scan(rows, cx));
        }));
        cx.notify();
    }

    fn finish_scan(&mut self, rows: Vec<RepoSummary>, cx: &mut Context<Self>) {
        self.repos.last_scan = Some(Instant::now());
        let changed = *self.repos.rows != rows || self.repos.load != RepoLoad::Ready;
        self.repos.load = RepoLoad::Ready;
        if changed {
            self.repos.rows = Arc::new(rows);
        }
        self.repos.task = None;
        cx.notify();
    }

    /// "Fetch todos": `git fetch --all --prune` in each listed repository, one after another,
    /// then a new scan so ahead / behind reflect the fetched state. The only network call of the
    /// view, and only on this explicit request.
    pub fn fetch_repos(&mut self, cx: &mut Context<Self>) {
        if self.repos.fetching || self.repos.load == RepoLoad::Scanning {
            return;
        }
        let roots: Vec<PathBuf> = self.repos.rows.iter().map(|r| r.root.clone()).collect();
        if roots.is_empty() {
            return;
        }
        self.repos.fetching = true;
        self.repos.fetch_failed = 0;
        self.repos.task = Some(cx.spawn(async move |this, cx| {
            let failed = cx
                .background_executor()
                .spawn(async move { fetch_each(&roots) })
                .await;
            let _ = this.update(cx, |m, cx| {
                m.repos.fetching = false;
                m.repos.fetch_failed = failed;
                m.scan_repos(cx);
            });
        }));
        cx.notify();
    }

    /// "Ver historial" on a repository of the list: the panel shows that repository (as if the
    /// user had picked it as a worktree, without the "cd aquí" hint). The caller switches to the
    /// history tab.
    pub fn open_repo_history(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.root().is_some_and(|r| data::same_path(r, &path)) {
            return;
        }
        self.override_root = Some(path);
        self.retarget(cx);
    }

    /// Asks the host for one of the row actions.
    pub fn emit_repo_event(&mut self, event: RepoEvent, cx: &mut Context<Self>) {
        cx.emit(event);
    }
}

/// Fetches every repository in `roots`; returns how many failed. Runs off the UI thread.
fn fetch_each(roots: &[PathBuf]) -> usize {
    roots.iter().filter(|root| !fetch_one(root)).count()
}

fn fetch_one(root: &Path) -> bool {
    Repo::discover(root)
        .ok()
        .flatten()
        .is_some_and(|repo| repo.fetch_all().is_ok())
}
