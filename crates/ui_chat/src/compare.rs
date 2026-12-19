//! "Comparar agentes": send the same prompt to 2–4 agents at once, each in its own git worktree,
//! and read the runs side by side. The entry is the "Enviar a varios…" menu of the composer; the
//! work is [`prepare_runs`] (worktree + thread + prompt per agent) and this page shows the live
//! columns while they run and a summary with status, duration, cost, files changed and a diff per
//! run when they finish.
//!
//! Nothing is merged or deleted without the user confirming it. The merge uses
//! [`git_svc::merge_branch`] (the exact argv is [`merge_plan`]'s `git merge --no-edit <branch>`).

use std::path::{Path, PathBuf};

use agents_driver::AgentKind;
use chat_core::{ChatStore, Role, ThreadId, ThreadSpec, ThreadStatus, should_checkpoint};
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use theme::{Radius, Theme};
use ui_kit::{
    Button, GhostButton, Icon, IconButton, RowStatus, ScrollArea, StatusGlyph, agent_icon, icon,
};

use crate::columns::{ColumnsView, MAX_COLUMNS, diff_block};
use crate::hub::ChatHub;
use crate::options::{ChatStart, agent_mark};
use crate::tab::ChatTab;
use crate::util::{format_cost, format_duration_ms, format_tokens};

/// Fewest agents a comparison makes sense with.
pub const MIN_AGENTS: usize = 2;
/// Diff shown per run, at most (chars).
const MAX_DIFF_CHARS: usize = 240_000;
/// Files whose committed diff is drawn when the worktree has commits (bounded work).
const MAX_COMMITTED_FILES: usize = 24;

/// What the user asked to compare: the project, the prompt and one start configuration per agent.
#[derive(Clone, Debug, PartialEq)]
pub struct CompareSpec {
    pub project: PathBuf,
    pub prompt: String,
    pub attachments: Vec<PathBuf>,
    pub starts: Vec<ChatStart>,
}

impl CompareSpec {
    /// Why this cannot be started (empty prompt, fewer than 2 or more than 4 agents...).
    pub fn validate(&self) -> Result<(), String> {
        if self.prompt.trim().is_empty() && self.attachments.is_empty() {
            return Err("Escribe un mensaje para enviarlo a varios agentes.".into());
        }
        if !self.project.is_dir() {
            return Err("El proyecto del hilo ya no existe.".into());
        }
        if self.starts.len() < MIN_AGENTS {
            return Err("Elige al menos dos agentes.".into());
        }
        if self.starts.len() > MAX_COLUMNS {
            return Err(format!("Como máximo {MAX_COLUMNS} agentes a la vez."));
        }
        Ok(())
    }
}

/// One agent of the comparison: its thread (once created), worktree, or why it could not start.
#[derive(Clone, Debug, PartialEq)]
pub struct StartedRun {
    pub agent: AgentKind,
    pub id: Option<ThreadId>,
    pub worktree: Option<PathBuf>,
    pub error: Option<String>,
}

/// What [`prepare_runs`] did, one entry per asked agent (order preserved).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompareOutcome {
    pub runs: Vec<StartedRun>,
}

impl CompareOutcome {
    pub fn threads(&self) -> Vec<ThreadId> {
        self.runs.iter().filter_map(|r| r.id).collect()
    }

    pub fn started(&self) -> usize {
        self.runs.iter().filter(|r| r.id.is_some()).count()
    }

    pub fn failures(&self) -> usize {
        self.runs.iter().filter(|r| r.error.is_some()).count()
    }
}

/// First line of the prompt, shortened, for the threads' title.
fn short_title(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Comparación");
    let mut out: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        out.push('…');
    }
    out
}

/// Creates one thread per agent, each in its own git worktree, sends the same prompt and returns
/// them. Blocking (git and database work): call it from the background executor. A failure of one
/// agent does not abort the others; it is reported in its [`StartedRun`].
pub fn prepare_runs(
    store: &ChatStore,
    spec: &CompareSpec,
) -> Result<CompareOutcome, chat_core::ChatError> {
    spec.validate().map_err(chat_core::ChatError::Invalid)?;
    let title = short_title(&spec.prompt);
    let mut runs = Vec::with_capacity(spec.starts.len());
    for start in &spec.starts {
        let mut thread = ThreadSpec::new(&spec.project, start.agent.clone());
        thread.title = Some(format!(
            "{} · {}",
            chat_core::agent_label(&start.agent),
            title
        ));
        thread.model = start.model.clone();
        thread.effort = start.effort.clone();
        thread.permission = start.permission;
        thread.use_worktree = true;
        thread.checkpoint_before_turn = should_checkpoint(start.permission);
        match store.create_thread(thread) {
            Ok(rec) => {
                let worktree = rec.worktree_path.clone();
                let error = store
                    .open(rec.id)
                    .and_then(|rt| rt.send(spec.prompt.clone(), spec.attachments.clone()))
                    .err()
                    .map(|e| e.to_string());
                runs.push(StartedRun {
                    agent: start.agent.clone(),
                    id: Some(rec.id),
                    worktree,
                    error,
                });
            }
            Err(e) => runs.push(StartedRun {
                agent: start.agent.clone(),
                id: None,
                worktree: None,
                error: Some(e.to_string()),
            }),
        }
    }
    Ok(CompareOutcome { runs })
}

