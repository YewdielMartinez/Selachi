use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chat_core::{
    ChatError, ChatStore, ThreadId, ThreadLink, ThreadRecord, ThreadRuntime, ThreadSpec,
    ThreadStatus, ToolStatus,
};
use parking_lot::Mutex;

use crate::agents::agent_name;
use crate::approval_policy::OwnedScope;
use crate::events::{EventLog, Recorder};
use crate::output::{cap_chars, diff_stat_of, CostOut, RunResult, RunStatus, UsageOut};
use crate::policy::{
    Permission, Refusal, RefusalCode, ENV_DELEGATION_DEPTH, ENV_PARENT_PERMISSION, ENV_PARENT_TAB,
    ENV_PARENT_THREAD,
};
use crate::profiles::prepare::{claude_tool_args, ExtraArgsGuard, Prepared};
use crate::registry::{RunRecord, MAX_FINAL_PROMPT_CHARS};
use crate::slots::{self, SlotGuard};
use crate::turns::{self, FollowKind, Next, Planner};

use super::approval::{
    denied_note, empty_answer_error, permission_reason, ApprovalCtx, EmptyAnswer,
};
use super::{ms_of, redacted, thread_title, RunRequest, Stop, MAX_SUMMARY_CHARS, POLL};

struct Turn {
    prep: Prepared,
    permission: Permission,
    agent: String,
    slot: SlotGuard,
    prompt: String,
    notes: Vec<String>,
    permission_reason: String,
    store: ChatStore,
    thread: ThreadRecord,
    run_id: String,
    run_dir: PathBuf,
    timeout: Duration,
    record: RunRecord,
    _tool_args: Option<ExtraArgsGuard>,
    recorder: Recorder,
    rt: ThreadRuntime,
    ctx: ApprovalCtx,
    run_start: Instant,
}

use super::Harness;

impl Harness {
    pub(super) fn run_inner(&self, req: RunRequest) -> Result<RunResult, Stop> {
        let mut turn = self.start_turn(req)?;
        let (outcome, last_obs, prior_answer) = self.drive_turn(&mut turn);
        Ok(self.finalize_turn(turn, outcome, last_obs, prior_answer))
    }

