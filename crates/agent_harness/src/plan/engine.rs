//! Running a plan.
//!
//! One git worktree per plan (`selachi/plan-<id>`, from the project's `HEAD`); every task is an
//! ordinary delegated run with `cwd` = that worktree and `worktree = false`, so each task sees what
//! the previous ones did. Writing tasks run one at a time, read-only tasks in parallel up to
//! `max_concurrent`.
//!
//! After each task the engine verifies it by itself: the files it changed against its scope, then the
//! shell checks. A task that fails is retried (up to `max_retries`) with the failure in its prompt;
//! when it really fails its dependents are skipped. The plan budget is the sum of the billable tokens
//! of every attempt: once spent, no other task starts.
//!
//! The engine talks to the runs through [`PlanRunner`], so tests drive it with a scripted runner and
//! never start a model. [`ProcessRunner`] runs each task as a `selachi-agent run` child process, the
//! same way teams do (each run gets the environment of its own run, so it cannot escalate when it
//! delegates in turn).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::mcp::runs::{self, Spec, Started};
use crate::mcp::CallState;
use crate::output::{cap_chars, RunResult, RunStatus};
use crate::policy::{Permission, RefusalCode};
use crate::registry::Registry;
use crate::run::Harness;

use super::checks;
use super::record::{
    self, now_rfc3339, Attempt, AttemptStatus, CheckResult, PlanDiffStat, PlanRecord, PlanStatus,
    TaskState,
};
use super::{Plan, ProfileView, Task};

/// Longest report of a dependency quoted to a task.
pub const MAX_DEP_REPORT_CHARS: usize = 4_000;
/// Longest failure context quoted to a retry.
pub const MAX_FAILURE_CHARS: usize = 4_000;
/// Longest task summary kept in the record.
pub const MAX_SUMMARY_CHARS: usize = 4_000;
/// How long a task waits for a free global run slot.
const SLOT_WAIT: Duration = Duration::from_secs(600);

/// What the engine needs from the world.
pub trait PlanRunner: Sync {
    /// Run one task to the end (blocking). `on_run_id` is told the run id as soon as it exists.
    fn run(&self, spec: &Spec, state: &CallState, on_run_id: &dyn Fn(&str)) -> RunResult;
    fn registry(&self) -> &Registry;
    /// The most permission a task may have (the caller's and `[delegation] max_permission`).
    fn caller_cap(&self) -> Permission;
    /// `[delegation] max_concurrent`.
    fn max_concurrent(&self) -> usize;
    /// A profile of the project, if it exists.
    fn profile(&self, project: &Path, name: &str) -> Option<ProfileView>;
    /// The timeout a task gets when its profile does not set one (`[delegation] timeout_secs`), if known.
    fn default_timeout(&self) -> Option<Duration> {
        None
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// First `n` non-empty lines of a report.
fn first_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .take(n)
        .collect();
    lines.join("\n")
}

fn scope_of<'a>(profile: &'a ProfileView, task: &'a Task) -> &'a [String] {
    if task.scope.is_empty() {
        &profile.write_scope
    } else {
        &task.scope
    }
}

fn checks_of(profile: &ProfileView, task: &Task) -> Vec<String> {
    let mut v: Vec<String> = profile.checks.clone();
    v.extend(task.checks.iter().cloned());
    v
}

/// How long a task may run, in words: «15 minutos», «90 segundos», «2 min 30 s».
fn duration_words(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} minutos", secs / 60)
    } else if secs > 60 {
        format!("{} min {} s", secs / 60, secs % 60)
    } else {
        format!("{secs} segundos")
    }
}

/// The real limits of one task, as the prompt tells them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskLimits {
    /// The timeout the run enforces (`None` = unknown).
    pub timeout: Option<Duration>,
    /// What this task may spend (`None` = no budget).
    pub budget_tokens: Option<u64>,
    /// How much of the plan's budget is left, when the plan has one.
    pub remaining_tokens: Option<u64>,
}

/// The plan block every task sees: name, overall goal and the state of every task.
fn plan_block(plan: &Plan, rec: &PlanRecord) -> String {
    use std::fmt::Write as _;
    let mut s = format!(
        "## Plan «{}»\nObjetivo general: {}\n\n### Tareas\n",
        plan.name, plan.goal
    );
    for t in &rec.tasks {
        let _ = writeln!(
            s,
            "- [{}] {} ({}){}",
            t.state.as_str(),
            t.id,
            t.profile,
            if t.depends.is_empty() {
                String::new()
            } else {
                format!(" · depende de {}", t.depends.join(", "))
            }
        );
    }
    s
}