/// The numbers of one run: status, duration, cost and files/lines changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunMetrics {
    pub status: ThreadStatus,
    /// Messages so far (a finished turn has the user message and the reply).
    pub messages: usize,
    pub duration_ms: i64,
    pub cost_usd: f64,
    pub cost_exact: bool,
    pub tokens: u64,
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    /// Branch the run's worktree is on (the target of "Quedarme con este").
    pub branch: Option<String>,
}

/// Reads the live state of one run and its git changes. Blocking (git): background executor.
pub fn collect_metrics(store: &ChatStore, id: ThreadId) -> RunMetrics {
    let rec = store.get_thread(id).ok().flatten();
    let fallback = rec
        .as_ref()
        .map(|r| RunMetrics {
            status: r.status,
            duration_ms: (r.updated_ms - r.created_ms).max(0),
            ..RunMetrics::default()
        })
        .unwrap_or_default();
    let (status, messages, duration_ms, cost_usd, cost_exact, tokens) = match store.open(id) {
        Ok(rt) => rt.with_state(|st| {
            let first = st
                .messages
                .iter()
                .find(|m| m.role == Role::User)
                .map(|m| m.created_ms);
            let last = st.messages.last().map(|m| m.created_ms);
            let duration = match (first, last) {
                (Some(a), Some(b)) => (b - a).max(0),
                _ => fallback.duration_ms,
            };
            (
                st.status,
                st.messages.len(),
                duration,
                st.usage.cost_usd(),
                st.usage.cost_is_exact(),
                st.usage.tokens(),
            )
        }),
        Err(_) => (fallback.status, 0, fallback.duration_ms, 0.0, true, 0),
    };
    let (files, added, removed, branch) = rec.as_ref().map(git_stats).unwrap_or_default();
    RunMetrics {
        status,
        messages,
        duration_ms,
        cost_usd,
        cost_exact,
        tokens,
        files,
        added,
        removed,
        branch,
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

/// Uncommitted changes of the worktree plus, when the branch has commits, its diff against the
/// main worktree's branch (three-dot). `(files, added, removed, branch)`.
fn git_stats(rec: &chat_core::ThreadRecord) -> (u32, u32, u32, Option<String>) {
    let cwd = rec.cwd();
    let Ok(Some(repo)) = git_svc::Repo::discover(cwd) else {
        return (0, 0, 0, None);
    };
    let (mut files, mut added, mut removed) = (0u32, 0u32, 0u32);
    if let Ok(stat) = repo.working_tree_stat() {
        files += stat.files;
        added += stat.added;
        removed += stat.removed;
    }
    let branch = match rec.worktree_path.as_deref() {
        Some(wt) => repo
            .worktrees()
            .ok()
            .and_then(|list| list.into_iter().find(|w| same_path(&w.path, wt)))
            .and_then(|w| w.branch),
        None => repo.status().ok().and_then(|s| s.branch),
    };
    if let (Some(wt), Some(br)) = (rec.worktree_path.as_deref(), branch.as_deref())
        && let Some((f, a, r)) = committed_against_main(wt, br)
    {
        files += f;
        added += a;
        removed += r;
    }
    (files, added, removed, branch)
}

/// Files/added/removed that the branch `br` of worktree `wt` has over the main worktree's branch.
fn committed_against_main(wt: &Path, br: &str) -> Option<(u32, u32, u32)> {
    let main = git_svc::worktree_main_root(wt)?;
    let main_repo = git_svc::Repo::discover(&main).ok().flatten()?;
    let base = main_repo.status().ok()?.branch?;
    if base == br {
        return None;
    }
    let cmp = git_svc::compare_refs(&main_repo, &base, br, true).ok()?;
    let mut files = 0u32;
    let (mut added, mut removed) = (0u32, 0u32);
    for f in &cmp.files {
        files += 1;
        added += f.added;
        removed += f.removed;
    }
    Some((files, added, removed))
}

/// The unified diff of a run: uncommitted changes, plus the committed ones (bounded) when the
/// worktree has commits. Blocking (git): background executor.
pub fn load_diff(store: &ChatStore, id: ThreadId) -> Result<String, String> {
    let rec = store
        .get_thread(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "El hilo ya no existe.".to_string())?;
    let repo = git_svc::Repo::discover(rec.cwd())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "El hilo no está en un repositorio git.".to_string())?;
    let mut text = repo.diff_head().unwrap_or_default();
    if text.trim().is_empty()
        && let Some(committed) = committed_diff(&rec)
    {
        text = committed;
    }
    if text.len() > MAX_DIFF_CHARS {
        text.truncate(MAX_DIFF_CHARS);
        text.push_str("\n… (diff recortado)");
    }
    Ok(text)
}

/// The diff of what the run committed over the main worktree's branch (bounded file count).
fn committed_diff(rec: &chat_core::ThreadRecord) -> Option<String> {
    let wt = rec.worktree_path.as_deref()?;
    let repo = git_svc::Repo::discover(rec.cwd()).ok().flatten()?;
    let br = repo
        .worktrees()
        .ok()?
        .into_iter()
        .find(|w| same_path(&w.path, wt))?
        .branch?;
    let main = git_svc::worktree_main_root(wt)?;
    let main_repo = git_svc::Repo::discover(&main).ok().flatten()?;
    let base = main_repo.status().ok()?.branch?;
    let cmp = git_svc::compare_refs(&main_repo, &base, &br, true).ok()?;
    let mut parts = Vec::new();
    for f in cmp.files.iter().take(MAX_COMMITTED_FILES) {
        if let Ok(d) = git_svc::file_diff_between(&main_repo, &base, &br, &f.path)
            && !d.trim().is_empty()
        {
            parts.push(d);
        }
    }
    Some(parts.join("\n"))
}

/// One row of the summary: the run and what is known about it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSnapshot {
    pub thread: Option<ThreadId>,
    pub status: ThreadStatus,
    pub metrics: Option<RunMetrics>,
}