    fn start_turn(&self, req: RunRequest) -> Result<Turn, Stop> {

        let now = chat_core::now_ms();

        // 0. the caller as it is now (the parent thread's current permission)
        let (caller, mut caller_notes, parent_lowered) = self.caller_now();

        // 1. the profile (if any), the effective limits (the minimum of profile, config and caller),
        //    the static rules (enabled, allowed agent, permission <= parent, never Full, depth) and
        //    the final prompt, redacted
        let prep = self.prepare_as(&req, &caller)?;
        let cwd = prep.project_root.clone();
        let permission = prep.permission;

        // 2. which agent exactly
        let kind = self.resolver.resolve(&prep.agent)?;
        let agent = agent_name(&kind);

        // 3. daily budget and the agent's weekly usage
        self.check_budgets(&agent, now)?;

        // 4. at most N runs at once, across processes
        let slot = match slots::acquire(&self.data_dir, self.cfg.slots()) {
            Ok(Some(s)) => s,
            Ok(None) => {
                return Err(Refusal::new(
                    RefusalCode::Concurrency,
                    format!(
                        "{} delegated runs are already in flight (max_concurrent = {}); wait for one to finish \
                         (`selachi-agent status <run_id>`) or cancel it",
                        self.cfg.slots(),
                        self.cfg.slots()
                    ),
                )
                .into())
            }
            Err(e) => return Err(Stop::Failed(format!("cannot take a run slot: {e}"))),
        };

        // 5. the prompt was redacted in `prepare`; its notes (lowered permission, redactions) travel on
        let prompt = prep.final_prompt.clone();
        let mut notes: Vec<String> = prep.notes.clone();
        notes.append(&mut caller_notes);
        let permission_reason = permission_reason(&req, &prep, &caller, parent_lowered.as_deref());

        // 6. child thread (+ worktree)
        let mut use_worktree = prep.worktree;
        if use_worktree && in_plan_worktree(&cwd) {
            // A plan task already runs in the plan's own worktree; a nested one would hide the
            // previous tasks' changes from it and from the plan's scope check.
            use_worktree = false;
            notes.push("the plan's worktree is used instead of a new one".into());
        }
        if use_worktree && !matches!(git_svc::Repo::discover(&cwd), Ok(Some(_))) {
            return Err(Refusal::new(
                RefusalCode::NotAGitRepo,
                format!(
                    "--worktree needs a git repository and {} is not inside one",
                    cwd.display()
                ),
            )
            .into());
        }
        let depth = caller.depth.saturating_add(1);
        let store = self.store().map_err(Stop::Failed)?;
        // A parent id that is not a thread of this database (stale or mistyped variable) must not
        // sink the run: `caller_now` already linked it to nothing, limited it to read-only and said so.
        let parent_thread = caller.parent_thread;
        let mut spec = ThreadSpec::new(&cwd, kind.clone());
        if kind == agents_driver::AgentKind::ClaudeCode {
            // The child runs on the account of the chat that delegated it.
            let parent = parent_thread.and_then(|p| {
                let id = ThreadId(p);
                store
                    .get_thread(id)
                    .ok()
                    .flatten()
                    .map(|_| store.thread_config_dir(id))
            });
            spec.config_dir = crate::account::pick_config_dir(
                parent,
                std::env::var(agents_driver::proc::CLAUDE_CONFIG_DIR)
                    .ok()
                    .as_deref(),
                crate::account::active_config_dir_in(&self.data_dir),
            );
        }
        spec.title = Some(thread_title(&agent, &prep.task_prompt));
        spec.model = prep.model.clone();
        spec.effort = prep
            .effort
            .clone()
            .filter(|_| agents_driver::supports_effort(&kind));
        spec.permission = permission.to_driver();
        spec.use_worktree = use_worktree;
        spec.link = Some(ThreadLink {
            parent_thread_id: parent_thread.map(ThreadId),
            parent_tab: caller.parent_tab.clone(),
            depth,
            delegated_by: Some(caller.channel.clone()),
        });
        let thread = match store.create_thread(spec) {
            Ok(t) => t,
            Err(ChatError::NotAGitRepo(p)) => {
                return Err(Refusal::new(
                    RefusalCode::NotAGitRepo,
                    format!("{} is not inside a git repository", p.display()),
                )
                .into())
            }
            Err(e) => return Err(Stop::Failed(format!("cannot create the child thread: {e}"))),
        };
        let run_id = thread.id.0.to_string();
        let run_dir = thread.cwd().to_path_buf();

        // 7. checkpoint: what `diff` and `apply` compare against
        let mut checkpoint_id: Option<String> = None;
        if let Ok(Some(repo)) = git_svc::Repo::discover(&run_dir) {
            match repo.create_checkpoint(&format!("delegacion {run_id} a {agent}")) {
                Ok(cp) => checkpoint_id = Some(cp.id),
                Err(e) => notes.push(format!(
                    "no checkpoint could be taken ({e}); the diff of this run will be unavailable"
                )),
            }
        }

        let timeout = prep.timeout;
        let started_ms = chat_core::now_ms();
        let record = RunRecord {
            run_id: run_id.clone(),
            thread_id: thread.id.0,
            agent: agent.clone(),
            model: prep.model.clone(),
            permission: permission.to_string(),
            cwd: run_dir.clone(),
            project_root: cwd,
            worktree_path: thread.worktree_path.clone(),
            checkpoint_id,
            prompt: cap_chars(&prep.task_prompt, 500),
            parent_thread_id: parent_thread,
            depth,
            started_ms,
            finished_ms: None,
            status: RunStatus::Running,
            runner_pid: std::process::id(),
            runner_start_ms: proc_svc::start_time_of(std::process::id()).and_then(ms_of),
            deadline_ms: started_ms + timeout.as_millis() as i64,
            result: None,
            applied_ms: None,
            profile: prep.profile.clone(),
            final_prompt: Some(cap_chars(&prompt, MAX_FINAL_PROMPT_CHARS)),
            limits: Some(prep.limits.clone()),
            launcher: Some(caller.channel),
            effort: prep.effort.clone(),
            output_format: prep.output_format.map(|f| f.as_str().to_string()),
            context_files: prep.context_files.iter().map(|c| c.path.clone()).collect(),
            continued_from: req.continued_from,
        };
        self.registry.clear_cancel(&run_id);
        if let Err(e) = self.registry.save(&record) {
            return Err(Stop::Failed(format!("cannot write the run record: {e}")));
        }

        if let Some(hook) = &self.on_started {
            hook(&run_id);
        }

        // 8. start the agent (inside its Job Object, through the chat runtime)
        if self.export_env {
            std::env::set_var(ENV_PARENT_PERMISSION, permission.as_str());
            std::env::set_var(ENV_DELEGATION_DEPTH, depth.to_string());
            std::env::set_var(ENV_PARENT_THREAD, run_id.as_str());
            std::env::remove_var(ENV_PARENT_TAB);
        }
        // Claude only: the profile's tool lists become command-line flags of this run's agent
        let tool_args = if prep.tools_enforced {
            match self.extra_args.register(
                &run_dir,
                claude_tool_args(&prep.allowed_tools, &prep.denied_tools),
            ) {
                Ok(g) => Some(g),
                Err(e) => return Err(Stop::Failed(e)),
            }
        } else {
            None
        };
        let mut recorder = Recorder::new(
            EventLog::open(self.registry.dir(), &run_id),
            &[record.project_root.as_path(), run_dir.as_path()],
        );
        if self.cfg.loop_action != crate::watchdog::LoopAction::Off {
            recorder.set_watchdog(crate::watchdog::Watchdog::new());
        }
        let rt = match store.open(thread.id) {
            Ok(rt) => rt,
            Err(e) => return Err(Stop::Failed(format!("cannot open the child thread: {e}"))),
        };
        let ctx = ApprovalCtx {
            mode: prep.approvals,
            allowed: prep.allowed_commands.clone(),
            scope: OwnedScope::new(&record.project_root, &run_dir),
            profile_path: prep.profile_path.clone(),
            profile_scope: prep.profile_scope,
            denials_logged: 0,
            refused: 0,
            last_refused: None,
            turn_denials: Vec::new(),
        };

        let run_start = Instant::now();

        Ok(Turn {
            prep,
            permission,
            agent,
            slot,
            prompt,
            notes,
            permission_reason,
            store,
            thread,
            run_id,
            run_dir,
            timeout,
            record,
            _tool_args: tool_args,
            recorder,
            rt,
            ctx,
            run_start,
        })
    }