/// Where the task is in the plan and the limits the harness enforces for it. The lines whose value
/// is unknown are left out; the hard limits (the plan and the profile) stay as backstops.
fn task_limits_block(idx: usize, total: usize, limits: &TaskLimits) -> String {
    use std::fmt::Write as _;
    let mut s = format!("\n## Límites de esta ejecución\n- Tarea {} de {} del plan.\n", idx + 1, total);
    if let Some(t) = limits.timeout {
        let _ = writeln!(s, "- Tiempo máximo: {}.", duration_words(t));
    }
    if let Some(b) = limits.budget_tokens {
        let _ = writeln!(s, "- Presupuesto de tokens para esta tarea: {b}.");
    }
    if let Some(r) = limits.remaining_tokens {
        let _ = writeln!(s, "- Quedan {r} tokens del presupuesto del plan.");
    }
    s.push_str(
        "Usa el tiempo y los tokens que la tarea necesite; si el tiempo se acaba, deja el trabajo en \
         un estado coherente y di qué falta.\n",
    );
    s
}

/// The exact prompt of one task (and of its retries).
pub fn task_prompt(
    plan: &Plan,
    rec: &PlanRecord,
    idx: usize,
    failure: Option<&str>,
    memory: Option<&str>,
    limits: &TaskLimits,
) -> String {
    use std::fmt::Write as _;
    let task = &plan.tasks[idx];
    let mut s = plan_block(plan, rec);
    if !task.depends.is_empty() {
        s.push_str("\n## Lo que hicieron tus dependencias\n");
        for d in &task.depends {
            let Some(dep) = rec.task(d) else { continue };
            let _ = writeln!(s, "\n### {} · {}", dep.id, dep.state.as_str());
            if let Some(sum) = dep.summary.as_deref().filter(|x| !x.trim().is_empty()) {
                s.push_str(&cap_chars(sum.trim(), MAX_DEP_REPORT_CHARS));
                s.push('\n');
            }
            if let Some(r) = dep.reason.as_deref().filter(|x| !x.trim().is_empty()) {
                let _ = writeln!(s, "(motivo: {})", cap_chars(r, 500));
            }
        }
    }
    if let Some(m) = memory.filter(|m| !m.trim().is_empty()) {
        s.push_str("\n## Memoria del perfil\n");
        s.push_str(&cap_chars(m, 12_000));
        s.push('\n');
    }
    let _ = write!(s, "\n## Tu tarea\n{}\n", task.goal);
    if !task.accept.is_empty() {
        s.push_str("\n## Criterios de aceptación\n");
        for a in &task.accept {
            let _ = writeln!(s, "- {a}");
        }
    }
    if let Some(f) = failure.filter(|f| !f.trim().is_empty()) {
        s.push_str("\n## Intento anterior falló\n");
        s.push_str(&cap_chars(f.trim(), MAX_FAILURE_CHARS));
        s.push('\n');
    }
    s.push_str(&task_limits_block(idx, plan.tasks.len(), limits));
    s.push_str(
        "\n## Informe\nIncluye: qué hiciste, qué archivos tocaste y, si lo comprobaste, cómo lo verificaste.",
    );
    if memory.is_some() {
        s.push_str("\nTermina además con una sección «## Lecciones» con viñetas de lo aprendido.");
    }
    s.push('\n');
    s
}

/// The bitácora written into the plan worktree after each task.
pub fn plan_log(rec: &PlanRecord) -> String {
    use std::fmt::Write as _;
    let mut s = format!(
        "# Plan {}\n\n{}\n\nEstado: {}\n\n",
        rec.name,
        rec.goal,
        rec.status.as_str()
    );
    for t in &rec.tasks {
        let _ = writeln!(
            s,
            "- [{}] {} · {}{}",
            t.state.as_str(),
            t.id,
            t.profile,
            t.reason
                .as_ref()
                .map(|r| format!(" · {r}"))
                .unwrap_or_default()
        );
        if let Some(sum) = t.summary.as_deref().filter(|x| !x.trim().is_empty()) {
            let first = first_lines(sum, 12);
            for line in first.lines() {
                let _ = writeln!(s, "  {line}");
            }
        }
    }
    s
}

fn write_plan_log(worktree: &Path, rec: &PlanRecord) {
    let dir = worktree.join(".selachi");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Err(e) = std::fs::write(dir.join("plan.md"), plan_log(rec)) {
        log::warn!("agent_harness: cannot write the plan log: {e}");
    }
}