/// Totals of a comparison (pure: the header chips and the tests read the same numbers).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunSummary {
    pub runs: usize,
    pub done: usize,
    pub failed: usize,
    pub running: usize,
    pub total_cost_usd: f64,
    pub total_added: u32,
    pub total_removed: u32,
    pub cheapest: Option<ThreadId>,
    pub fastest: Option<ThreadId>,
}

/// Aggregates the runs of a comparison.
pub fn summarize(runs: &[RunSnapshot]) -> RunSummary {
    let mut s = RunSummary {
        runs: runs.len(),
        ..RunSummary::default()
    };
    let mut cheapest: Option<(f64, ThreadId)> = None;
    let mut fastest: Option<(i64, ThreadId)> = None;
    for run in runs {
        if run.status.is_busy() {
            s.running += 1;
        } else if run.status == ThreadStatus::Error {
            s.failed += 1;
        } else {
            s.done += 1;
        }
        let Some(m) = &run.metrics else {
            continue;
        };
        s.total_cost_usd += m.cost_usd;
        s.total_added += m.added;
        s.total_removed += m.removed;
        if let Some(id) = run.thread
            && !m.status.is_busy()
            && m.status != ThreadStatus::Error
        {
            if cheapest.is_none_or(|(cost, _)| m.cost_usd < cost) {
                cheapest = Some((m.cost_usd, id));
            }
            if m.duration_ms > 0 && fastest.is_none_or(|(d, _)| m.duration_ms < d) {
                fastest = Some((m.duration_ms, id));
            }
        }
    }
    s.cheapest = cheapest.map(|(_, id)| id);
    s.fastest = fastest.map(|(_, id)| id);
    s
}

/// The directory and exact argv of "Quedarme con este" (`git merge --no-edit <branch>` in the
/// project). Kept separate so the summary can show what it will run and tests can check it.
pub fn merge_plan(project: &Path, branch: &str) -> (PathBuf, Vec<String>) {
    (project.to_path_buf(), git_svc::merge_argv(branch))
}

#[derive(Clone, Debug)]
enum DiffState {
    Idle,
    Loading,
    Ready(String),
    Error(String),
}