    fn drive_turn(&self, turn: &mut Turn) -> (Outcome, turns::Observation, String) {
        let mut outcome = match turn
            .rt
            .send(std::mem::take(&mut turn.prompt), Vec::new())
        {
            Ok(()) => self.wait(
                &turn.rt,
                &mut turn.record,
                &mut turn.ctx,
                &mut turn.recorder,
                turn.prep.budget_tokens,
                turn.timeout,
                &mut turn.notes,
            ),
            Err(e) => Outcome::Failed(format!("cannot send the prompt: {e}")),
        };
        let mut planner = Planner::new(turn.prep.wait_for_background);
        let mut turn_start = 0usize;
        let mut prior_answer = String::new();
        let last_obs = loop {
            Self::note_denials(&turn.rt, &mut turn.ctx, &mut turn.recorder);
            let obs =
                turn.rt
                    .with_state(|s| turns::observe(s, turn_start, &turn.ctx.turn_denials));
            if !matches!(outcome, Outcome::Done) {
                break obs;
            }
            let Next::FollowUp { kind, text } = planner.after_turn(&obs) else {
                break obs;
            };
            let left = turn.timeout.saturating_sub(turn.run_start.elapsed());
            if left.is_zero() {
                outcome = Outcome::TimedOut;
                break obs;
            }
            if !obs.answer.trim().is_empty() {
                prior_answer = obs.answer.clone();
            }
            turn.notes.push(match kind {
                FollowKind::Background => "el agente terminó el turno con un comando sin terminar; se le pidió esperar y responder con el resultado final".to_string(),
                FollowKind::Denial => format!(
                    "el agente terminó el turno tras {} rechazo(s); se le dijo por qué y se le pidió continuar sin ese comando",
                    obs.denials.len()
                ),
            });
            turn.recorder.sync(&turn.rt);
            turn.recorder.follow_up(kind.as_str(), &text);
            turn_start = turn.rt.with_state(|s| s.messages.len());
            turn.ctx.begin_turn();
            outcome = match turn.rt.send(text, Vec::new()) {
                Ok(()) => {
                    // the user message is in the state (and the thread Working) before we wait
                    turn.rt
                        .wait_for(Duration::from_secs(10), |s| s.messages.len() > turn_start);
                    self.wait(
                        &turn.rt,
                        &mut turn.record,
                        &mut turn.ctx,
                        &mut turn.recorder,
                        turn.prep.budget_tokens,
                        left,
                        &mut turn.notes,
                    )
                }
                Err(e) => Outcome::Failed(format!("cannot send the follow-up: {e}")),
            };
        };
        (outcome, last_obs, prior_answer)
    }

