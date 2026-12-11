use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::mcp::CallState;
use crate::output::{cap_chars, RunStatus};
use crate::policy::{Permission, RefusalCode};

use crate::teams::glob;
use crate::teams::record::{Phase, RoleEntry, RoleState, Synthesis, TeamRecord, TeamStatus};
use super::spec::{
    allocate_budget, review_extra, role_prompt, role_spec, synthesis_prompt, SpecInput,
};
use super::{
    ms_of, plan_entries, state_of, Mode, ResolvedTeam, Role, RoleRunner, TeamRequest, MAX_TASK_CHARS,
    SLOT_WAIT,
};

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

struct Job<'a> {
    idx: usize,
    role: &'a Role,
    task: String,
    /// What this role adds to the prompt: the diff a reviewer reviews, the reports a synthesis merges.
    extra: Option<String>,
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

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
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
        // the prompt states the limit this role really got, so it is built once the budget is known
        let prompt = role_prompt(
            &self.team.team,
            job.role,
            &job.task,
            job.extra.as_deref(),
            budget,
        );
        let spec = role_spec(&SpecInput {
            team: &self.team.team,
            role: job.role,
            prompt,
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
                    task: task.to_string(),
                    extra: None,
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
                        task: task.to_string(),
                        extra: Some(extra.clone()),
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
                    task: task.to_string(),
                    extra: Some(merged),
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