struct Run {
    agent: AgentKind,
    id: Option<ThreadId>,
    worktree: Option<PathBuf>,
    error: Option<String>,
    metrics: Option<RunMetrics>,
    diff: DiffState,
    expanded: bool,
}

#[derive(Clone, Debug)]
enum Confirm {
    Merge {
        ix: usize,
        branch: String,
    },
    Cleanup {
        paths: Vec<PathBuf>,
        labels: Vec<String>,
    },
}

/// See the module docs.
pub struct CompareView {
    theme: Theme,
    store: ChatStore,
    project: PathBuf,
    prompt: String,
    runs: Vec<Run>,
    columns: Entity<ColumnsView>,
    show_columns: bool,
    all_done: bool,
    seq: u64,
    collecting: bool,
    confirm: Option<Confirm>,
    notice: Option<SharedString>,
    tab: WeakEntity<ChatTab>,
    _sub: Subscription,
}

impl CompareView {
    pub(crate) fn new(
        hub: Entity<ChatHub>,
        theme: Theme,
        store: ChatStore,
        project: PathBuf,
        prompt: String,
        outcome: CompareOutcome,
        tab: WeakEntity<ChatTab>,
        cx: &mut Context<Self>,
    ) -> Self {
        let runs: Vec<Run> = outcome
            .runs
            .into_iter()
            .map(|r| Run {
                agent: r.agent,
                id: r.id,
                worktree: r.worktree,
                error: r.error,
                metrics: None,
                diff: DiffState::Idle,
                expanded: false,
            })
            .collect();
        let ids: Vec<ThreadId> = runs.iter().filter_map(|r| r.id).collect();
        let columns = {
            let hub = hub.clone();
            let tab = tab.clone();
            let project = project.clone();
            let cols_store = store.clone();
            cx.new(|cx| {
                ColumnsView::new(
                    hub,
                    theme,
                    cols_store,
                    Some(project),
                    &ids,
                    None,
                    tab,
                    false,
                    false,
                    cx,
                )
            })
        };
        let sub = cx.subscribe(&hub, |this, _h, u: &chat_core::ThreadUpdate, cx| {
            if !this.runs.iter().any(|r| r.id == Some(u.thread_id)) {
                return;
            }
            if u.changed.status {
                this.refresh(cx);
            }
        });
        let mut view = Self {
            theme,
            store,
            project,
            prompt,
            runs,
            columns,
            show_columns: true,
            all_done: false,
            seq: 0,
            collecting: false,
            confirm: None,
            notice: None,
            tab,
            _sub: sub,
        };
        view.refresh(cx);
        view
    }