/// Read the memory of a profile, when it has one and the file exists.
fn memory_text(project: &Path, profile: &str, view: &ProfileView) -> Option<String> {
    if !view.memory {
        return None;
    }
    let path = crate::profiles::memory::memory_path(project, profile);
    std::fs::read_to_string(path)
        .ok()
        .filter(|t| !t.trim().is_empty())
}

struct Shared<'a> {
    runner: &'a dyn PlanRunner,
    plan: &'a Plan,
    project: PathBuf,
    worktree: PathBuf,
    dir: PathBuf,
    rec: Mutex<PlanRecord>,
    live: Mutex<HashMap<usize, Arc<CallState>>>,
    cancelled: AtomicBool,
}

impl Shared<'_> {
    fn save(&self, rec: &PlanRecord) {
        if let Err(e) = record::save(&self.dir, rec) {
            log::warn!("agent_harness: cannot write the plan record: {e}");
        }
    }

    fn update(&self, f: impl FnOnce(&mut PlanRecord)) {
        let mut rec = lock(&self.rec);
        f(&mut rec);
        self.save(&rec);
    }

    fn update_with<T>(&self, f: impl FnOnce(&mut PlanRecord) -> T) -> T {
        let mut rec = lock(&self.rec);
        let out = f(&mut rec);
        self.save(&rec);
        out
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn cancel_all(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        for s in lock(&self.live).values() {
            s.cancel();
        }
    }

    fn budget_spent(&self) -> bool {
        let rec = lock(&self.rec);
        rec.budget_tokens
            .is_some_and(|b| rec.billable_tokens() >= b)
    }

    fn finish(&self, idx: usize, state: TaskState, reason: Option<String>) {
        self.update(|r| {
            let t = &mut r.tasks[idx];
            t.state = state;
            t.reason = reason;
            r.used_tokens = r.billable_tokens();
            r.cost_usd = r.total_cost_usd();
        });
    }

    /// What a task may spend and how much of the plan's budget is left (both `None` = unbudgeted).
    fn task_limits(&self, task: &Task) -> (Option<u64>, Option<u64>) {
        let rec = lock(&self.rec);
        let remaining = rec
            .budget_tokens
            .map(|b| b.saturating_sub(rec.billable_tokens()));
        let budget = match (task.budget_tokens, remaining) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        (budget, remaining)
    }

    /// Run one task, retries included. Never panics.
    fn run_task(&self, idx: usize) {
        let task = self.plan.tasks[idx].clone();
        if self.is_cancelled() {
            self.finish(idx, TaskState::Cancelled, Some("el plan se canceló".into()));
            return;
        }
        let Some(view) = self.runner.profile(&self.project, &task.profile) else {
            self.finish(
                idx,
                TaskState::Failed,
                Some(format!(
                    "el perfil «{}» ya no existe; no se puede ejecutar la tarea",
                    task.profile
                )),
            );
            return;
        };
        let scope = scope_of(&view, &task).to_vec();
        let commands = checks_of(&view, &task);
        let memory = memory_text(&self.project, &task.profile, &view);
        let max_attempts = 1 + self.plan.max_retries as usize;
        let mut failure: Option<String> = None;

        for _ in 0..max_attempts {
            if self.is_cancelled() {
                self.finish(idx, TaskState::Cancelled, Some("el plan se canceló".into()));
                return;
            }
            if self.budget_spent() {
                self.finish(
                    idx,
                    TaskState::Failed,
                    Some("presupuesto agotado: el plan no puede lanzar más tareas".into()),
                );
                return;
            }
            let (budget, remaining) = self.task_limits(&task);
            let prompt = {
                let rec = lock(&self.rec);
                task_prompt(
                    self.plan,
                    &rec,
                    idx,
                    failure.as_deref(),
                    memory.as_deref(),
                    &TaskLimits {
                        timeout: self.runner.default_timeout(),
                        budget_tokens: budget,
                        remaining_tokens: remaining,
                    },
                )
            };
            let spec = Spec {
                agent: None,
                profile: Some(task.profile.clone()),
                prompt,
                cwd: self.worktree.clone(),
                model: None,
                effort: None,
                wait_for_background: None,
                // the profile's permission applies (the harness lowers it to the caller's)
                permission: None,
                worktree: false,
                timeout_s: None,
                budget_tokens: budget,
                approvals: None,
                allowed_commands: Vec::new(),
                background: false,
                continue_from: None,
                cancel_previous: false,
            };
            let attempt = self.update_with(|r| {
                let t = &mut r.tasks[idx];
                t.state = TaskState::Running;
                t.reason = None;
                t.attempts.push(Attempt {
                    started_at: Some(now_rfc3339()),
                    status: Some(AttemptStatus::Running),
                    ..Attempt::default()
                });
                t.attempts.len() - 1
            });
            let state = Arc::new(CallState::default());
            lock(&self.live).insert(idx, state.clone());
            if self.is_cancelled() {
                state.cancel();
            }
            let on_id = |id: &str| {
                self.update(|r| {
                    if let Some(a) = r.tasks[idx].attempts.get_mut(attempt) {
                        a.run_id = Some(id.to_string());
                    }
                });
            };
            let result = self.run_with_slots(&spec, &state, &on_id);
            lock(&self.live).remove(&idx);

            let tokens = result.usage.billable;
            let cost = result.cost.usd;
            let cancelled = self.is_cancelled() || result.status == RunStatus::Cancelled;
            let mut violations: Vec<String> = Vec::new();
            let mut check_results: Vec<CheckResult> = Vec::new();
            let mut problem: Option<String> = None;
            if cancelled {
                problem = Some("la ejecución se canceló".into());
            } else if result.status != RunStatus::Done {
                problem = Some(format!(
                    "el agente terminó en {}: {}",
                    result.status.as_str(),
                    result.reason.as_deref().unwrap_or("sin detalle")
                ));
            } else {
                violations = checks::scope_violations(&scope, &result.files_changed);
                if !violations.is_empty() {
                    problem = Some(format!(
                        "cambió archivos fuera de su alcance: {}",
                        violations.join(", ")
                    ));
                } else {
                    for cmd in &commands {
                        let c = checks::run_check(&self.worktree, cmd);
                        let ok = c.ok;
                        let tail = c.output_tail.clone();
                        let code = c.exit_code;
                        check_results.push(c);
                        if !ok {
                            problem = Some(format!(
                                "el check `{cmd}` falló (exit {})\n{tail}",
                                code.map(|c| c.to_string()).unwrap_or_else(|| "?".into())
                            ));
                            break;
                        }
                    }
                }
            }

            let attempt_status = if cancelled {
                AttemptStatus::Cancelled
            } else {
                match result.status {
                    RunStatus::Done => AttemptStatus::Ok,
                    RunStatus::TimedOut => AttemptStatus::Timeout,
                    _ => AttemptStatus::Error,
                }
            };
            let summary = if result.summary.trim().is_empty() {
                None
            } else {
                Some(cap_chars(
                    &first_lines(&result.summary, 12),
                    MAX_SUMMARY_CHARS,
                ))
            };
            let lessons = if view.memory {
                crate::profiles::memory::extract_lessons(&result.summary)
            } else {
                Vec::new()
            };
            let ok = problem.is_none();
            let can_retry = !ok && !cancelled && attempts_left(self.plan.max_retries, attempt + 1);
            self.update(|r| {
                let t = &mut r.tasks[idx];
                if let Some(a) = t.attempts.get_mut(attempt) {
                    a.ended_at = Some(now_rfc3339());
                    a.status = Some(attempt_status);
                    a.tokens = tokens;
                    a.cost_usd = cost;
                    a.scope_violations = violations.clone();
                    a.checks = check_results.clone();
                }
                t.state = if ok {
                    TaskState::Done
                } else if cancelled {
                    TaskState::Cancelled
                } else if can_retry {
                    TaskState::Retrying
                } else {
                    TaskState::Failed
                };
                t.reason = problem.clone();
                if let Some(a) = &result.agent {
                    t.agent = Some(a.clone());
                }
                if let Some(m) = &result.model {
                    t.model = Some(m.clone());
                }
                if ok {
                    t.summary = summary.clone();
                    t.lessons = lessons.clone();
                }
                r.used_tokens = r.billable_tokens();
                r.cost_usd = r.total_cost_usd();
            });
            {
                let rec = lock(&self.rec);
                write_plan_log(&self.worktree, &rec);
            }
            if ok {
                return;
            }
            if cancelled {
                self.finish(idx, TaskState::Cancelled, problem);
                return;
            }
            if !can_retry {
                return;
            }
            failure = problem;
        }
    }

    fn run_with_slots(&self, spec: &Spec, state: &CallState, on_id: &dyn Fn(&str)) -> RunResult {
        let wait_start = Instant::now();
        loop {
            let res = self.runner.run(spec, state, on_id);
            let busy =
                res.status == RunStatus::Refused && res.code == Some(RefusalCode::Concurrency);
            if busy && !self.is_cancelled() && wait_start.elapsed() < SLOT_WAIT {
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until && !self.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
            break res;
        }
    }

    fn run_batch(&self, jobs: Vec<usize>, limit: usize) {
        if jobs.is_empty() {
            return;
        }
        let n = limit.max(1).min(jobs.len());
        let queue: Mutex<VecDeque<usize>> = Mutex::new(jobs.into());
        std::thread::scope(|sc| {
            for _ in 0..n {
                sc.spawn(|| loop {
                    let Some(idx) = lock(&queue).pop_front() else {
                        break;
                    };
                    self.run_task(idx);
                });
            }
        });
    }

    /// Pick the next work: one writing task alone, or a batch of read-only tasks, or mark the
    /// dependents of a failure as skipped. `None` = nothing left.
    fn drive(&self, conc: usize) {
        loop {
            if self.is_cancelled() {
                self.update(|r| {
                    for t in &mut r.tasks {
                        if !t.state.is_final() {
                            t.state = TaskState::Cancelled;
                            t.reason = Some("el plan se canceló".into());
                        }
                    }
                });
                return;
            }
            let (single, batch) = {
                let mut rec = lock(&self.rec);
                let pending = rec.tasks.iter().filter(|t| !t.state.is_final()).count();
                if pending == 0 {
                    self.save(&rec);
                    return;
                }
                if rec
                    .budget_tokens
                    .is_some_and(|b| rec.billable_tokens() >= b)
                {
                    let used = rec.billable_tokens();
                    let total = rec.budget_tokens.unwrap_or(used);
                    for t in &mut rec.tasks {
                        if !t.state.is_final() {
                            t.state = TaskState::Failed;
                            t.reason =
                                Some(format!("presupuesto agotado ({used} de {total} tokens)"));
                        }
                    }
                    self.save(&rec);
                    return;
                }
                let positions: HashMap<String, usize> = rec
                    .tasks
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (t.id.clone(), i))
                    .collect();
                let states: Vec<TaskState> = rec.tasks.iter().map(|t| t.state).collect();
                // 1) skip the tasks whose dependencies did not end well
                let mut skipped: Vec<(usize, String)> = Vec::new();
                for (i, t) in rec.tasks.iter().enumerate() {
                    if t.state.is_final() {
                        continue;
                    }
                    for d in &t.depends {
                        let Some(&j) = positions.get(d) else { continue };
                        let st = states[j];
                        if st.is_final() && st != TaskState::Done {
                            skipped.push((
                                i,
                                format!(
                                    "la dependencia «{d}» terminó en {}: {}",
                                    st.as_str(),
                                    rec.tasks[j].reason.clone().unwrap_or_default()
                                ),
                            ));
                            break;
                        }
                    }
                }
                if !skipped.is_empty() {
                    for (i, why) in skipped {
                        rec.tasks[i].state = TaskState::Skipped;
                        rec.tasks[i].reason = Some(why);
                    }
                    self.save(&rec);
                    continue;
                }
                // 2) the ready tasks (all their dependencies are done)
                let ready: Vec<usize> = self
                    .plan
                    .order
                    .iter()
                    .copied()
                    .filter(|&i| {
                        if rec.tasks[i].state.is_final() {
                            return false;
                        }
                        self.plan.tasks[i].depends.iter().all(|d| {
                            positions
                                .get(d)
                                .is_none_or(|&j| states[j] == TaskState::Done)
                        })
                    })
                    .collect();
                if ready.is_empty() {
                    for t in &mut rec.tasks {
                        if !t.state.is_final() {
                            t.state = TaskState::Failed;
                            t.reason = Some("sus dependencias no se pudieron resolver".into());
                        }
                    }
                    self.save(&rec);
                    return;
                }
                if let Some(&w) = ready.iter().find(|&&i| rec.tasks[i].writes) {
                    (Some(w), Vec::new())
                } else {
                    (None, ready.into_iter().take(conc).collect())
                }
            };
            if let Some(i) = single {
                self.run_task(i);
            } else {
                self.run_batch(batch, conc);
            }
        }
    }
}