    fn finalize_turn(
        &self,
        turn: Turn,
        outcome: Outcome,
        last_obs: turns::Observation,
        prior_answer: String,
    ) -> RunResult {
        let Turn {
            prep,
            permission,
            agent,
            slot: _slot,
            prompt: _,
            mut notes,
            permission_reason,
            store,
            thread,
            run_id,
            run_dir,
            timeout,
            mut record,
            _tool_args,
            mut recorder,
            rt,
            mut ctx,
            run_start: _,
        } = turn;

        // 9. stop the agent (kills its tree; the Job Object catches stragglers) and collect
        store.close_thread(thread.id);
        let state = rt.snapshot();
        // The agent may have reported the real model it is running (Claude's init event, Codex's
        // thread, an ACP session): prefer that over what was asked for.
        let reported_model = state.model.clone();
        let totals = state.usage;
        let usage = UsageOut::new(
            totals.input,
            totals.output,
            totals.cache_create,
            totals.cache_read,
        );
        let usd = totals.cost_usd();
        let cost = CostOut {
            usd,
            exact: usd > 0.0 && totals.cost_is_exact(),
            source: match (
                totals.cost_reported_usd > 0.0,
                totals.cost_estimated_usd > 0.0,
            ) {
                (true, false) => "reported",
                (false, true) => "estimated",
                (true, true) => "mixed",
                (false, false) => "none",
            }
            .into(),
        };
        let answer = if last_obs.answer.trim().is_empty() {
            prior_answer
        } else {
            last_obs.answer.clone()
        };
        let (mut status, mut reason) = match &outcome {
            Outcome::Done => (RunStatus::Done, None),
            Outcome::Failed(msg) => (RunStatus::Error, Some(redacted(state.error.as_deref().unwrap_or(msg)))),
            Outcome::Cancelled => (RunStatus::Cancelled, Some("cancelled with `selachi-agent cancel`".to_string())),
            Outcome::LoopDetected(detail) => (
                RunStatus::Cancelled,
                Some(format!("bucle detectado: {detail}")),
            ),
            Outcome::TimedOut => (RunStatus::TimedOut, Some(format!("no result within {} s; the agent was interrupted", timeout.as_secs()))),
            Outcome::OverBudget(limit) => (
                RunStatus::BudgetExceeded,
                Some(format!("the run used {} billable tokens, over --budget-tokens {limit}; the agent was interrupted", usage.billable)),
            ),
        };
        // the events log: whatever the last observation missed (the thread was closed since), the
        // refusals the driver made on its own, then the final status
        recorder.observe(&state);
        recorder.commit();
        Self::log_denials(
            state.policy_denied_total,
            &state.policy_denials,
            &mut ctx,
            &mut recorder,
        );
        // An agent that ended its last turn waiting for a command (or with one still running) did not
        // finish: an error that says so, never `done`.
        let mut incomplete = false;
        if status == RunStatus::Done {
            if let Some(problem) = turns::final_problem(prep.wait_for_background, &last_obs) {
                status = RunStatus::Error;
                reason = Some(problem);
                incomplete = true;
            }
        }
        // An agent that ended its turn without saying anything did not do the task, whatever the
        // protocol says: it is an error with what happened and how to fix it, never a silent success.
        if status == RunStatus::Done && answer.trim().is_empty() {
            status = RunStatus::Error;
            reason = Some(empty_answer_error(&EmptyAnswer {
                denied: state.policy_denied_total,
                last_denied: state.policy_denials.last(),
                refused: ctx.refused,
                last_refused: ctx.last_refused.as_deref(),
                stop_reason: state.stop_reason.as_deref(),
                permission,
                thread_id: thread.id.0,
            }));
        }
        recorder.finish(status.as_str());
        if state.policy_denied_total > 0 {
            if let Some(last) = state.policy_denials.last() {
                notes.push(denied_note(state.policy_denied_total, last));
            }
        }
        if let Some(sr) = &state.stop_reason {
            notes.push(format!(
                "el agente terminó el turno con el motivo de parada `{sr}`"
            ));
        }
        let unfinished = state
            .last_assistant()
            .map(|m| {
                m.tool_runs()
                    .filter(|t| t.status == ToolStatus::Cancelled)
                    .count()
            })
            .unwrap_or(0);
        if unfinished > 0 {
            notes.push(format!(
                "{unfinished} herramienta(s) quedaron sin resultado cuando el agente terminó el turno"
            ));
        }

        let summary = if incomplete {
            format!(
                "{}

Último mensaje del agente:
{}",
                reason.clone().unwrap_or_default(),
                cap_chars(&redacted(&answer), MAX_SUMMARY_CHARS / 2)
            )
        } else if answer.trim().is_empty() {
            reason.clone().unwrap_or_default()
        } else {
            cap_chars(&redacted(&answer), MAX_SUMMARY_CHARS)
        };

        if status == RunStatus::Done
            && prep.output_format == Some(crate::profiles::OutputFormat::Json)
        {
            if let Some(problem) = crate::profiles::prepare::json_reply_problem(&answer) {
                notes.push(format!("output_format = json: {problem}"));
            }
        }

        if let Some(l) = record.limits.as_ref().filter(|l| l.auto_approved > 0) {
            notes.push(format!(
                "{} request(s) were approved without asking (approvals = {}); the last ones are in the run record (limits.auto_approved_commands)",
                l.auto_approved, l.approvals
            ));
        }

        let (files_changed, diff_stat) =
            match (&record.checkpoint_id, git_svc::Repo::discover(&run_dir)) {
                (Some(cp), Ok(Some(repo))) => {
                    let files = repo
                        .changed_files_since(cp)
                        .map(|v| {
                            v.into_iter()
                                .map(|c| c.path.to_string_lossy().replace('\\', "/"))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let stat = repo
                        .diff_since_checkpoint(cp)
                        .map(|d| diff_stat_of(&d))
                        .unwrap_or_default();
                    (files, stat)
                }
                _ => (Vec::new(), Default::default()),
            };

        let finished_ms = chat_core::now_ms();
        let run_model = reported_model.or_else(|| prep.model.clone());
        let result = RunResult {
            run_id: Some(run_id.clone()),
            status,
            summary,
            files_changed,
            diff_stat,
            usage,
            cost,
            worktree_path: record
                .worktree_path
                .as_ref()
                .map(|p| store::paths::clean_display(&p.to_string_lossy())),
            agent: Some(agent),
            permission: Some(permission.to_string()),
            thread_id: Some(thread.id.0),
            reason,
            code: None,
            notes,
            profile: prep.profile,
            permission_reason: Some(permission_reason),
            model: run_model,
            started_ms: Some(record.started_ms),
            finished_ms: Some(finished_ms),
            duration_ms: Some((finished_ms - record.started_ms).max(0)),
        };
        record.status = status;
        record.finished_ms = Some(finished_ms);
        if result.model.is_some() {
            record.model = result.model.clone();
        }
        record.result = Some(result.clone());
        if let Err(e) = self.registry.save(&record) {
            log::warn!("agent_harness: cannot write the final run record: {e}");
        }
        self.registry.clear_cancel(&run_id);
        result
    }

    /// Wait for the turn to end, answering approvals and enforcing timeout, cancel and token budget.
    #[allow(clippy::too_many_arguments)]
    fn wait(
        &self,
        rt: &ThreadRuntime,
        record: &mut RunRecord,
        ctx: &mut ApprovalCtx,
        rec: &mut Recorder,
        budget_tokens: Option<u64>,
        timeout: Duration,
        notes: &mut Vec<String>,
    ) -> Outcome {
        let start = Instant::now();
        let deadline = start + timeout;
        let handled: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
        loop {
            rec.sync(rt);
            for alert in rec.take_alerts() {
                notes.push(format!("bucle detectado: {}", alert.detail));
                if self.cfg.loop_action == crate::watchdog::LoopAction::Stop {
                    let _ = rt.interrupt();
                    return Outcome::LoopDetected(alert.detail);
                }
            }
            let (total, kept) =
                rt.with_state(|s| (s.policy_denied_total, s.policy_denials.clone()));
            Self::log_denials(total, &kept, ctx, rec);
            if self.registry.cancel_requested(&record.run_id) {
                let _ = rt.interrupt();
                return Outcome::Cancelled;
            }
            if Instant::now() >= deadline {
                let _ = rt.interrupt();
                return Outcome::TimedOut;
            }
            if let Some(limit) = budget_tokens {
                let used = rt.with_state(|s| s.usage.input + s.usage.output + s.usage.cache_create);
                if used > limit {
                    let _ = rt.interrupt();
                    return Outcome::OverBudget(limit);
                }
            }
            let silent = rt.with_state(turns::trailing_silent_failures);
            if silent >= turns::MAX_SILENT_FAILURES {
                let _ = rt.interrupt();
                return Outcome::Failed(format!(
                    "Detenido: las últimas {silent} llamadas de herramienta del agente fallaron sin ningún mensaje (cada lectura o edición respondió solo con su ruta).                      Suele pasar después de un comando rechazado o con una ruta que el agente no puede usar; abre el hilo {} para ver qué intentaba.",
                    record.thread_id
                ));
            }
            let pending: Vec<(String, String, String)> = {
                let seen = handled.lock();
                rt.with_state(|s| {
                    s.pending_approvals()
                        .into_iter()
                        .filter(|a| !seen.contains(&a.request_id))
                        .map(|a| (a.request_id.clone(), a.tool.clone(), a.detail.clone()))
                        .collect()
                })
            };
            for (request_id, tool, detail) in pending {
                handled.lock().insert(request_id.clone());
                self.answer_approval(
                    rt,
                    record,
                    ctx,
                    rec,
                    &request_id,
                    &tool,
                    &detail,
                    deadline,
                    notes,
                );
            }
            let (status, error) = rt.with_state(|s| (s.status, s.error.clone()));
            match status {
                ThreadStatus::Done => return Outcome::Done,
                ThreadStatus::Error => {
                    return Outcome::Failed(
                        error.unwrap_or_else(|| "the agent reported an error".into()),
                    )
                }
                _ => {}
            }
            rt.wait_for(POLL, |s| {
                matches!(s.status, ThreadStatus::Done | ThreadStatus::Error)
                    || s.pending_approvals()
                        .iter()
                        .any(|a| !handled.lock().contains(&a.request_id))
            });
        }
    }
}

enum Outcome {
    Done,
    Failed(String),
    Cancelled,
    TimedOut,
    OverBudget(u64),
    /// The loop watchdog asked to stop the run (`[delegation] loop_action = "stop"`).
    LoopDetected(String),
}

/// Whether `cwd` is inside a plan's worktree (branch `selachi/plan-<id>`, see [`crate::plan`]).
fn in_plan_worktree(cwd: &std::path::Path) -> bool {
    matches!(git_svc::Repo::discover(cwd), Ok(Some(repo))
        if repo.status().ok().and_then(|s| s.branch).is_some_and(|b| b.starts_with("selachi/plan-")))
}
