//! Running a team: the same task sent to each role (fan-out), a role that changes the code followed by
//! the roles that review its diff, and the merge of the reports.
//!
//! Every role is an ordinary delegated run (`selachi-agent run`, one process per run: policy, limits,
//! worktree, approvals, redaction and the events log are the harness's own). This module only decides
//! **what** runs, **when**, with **which prompt and limits**, and keeps the `team-<id>.json` record the
//! map and `team status` read. It talks to the runs through [`RoleRunner`], so tests drive it with a
//! scripted runner and never start a model.
//!
//! Limits:
//! * a role never has more permission than the caller (`caller_cap`: the calling session and
//!   `[delegation] max_permission`); the run itself checks it again;
//! * at most `min(team.max_concurrent, [delegation] max_concurrent)` roles at once; a role the harness
//!   refuses because other runs fill the slots waits and tries again;
//! * `budget_tokens` of the team is the sum of its roles: each role gets its own budget or a fair share
//!   of the team's, never more than what is left; once spent the remaining roles are skipped;
//! * cancelling the team (the `team-<id>.cancel` marker or [`CallState::cancel`] of the caller) cancels
//!   every running role and starts no other.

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
use crate::run::{Harness, RunRequest};

use super::glob;
use super::record::{Phase, RoleEntry, RoleState, Synthesis, TeamRecord, TeamStatus};
use super::{Mode, ResolvedTeam, Role, Team};

/// Longest report of one role quoted to a reviewer or the synthesis.
pub const MAX_REPORT_CHARS: usize = 12_000;
/// Longest diff given to a reviewer.
pub const MAX_DIFF_CHARS: usize = 60_000;
/// Longest task kept in the record.
pub const MAX_TASK_CHARS: usize = 4_000;
/// How long a role waits for a free slot when other runs fill them.
const SLOT_WAIT: Duration = Duration::from_secs(600);

/// What the engine needs from the world.
pub trait RoleRunner: Sync {
    /// Run one role to the end (blocking). `on_run_id` is told the run id as soon as it exists.
    fn run(&self, spec: &Spec, state: &CallState, on_run_id: &dyn Fn(&str)) -> RunResult;
    /// The diff of a finished run (raw; the engine redacts it).
    fn diff(&self, run_id: &str) -> Result<String, String>;
    /// The files touched in the project (uncommitted changes), project-relative; `None` = unknown.
    fn touched_files(&self, cwd: &Path) -> Option<Vec<String>>;
    fn registry(&self) -> &Registry;
    /// The most permission a role may have: the caller's, and `[delegation] max_permission`.
    fn caller_cap(&self) -> Permission;
    /// `[delegation] max_concurrent`.
    fn max_concurrent(&self) -> usize;
    /// The permission a profile asks for, if it exists.
    fn profile_permission(&self, cwd: &Path, profile: &str) -> Option<Permission>;
}

/// What to run.
#[derive(Debug, Clone, Default)]
pub struct TeamRequest {
    pub task: String,
    pub cwd: PathBuf,
    /// The touched files, when the caller knows them (else the uncommitted changes of the project).
    pub files: Option<Vec<String>>,
    /// Run every role whatever its `when` says.
    pub ignore_when: bool,
    /// `cli`, `mcp` or `app`.
    pub launcher: String,
    pub parent_thread_id: Option<i64>,
    pub parent_tab: Option<String>,
    /// A budget for this run; it can only lower the team's.
    pub budget_tokens: Option<u64>,
}

// ---------------------------------------------------------------------------
// Pure pieces: prompts, specs, budgets
// ---------------------------------------------------------------------------

fn or_default(s: &str, default: &'static str) -> String {
    if s.trim().is_empty() {
        default.to_string()
    } else {
        s.trim().to_string()
    }
}

/// The prompt a role gets: its role and focus, how to report, the task, and `extra` (what a reviewer
/// reviews, what the synthesis merges).
pub fn role_prompt(team: &Team, role: &Role, task: &str, extra: Option<&str>) -> String {
    let mut s = format!(
        "Eres «{}» en el equipo «{}». Respondes desde tu rol; otros roles cubren el resto.\n\n## Tu rol\n{}\n\n## Formato del informe\n{}\n\n## Tarea\n{}\n",
        role.label,
        team.name,
        role.focus.trim(),
        or_default(
            &role.output,
            "Un informe claro en Markdown: hallazgos o cambios, archivos afectados y siguientes pasos."
        ),
        task.trim()
    );
    if let Some(x) = extra.map(str::trim).filter(|x| !x.is_empty()) {
        s.push('\n');
        s.push_str(x);
        s.push('\n');
    }
    s
}

/// What a reviewer reviews: the executor's report and its diff.
pub fn review_extra(
    executor: &RoleEntry,
    diff: Option<&str>,
    diff_problem: Option<&str>,
    worktree: Option<&str>,
) -> String {
    let mut s = format!("## Cambio que revisas (hecho por «{}»)\n", executor.label);
    if let Some(w) = worktree {
        s.push_str(&format!("Worktree con el cambio: {w}\n"));
    }
    if !executor.files_changed.is_empty() {
        s.push_str(&format!(
            "Archivos cambiados: {}\n",
            executor.files_changed.join(", ")
        ));
    }
    if let Some(r) = executor.summary.as_deref().filter(|r| !r.trim().is_empty()) {
        s.push_str(&format!(
            "\n### Informe del ejecutor\n{}\n",
            cap_chars(r.trim(), MAX_REPORT_CHARS)
        ));
    }
    match (diff, diff_problem) {
        (Some(d), _) if !d.trim().is_empty() => {
            let shown = cap_chars(&store::redact(d).text, MAX_DIFF_CHARS);
            s.push_str(&format!("\n### Diff\n```diff\n{}\n```\n", shown.trim_end()));
        }
        (_, Some(p)) => s.push_str(&format!("\n(No hay diff disponible: {p}.)\n")),
        _ => s.push_str("\n(El ejecutor no dejó cambios en el diff.)\n"),
    }
    s.push_str(
        "\nRevisa este cambio desde tu rol: no lo reescribas, informa de lo que encuentres.",
    );
    s
}