/// `attempt_no` is 1-based; `max_retries` extra attempts are allowed after the first one.
fn attempts_left(max_retries: u32, attempt_no: usize) -> bool {
    attempt_no <= max_retries as usize
}

fn create_worktree(rec: &mut PlanRecord) -> Result<PathBuf, String> {
    let repo = match git_svc::Repo::discover(&rec.project) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return Err(format!(
                "{} is not inside a git repository; a plan needs git for its worktree",
                rec.project.display()
            ))
        }
        Err(e) => return Err(format!("cannot open the project repository: {e}")),
    };
    let opts = git_svc::NewWorktree::new(rec.id.clone());
    let wt = repo
        .create_worktree(&opts)
        .map_err(|e| format!("cannot create the plan worktree: {e}"))?;
    rec.branch = wt.branch.clone();
    rec.worktree = Some(wt.path.clone());
    let wt_repo = git_svc::Repo::discover(&wt.path)
        .map_err(|e| format!("cannot open the plan worktree: {e}"))?
        .ok_or_else(|| format!("{} is not a git worktree", wt.path.display()))?;
    let cp = wt_repo
        .create_checkpoint(&format!("plan {} start", rec.id))
        .map_err(|e| format!("cannot take the plan checkpoint: {e}"))?;
    rec.base_checkpoint = Some(cp.id);
    Ok(wt.path)
}