    /// Reads every run's metrics in the background and repaints when they arrive.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<ThreadId> = self.runs.iter().filter_map(|r| r.id).collect();
        if ids.is_empty() {
            self.reevaluate(cx);
            return;
        }
        self.seq += 1;
        let seq = self.seq;
        self.collecting = true;
        let store = self.store.clone();
        let task = cx.background_spawn(async move {
            ids.into_iter()
                .map(|id| (id, collect_metrics(&store, id)))
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let got = task.await;
            let _ = this.update(cx, |view, cx| {
                if view.seq != seq {
                    return;
                }
                view.collecting = false;
                for (id, metrics) in got {
                    if let Some(run) = view.runs.iter_mut().find(|r| r.id == Some(id)) {
                        run.metrics = Some(metrics);
                    }
                }
                view.reevaluate(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// A run is finished when its last turn ended (a user message and a reply, or an error).
    fn reevaluate(&mut self, cx: &mut Context<Self>) {
        let done = self
            .runs
            .iter()
            .all(|r| match (&r.error, r.id, &r.metrics) {
                (Some(_), _, _) => true,
                (None, Some(_), Some(m)) => {
                    !m.status.is_busy() && (m.status == ThreadStatus::Error || m.messages >= 2)
                }
                (None, Some(_), None) => false,
                (None, None, _) => true,
            });
        if done && !self.all_done {
            self.all_done = true;
            self.show_columns = false;
        }
        cx.notify();
    }

    fn snapshots(&self) -> Vec<RunSnapshot> {
        self.runs
            .iter()
            .map(|r| RunSnapshot {
                thread: r.id,
                status: r
                    .metrics
                    .as_ref()
                    .map(|m| m.status)
                    .unwrap_or(ThreadStatus::Idle),
                metrics: r.metrics.clone(),
            })
            .collect()
    }

    fn toggle_diff(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(run) = self.runs.get_mut(ix) else {
            return;
        };
        if run.expanded {
            run.expanded = false;
            cx.notify();
            return;
        }
        run.expanded = true;
        if matches!(run.diff, DiffState::Idle)
            && let Some(id) = run.id
        {
            run.diff = DiffState::Loading;
            let store = self.store.clone();
            let task = cx.background_spawn(async move { load_diff(&store, id) });
            cx.spawn(async move |this, cx| {
                let res = task.await;
                let _ = this.update(cx, |view, cx| {
                    if let Some(run) = view.runs.get_mut(ix) {
                        run.diff = match res {
                            Ok(text) => DiffState::Ready(text),
                            Err(e) => DiffState::Error(e),
                        };
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// "Quedarme con este": asks for confirmation before merging.
    fn ask_merge(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(run) = self.runs.get(ix) else {
            return;
        };
        let Some(branch) = run.metrics.as_ref().and_then(|m| m.branch.clone()) else {
            self.notice = Some("Esta ejecución no está en una rama propia.".into());
            cx.notify();
            return;
        };
        self.confirm = Some(Confirm::Merge { ix, branch });
        cx.notify();
    }

    fn do_merge(&mut self, ix: usize, branch: String, cx: &mut Context<Self>) {
        self.confirm = None;
        let project = self.project.clone();
        let (dir, _argv) = merge_plan(&project, &branch);
        let task_branch = branch.clone();
        let task = cx.background_spawn(async move { git_svc::merge_branch(&dir, &task_branch) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(_) => {
                        view.notice = Some(SharedString::from(format!("Fusionado {branch}.")));
                        // Offer to remove the other worktrees (their branches are kept).
                        let others: Vec<(PathBuf, String)> = view
                            .runs
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| *i != ix)
                            .filter_map(|(_, r)| {
                                let wt = r.worktree.clone()?;
                                Some((wt, chat_core::agent_label(&r.agent)))
                            })
                            .collect();
                        if !others.is_empty() {
                            view.confirm = Some(Confirm::Cleanup {
                                paths: others.iter().map(|(p, _)| p.clone()).collect(),
                                labels: others.into_iter().map(|(_, l)| l).collect(),
                            });
                        }
                    }
                    Err(e) => {
                        view.notice = Some(SharedString::from(format!("No se pudo fusionar: {e}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn do_cleanup(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.confirm = None;
        let project = self.project.clone();
        let task = cx.background_spawn(async move {
            let repo = git_svc::Repo::discover(&project).ok().flatten();
            let mut removed = 0usize;
            let mut failed = 0usize;
            for path in paths {
                match repo.as_ref() {
                    Some(repo) => match repo.remove_worktree(&path, true) {
                        Ok(()) => removed += 1,
                        Err(_) => failed += 1,
                    },
                    None => failed += 1,
                }
            }
            (removed, failed)
        });
        cx.spawn(async move |this, cx| {
            let (removed, failed) = task.await;
            let _ = this.update(cx, |view, cx| {
                view.notice = Some(SharedString::from(if failed == 0 {
                    format!("Worktrees eliminados: {removed}.")
                } else {
                    format!("Worktrees eliminados: {removed}; fallaron {failed}.")
                }));
                cx.notify();
            });
        })
        .detach();
    }

    fn back_to_chat(&self, cx: &mut Context<Self>) {
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        tab.update(cx, |t, cx| t.exit_deck(cx));
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.columns.update(cx, |c, cx| c.set_theme(theme, cx));
        cx.notify();
    }

    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.columns.update(cx, |c, cx| c.release(cx));
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let summary = summarize(&self.snapshots());
        let mut chips: Vec<AnyElement> = Vec::new();
        if summary.running > 0 {
            chips.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(StatusGlyph::new(&t, RowStatus::Working))
                    .child(SharedString::from(format!("{} en curso", summary.running)))
                    .into_any_element(),
            );
        }
        if summary.done > 0 {
            chips.push(
                div()
                    .child(format!("{} listas", summary.done))
                    .into_any_element(),
            );
        }
        if summary.failed > 0 {
            chips.push(
                div()
                    .text_color(c.error)
                    .child(format!("{} con error", summary.failed))
                    .into_any_element(),
            );
        }
        if summary.total_cost_usd > 0.0 {
            chips.push(
                div()
                    .child(format!("coste {}", format_cost(summary.total_cost_usd)))
                    .into_any_element(),
            );
        }
        if summary.total_added + summary.total_removed > 0 {
            chips.push(
                div()
                    .child(format!(
                        "+{} / −{}",
                        summary.total_added, summary.total_removed
                    ))
                    .into_any_element(),
            );
        }
        let toggle_label = if self.show_columns {
            "Ver comparación"
        } else {
            "Ver conversaciones"
        };
        let toggle = GhostButton::new("cmp-toggle", &t, toggle_label)
            .icon(if self.show_columns {
                Icon::Grid
            } else {
                Icon::Chat
            })
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.show_columns = !this.show_columns;
                cx.notify();
            }));
        let back = IconButton::new("cmp-back", &t, Icon::Close)
            .size(26.0)
            .icon_size(14.0)
            .tooltip("Volver al chat")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.back_to_chat(cx)));
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .px(px(12.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(c.outline_soft)
            .bg(c.surface_1)
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(Icon::Layers, 16.0, c.muted))
                    .child(
                        div()
                            .text_size(px(ty.ui_size_md))
                            .text_color(c.text)
                            .child("Comparar agentes"),
                    )
                    .child(div().flex_1())
                    .children(chips)
                    .child(toggle)
                    .child(back),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(SharedString::from(one_line(&self.prompt, 140))),
            )
            .into_any_element()
    }

    fn run_card(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let run = &self.runs[ix];
        let label = chat_core::agent_label(&run.agent);
        let status = run
            .metrics
            .as_ref()
            .map(|m| m.status)
            .unwrap_or(ThreadStatus::Idle);
        let glyph = match status {
            ThreadStatus::Working => Some(RowStatus::Working),
            ThreadStatus::WaitingForInput => Some(RowStatus::Waiting),
            ThreadStatus::Done => Some(RowStatus::Done),
            ThreadStatus::Error => Some(RowStatus::Error),
            ThreadStatus::Idle => None,
        };
        let mut title = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(agent_icon(agent_mark(&run.agent), 16.0, c.muted))
            .child(
                div()
                    .text_size(px(ty.ui_size_md))
                    .text_color(c.text)
                    .child(SharedString::from(label)),
            );
        if let Some(g) = glyph {
            title = title.child(StatusGlyph::new(&t, g));
        }
        let mut meta: Vec<AnyElement> = Vec::new();
        if let Some(m) = &run.metrics {
            meta.push(
                div()
                    .child(format_duration_ms(m.duration_ms))
                    .into_any_element(),
            );
            meta.push(
                div()
                    .child(format!(
                        "{}{}",
                        format_cost(m.cost_usd),
                        if m.cost_exact { "" } else { " (est.)" }
                    ))
                    .into_any_element(),
            );
            meta.push(
                div()
                    .child(format!("{} tokens", format_tokens(m.tokens)))
                    .into_any_element(),
            );
            meta.push(
                div()
                    .child(SharedString::from(format!(
                        "{} archivos  +{} / −{}",
                        m.files, m.added, m.removed
                    )))
                    .into_any_element(),
            );
            if let Some(b) = &m.branch {
                meta.push(
                    div()
                        .child(SharedString::from(b.clone()))
                        .into_any_element(),
                );
            }
        }
        let expandable = run.id.is_some();
        let expand_label = if run.expanded {
            "Ocultar diff"
        } else {
            "Ver diff"
        };
        let diff_btn = GhostButton::new(format!("cmp-diff-{ix}"), &t, expand_label)
            .icon(Icon::Review)
            .disabled(!expandable)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_diff(ix, cx)));
        let can_keep = run.id.is_some()
            && run.error.is_none()
            && run
                .metrics
                .as_ref()
                .is_some_and(|m| m.branch.is_some() && !m.status.is_busy());
        let keep = Button::primary(format!("cmp-keep-{ix}"), &t, "Quedarme con este")
            .disabled(!can_keep)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.ask_merge(ix, cx)));
        let diff: Option<AnyElement> = if run.expanded {
            Some(match &run.diff {
                DiffState::Idle | DiffState::Loading => div()
                    .text_color(c.muted)
                    .child("Cargando diff…")
                    .into_any_element(),
                DiffState::Ready(text) => diff_block(&t, &format!("cmp-{ix}"), text, 280.0),
                DiffState::Error(e) => div()
                    .text_color(c.error)
                    .child(SharedString::from(e.clone()))
                    .into_any_element(),
            })
        } else {
            None
        };
        div()
            .w_full()
            .flex_none()
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_1)
            .border_1()
            .border_color(c.outline_soft)
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_sm))
            .text_color(c.muted)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(title)
                    .child(div().flex_1())
                    .child(diff_btn)
                    .child(keep),
            )
            .children((!meta.is_empty()).then(|| {
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.0))
                    .children(meta)
            }))
            .when_some(run.error.clone(), |d, e| {
                d.child(div().text_color(c.error).child(SharedString::from(e)))
            })
            .children(diff)
            .into_any_element()
    }

    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        for ix in 0..self.runs.len() {
            rows.push(self.run_card(ix, cx));
        }
        ScrollArea::new("cmp-list", &self.theme)
            .size_full()
            .p(px(12.0))
            .child(div().flex().flex_col().gap(px(10.0)).children(rows))
            .into_any_element()
    }

    fn confirm_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let confirm = self.confirm.clone()?;
        let t = self.theme;
        let c = t.colors;
        let ty = t.typography;
        let (title, body, ok_label) = match &confirm {
            Confirm::Merge { branch, .. } => (
                "Quedarme con este".to_string(),
                format!(
                    "Se fusionará la rama {branch} en la rama actual del proyecto. Los cambios sin \
                     confirmar del worktree no entran en la fusión."
                ),
                "Fusionar rama".to_string(),
            ),
            Confirm::Cleanup { paths, labels } => (
                "Eliminar los otros worktrees".to_string(),
                format!(
                    "Se eliminarán {} worktrees ({}). Se descartarán los cambios sin guardar que \
                     tengan; las ramas se conservan y los hilos siguen en el historial.",
                    paths.len(),
                    labels.join(", ")
                ),
                "Eliminar worktrees".to_string(),
            ),
        };
        let card = div()
            .id("cmp-confirm-card")
            .occlude()
            .w_full()
            .max_w(px(420.0))
            .p(px(18.0))
            .rounded(px(Radius::MD))
            .bg(c.surface_2)
            .border_1()
            .border_color(c.outline_soft)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .font_family(ty.ui_family)
            .text_size(px(ty.ui_size_md))
            .text_color(c.text)
            .child(
                div()
                    .text_size(px(ty.ui_size_lg))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(c.muted)
                    .child(SharedString::from(body)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        Button::tonal("cmp-cancel", &t, "Cancelar").on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.confirm = None;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        Button::primary("cmp-ok", &t, ok_label).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| match &confirm {
                                Confirm::Merge { ix, branch } => {
                                    this.do_merge(*ix, branch.clone(), cx)
                                }
                                Confirm::Cleanup { paths, .. } => {
                                    this.do_cleanup(paths.clone(), cx)
                                }
                            },
                        )),
                    ),
            );
        Some(
            div()
                .id("cmp-scrim")
                .absolute()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.0))
                .bg(c.scrim)
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.confirm = None;
                    cx.notify();
                }))
                .child(card)
                .into_any_element(),
        )
    }
}

fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(max).collect();
    if flat.chars().count() > max {
        out.push('…');
    }
    out
}

impl Render for CompareView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.theme.colors;
        let body: AnyElement = if self.show_columns {
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(self.columns.clone())
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .child(self.list(cx))
                .into_any_element()
        };
        div()
            .relative()
            .size_full()
            .min_w_0()
            .bg(c.bg)
            .flex()
            .flex_col()
            .child(self.header(cx))
            .when_some(self.notice.clone(), |d, n| {
                d.child(
                    div()
                        .flex_none()
                        .px(px(12.0))
                        .py(px(6.0))
                        .bg(c.surface_2)
                        .text_size(px(12.5))
                        .text_color(c.text)
                        .child(n),
                )
            })
            .child(body)
            .children(self.confirm_overlay(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FactoryHandle, FakeFactory};
    use std::process::Command;
    use std::sync::Arc;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_repo(parent: &Path, name: &str) -> PathBuf {
        let root = parent.join(name);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.name", "Test User"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("a.txt"), "alpha\n").unwrap();
        git(&root, &["add", "a.txt"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        root
    }

    fn start(agent: AgentKind) -> ChatStart {
        ChatStart {
            agent,
            model: None,
            effort: None,
            permission: agents_driver::PermissionMode::Ask,
        }
    }

    fn metric(status: ThreadStatus, cost: f64, duration: i64, files: u32) -> RunMetrics {
        RunMetrics {
            status,
            messages: 2,
            duration_ms: duration,
            cost_usd: cost,
            cost_exact: true,
            tokens: 10,
            files,
            added: 3,
            removed: 1,
            branch: Some("selachi/x".into()),
        }
    }

    #[test]
    fn aggregation_counts_statuses_and_totals() {
        let a = ThreadId(1);
        let b = ThreadId(2);
        let c = ThreadId(3);
        let runs = vec![
            RunSnapshot {
                thread: Some(a),
                status: ThreadStatus::Done,
                metrics: Some(metric(ThreadStatus::Done, 0.50, 1200, 2)),
            },
            RunSnapshot {
                thread: Some(b),
                status: ThreadStatus::Done,
                metrics: Some(metric(ThreadStatus::Done, 0.10, 800, 1)),
            },
            RunSnapshot {
                thread: Some(c),
                status: ThreadStatus::Error,
                metrics: Some(metric(ThreadStatus::Error, 0.0, 0, 0)),
            },
        ];
        let s = summarize(&runs);
        assert_eq!(s.runs, 3);
        assert_eq!(s.done, 2);
        assert_eq!(s.failed, 1);
        assert_eq!(s.running, 0);
        assert!((s.total_cost_usd - 0.60).abs() < 1e-9);
        assert_eq!(s.total_added, 9);
        assert_eq!(s.total_removed, 3);
        assert_eq!(s.cheapest, Some(b));
        assert_eq!(s.fastest, Some(b));
    }

    #[test]
    fn a_running_run_is_not_counted_as_done() {
        let s = summarize(&[RunSnapshot {
            thread: Some(ThreadId(9)),
            status: ThreadStatus::Working,
            metrics: Some(metric(ThreadStatus::Working, 0.2, 300, 0)),
        }]);
        assert_eq!(s.running, 1);
        assert_eq!(s.done, 0);
        assert_eq!(s.cheapest, None, "a running run has no winner yet");
    }

    #[test]
    fn the_merge_command_is_the_expected_argv() {
        let (dir, argv) = merge_plan(Path::new("C:/repo"), "selachi/idea-2");
        assert_eq!(dir, PathBuf::from("C:/repo"));
        assert_eq!(
            argv,
            vec![
                "git".to_string(),
                "merge".to_string(),
                "--no-edit".to_string(),
                "selachi/idea-2".to_string()
            ]
        );
        assert_eq!(argv, git_svc::merge_argv("selachi/idea-2"));
    }

    #[test]
    fn a_spec_needs_a_prompt_and_two_to_four_agents() {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = CompareSpec {
            project: dir.path().to_path_buf(),
            prompt: String::new(),
            attachments: Vec::new(),
            starts: vec![start(AgentKind::ClaudeCode), start(AgentKind::Codex)],
        };
        assert!(spec.validate().is_err(), "empty prompt");
        spec.prompt = "arregla el bug".into();
        assert!(spec.validate().is_ok());
        spec.starts.truncate(1);
        assert!(spec.validate().is_err(), "one agent");
        spec.starts = (0..5)
            .map(|_| start(AgentKind::ClaudeCode))
            .collect::<Vec<_>>();
        assert!(spec.validate().is_err(), "more than four agents");
    }

    #[test]
    fn prepare_runs_creates_one_worktree_and_one_prompt_per_agent() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path(), "proj");
        let factory = FakeFactory::silent();
        let store = ChatStore::builder()
            .path(dir.path().join("chat.db"))
            .factory(Arc::new(FactoryHandle(factory.clone())))
            .open()
            .unwrap();
        let spec = CompareSpec {
            project: repo,
            prompt: "arregla el bug del parser".into(),
            attachments: Vec::new(),
            starts: vec![start(AgentKind::ClaudeCode), start(AgentKind::Codex)],
        };
        let outcome = prepare_runs(&store, &spec).unwrap();
        assert_eq!(outcome.runs.len(), 2);
        assert_eq!(outcome.started(), 2);
        assert_eq!(outcome.failures(), 0);
        let mut worktrees = Vec::new();
        for run in &outcome.runs {
            let id = run.id.expect("thread created");
            let rec = store.get_thread(id).unwrap().expect("thread stored");
            let wt = rec.worktree_path.clone().expect("worktree path");
            assert!(wt.is_dir(), "{wt:?} should exist");
            assert_eq!(rec.agent, run.agent);
            worktrees.push(wt);
        }
        assert_ne!(worktrees[0], worktrees[1], "one worktree per agent");
        // The send is dispatched on the runtime's worker: wait (bounded) for both to arrive.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let hits = factory
                .sent()
                .iter()
                .filter(|s| s.as_str() == "arregla el bug del parser")
                .count();
            if hits >= 2 || std::time::Instant::now() >= deadline {
                assert_eq!(
                    hits,
                    2,
                    "the same prompt must reach both agents: {:?}",
                    factory.sent()
                );
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        for id in outcome.threads() {
            store.close_thread(id);
        }
    }
}