/// The reports a synthesis merges: `(label, state, report or reason)`.
pub fn synthesis_prompt(team_name: &str, task: &str, entries: &[&RoleEntry]) -> String {
    let mut s = format!(
        "Junta en un solo informe lo que dijeron los roles del equipo «{team_name}» sobre esta tarea.\n\n## Tarea original\n{}\n\n## Informes de los roles\n",
        task.trim()
    );
    let mut missing: Vec<String> = Vec::new();
    for e in entries {
        if e.state.is_ok() && e.summary.as_deref().is_some_and(|x| !x.trim().is_empty()) {
            s.push_str(&format!(
                "\n### {} ({})\n{}\n",
                e.label,
                e.phase.as_str(),
                cap_chars(e.summary.as_deref().unwrap_or("").trim(), MAX_REPORT_CHARS)
            ));
            if !e.files_changed.is_empty() {
                s.push_str(&format!(
                    "Archivos cambiados: {}\n",
                    e.files_changed.join(", ")
                ));
            }
        } else {
            missing.push(format!(
                "{} ({}{})",
                e.label,
                e.state.as_str(),
                e.reason
                    .as_deref()
                    .map(|r| format!(": {}", cap_chars(r, 200)))
                    .unwrap_or_default()
            ));
        }
    }
    if !missing.is_empty() {
        s.push_str(&format!("\n## Roles sin informe\n{}\n", missing.join("\n")));
    }
    s.push_str(
        "\n## Qué entregar\n\
1. **Conflictos**: dónde los informes se contradicen o se pisan, quién dice qué y qué postura es la más sólida.\n\
2. **Prioridades**: los hallazgos sin duplicados, ordenados por severidad e impacto.\n\
3. **Qué aplicar**: la lista concreta y ordenada de cambios a hacer, y lo que se descarta y por qué.\n\
No inventes hallazgos que ningún rol haya reportado.",
    );
    s
}

/// The tokens a role may use, or `Err` when the team's budget is spent. `used` are the tokens of the
/// roles that finished, `reserved` the caps of the ones running, `planned` how many roles will run.
pub fn allocate_budget(
    team_budget: Option<u64>,
    used: u64,
    reserved: u64,
    planned: usize,
    role_budget: Option<u64>,
) -> Result<Option<u64>, String> {
    let Some(total) = team_budget else {
        return Ok(role_budget);
    };
    let available = total.saturating_sub(used.saturating_add(reserved));
    if available == 0 {
        return Err(format!(
            "the team's token budget is spent ({used} of {total} billable tokens used{})",
            if reserved > 0 {
                format!(", {reserved} reserved by roles still running")
            } else {
                String::new()
            }
        ));
    }
    let share = total.div_ceil(planned.max(1) as u64);
    Ok(Some(role_budget.unwrap_or(share).min(available)))
}

/// The run of one role as a [`Spec`].
pub struct SpecInput<'a> {
    pub team: &'a Team,
    pub role: &'a Role,
    pub prompt: String,
    pub cwd: &'a Path,
    pub cap: Permission,
    /// The permission the role's profile asks for (when it has one that exists).
    pub profile_permission: Option<Permission>,
    pub budget_tokens: Option<u64>,
}

/// The effective permission of a role: its own, else its profile's, else read-only, never above `cap`.
pub fn role_permission(
    role: &Role,
    profile_permission: Option<Permission>,
    cap: Permission,
) -> Permission {
    role.permission
        .or(profile_permission)
        .unwrap_or(Permission::ReadOnly)
        .min(cap)
}

/// A role that can change files (it needs its own worktree).
pub fn is_editing(role: &Role, profile_permission: Option<Permission>, cap: Permission) -> bool {
    role_permission(role, profile_permission, cap) >= Permission::Ask
}

pub fn role_spec(i: &SpecInput<'_>) -> Spec {
    let perm = role_permission(i.role, i.profile_permission, i.cap);
    let permission = match (i.role.permission, &i.role.profile) {
        // its own permission, never above the caller's
        (Some(p), _) => Some(p.min(i.cap).as_str().to_string()),
        // the profile's applies (the run lowers it to the caller's)
        (None, Some(_)) => None,
        (None, None) => Some(Permission::ReadOnly.as_str().to_string()),
    };
    Spec {
        agent: i.role.agent.clone(),
        profile: i.role.profile.clone(),
        prompt: i.prompt.clone(),
        cwd: i.cwd.to_path_buf(),
        model: i.role.model.clone(),
        effort: i.role.effort.clone(),
        wait_for_background: None,
        permission,
        // an editing role always works in its own worktree: two roles never write the same tree
        worktree: perm >= Permission::Ask,
        timeout_s: i.role.timeout.map(|d| d.as_secs()),
        budget_tokens: match (i.role.budget_tokens, i.budget_tokens) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        },
        approvals: i.role.approvals,
        allowed_commands: i.role.allowed_commands.clone(),
        background: false,
        continue_from: None,
        cancel_previous: false,
    }
}

/// A [`Spec`] as the request the harness prepares (the editor's dry run, `team dry-run`).
pub fn spec_to_request(spec: &Spec) -> RunRequest {
    let mut req = RunRequest::new(
        spec.agent.clone().unwrap_or_default(),
        spec.prompt.clone(),
        spec.cwd.clone(),
    );
    req.profile = spec.profile.clone();
    req.model = spec.model.clone();
    req.effort = spec.effort.clone();
    if let Some(p) = spec.permission.as_deref().and_then(Permission::parse) {
        req.permission = p;
        req.permission_explicit = true;
    }
    req.worktree = spec.worktree;
    req.timeout = spec.timeout_s.map(Duration::from_secs);
    req.budget_tokens = spec.budget_tokens;
    req.approvals = spec.approvals;
    req.allowed_commands = spec.allowed_commands.clone();
    req
}

fn state_of(s: RunStatus) -> RoleState {
    match s {
        RunStatus::Running => RoleState::Running,
        RunStatus::Done => RoleState::Done,
        RunStatus::Error => RoleState::Error,
        RunStatus::Cancelled => RoleState::Cancelled,
        RunStatus::TimedOut => RoleState::TimedOut,
        RunStatus::BudgetExceeded => RoleState::BudgetExceeded,
        RunStatus::Interrupted => RoleState::Error,
        RunStatus::Refused => RoleState::Refused,
    }
}