fn diff_of(worktree: &Path, base: Option<&str>) -> PlanDiffStat {
    let (Some(base), Ok(Some(repo))) = (base, git_svc::Repo::discover(worktree)) else {
        return PlanDiffStat::default();
    };
    repo.diff_since_checkpoint(base)
        .ok()
        .map(|d| PlanDiffStat::from(crate::output::diff_stat_of(&d)))
        .unwrap_or_default()
}

/// Run a plan to the end (blocking) and return its final record. `initial` must be `running` and its
/// tasks must match `plan.tasks` in order. The record is saved after every change.
pub fn run_plan(runner: &dyn PlanRunner, plan: &Plan, mut initial: PlanRecord) -> PlanRecord {
    let dir = record::plans_dir(runner.registry());
    let pid = std::process::id();
    initial.status = PlanStatus::Running;
    initial.started_at = Some(initial.started_at.clone().unwrap_or_else(now_rfc3339));
    initial.runner_pid = pid;
    initial.runner_start_ms = proc_svc::start_time_of(pid).and_then(|t| {
        t.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as i64)
    });
    if initial.tasks.len() != plan.tasks.len() {
        initial.status = PlanStatus::Failed;
        initial.reason =
            Some("the plan definition does not match its record; create it again".into());
        initial.ended_at = Some(now_rfc3339());
        let _ = record::save(&dir, &initial);
        return initial;
    }
    record::clear_cancel(&dir, &initial.id);
    // The record was built when the draft was created: refresh what depends on the profiles as they
    // are now (a profile may have changed between `plan run` and `plan start`).
    for t in &mut initial.tasks {
        if let Some(view) = runner.profile(&initial.project, &t.profile) {
            t.writes = view.writes();
            t.agent = Some(view.agent);
            t.model = view.model;
        }
    }
    let worktree = match create_worktree(&mut initial) {
        Ok(w) => w,
        Err(e) => {
            initial.status = PlanStatus::Failed;
            initial.reason = Some(e);
            initial.ended_at = Some(now_rfc3339());
            let _ = record::save(&dir, &initial);
            return initial;
        }
    };
    let _ = record::save(&dir, &initial);
    write_plan_log(&worktree, &initial);

    let shared = Shared {
        runner,
        plan,
        project: initial.project.clone(),
        worktree: worktree.clone(),
        dir: dir.clone(),
        rec: Mutex::new(initial),
        live: Mutex::new(HashMap::new()),
        cancelled: AtomicBool::new(false),
    };
    let conc = plan
        .max_concurrent
        .unwrap_or_else(|| runner.max_concurrent())
        .min(runner.max_concurrent().max(1))
        .max(1);
    let finished = AtomicBool::new(false);
    std::thread::scope(|sc| {
        // the cancel marker is polled only while the plan runs (zero cost at rest)
        sc.spawn(|| {
            while !finished.load(Ordering::SeqCst) {
                if !shared.is_cancelled() && record::cancel_requested(&dir, &shared.plan_name()) {
                    shared.cancel_all();
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        shared.drive(conc);
        // final checks, unless the plan was cancelled
        if !shared.is_cancelled() {
            shared.update(|r| {
                r.status = PlanStatus::Verifying;
                r.used_tokens = r.billable_tokens();
                r.cost_usd = r.total_cost_usd();
            });
            for cmd in &plan.checks {
                let c = checks::run_check(&worktree, cmd);
                let failed = !c.ok;
                shared.update(|r| r.final_checks.push(c));
                if failed {
                    break;
                }
            }
        }
        finished.store(true, Ordering::SeqCst);
    });

    let mut rec = lock(&shared.rec).clone();
    let cancelled = shared.is_cancelled();
    for t in &mut rec.tasks {
        if !t.state.is_final() {
            t.state = if cancelled {
                TaskState::Cancelled
            } else {
                TaskState::Failed
            };
            t.reason = Some(if cancelled {
                "el plan se canceló".into()
            } else {
                "la tarea no terminó".into()
            });
        }
    }
    rec.status = rec.final_status(cancelled);
    if rec.status == PlanStatus::Failed && rec.reason.is_none() {
        if let Some(bad) = rec
            .tasks
            .iter()
            .find(|t| matches!(t.state, TaskState::Failed | TaskState::Skipped))
        {
            rec.reason = Some(format!(
                "la tarea «{}» terminó en {}: {}",
                bad.id,
                bad.state.as_str(),
                bad.reason.clone().unwrap_or_default()
            ));
        } else if let Some(c) = rec.final_checks.iter().find(|c| !c.ok) {
            rec.reason = Some(format!("el check final `{}` falló", c.cmd));
        }
    }
    rec.used_tokens = rec.billable_tokens();
    rec.cost_usd = rec.total_cost_usd();
    rec.diff_stat = diff_of(&worktree, rec.base_checkpoint.as_deref());
    rec.ended_at = Some(now_rfc3339());
    record::clear_cancel(&dir, &rec.id);
    if let Err(e) = record::save(&dir, &rec) {
        log::warn!("agent_harness: cannot write the final plan record: {e}");
    }
    write_plan_log(&worktree, &rec);
    rec
}

impl Shared<'_> {
    fn plan_name(&self) -> String {
        lock(&self.rec).id.clone()
    }
}

// ---------------------------------------------------------------------------
// The real runner
// ---------------------------------------------------------------------------

/// Runs tasks as `selachi-agent run` child processes (one per task, like teams).
pub struct ProcessRunner {
    data_dir: PathBuf,
    caller: crate::policy::Caller,
    config: crate::policy::DelegationConfig,
    registry: Registry,
}

impl ProcessRunner {
    pub fn new(h: &Harness) -> ProcessRunner {
        ProcessRunner {
            data_dir: h.data_dir().to_path_buf(),
            caller: h.caller().clone(),
            config: h.config().clone(),
            registry: h.registry().clone(),
        }
    }

    fn harness(&self) -> Result<Harness, String> {
        let b = Harness::builder()
            .data_dir(self.data_dir.clone())
            .caller(self.caller.clone());
        crate::fake::apply_env(b)?.build()
    }
}

impl PlanRunner for ProcessRunner {
    fn run(&self, spec: &Spec, state: &CallState, on_run_id: &dyn Fn(&str)) -> RunResult {
        match runs::start_with(spec, state, &self.registry, on_run_id) {
            Ok(Started::Finished(r)) => *r,
            Ok(Started::Background { run_id }) => RunResult {
                run_id: Some(run_id),
                ..RunResult::empty(RunStatus::Running)
            },
            Err(e) => RunResult {
                summary: e.clone(),
                reason: Some(e),
                ..RunResult::empty(RunStatus::Error)
            },
        }
    }

    fn registry(&self) -> &Registry {
        &self.registry
    }

    fn caller_cap(&self) -> Permission {
        self.caller
            .permission
            .min(self.config.max_permission.min(Permission::AcceptEdits))
    }

    fn max_concurrent(&self) -> usize {
        self.config.slots()
    }

    fn profile(&self, project: &Path, name: &str) -> Option<ProfileView> {
        let h = self.harness().ok()?;
        let p = h.library(Some(project)).find(name).ok()?;
        Some(ProfileView {
            agent: p.agent,
            model: p.model,
            permission: p.permission.unwrap_or(Permission::ReadOnly),
            worktree: p.worktree,
            write_scope: p.write_scope,
            checks: p.checks,
            memory: p.memory,
        })
    }

    fn default_timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(self.config.timeout_secs.max(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Task, DEFAULT_MAX_RETRIES};

    fn plan() -> Plan {
        Plan {
            name: "Login".into(),
            goal: "agregar login".into(),
            budget_tokens: None,
            max_concurrent: None,
            max_retries: DEFAULT_MAX_RETRIES,
            checks: Vec::new(),
            auto_start: false,
            tasks: vec![
                Task {
                    id: "diseno".into(),
                    profile: "Arquitecto".into(),
                    goal: "diseña".into(),
                    accept: vec!["tipos".into()],
                    depends: vec![],
                    scope: vec![],
                    checks: vec![],
                    budget_tokens: None,
                },
                Task {
                    id: "api".into(),
                    profile: "Backend".into(),
                    goal: "implementa".into(),
                    accept: vec!["los tests pasan".into()],
                    depends: vec!["diseno".into()],
                    scope: vec!["src/**".into()],
                    checks: vec![],
                    budget_tokens: None,
                },
            ],
            order: vec![0, 1],
        }
    }

    fn draft(plan: &Plan) -> PlanRecord {
        PlanRecord::from_plan(
            plan,
            Path::new("C:/proj"),
            "plan-20260101-000000-0001".into(),
            None,
            &|name| {
                Some(ProfileView {
                    agent: "codex".into(),
                    model: None,
                    permission: if name == "Arquitecto" {
                        Permission::ReadOnly
                    } else {
                        Permission::AcceptEdits
                    },
                    worktree: false,
                    write_scope: Vec::new(),
                    checks: Vec::new(),
                    memory: false,
                })
            },
        )
    }

    #[test]
    fn prompts_carry_the_plan_dependencies_and_lessons() {
        let p = plan();
        let mut rec = draft(&p);
        rec.tasks[0].state = TaskState::Done;
        rec.tasks[0].summary = Some("dejé los tipos".into());
        let text = task_prompt(
            &p,
            &rec,
            1,
            Some("el check falló"),
            Some("- usa JWT"),
            &TaskLimits::default(),
        );
        assert!(text.contains("## Plan «Login»"), "{text}");
        assert!(
            text.contains("dejé los tipos") && text.contains("## Tu tarea"),
            "{text}"
        );
        assert!(text.contains("Criterios de aceptación"), "{text}");
        assert!(text.contains("Intento anterior falló") && text.contains("el check falló"));
        assert!(text.contains("Memoria del perfil") && text.contains("## Lecciones"));
    }

    #[test]
    fn prompts_show_the_limits_that_are_enforced() {
        let p = plan();
        let rec = draft(&p);
        let limits = TaskLimits {
            timeout: Some(Duration::from_secs(900)),
            budget_tokens: Some(2_000),
            remaining_tokens: Some(5_000),
        };
        let text = task_prompt(&p, &rec, 1, None, None, &limits);
        assert!(text.contains("## Límites de esta ejecución"), "{text}");
        assert!(text.contains("Tarea 2 de 2 del plan"), "{text}");
        assert!(text.contains("Tiempo máximo: 15 minutos"), "{text}");
        assert!(
            text.contains("Presupuesto de tokens para esta tarea: 2000"),
            "{text}"
        );
        assert!(
            text.contains("Quedan 5000 tokens del presupuesto del plan"),
            "{text}"
        );
        assert!(text.contains("deja el trabajo en un estado coherente"), "{text}");
        // "cómo verificarlo" is optional now, not a closing ritual
        assert!(text.contains("si lo comprobaste"), "{text}");
    }

    #[test]
    fn prompts_omit_the_limits_that_are_unknown() {
        let p = plan();
        let rec = draft(&p);
        let text = task_prompt(&p, &rec, 0, None, None, &TaskLimits::default());
        assert!(text.contains("Tarea 1 de 2 del plan"), "{text}");
        assert!(!text.contains("Tiempo máximo"), "{text}");
        assert!(!text.contains("Presupuesto de tokens"), "{text}");
        assert!(!text.contains("Quedan"), "{text}");
    }

    #[test]
    fn retry_arithmetic() {
        assert!(attempts_left(1, 1));
        assert!(!attempts_left(1, 2));
        assert!(attempts_left(3, 3));
        assert!(!attempts_left(0, 1));
    }

    #[test]
    fn scope_falls_back_to_the_profile() {
        let view = ProfileView {
            agent: "codex".into(),
            model: None,
            permission: Permission::AcceptEdits,
            worktree: false,
            write_scope: vec!["src/**".into()],
            checks: vec!["cargo check".into()],
            memory: false,
        };
        let mut task = plan().tasks[1].clone();
        assert_eq!(scope_of(&view, &task), ["src/**"]);
        task.scope = vec!["tests/**".into()];
        assert_eq!(scope_of(&view, &task), ["tests/**"]);
        assert_eq!(checks_of(&view, &task), ["cargo check"]);
        task.checks = vec!["cargo test".into()];
        assert_eq!(checks_of(&view, &task), ["cargo check", "cargo test"]);
    }
}