fn ms_of(t: std::time::SystemTime) -> Option<i64> {
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

/// The skeleton entries of a run: every role, then the synthesis role if there is one.
pub fn plan_entries(team: &ResolvedTeam) -> Vec<RoleEntry> {
    let exec = team.executor().map(|r| r.name.clone());
    let mut out: Vec<RoleEntry> = Vec::new();
    // in review mode the executor is first
    let ordered: Vec<&Role> = match &exec {
        Some(e) => team
            .roles
            .iter()
            .filter(|r| r.name == *e)
            .chain(team.roles.iter().filter(|r| r.name != *e))
            .collect(),
        None => team.roles.iter().collect(),
    };
    for r in ordered {
        let phase = match (&exec, team.team.mode) {
            (Some(e), Mode::Review) if r.name == *e => Phase::Executor,
            (Some(_), Mode::Review) => Phase::Review,
            _ => Phase::Role,
        };
        out.push(RoleEntry::new(&r.name, &r.label, phase));
    }
    if let Some(s) = &team.synthesizer {
        out.push(RoleEntry::new(&s.name, &s.label, Phase::Synthesis));
    }
    out
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

struct Job<'a> {
    idx: usize,
    role: &'a Role,
    prompt: String,
}

struct Shared<'a> {
    runner: &'a dyn RoleRunner,
    team: &'a ResolvedTeam,
    cwd: &'a Path,
    cap: Permission,
    planned: usize,
    rec: Mutex<TeamRecord>,
    live: Mutex<HashMap<usize, Arc<CallState>>>,
    reserved: Mutex<HashMap<usize, u64>>,
    cancelled: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared<'_> {
    fn save(&self, rec: &TeamRecord) {
        if let Err(e) = self.runner.registry().save_team(rec) {
            log::warn!("agent_harness: cannot write the team record: {e}");
        }
    }

    fn update(&self, f: impl FnOnce(&mut TeamRecord)) {
        let mut rec = lock(&self.rec);
        f(&mut rec);
        self.save(&rec);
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

    fn finish_entry(&self, idx: usize, state: RoleState, reason: Option<String>) {
        self.update(|r| {
            let e = &mut r.entries[idx];
            e.state = state;
            e.reason = reason;
            e.finished_ms = Some(chat_core::now_ms());
        });
    }

    /// Run one role. Never panics; every outcome ends in the entry.
    fn run_role(&self, job: &Job<'_>) {
        let idx = job.idx;
        if self.is_cancelled() {
            self.finish_entry(
                idx,
                RoleState::Cancelled,
                Some("the team was cancelled before this role started".into()),
            );
            return;
        }
        // the budget: the check and the reservation are one step
        let budget = {
            let rec = lock(&self.rec);
            let mut reserved = lock(&self.reserved);
            let used = rec.billable_tokens();
            let held: u64 = reserved.values().sum();
            match allocate_budget(
                rec.budget_tokens,
                used,
                held,
                self.planned,
                job.role.budget_tokens,
            ) {
                Ok(b) => {
                    reserved.insert(idx, b.unwrap_or(0));
                    b
                }
                Err(why) => {
                    drop(reserved);
                    drop(rec);
                    self.finish_entry(idx, RoleState::Skipped, Some(why));
                    return;
                }
            }
        };
        let profile_permission = job
            .role
            .profile
            .as_deref()
            .and_then(|p| self.runner.profile_permission(self.cwd, p));
        let spec = role_spec(&SpecInput {
            team: &self.team.team,
            role: job.role,
            prompt: job.prompt.clone(),
            cwd: self.cwd,
            cap: self.cap,
            profile_permission,
            budget_tokens: budget,
        });
        self.update(|r| {
            let e = &mut r.entries[idx];
            e.state = RoleState::Running;
            e.started_ms = Some(chat_core::now_ms());
            e.budget_tokens = budget;
            e.agent = spec.agent.clone();
            e.permission = spec.permission.clone();
        });
        let state = Arc::new(CallState::default());
        lock(&self.live).insert(idx, state.clone());
        if self.is_cancelled() {
            state.cancel();
        }
        let on_id = |id: &str| {
            self.update(|r| r.entries[idx].run_id = Some(id.to_string()));
        };
        let wait_start = Instant::now();
        let result = loop {
            let res = self.runner.run(&spec, &state, &on_id);
            let busy =
                res.status == RunStatus::Refused && res.code == Some(RefusalCode::Concurrency);
            if busy && !self.is_cancelled() && wait_start.elapsed() < SLOT_WAIT {
                // other runs fill the slots: wait for one, then try again
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until && !self.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
            break res;
        };
        lock(&self.live).remove(&idx);
        lock(&self.reserved).remove(&idx);
        self.update(|r| {
            let e = &mut r.entries[idx];
            e.state = state_of(result.status);
            if result.run_id.is_some() {
                e.run_id = result.run_id.clone();
            }
            e.reason = result.reason.clone();
            e.summary = Some(result.summary.clone()).filter(|s| !s.trim().is_empty());
            e.files_changed = result.files_changed.clone();
            e.billable_tokens = result.usage.billable;
            e.cost_usd = result.cost.usd;
            e.worktree_path = result.worktree_path.clone();
            if let Some(p) = &result.permission {
                e.permission = Some(p.clone());
            }
            if let Some(a) = &result.agent {
                e.agent = Some(a.clone());
            }
            if let Some(m) = &result.model {
                e.model = Some(m.clone());
            }
            e.finished_ms = Some(chat_core::now_ms());
            r.tokens_used = r.billable_tokens();
        });
    }

    /// Run `jobs` at most `limit` at a time.
    fn run_batch(&self, jobs: Vec<Job<'_>>, limit: usize) {
        if jobs.is_empty() {
            return;
        }
        let n = limit.max(1).min(jobs.len());
        let queue: Mutex<VecDeque<Job<'_>>> = Mutex::new(jobs.into());
        std::thread::scope(|sc| {
            for _ in 0..n {
                sc.spawn(|| loop {
                    let Some(job) = lock(&queue).pop_front() else {
                        break;
                    };
                    self.run_role(&job);
                });
            }
        });
    }
}

fn entry_index(entries: &[RoleEntry], role: &str) -> Option<usize> {
    entries.iter().position(|e| e.role == role)
}

/// Does `role` run, given the touched files? `Err` carries the reason it is skipped.
fn when_allows(
    role: &Role,
    touched: Option<&[String]>,
    ignore: bool,
) -> Result<Option<String>, String> {
    if role.when.is_empty() || ignore {
        return Ok(None);
    }
    match touched {
        None => Ok(Some(format!(
            "`when` of {:?} could not be checked (the touched files are unknown), so it runs",
            role.label
        ))),
        Some(files) => {
            let hit = glob::matching(&role.when, files);
            if hit.is_empty() {
                Err(format!(
                    "none of the touched files matches when = [{}]{}",
                    role.when.join(", "),
                    if files.is_empty() {
                        " (no file is touched: pass --files or --all to run it anyway)"
                    } else {
                        ""
                    }
                ))
            } else {
                Ok(None)
            }
        }
    }
}

/// Run a team to the end (blocking) and return its final record. `on_team_id` is told the team run
/// id as soon as the record exists. The record is saved after every change.
pub fn run_team(
    runner: &dyn RoleRunner,
    team: &ResolvedTeam,
    req: &TeamRequest,
    on_team_id: &dyn Fn(&str),
) -> TeamRecord {
    let registry = runner.registry();
    let id = registry.new_team_run_id();
    let started_ms = chat_core::now_ms();
    let pid = std::process::id();
    let budget = match (team.team.budget_tokens, req.budget_tokens) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let conc = team
        .team
        .max_concurrent
        .min(runner.max_concurrent().max(1))
        .max(1);
    let task = store::redact(&req.task).text;
    let entries = plan_entries(team);
    let planned = entries.len();
    let rec = TeamRecord {
        team_run_id: id.clone(),
        team: team.team.name.clone(),
        mode: team.team.mode.as_str().to_string(),
        task: cap_chars(&task, MAX_TASK_CHARS),
        project_root: req.cwd.clone(),
        parent_thread_id: req.parent_thread_id,
        parent_tab: req.parent_tab.clone(),
        launcher: Some(req.launcher.clone()).filter(|l| !l.is_empty()),
        started_ms,
        finished_ms: None,
        status: TeamStatus::Running,
        runner_pid: pid,
        runner_start_ms: proc_svc::start_time_of(pid).and_then(ms_of),
        budget_tokens: budget,
        tokens_used: 0,
        max_concurrent: conc,
        entries,
        synthesis: None,
        notes: Vec::new(),
    };
    registry.clear_team_cancel(&id);
    let shared = Shared {
        runner,
        team,
        cwd: &req.cwd,
        cap: runner.caller_cap(),
        planned,
        rec: Mutex::new(rec),
        live: Mutex::new(HashMap::new()),
        reserved: Mutex::new(HashMap::new()),
        cancelled: AtomicBool::new(false),
    };
    shared.update(|_| {});
    on_team_id(&id);

    let finished = AtomicBool::new(false);
    std::thread::scope(|sc| {
        // the cancel marker: polled only while the team runs
        sc.spawn(|| {
            while !finished.load(Ordering::SeqCst) {
                if !shared.is_cancelled() && runner.registry().team_cancel_requested(&id) {
                    shared.cancel_all();
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        drive(&shared, team, req, &task, conc);
        finished.store(true, Ordering::SeqCst);
    });

    let mut rec = lock(&shared.rec).clone();
    let cancelled = shared.is_cancelled();
    rec.status = rec.final_status(cancelled);
    rec.finished_ms = Some(chat_core::now_ms());
    rec.tokens_used = rec.billable_tokens();
    if cancelled {
        for e in &mut rec.entries {
            if !e.state.is_final() {
                e.state = RoleState::Cancelled;
            }
        }
    }
    runner.registry().clear_team_cancel(&id);
    if let Err(e) = runner.registry().save_team(&rec) {
        log::warn!("agent_harness: cannot write the final team record: {e}");
    }
    rec
}

fn skip_pending(shared: &Shared<'_>, idxs: &[usize], state: RoleState, why: &str) {
    for &i in idxs {
        let pending = lock(&shared.rec).entries[i].state == RoleState::Pending;
        if pending {
            shared.finish_entry(i, state, Some(why.to_string()));
        }
    }
}

fn drive(shared: &Shared<'_>, team: &ResolvedTeam, req: &TeamRequest, task: &str, conc: usize) {
    let needs_files = team.roles.iter().any(|r| !r.when.is_empty()) && !req.ignore_when;
    let touched: Option<Vec<String>> = if needs_files {
        req.files
            .clone()
            .or_else(|| shared.runner.touched_files(&req.cwd))
    } else {
        None
    };
    if needs_files && touched.is_none() {
        shared.update(|r| {
            r.notes.push(
                "the touched files are unknown (not a git repository?): roles with `when` run anyway"
                    .into(),
            )
        });
    }
    let entries_snapshot = lock(&shared.rec).entries.clone();
    // the entries were planned from these roles, so a miss is an internal error: it fails the entry
    let role_of = |name: &str| -> Option<&Role> {
        team.roles
            .iter()
            .chain(team.synthesizer.iter())
            .find(|r| r.name == name)
    };

    // ---- phase 1: the roles (broadcast) or the executor (review) ----
    let first: Vec<usize> = entries_snapshot
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e.phase, Phase::Role | Phase::Executor))
        .map(|(i, _)| i)
        .collect();
    let mut jobs: Vec<Job<'_>> = Vec::new();
    for &i in &first {
        let e = &entries_snapshot[i];
        let Some(role) = role_of(&e.role) else {
            shared.finish_entry(
                i,
                RoleState::Error,
                Some("internal error: the role is not in the team".into()),
            );
            continue;
        };
        // the executor always runs; the others obey `when`
        let verdict = if e.phase == Phase::Executor {
            Ok(None)
        } else {
            when_allows(role, touched.as_deref(), req.ignore_when)
        };
        match verdict {
            Ok(note) => {
                if let Some(n) = note {
                    shared.update(|r| r.notes.push(n));
                }
                jobs.push(Job {
                    idx: i,
                    role,
                    prompt: role_prompt(&team.team, role, task, None),
                });
            }
            Err(why) => shared.finish_entry(i, RoleState::Skipped, Some(why)),
        }
    }
    shared.run_batch(jobs, conc);

    // ---- phase 2 (review): the reviewers get the executor's diff ----
    let review: Vec<usize> = entries_snapshot
        .iter()
        .enumerate()
        .filter(|(_, e)| e.phase == Phase::Review)
        .map(|(i, _)| i)
        .collect();
    if !review.is_empty() {
        let Some(exec_i) = entries_snapshot
            .iter()
            .position(|e| e.phase == Phase::Executor)
        else {
            skip_pending(
                shared,
                &review,
                RoleState::Skipped,
                "the team has no executor, so there is nothing to review",
            );
            return;
        };
        let exec = lock(&shared.rec).entries[exec_i].clone();
        if shared.is_cancelled() {
            skip_pending(
                shared,
                &review,
                RoleState::Cancelled,
                "the team was cancelled",
            );
        } else if !exec.state.is_ok() {
            skip_pending(
                shared,
                &review,
                RoleState::Skipped,
                &format!(
                    "the executor «{}» did not finish ({}), so there is nothing to review",
                    exec.label,
                    exec.state.as_str()
                ),
            );
        } else if exec.files_changed.is_empty() {
            skip_pending(
                shared,
                &review,
                RoleState::Skipped,
                &format!(
                    "the executor «{}» changed no files, so there is nothing to review",
                    exec.label
                ),
            );
        } else {
            let (diff, problem) = match exec.run_id.as_deref() {
                Some(rid) => match shared.runner.diff(rid) {
                    Ok(d) => (Some(d), None),
                    Err(e) => (None, Some(e)),
                },
                None => (None, Some("the executor has no run".to_string())),
            };
            if let Some(p) = &problem {
                shared.update(|r| {
                    r.notes
                        .push(format!("the executor's diff is unavailable: {p}"))
                });
            }
            let extra = review_extra(
                &exec,
                diff.as_deref(),
                problem.as_deref(),
                exec.worktree_path.as_deref(),
            );
            let mut jobs: Vec<Job<'_>> = Vec::new();
            for &i in &review {
                let Some(role) = role_of(&entries_snapshot[i].role) else {
                    shared.finish_entry(
                        i,
                        RoleState::Error,
                        Some("internal error: the role is not in the team".into()),
                    );
                    continue;
                };
                match when_allows(role, Some(exec.files_changed.as_slice()), req.ignore_when) {
                    Ok(_) => jobs.push(Job {
                        idx: i,
                        role,
                        prompt: role_prompt(&team.team, role, task, Some(&extra)),
                    }),
                    Err(why) => shared.finish_entry(
                        i,
                        RoleState::Skipped,
                        Some(why.replace("the touched files", "the files the executor changed")),
                    ),
                }
            }
            shared.run_batch(jobs, conc);
        }
    }

    // ---- phase 3: the synthesis ----
    let wants_synthesis = team.synthesizer.is_some() || team.team.mode == Mode::Synthesis;
    if !wants_synthesis {
        return;
    }
    let all = lock(&shared.rec).entries.clone();
    let reports: Vec<&RoleEntry> = all.iter().filter(|e| e.phase != Phase::Synthesis).collect();
    let any_ok = reports.iter().any(|e| e.state.is_ok());
    let synth_i = entry_index(
        &all,
        team.synthesizer
            .as_ref()
            .map(|s| s.name.as_str())
            .unwrap_or(""),
    );
    if shared.is_cancelled() {
        if let Some(i) = synth_i {
            skip_pending(shared, &[i], RoleState::Cancelled, "the team was cancelled");
        }
        return;
    }
    if !any_ok {
        if let Some(i) = synth_i {
            skip_pending(
                shared,
                &[i],
                RoleState::Skipped,
                "no role produced a report to merge",
            );
        }
        shared.update(|r| {
            r.notes
                .push("no role produced a report, so there is nothing to merge".into())
        });
        return;
    }
    let merged = synthesis_prompt(&team.team.name, task, &reports);
    match (&team.synthesizer, synth_i) {
        (Some(role), Some(i)) => {
            shared.run_batch(
                vec![Job {
                    idx: i,
                    role,
                    prompt: role_prompt(&team.team, role, task, Some(&merged)),
                }],
                1,
            );
            let e = lock(&shared.rec).entries[i].clone();
            shared.update(|r| {
                r.synthesis = Some(Synthesis {
                    by: role.name.clone(),
                    report: e.summary.clone().filter(|_| e.state.is_ok()),
                    prompt: None,
                })
            });
        }
        _ => shared.update(|r| {
            r.synthesis = Some(Synthesis {
                by: "orchestrator".into(),
                report: None,
                prompt: Some(merged.clone()),
            })
        }),
    }
}

/// Everything `team dry-run` and the editor's dry run show without running anything: the spec of each
/// role (review reviewers and the synthesis get a placeholder where the executor's diff and the
/// reports will go).
pub fn dry_specs(
    runner: &dyn RoleRunner,
    team: &ResolvedTeam,
    req: &TeamRequest,
) -> Vec<(RoleEntry, Spec)> {
    let cap = runner.caller_cap();
    let entries = plan_entries(team);
    let planned = entries.len();
    let budget = match (team.team.budget_tokens, req.budget_tokens) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    entries
        .into_iter()
        .filter_map(|mut e| {
            let role = team
                .roles
                .iter()
                .chain(team.synthesizer.iter())
                .find(|r| r.name == e.role)?;
            let extra = match e.phase {
                Phase::Review => Some(
                    "## Cambio que revisas\n(aquí irán el informe del ejecutor y su diff cuando termine)".to_string(),
                ),
                Phase::Synthesis => Some(
                    "## Informes de los roles\n(aquí irán los informes de los demás roles cuando terminen)".to_string(),
                ),
                _ => None,
            };
            let profile_permission = role
                .profile
                .as_deref()
                .and_then(|p| runner.profile_permission(&req.cwd, p));
            let role_budget = allocate_budget(budget, 0, 0, planned, role.budget_tokens)
                .ok()
                .flatten();
            let spec = role_spec(&SpecInput {
                team: &team.team,
                role,
                prompt: role_prompt(&team.team, role, &req.task, extra.as_deref()),
                cwd: &req.cwd,
                cap,
                profile_permission,
                budget_tokens: role_budget,
            });
            e.budget_tokens = spec.budget_tokens;
            e.permission = spec.permission.clone();
            e.agent = spec.agent.clone();
            Some((e, spec))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The real runner
// ---------------------------------------------------------------------------

/// Runs roles as `selachi-agent run` child processes (one per role: each gets the environment of its
/// own run, so it cannot escalate when it delegates in turn).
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

impl RoleRunner for ProcessRunner {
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

    fn diff(&self, run_id: &str) -> Result<String, String> {
        self.harness()?.diff(run_id)
    }

    fn touched_files(&self, cwd: &Path) -> Option<Vec<String>> {
        let repo = git_svc::Repo::discover(cwd).ok()??;
        let st = repo.status().ok()?;
        let mut files: Vec<String> = Vec::new();
        let mut add = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if !files.contains(&s) {
                files.push(s);
            }
        };
        for c in st.staged.iter().chain(st.unstaged.iter()) {
            add(&c.path);
        }
        for p in st.untracked.iter().chain(st.conflicted.iter()) {
            add(p);
        }
        Some(files)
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

    fn profile_permission(&self, cwd: &Path, profile: &str) -> Option<Permission> {
        let h = self.harness().ok()?;
        h.library(Some(cwd))
            .find(profile)
            .ok()
            .and_then(|p| p.permission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::teams::Scope;
    use std::sync::atomic::AtomicUsize;

    fn role(name: &str, extra: &str) -> Role {
        Role::from_toml(
            &format!(
                "name=\"{name}\"\nrole=\"{}\"\nfocus=\"focus of {name}\"\nagent=\"codex\"\n{extra}",
                name.to_uppercase()
            ),
            Path::new("C:/x/r.toml"),
            Scope::Global,
        )
        .unwrap()
    }

    fn team_of(mode: &str, extra: &str, roles: Vec<Role>, synth: Option<Role>) -> ResolvedTeam {
        let names: Vec<String> = roles.iter().map(|r| format!("\"{}\"", r.name)).collect();
        let synth_line = synth
            .as_ref()
            .map(|s| format!("synthesizer=\"{}\"\n", s.name))
            .unwrap_or_default();
        let team = Team::from_toml(
            &format!(
                "name=\"Eq\"\nmode=\"{mode}\"\nroles=[{}]\n{synth_line}{extra}",
                names.join(",")
            ),
            Path::new("C:/x/t.toml"),
            Scope::Global,
        )
        .unwrap();
        ResolvedTeam {
            team,
            roles,
            synthesizer: synth,
        }
    }

    /// What a scripted role answers: status, report, files changed, billable tokens, delay in ms.
    type Answer = (RunStatus, String, Vec<String>, u64, u64);
    type ScriptFn = dyn Fn(&Spec) -> Answer + Send + Sync;

    /// A runner that answers from a script, records what it was asked and how many ran at once.
    struct Scripted {
        reg: Registry,
        _dir: tempfile::TempDir,
        cap: Permission,
        conc: usize,
        touched: Option<Vec<String>>,
        /// role marker (in the prompt) -> (status, summary, files, billable tokens, delay ms)
        script: Box<ScriptFn>,
        seen: Mutex<Vec<Spec>>,
        now: AtomicUsize,
        peak: AtomicUsize,
        next_id: AtomicUsize,
        diff: Result<String, String>,
    }

    impl Scripted {
        fn new(
            script: impl Fn(&Spec) -> (RunStatus, String, Vec<String>, u64, u64) + Send + Sync + 'static,
        ) -> Scripted {
            let dir = tempfile::tempdir().unwrap();
            Scripted {
                reg: Registry::new(dir.path()),
                _dir: dir,
                cap: Permission::AcceptEdits,
                conc: 8,
                touched: Some(Vec::new()),
                script: Box::new(script),
                seen: Mutex::new(Vec::new()),
                now: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
                next_id: AtomicUsize::new(100),
                diff: Ok("diff --git a/a.rs b/a.rs\n+nuevo\n".into()),
            }
        }
        fn prompts(&self) -> Vec<String> {
            lock(&self.seen).iter().map(|s| s.prompt.clone()).collect()
        }
        fn spec_for(&self, who: &str) -> Spec {
            lock(&self.seen)
                .iter()
                .find(|s| s.prompt.contains(&format!("Eres «{}»", who.to_uppercase())))
                .cloned()
                .unwrap_or_else(|| panic!("no run of {who}: {:?}", self.prompts()))
        }
    }

    impl RoleRunner for Scripted {
        fn run(&self, spec: &Spec, state: &CallState, on_run_id: &dyn Fn(&str)) -> RunResult {
            let n = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(n, Ordering::SeqCst);
            lock(&self.seen).push(spec.clone());
            let id = self.next_id.fetch_add(1, Ordering::SeqCst).to_string();
            on_run_id(&id);
            let (status, summary, files, tokens, delay) = (self.script)(spec);
            let mut waited = 0;
            let mut status = status;
            while waited < delay {
                if state.is_cancelled() {
                    status = RunStatus::Cancelled;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
                waited += 10;
            }
            self.now.fetch_sub(1, Ordering::SeqCst);
            let mut r = RunResult::empty(status);
            r.run_id = Some(id);
            r.summary = summary;
            r.files_changed = files;
            r.usage = crate::output::UsageOut::new(tokens, 0, 0, 0);
            r.reason = (status != RunStatus::Done).then(|| format!("it ended {}", status.as_str()));
            r
        }
        fn diff(&self, _id: &str) -> Result<String, String> {
            self.diff.clone()
        }
        fn touched_files(&self, _cwd: &Path) -> Option<Vec<String>> {
            self.touched.clone()
        }
        fn registry(&self) -> &Registry {
            &self.reg
        }
        fn caller_cap(&self) -> Permission {
            self.cap
        }
        fn max_concurrent(&self) -> usize {
            self.conc
        }
        fn profile_permission(&self, _cwd: &Path, _p: &str) -> Option<Permission> {
            None
        }
    }

    fn request(task: &str) -> TeamRequest {
        TeamRequest {
            task: task.into(),
            cwd: PathBuf::from("C:/proj"),
            launcher: "cli".into(),
            ..TeamRequest::default()
        }
    }

    fn ok(summary: &str) -> (RunStatus, String, Vec<String>, u64, u64) {
        (RunStatus::Done, summary.into(), Vec::new(), 10, 0)
    }

    #[test]
    fn fan_out_sends_the_task_to_every_role_in_parallel_under_the_limit() {
        let r = Scripted::new(|s| {
            (
                RunStatus::Done,
                format!("report {}", s.prompt.len() % 7),
                Vec::new(),
                5,
                120,
            )
        });
        let team = team_of(
            "broadcast",
            "max_concurrent=2\n",
            vec![role("a", ""), role("b", ""), role("c", ""), role("d", "")],
            None,
        );
        let rec = run_team(&r, &team, &request("revisa auth"), &|_| {});
        assert_eq!(rec.status, TeamStatus::Done);
        assert_eq!(rec.entries.len(), 4);
        assert!(rec
            .entries
            .iter()
            .all(|e| e.state == RoleState::Done && e.run_id.is_some()));
        // every role got the task, from its own point of view
        for p in r.prompts() {
            assert!(p.contains("revisa auth") && p.contains("## Tu rol"), "{p}");
        }
        assert!(r.spec_for("c").prompt.contains("focus of c"));
        let peak = r.peak.load(Ordering::SeqCst);
        assert_eq!(peak, 2, "max_concurrent = 2 with 4 roles");
        // the record on disk is the final one
        let disk = r.reg.load_team(&rec.team_run_id).unwrap();
        assert_eq!(disk.status, TeamStatus::Done);
        assert_eq!(disk.tokens_used, 20);
        assert!(rec.synthesis.is_none());
        // [delegation] max_concurrent also limits it
        let mut r2 = Scripted::new(|_| (RunStatus::Done, "x".into(), Vec::new(), 1, 80));
        r2.conc = 1;
        run_team(&r2, &team, &request("t"), &|_| {});
        assert_eq!(r2.peak.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn permissions_never_exceed_the_caller_and_editing_roles_get_a_worktree() {
        let mut r = Scripted::new(|_| ok("x"));
        r.cap = Permission::ReadOnly;
        let team = team_of(
            "broadcast",
            "",
            vec![
                role("edit", "permission=\"accept-edits\"\n"),
                role("read", "permission=\"read-only\"\n"),
                role("plain", ""),
            ],
            None,
        );
        run_team(&r, &team, &request("t"), &|_| {});
        for who in ["edit", "read", "plain"] {
            let s = r.spec_for(who);
            assert_eq!(s.permission.as_deref(), Some("read-only"), "{who}");
            assert!(
                !s.worktree,
                "{who} cannot edit when the caller is read-only"
            );
        }
        // with a caller that may edit, the editing role gets its own worktree and the others not
        let r = Scripted::new(|_| ok("x"));
        run_team(&r, &team, &request("t"), &|_| {});
        assert_eq!(
            r.spec_for("edit").permission.as_deref(),
            Some("accept-edits")
        );
        assert!(r.spec_for("edit").worktree);
        assert!(!r.spec_for("read").worktree);
        assert!(!r.spec_for("plain").worktree);
        // a role with a profile and no permission of its own leaves it to the profile
        let with_profile = team_of(
            "broadcast",
            "",
            vec![Role::from_toml(
                "name=\"p\"\nrole=\"P\"\nfocus=\"f\"\nprofile=\"Tests\"\n",
                Path::new("x.toml"),
                Scope::Global,
            )
            .unwrap()],
            None,
        );
        let r = Scripted::new(|_| ok("x"));
        run_team(&r, &with_profile, &request("t"), &|_| {});
        let s = lock(&r.seen)[0].clone();
        assert_eq!(
            (s.permission, s.profile.as_deref(), s.agent),
            (None, Some("Tests"), None)
        );
    }

    #[test]
    fn review_mode_runs_the_executor_first_and_the_reviewers_get_its_diff() {
        let order = Arc::new(Mutex::new(Vec::<String>::new()));
        let o = order.clone();
        let r = Scripted::new(move |s| {
            let who = s
                .prompt
                .split('«')
                .nth(1)
                .and_then(|x| x.split('»').next())
                .unwrap_or("?")
                .to_string();
            lock(&o).push(who.clone());
            if who == "EXEC" {
                (
                    RunStatus::Done,
                    "cambié a.rs".into(),
                    vec!["a.rs".into()],
                    7,
                    60,
                )
            } else {
                (
                    RunStatus::Done,
                    format!("revisión de {who}"),
                    Vec::new(),
                    3,
                    0,
                )
            }
        });
        let team = team_of(
            "review",
            "executor=\"exec\"\n",
            vec![
                role("rev1", ""),
                role("exec", "permission=\"accept-edits\"\n"),
                role("rev2", ""),
            ],
            None,
        );
        let rec = run_team(&r, &team, &request("arregla el bug"), &|_| {});
        assert_eq!(rec.status, TeamStatus::Done);
        let seen = lock(&order).clone();
        assert_eq!(
            seen[0], "EXEC",
            "the executor runs before any reviewer: {seen:?}"
        );
        assert_eq!(seen.len(), 3);
        // the executor does not get a diff; the reviewers do, with its report
        assert!(!r.spec_for("exec").prompt.contains("```diff"));
        for who in ["rev1", "rev2"] {
            let p = r.spec_for(who).prompt;
            assert!(p.contains("```diff") && p.contains("+nuevo"), "{who}: {p}");
            assert!(
                p.contains("cambié a.rs") && p.contains("hecho por «EXEC»"),
                "{p}"
            );
            assert!(p.contains("arregla el bug"));
            assert!(!r.spec_for(who).worktree);
        }
        assert!(r.spec_for("exec").worktree);
        assert_eq!(rec.entries[0].phase, Phase::Executor);
        assert_eq!(rec.entries[1].phase, Phase::Review);
    }

    #[test]
    fn review_without_a_finished_executor_or_changes_skips_the_reviewers() {
        let team = team_of(
            "review",
            "executor=\"exec\"\n",
            vec![
                role("exec", "permission=\"accept-edits\"\n"),
                role("rev", ""),
            ],
            None,
        );
        // the executor fails
        let r = Scripted::new(|s| {
            if s.prompt.starts_with("Eres «EXEC»") {
                (RunStatus::Error, "boom".into(), Vec::new(), 1, 0)
            } else {
                ok("x")
            }
        });
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert_eq!(rec.entries[1].state, RoleState::Skipped);
        assert!(rec.entries[1]
            .reason
            .as_deref()
            .unwrap()
            .contains("did not finish"));
        assert_eq!(rec.status, TeamStatus::Error);
        assert_eq!(r.prompts().len(), 1);
        // the executor changes nothing
        let r = Scripted::new(|_| ok("nada que cambiar"));
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(rec.entries[1]
            .reason
            .as_deref()
            .unwrap()
            .contains("changed no files"));
        assert_eq!(r.prompts().len(), 1);
        // the diff cannot be read: the reviewers still run, told why
        let mut r = Scripted::new(|s| {
            if s.prompt.starts_with("Eres «EXEC»") {
                (RunStatus::Done, "ok".into(), vec!["a.rs".into()], 1, 0)
            } else {
                ok("rev")
            }
        });
        r.diff = Err("no checkpoint".into());
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(r
            .spec_for("rev")
            .prompt
            .contains("No hay diff disponible: no checkpoint"));
        assert!(rec.notes.iter().any(|n| n.contains("diff is unavailable")));
    }

    #[test]
    fn synthesis_merges_the_reports_by_a_role_or_leaves_them_to_the_orchestrator() {
        let r = Scripted::new(|s| {
            if s.prompt.starts_with("Eres «SINT»") {
                (RunStatus::Done, "informe final".into(), Vec::new(), 4, 0)
            } else if s.prompt.starts_with("Eres «B»") {
                (RunStatus::Error, "".into(), Vec::new(), 1, 0)
            } else {
                ok("hallazgo de A")
            }
        });
        let team = team_of(
            "synthesis",
            "",
            vec![role("a", ""), role("b", "")],
            Some(role("sint", "")),
        );
        let rec = run_team(&r, &team, &request("tarea"), &|_| {});
        // the synthesizer ran last, once, and saw what each role said and who failed
        let p = r.spec_for("sint").prompt;
        assert!(
            p.contains("### A (role)") && p.contains("hallazgo de A"),
            "{p}"
        );
        assert!(
            p.contains("## Roles sin informe") && p.contains("B (error"),
            "{p}"
        );
        assert!(p.contains("Conflictos") && p.contains("Prioridades") && p.contains("Qué aplicar"));
        assert_eq!(r.prompts().len(), 3);
        let syn = rec.synthesis.as_ref().unwrap();
        assert_eq!(
            (syn.by.as_str(), syn.report.as_deref()),
            ("sint", Some("informe final"))
        );
        assert_eq!(rec.entries.last().unwrap().phase, Phase::Synthesis);
        assert_eq!(rec.status, TeamStatus::Partial);
        // without a synthesizer role the orchestrator gets the merged prompt
        let r = Scripted::new(|_| ok("hallazgo"));
        let team = team_of("synthesis", "", vec![role("a", ""), role("b", "")], None);
        let rec = run_team(&r, &team, &request("tarea"), &|_| {});
        let syn = rec.synthesis.unwrap();
        assert_eq!(syn.by, "orchestrator");
        assert!(syn.prompt.unwrap().contains("hallazgo"));
        assert_eq!(r.prompts().len(), 2, "no extra run");
        // when nothing produced a report there is nothing to merge
        let r = Scripted::new(|_| (RunStatus::Error, String::new(), Vec::new(), 0, 0));
        let team = team_of("synthesis", "", vec![role("a", "")], Some(role("sint", "")));
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert_eq!(rec.entries[1].state, RoleState::Skipped);
        assert_eq!(rec.status, TeamStatus::Error);
        assert_eq!(r.prompts().len(), 1);
    }

    #[test]
    fn when_skips_the_roles_whose_files_are_not_touched() {
        let team = team_of(
            "broadcast",
            "",
            vec![
                role("front", "when=[\"**/*.tsx\"]\n"),
                role("back", "when=[\"src/**/*.rs\"]\n"),
                role("any", ""),
            ],
            None,
        );
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = Some(vec!["web/App.tsx".into(), "README.md".into()]);
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        let by = |n: &str| rec.entry(n).unwrap().clone();
        assert_eq!(by("front").state, RoleState::Done);
        assert_eq!(by("back").state, RoleState::Skipped);
        assert!(by("back")
            .reason
            .unwrap()
            .contains("none of the touched files matches"));
        assert_eq!(by("any").state, RoleState::Done);
        assert_eq!(r.prompts().len(), 2);
        assert_eq!(
            rec.status,
            TeamStatus::Done,
            "a skipped role is not a failure"
        );
        // explicit files win over the project's changes
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = Some(vec![]);
        let mut req = request("t");
        req.files = Some(vec!["src/a/b.rs".into()]);
        let rec = run_team(&r, &team, &req, &|_| {});
        assert_eq!(rec.entry("back").unwrap().state, RoleState::Done);
        assert_eq!(rec.entry("front").unwrap().state, RoleState::Skipped);
        // an untouched project skips them all, and says how to run anyway
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = Some(vec![]);
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(rec
            .entry("front")
            .unwrap()
            .reason
            .as_deref()
            .unwrap()
            .contains("--all"));
        // `--all`
        let mut req = request("t");
        req.ignore_when = true;
        let r = Scripted::new(|_| ok("x"));
        let rec = run_team(&r, &team, &req, &|_| {});
        assert!(rec.entries.iter().all(|e| e.state == RoleState::Done));
        // not a git repository: the roles run, with a note
        let mut r = Scripted::new(|_| ok("x"));
        r.touched = None;
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        assert!(rec.entries.iter().all(|e| e.state == RoleState::Done));
        assert!(rec
            .notes
            .iter()
            .any(|n| n.contains("touched files are unknown")));
    }

    #[test]
    fn the_team_budget_is_the_sum_of_the_roles() {
        // pure allocation
        assert_eq!(allocate_budget(None, 0, 0, 3, Some(5)).unwrap(), Some(5));
        assert_eq!(allocate_budget(None, 0, 0, 3, None).unwrap(), None);
        assert_eq!(
            allocate_budget(Some(900), 0, 0, 3, None).unwrap(),
            Some(300)
        );
        assert_eq!(
            allocate_budget(Some(900), 0, 0, 3, Some(100)).unwrap(),
            Some(100)
        );
        assert_eq!(
            allocate_budget(Some(900), 0, 0, 3, Some(5000)).unwrap(),
            Some(900)
        );
        assert_eq!(
            allocate_budget(Some(900), 500, 300, 3, None).unwrap(),
            Some(100)
        );
        assert!(allocate_budget(Some(900), 600, 300, 3, None)
            .unwrap_err()
            .contains("spent"));
        // through a run: each role is capped, and what the first ones used is not given again
        let r = Scripted::new(|_| (RunStatus::Done, "x".into(), Vec::new(), 400, 0));
        let team = team_of(
            "broadcast",
            "budget_tokens=1000\nmax_concurrent=1\n",
            vec![role("a", ""), role("b", ""), role("c", ""), role("d", "")],
            None,
        );
        let rec = run_team(&r, &team, &request("t"), &|_| {});
        let caps: Vec<Option<u64>> = rec.entries.iter().map(|e| e.budget_tokens).collect();
        assert_eq!(caps[0], Some(250));
        assert_eq!(lock(&r.seen)[0].budget_tokens, Some(250));
        // 400 tokens each: after three roles 1200 > 1000, the fourth finds nothing left
        assert_eq!(
            rec.entries[3].state,
            RoleState::Skipped,
            "{:?}",
            rec.entries
                .iter()
                .map(|e| (e.state, e.budget_tokens))
                .collect::<Vec<_>>()
        );
        assert!(rec.entries[3]
            .reason
            .as_deref()
            .unwrap()
            .contains("budget is spent"));
        assert_eq!(rec.budget_tokens, Some(1000));
        // a role's own budget is respected, and a request can only lower the team's
        let r = Scripted::new(|_| ok("x"));
        let team = team_of(
            "broadcast",
            "budget_tokens=1000\n",
            vec![role("a", "budget_tokens=50\n"), role("b", "")],
            None,
        );
        let mut req = request("t");
        req.budget_tokens = Some(400);
        let rec = run_team(&r, &team, &req, &|_| {});
        assert_eq!(rec.budget_tokens, Some(400));
        assert_eq!(r.spec_for("a").budget_tokens, Some(50));
        assert_eq!(r.spec_for("b").budget_tokens, Some(200));
    }

    #[test]
    fn cancelling_the_team_cancels_every_running_role_and_starts_no_other() {
        let r = Arc::new(Scripted::new(|_| {
            (RunStatus::Done, "x".into(), Vec::new(), 1, 5000)
        }));
        let team = team_of(
            "broadcast",
            "max_concurrent=2\n",
            vec![role("a", ""), role("b", ""), role("c", ""), role("d", "")],
            None,
        );
        let id_seen = Arc::new(Mutex::new(None::<String>));
        let rr = r.clone();
        let seen = id_seen.clone();
        let started = Instant::now();
        let h = std::thread::scope(|sc| {
            let t = sc.spawn(|| {
                run_team(&*rr, &team, &request("t"), &|id| {
                    *lock(&seen) = Some(id.to_string())
                })
            });
            // wait until two roles run, then cancel through the marker, like `team cancel`
            let until = Instant::now() + Duration::from_secs(5);
            while r.now.load(Ordering::SeqCst) < 2 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            let id = lock(&id_seen).clone().expect("the team id is announced");
            r.reg.request_team_cancel(&id).unwrap();
            t.join().unwrap()
        });
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the roles stopped early"
        );
        assert_eq!(h.status, TeamStatus::Cancelled);
        let states: Vec<RoleState> = h.entries.iter().map(|e| e.state).collect();
        assert_eq!(
            states
                .iter()
                .filter(|s| **s == RoleState::Cancelled)
                .count(),
            4,
            "{states:?}"
        );
        assert_eq!(r.prompts().len(), 2, "the queued roles never started");
        // the marker is cleaned up
        assert!(!r.reg.team_cancel_requested(&h.team_run_id));
    }

    #[test]
    fn dry_specs_show_each_roles_prompt_and_limits_without_running() {
        let r = Scripted::new(|_| ok("x"));
        let team = team_of(
            "review",
            "executor=\"exec\"\nbudget_tokens=900\n",
            vec![
                role("exec", "permission=\"accept-edits\"\n"),
                role("rev", ""),
            ],
            Some(role("sint", "")),
        );
        let specs = dry_specs(&r, &team, &request("la tarea"));
        assert_eq!(specs.len(), 3);
        assert!(r.prompts().is_empty(), "nothing ran");
        assert_eq!(specs[0].0.phase, Phase::Executor);
        assert!(specs[0].1.worktree && specs[0].1.prompt.contains("la tarea"));
        assert!(specs[1].1.prompt.contains("cuando termine"));
        assert_eq!(specs[2].0.phase, Phase::Synthesis);
        assert_eq!(specs[0].1.budget_tokens, Some(300));
        let req = spec_to_request(&specs[0].1);
        assert_eq!(
            (req.permission, req.worktree, req.agent.as_str()),
            (Permission::AcceptEdits, true, "codex")
        );
    }
}
